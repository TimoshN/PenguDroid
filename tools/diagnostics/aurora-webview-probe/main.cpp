// Offline probe for Aurora's Qt WebView. No Android process or user profile.
#include <auroraapp.h>
#include <webenginecontext.h>
#include <QGuiApplication>
#include <QDir>
#include <QFile>
#include <QQmlContext>
#include <QQuickView>
#include <QQuickItem>
#include <QQuickItemGrabResult>
#include <QStandardPaths>
#include <QTimer>
#include <QTcpServer>
#include <QTcpSocket>
#include <QUuid>
#include "frames.h"
#include "aurorawebcontext.h"

class Probe : public QObject {
    Q_OBJECT
    QFile output;
    QSharedPointer<QQuickItemGrabResult> grab;
    QTcpServer server;
    const QByteArray path = "/" + QUuid::createUuid().toByteArray().toHex();
public:
    Probe() {
        const auto dir = QStandardPaths::writableLocation(QStandardPaths::CacheLocation);
        QDir().mkpath(dir);
        output.setFileName(dir + "/probe.log");
        output.open(QIODevice::WriteOnly | QIODevice::Truncate);
        note("start");
    }

    Q_INVOKABLE void note(const QString &line) {
        qInfo("web-probe: %s", qPrintable(line));
        if (output.isOpen()) {
            output.write(line.toUtf8() + '\n');
            output.flush();
        }
    }

    // Bind only to loopback, use an unguessable path and never log cookie values.
    Q_INVOKABLE QString cookieOrigin() {
        if (!server.listen(QHostAddress::LocalHost)) {
            note("loopback: " + server.errorString());
            return {};
        }
        connect(&server, &QTcpServer::newConnection, this, [this] {
            while (auto *peer = server.nextPendingConnection()) {
                peer->setReadBufferSize(8192);
                connect(peer, &QTcpSocket::disconnected, peer, &QObject::deleteLater);
                QTimer::singleShot(4000, peer, &QTcpSocket::close);
                connect(peer, &QTcpSocket::readyRead, peer, [this, peer] {
                    if (!peer->peek(8192).contains("\r\n\r\n")) return;
                    const QByteArray req = peer->readAll();
                    const QByteArray get = "GET " + path;
                    if (req.startsWith(get + " HTTP/")) {
                        peer->write("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n"
                                    "Set-Cookie: pd_http=server; Path=/; HttpOnly; SameSite=Strict\r\n"
                                    "Connection: close\r\n\r\n<!doctype html><body>Cookie probe<script>"
                                    "document.cookie='pd_js=client; Path=/; SameSite=Strict';"
                                    "fetch(location.pathname+'/check').then(function(){document.title='checked'})"
                                    "</script>");
                    } else if (req.startsWith(get + "/expire HTTP/")) {
                        peer->write("HTTP/1.1 204 No Content\r\nCache-Control: no-store\r\n"
                                    "Set-Cookie: pd_http=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict\r\n"
                                    "Set-Cookie: pd_js=; Path=/; Max-Age=0; SameSite=Strict\r\n"
                                    "Connection: close\r\n\r\n");
                    } else if (req.startsWith(get + "/check HTTP/") || req.startsWith(get + "/after-expiry HTTP/")) {
                        const bool expired = req.startsWith(get + "/after-expiry ");
                        note(QString(expired ? "after expiry httpOnly=%1 js=%2" : "cookie sent httpOnly=%1 js=%2")
                             .arg(req.contains("pd_http=server")).arg(req.contains("pd_js=client")));
                        peer->write("HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
                    } else peer->write("HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n");
                    peer->disconnectFromHost();
                });
            }
        });
        return QString("http://127.0.0.1:%1%2").arg(server.serverPort()).arg(QString::fromLatin1(path));
    }

    // Exercise the replica's actual Qt input routing, not a JS click().
    Q_INVOKABLE void tap(QQuickItem *mirror, bool down) {
        if (!mirror || !mirror->window()) return;
        auto *window = mirror->window();
        const auto point = mirror->mapToScene({mirror->width() / 2, mirror->height() / 2});
        QMouseEvent event(down ? QEvent::MouseButtonPress : QEvent::MouseButtonRelease,
                          point, Qt::LeftButton, down ? Qt::LeftButton : Qt::NoButton, Qt::NoModifier);
        QCoreApplication::sendEvent(window, &event);
        note(QString("mirror tap down=%1 accepted=%2").arg(down).arg(event.isAccepted()));
    }

    Q_INVOKABLE int addOne(int value) {
        note(QString("native addOne input=%1").arg(value));
        return value == 41 ? 42 : -1;
    }

    // Sample only the synthetic scene, never the desktop or other apps.
    Q_INVOKABLE void sample(QQuickItem *scene) {
        if (grab || !scene) return;
        grab = scene->grabToImage(QSize(64, 128));
        if (!grab) { note("grab rejected"); return; }
        connect(grab.data(), &QQuickItemGrabResult::ready, this, [this] {
            auto image = grab->image();
            if (image.isNull()) note("empty image");
            else note(QString("direct=%1 texture=%2")
                     .arg(QColor::fromRgba(image.pixel(32, 32)).name())
                     .arg(QColor::fromRgba(image.pixel(32, 96)).name()));
            grab.reset();
        });
    }
};

int main(int argc, char **argv) {
    if (argc == 2 && !qstrcmp(argv[1], "--consume-frame")) return Frames::receive(argc, argv);
    if (!prepareWebViewStorage("io.github.denizomer10", "PenguWebProbe")) return 1;
    Aurora::WebView::WebEngineContext::StartProcess(argc, argv);
    QCoreApplication::setAttribute(Qt::AA_ShareOpenGLContexts);
    QScopedPointer<QGuiApplication> app(Aurora::Application::application(argc, argv));
    app->setOrganizationName("io.github.denizomer10");
    app->setApplicationName("PenguWebProbe");
    Probe probe;
    Frames frames;
    QObject::connect(&frames, &Frames::report, &probe, &Probe::note);
    QScopedPointer<QQuickView> view(Aurora::Application::createView());
    Aurora::WebView::WebEngineContext::InitBrowser();
    probe.note("browser initialized");
    view->rootContext()->setContextProperty("probe", &probe);
    view->setResizeMode(QQuickView::SizeRootObjectToView);
    view->setSource(QUrl("qrc:/probe.qml"));
    if (view->status() == QQuickView::Error) {
        for (const auto &error : view->errors()) probe.note(error.toString());
        return 2;
    }
    auto *mirror = view->rootObject()->findChild<QQuickItem *>("mirror");
    if (!mirror) return 3;
    frames.watch(view.data(), mirror);
    QObject::connect(view->rootObject(), SIGNAL(checkFrame()), &frames, SLOT(request()));
    view->show();
    frames.startReceiver();
    QTimer::singleShot(25000, app.data(), [&probe] {
        probe.note("done");
        QCoreApplication::quit();
    });
    return app->exec();
}

#include "main.moc"
