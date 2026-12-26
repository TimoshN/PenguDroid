// SPDX-License-Identifier: Apache-2.0
#include "aurorawebview.h"

#include <QDataStream>
#include <QElapsedTimer>
#include <QThread>
#include <QTimer>
#include <QGuiApplication>
#include <QFile>
#include <QStandardPaths>
#include <QJsonDocument>
#include <QJsonObject>
#include <QQmlComponent>
#include <QQmlContext>
#include <QQuickItem>
#include <QQmlEngine>
#include <QQuickRenderControl>
#include <QQuickWindow>
#include <QOffscreenSurface>
#include <QOpenGLContext>
#include <QOpenGLFramebufferObject>
#include <QPointer>
#include <webenginecontext.h>
#include <QtEndian>
#include <sys/socket.h>
#include <unistd.h>

namespace {
constexpr int limit = 4 * 1024 * 1024;
}

// A worker must not map another Wayland window, steal focus or own an
// application card. Render just the selected WebView into a private FBO.
class BrowserScene {
public:
    QOpenGLContext gl;
    QOffscreenSurface surface;
    QQuickRenderControl control;
    QQuickWindow window{&control};
    QQmlEngine engine;
    std::unique_ptr<QOpenGLFramebufferObject> fbo;
    QPointer<QQuickItem> root;
    bool initialized = false;

    bool init() {
        gl.setShareContext(QOpenGLContext::globalShareContext());
        if (!gl.create()) return false;
        surface.setFormat(gl.format());
        surface.create();
        if (!surface.isValid() || !gl.makeCurrent(&surface)) return false;
        control.initialize(&gl);
        initialized = true;
        window.setColor(Qt::transparent);
        return true;
    }

    ~BrowserScene() {
        if (initialized) {
            gl.makeCurrent(&surface);
            delete root.data();
            control.invalidate();
        }
    }

    QImage capture(QQuickItem *item, const QSize &size) {
        if (!root || !gl.makeCurrent(&surface)) return {};
        if (!fbo || fbo->size() != size) {
            fbo.reset(new QOpenGLFramebufferObject(size, QOpenGLFramebufferObject::CombinedDepthStencil));
            if (!fbo->isValid()) { fbo.reset(); return {}; }
            window.setGeometry(0, 0, size.width(), size.height());
            window.setRenderTarget(fbo.get());
        }
        for (auto *child : root->childItems()) child->setX(child == item ? 0 : -8192);
        item->setTransformOrigin(QQuickItem::TopLeft);
        item->setScale(qMin(size.width() / item->width(), size.height() / item->height()));
        control.polishItems();
        control.sync();
        control.render();
        window.resetOpenGLState();
        return fbo->toImage();
    }
};

AuroraWebView::AuroraWebView() : scene(new BrowserScene) {}
AuroraWebView::~AuroraWebView() = default;

bool AuroraWebView::start(int fd) {
    if (!socket.setSocketDescriptor(fd) || !scene->init()) return false;
    Aurora::WebView::WebEngineContext::InitBrowser();
    auto *context = scene->engine.rootContext();
    context->setContextProperty("webChannel", this);
    trace = QFile::remove(QStandardPaths::writableLocation(QStandardPaths::CacheLocation)
                          + QStringLiteral("/webview-trace-once"));
    context->setContextProperty("webTrace", trace);
    QQmlComponent component(&scene->engine, QUrl("qrc:/qml/AuroraBrowser.qml"));
    auto *root = qobject_cast<QQuickItem *>(component.create(context));
    if (!root) {
        qWarning() << "aurora-webview:" << component.errors();
        return false;
    }
    scene->root = root;
    root->setParentItem(scene->window.contentItem());
    socket.setReadBufferSize(limit + 4);
    connect(&socket, &QLocalSocket::readyRead, this, &AuroraWebView::receive);
    connect(&socket, &QLocalSocket::disconnected, qApp, &QCoreApplication::quit);
    return true;
}

void AuroraWebView::receive() {
    pending += socket.readAll();
    while (pending.size() >= 4) {
        const quint32 size = qFromBigEndian<quint32>(reinterpret_cast<const uchar *>(pending.constData()));
        if (!size || size > limit) { socket.abort(); return; }
        if (pending.size() < int(size) + 4) return;
        const auto packet = pending.mid(4, size);
        pending.remove(0, size + 4);
        const auto object = QJsonDocument::fromJson(packet).object();
        if (object.isEmpty()) { socket.abort(); return; }
        const auto op = object.value("op").toString();
        int id = object.value("id").toInt();
        if (op == "hostActive") active = object.value("value").toBool();
        else if (op == "ack") busy.remove(id);
        else if (op == "return") {
            if (waiting == id && object.value("request").toInt() == serial)
                reply = object.value("value").toString();
        } else if (waiting) {
            // Do not reenter QML or spin a nested event loop during a synchronous call.
            QTimer::singleShot(0, this, [this, packet] { emit command(QString::fromUtf8(packet)); });
        } else emit command(QString::fromUtf8(packet));
    }
}

void AuroraWebView::send(const QString &json) {
    if (!socket.isOpen()) return;
    const auto bytes = json.toUtf8();
    if (bytes.isEmpty() || bytes.size() > limit || socket.bytesToWrite() > 2 * limit) {
        socket.abort();
        return;
    }
    QDataStream out(&socket);
    out << qint32(bytes.size());
    socket.write(bytes);
}

QString AuroraWebView::call(int id, const QString &payload) {
    // Only the optional JavaScriptHandler on newer Aurora releases uses
    // this path. Never process unrelated Qt events while CEF waits.
    if (QThread::currentThread() != thread() || waiting || id <= 0 ||
            payload.size() > 65536 || !socket.isOpen()) return "[null]";
    waiting = id;
    serial = serial == INT_MAX ? 1 : serial + 1;
    reply.clear();
    QJsonObject msg{{"id", id}, {"op", "interface"}, {"value", payload}, {"request", serial}};
    send(QString::fromUtf8(QJsonDocument(msg).toJson(QJsonDocument::Compact)));
    QElapsedTimer timer;
    timer.start();
    while (reply.isEmpty() && socket.isOpen()) {
        const int remaining = 500 - int(timer.elapsed());
        if (remaining <= 0) break;
        if (!socket.bytesAvailable() && !socket.waitForReadyRead(remaining)) break;
        if (socket.bytesAvailable()) receive();
    }
    waiting = 0;
    return reply.isEmpty() ? QStringLiteral("[null]") : reply;
}

void AuroraWebView::forget(int id) {
    varied.remove(id);
    previous.remove(id);
    busy.remove(id);
}

void AuroraWebView::capture(int id, QQuickItem *item) {
    if (!item || busy.contains(id) || !socket.isOpen() || socket.bytesToWrite() > limit ||
            !active) return;
    // Canvas path: one outstanding image per view, at most 1 MP. The
    // receiver ACKs on its view looper, not the socket thread.
    QSize size(int(item->width()), int(item->height()));
    if (size.isEmpty()) return;
    if (size.width() > 1024 || size.height() > 1024) size.scale(1024, 1024, Qt::KeepAspectRatio);
    const int fence = item->property("requested").toInt();
    busy.insert(id);
    const auto raw = scene->capture(item, size);
    if (raw.isNull()) { busy.remove(id); return; }
    if (raw == previous.value(id)) {
        busy.remove(id);
        item->setProperty("unchanged", qMin(5, item->property("unchanged").toInt() + 1));
        item->setProperty("presented", fence);
        return;
    }
    item->setProperty("unchanged", 0);
    const auto image = raw.convertToFormat(QImage::Format_RGBA8888_Premultiplied);
    const int bytes = image.byteCount();
    if (!bytes || bytes > limit || socket.bytesToWrite() > limit) { busy.remove(id); return; }
    if (!previous.contains(id))
        qInfo("aurora-webview: first frame id=%d size=%dx%d", id, image.width(), image.height());
    if (trace && !varied.contains(id)) {
        const auto corner = raw.pixel(0, 0);
        for (int y = 0; y < raw.height() && !varied.contains(id); y += 8) {
            for (int x = 0; x < raw.width(); x += 8) {
                if (raw.pixel(x, y) != corner) {
                    varied.insert(id);
                    qInfo("aurora-webview: nonuniform id=%d", id);
                    break;
                }
            }
        }
    }
    previous.insert(id, raw);
    QDataStream out(&socket);
    out << qint32(-bytes) << qint32(id) << qint32(image.width()) << qint32(image.height());
    socket.write(reinterpret_cast<const char *>(image.constBits()), bytes);
    // The socket preserves order: ART posts the new bitmap before this
    // signal's callback, even when requests arrive during a grab.
    item->setProperty("presented", fence);
}
