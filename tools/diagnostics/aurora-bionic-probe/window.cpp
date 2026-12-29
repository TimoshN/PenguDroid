// Presentation end of the diagnostic's single-buffer software display.
// The guest can only write between a request and its ready notification.
#include <auroraapp.h>
#include <QGuiApplication>
#include <QImage>
#include <QPainter>
#include <QMouseEvent>
#include <ctime>
#include <QQuickPaintedItem>
#include <QQuickView>
#include <QScopedPointer>
#include <QSocketNotifier>
#include <QTimer>
#include <cstdio>
#include <sys/mman.h>
#include <sys/socket.h>
#include <unistd.h>

namespace {
constexpr int widthPx = 480;
constexpr int heightPx = 720;
constexpr size_t bytes = widthPx * heightPx * 4;

class Display final : public QQuickPaintedItem {
public:
    Display(QQuickItem *parent, int fd) : QQuickPaintedItem(parent), channel(fd) {
        // Qt Quick delivers the primary touch as a mouse sequence.
        setAcceptedMouseButtons(Qt::LeftButton);
    }
    void submit(const uchar *pixels) {
        image = QImage(pixels, widthPx, heightPx, QImage::Format_ARGB32).copy();
        update();
    }
    void paint(QPainter *painter) override {
        if (image.isNull()) return;
        painter->setRenderHint(QPainter::SmoothPixmapTransform);
        painter->drawImage(viewport(), image);
    }

    void cancel() {
        if (pressed) pointer(3, last);
        pressed = false;
    }

protected:
    void mousePressEvent(QMouseEvent *event) override {
        if (image.isNull() || !viewport().contains(event->localPos())) {
            event->ignore();
            return;
        }
        pressed = true;
        pointer(0, event->localPos());
        event->accept();
    }
    void mouseMoveEvent(QMouseEvent *event) override {
        if (pressed) pointer(2, event->localPos());
    }
    void mouseReleaseEvent(QMouseEvent *event) override {
        if (pressed) pointer(1, event->localPos());
        pressed = false;
    }
    void mouseUngrabEvent() override { cancel(); }

private:
    QRectF viewport() const {
        QSizeF size(image.size());
        size.scale(width(), height(), Qt::KeepAspectRatio);
        return QRectF((width() - size.width()) / 2, (height() - size.height()) / 2,
                      size.width(), size.height());
    }
    void pointer(quint32 action, const QPointF &point) {
        const QRectF target = viewport();
        if (target.isEmpty()) return;
        last = point;
        const int x = qBound(0, int((point.x() - target.left()) * widthPx / target.width()), widthPx - 1);
        const int y = qBound(0, int((point.y() - target.top()) * heightPx / target.height()), heightPx - 1);
        timespec now{};
        clock_gettime(CLOCK_MONOTONIC, &now);
        const quint32 ms = quint32(now.tv_sec) * 1000u + quint32(now.tv_nsec / 1000000);
        const quint32 packet[] = {action, quint32(x), quint32(y), ms};
        if (send(channel, packet, sizeof(packet), MSG_NOSIGNAL | MSG_DONTWAIT) != sizeof(packet))
            QCoreApplication::exit(4);
    }
    QImage image;
    const int channel;
    bool pressed = false;
    QPointF last;
};
}

extern "C" int pd_present(int argc, char **argv, int socket, int memory)
{
    void *ptr = mmap(nullptr, bytes, PROT_READ, MAP_SHARED, memory, 0);
    if (ptr == MAP_FAILED) return 1;
    QScopedPointer<QGuiApplication> app(Aurora::Application::application(argc, argv));
    app->setOrganizationName(QStringLiteral("io.github.denizomer10"));
    app->setApplicationName(QStringLiteral("PenguDroidBionicProbe"));
    QScopedPointer<QQuickView> view(Aurora::Application::createView());
    view->setColor(Qt::black);
    Display surface(view->contentItem(), socket);
    QObject::connect(app.data(), &QGuiApplication::applicationStateChanged, &surface,
        [&](Qt::ApplicationState state) { if (state != Qt::ApplicationActive) surface.cancel(); });
    auto resize = [&] {
        surface.setWidth(view->width());
        surface.setHeight(view->height());
    };
    QObject::connect(view.data(), &QQuickView::widthChanged, &surface, resize);
    QObject::connect(view.data(), &QQuickView::heightChanged, &surface, resize);
    resize();
    QSocketNotifier ready(socket, QSocketNotifier::Read);
    int submitted = 0;
    int swapped = 0;
    bool pending = false;
    auto request = [&] {
        if (!pending && send(socket, "N", 1, MSG_NOSIGNAL | MSG_DONTWAIT) == 1) pending = true;
    };
    QObject::connect(&ready, &QSocketNotifier::activated, &surface, [&](int) {
        char c;
        if (recv(socket, &c, 1, MSG_DONTWAIT) != 1 || c != 'F' || !pending) {
            ready.setEnabled(false);
            app->exit(2);
            return;
        }
        surface.submit(static_cast<const uchar *>(ptr));
        ++submitted;
        pending = false;
    });
    QObject::connect(view.data(), &QQuickWindow::frameSwapped, &surface, [&] {
        if (submitted && swapped == 0) {
            puts("qt: first Android frame swapped");
            // This is a timed probe, not the normal application launcher.
            QTimer::singleShot(15000, app.data(), &QCoreApplication::quit);
        }
        swapped = submitted;
    }, Qt::QueuedConnection);
    QTimer tick;
    QObject::connect(&tick, &QTimer::timeout, &surface, request);
    tick.start(250);
    view->showFullScreen();
    QTimer::singleShot(75000, app.data(), &QCoreApplication::quit);
    request();
    int status = app->exec();
    // Queue stop after any outstanding request. Keep the read side open
    // until the child exits, so an in-flight reply cannot race with close.
    tick.stop();
    ready.setEnabled(false);
    surface.cancel();
    if (send(socket, "Q", 1, MSG_NOSIGNAL | MSG_DONTWAIT) != 1) {
        shutdown(socket, SHUT_WR);
        status = 3;
    }
    munmap(ptr, bytes);
    printf("qt: submitted=%d last_swapped=%d status=%d\n", submitted, swapped, status);
    return status || !swapped;
}
