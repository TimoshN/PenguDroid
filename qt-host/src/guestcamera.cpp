#include "guestcamera.h"

#include <QDir>
#include <QLibrary>
#include <QPainter>
#include <QStandardPaths>
#include <QTemporaryFile>
#include <QTransform>
#include <utility>
#include <cstdint>

namespace {
// The subset of streamcamera-compat.h common to Aurora StreamCamera 1.6
// and later. Opaque handles are owned by the matching *_unref functions.
struct Manager;
struct Info;
struct Capabilities;
struct Camera;
struct Listener;
struct Buffer;
struct Yuv;
struct CameraInfo { const char *id, *name, *provider; int facing, angle; const char *metadata; };
struct Mode { unsigned width, height, fps; };
struct YuvData {
    const uint8_t *y, *cb, *cr;
    uint16_t yStride, cStride, step, width, height;
    uint64_t timestamp;
};
struct Callbacks {
    void (*frame)(Buffer *, void *);
    void (*error)(const char *, void *);
    void (*parameterChanged)(int, const char *, void *);
};

constexpr int Front = 1;
constexpr int Rear = 2;

QImage toImage(const YuvData &f)
{
    if (!f.y || !f.cb || !f.cr || !f.width || !f.height || f.width > 1920 || f.height > 1920
            || f.yStride < f.width || (f.step != 1 && f.step != 2)
            || f.cStride <= ((f.width - 1) / 2) * f.step)
        return {};
    QImage image(f.width, f.height, QImage::Format_RGB32);
    if (image.isNull())
        return {};
    const auto clamp = [](int v) { return qBound(0, v >> 8, 255); };
    for (int y = 0; y < f.height; ++y) {
        auto *dst = reinterpret_cast<QRgb *>(image.scanLine(y));
        const auto *luma = f.y + y * f.yStride;
        const auto *cb = f.cb + (y / 2) * f.cStride;
        const auto *cr = f.cr + (y / 2) * f.cStride;
        for (int x = 0; x < f.width; ++x) {
            const int c = 298 * qMax(0, int(luma[x]) - 16) + 128;
            const int u = cb[(x / 2) * f.step] - 128;
            const int v = cr[(x / 2) * f.step] - 128;
            dst[x] = qRgb(clamp(c + 409 * v), clamp(c - 100 * u - 208 * v), clamp(c + 516 * u));
        }
    }
    return image;
}
}

struct GuestCamera::Stream {
    explicit Stream(GuestCamera *item) : item(item) {}
    ~Stream()
    {
        if (camera) {
            if (started)
                sc_camera_stop_capture(camera);
            sc_camera_set_listener(camera, nullptr);
            sc_camera_unref(camera);
        }
        if (listener)
            sc_camera_listener_free(listener);
    }

    QLibrary library{QStringLiteral("libstreamcamera-compat.so.0")};
    GuestCamera *item;
    Camera *camera = nullptr;
    Listener *listener = nullptr;
    bool started = false;
    int angle = 0;

    Manager *(*sc_camera_manager_get)();
    int (*sc_camera_manager_get_number_of_cameras)(Manager *);
    Info *(*sc_camera_manager_get_camera_info)(Manager *, int);
    bool (*sc_camera_info_get_data)(Info *, CameraInfo *);
    void (*sc_camera_info_unref)(Info *);
    Capabilities *(*sc_camera_manager_query_capabilities)(Manager *, const char *);
    size_t (*sc_camera_capability_list_size)(Capabilities *);
    bool (*sc_camera_capability_list_item)(Capabilities *, unsigned, Mode *);
    void (*sc_camera_capability_list_unref)(Capabilities *);
    Camera *(*sc_camera_manager_open_camera)(Manager *, const char *);
    Listener *(*sc_camera_listener_alloc)(const Callbacks *, void *);
    void (*sc_camera_listener_free)(Listener *);
    void (*sc_camera_set_listener)(Camera *, Listener *);
    bool (*sc_camera_start_capture)(Camera *, Mode *);
    bool (*sc_camera_stop_capture)(Camera *);
    void (*sc_camera_unref)(Camera *);
    Yuv *(*sc_graphic_buffer_map_ycbcr)(Buffer *);
    void (*sc_graphic_buffer_unref)(Buffer *);
    void (*sc_ycbcr_frame_get_data)(Yuv *, YuvData *);
    void (*sc_ycbcr_frame_unref)(Yuv *);

    bool open(bool front)
    {
        // The droid driver and manager remain process-global across captures.
        library.setLoadHints(QLibrary::PreventUnloadHint);
#define RESOLVE(symbol) \
        symbol = reinterpret_cast<decltype(symbol)>(library.resolve(#symbol)); \
        if (!symbol) return false
        RESOLVE(sc_camera_manager_get);
        RESOLVE(sc_camera_manager_get_number_of_cameras);
        RESOLVE(sc_camera_manager_get_camera_info);
        RESOLVE(sc_camera_info_get_data);
        RESOLVE(sc_camera_info_unref);
        RESOLVE(sc_camera_manager_query_capabilities);
        RESOLVE(sc_camera_capability_list_size);
        RESOLVE(sc_camera_capability_list_item);
        RESOLVE(sc_camera_capability_list_unref);
        RESOLVE(sc_camera_manager_open_camera);
        RESOLVE(sc_camera_listener_alloc);
        RESOLVE(sc_camera_listener_free);
        RESOLVE(sc_camera_set_listener);
        RESOLVE(sc_camera_start_capture);
        RESOLVE(sc_camera_stop_capture);
        RESOLVE(sc_camera_unref);
        RESOLVE(sc_graphic_buffer_map_ycbcr);
        RESOLVE(sc_graphic_buffer_unref);
        RESOLVE(sc_ycbcr_frame_get_data);
        RESOLVE(sc_ycbcr_frame_unref);
#undef RESOLVE
        auto *manager = sc_camera_manager_get();
        if (!manager)
            return false;
        QByteArray id;
        const int count = sc_camera_manager_get_number_of_cameras(manager);
        for (int i = 0; i < count; ++i) {
            auto *info = sc_camera_manager_get_camera_info(manager, i);
            if (!info)
                continue;
            CameraInfo data{};
            if (sc_camera_info_get_data(info, &data) && data.facing == (front ? Front : Rear)) {
                id = data.id;
                angle = (data.angle % 360 + 360) % 360;
            }
            sc_camera_info_unref(info);
            if (!id.isEmpty())
                break;
        }
        if (id.isEmpty())
            return false;
        auto *modes = sc_camera_manager_query_capabilities(manager, id.constData());
        if (!modes)
            return false;
        // Budget the CPU-mapped preview. Prefer VGA, but allow other common
        // modes up to 720p on devices that do not advertise VGA.
        Mode selected{};
        unsigned bestScore = 0;
        for (size_t i = 0; i < sc_camera_capability_list_size(modes); ++i) {
            Mode mode{};
            if (!sc_camera_capability_list_item(modes, i, &mode) || !mode.fps || !mode.width
                    || !mode.height || mode.width > 1280 || mode.height > 960)
                continue;
            unsigned score = mode.width * mode.height;
            if (mode.width == 640 && mode.height == 480)
                score += 1280 * 960;
            if (score > bestScore || (score == bestScore && mode.fps > selected.fps)) {
                bestScore = score;
                selected = mode;
            }
        }
        sc_camera_capability_list_unref(modes);
        if (!selected.width)
            return false;
        camera = sc_camera_manager_open_camera(manager, id.constData());
        const Callbacks callbacks{frame, error, nullptr};
        if (!camera || !(listener = sc_camera_listener_alloc(&callbacks, this)))
            return false;
        sc_camera_set_listener(camera, listener);
        started = sc_camera_start_capture(camera, &selected);
        qInfo("StreamCamera photo: %s %ux%u started=%d", id.constData(), selected.width, selected.height, started);
        return started;
    }

    static void frame(Buffer *buffer, void *context)
    {
        auto &stream = *static_cast<Stream *>(context);
        auto *mapped = stream.sc_graphic_buffer_map_ycbcr(buffer);
        QImage image;
        if (mapped) {
            YuvData data{};
            stream.sc_ycbcr_frame_get_data(mapped, &data);
            image = toImage(data);
            stream.sc_ycbcr_frame_unref(mapped);
        }
        // StreamCamera transfers a reference to each callback. Keeping even
        // three of them exhausts the droid driver's ARMv7 capture pool.
        stream.sc_graphic_buffer_unref(buffer);
        if (!image.isNull()) {
            if (stream.angle)
                image = image.transformed(QTransform().rotate(stream.angle));
            stream.item->receiveImage(std::move(image));
        }
    }

    static void error(const char *error, void *context)
    {
        qWarning("StreamCamera photo error: %s", error);
        auto *item = static_cast<Stream *>(context)->item;
        QMetaObject::invokeMethod(item, "cameraError", Qt::QueuedConnection);
    }
};

GuestCamera::GuestCamera(QQuickItem *parent) : QQuickPaintedItem(parent) {}
GuestCamera::~GuestCamera() { releaseStream(); }

bool GuestCamera::start(bool front)
{
    stop();
    m_stream.reset(new Stream(this));
    if (m_stream->open(front))
        return true;
    stop();
    return false;
}

void GuestCamera::releaseStream() { m_stream.reset(); }

void GuestCamera::stop()
{
    releaseStream();
    {
        QMutexLocker lock(&m_imageMutex);
        m_image = QImage();
        m_frozen = false;
    }
    setReady(false);
    update();
}

void GuestCamera::receiveImage(QImage image)
{
    QMutexLocker lock(&m_imageMutex);
    if (m_frozen)
        return;
    m_image = std::move(image);
    if (m_updateQueued)
        return;
    m_updateQueued = true;
    QMetaObject::invokeMethod(this, "publishImage", Qt::QueuedConnection);
}

void GuestCamera::publishImage()
{
    bool ready;
    {
        QMutexLocker lock(&m_imageMutex);
        m_updateQueued = false;
        ready = !m_image.isNull();
    }
    setReady(ready);
    update();
}

void GuestCamera::setReady(bool ready)
{
    if (m_ready != ready) {
        m_ready = ready;
        emit readyChanged();
    }
}

void GuestCamera::paint(QPainter *painter)
{
    QImage image;
    {
        QMutexLocker lock(&m_imageMutex);
        image = m_image;
    }
    if (!image.isNull()) {
        const QSizeF size = image.size().scaled(boundingRect().size().toSize(), Qt::KeepAspectRatio);
        QRectF target(QPointF(), size);
        target.moveCenter(boundingRect().center());
        painter->drawImage(target, image);
    }
}

bool GuestCamera::freeze()
{
    {
        QMutexLocker lock(&m_imageMutex);
        if (m_image.isNull())
            return false;
        m_frozen = true;
    }
    releaseStream();
    return true;
}

QString GuestCamera::savePhoto()
{
    if (!m_frozen)
        return {};
    // Sailjail can leave XDG_CACHE_HOME unset for the host, while the guest
    // launcher supplies the package's XDG directory explicitly. Qt's app
    // cache fallback is the same directory in that case.
    QString cache = QString::fromLocal8Bit(qgetenv("XDG_CACHE_HOME"));
    if (cache.isEmpty())
        cache = QStandardPaths::writableLocation(QStandardPaths::CacheLocation);
    const QString directory = cache + QStringLiteral("/pengudroid-camera");
    if (cache.isEmpty() || !QDir().mkpath(directory)) {
        qWarning("cannot create the private camera handoff directory");
        return {};
    }
    QTemporaryFile jpeg(directory + QStringLiteral("/guest-camera-XXXXXX.jpg"));
    if (!jpeg.open() || !m_image.save(&jpeg, "JPEG", 90) || !jpeg.flush()) {
        qWarning("cannot write the private camera JPEG: %s", qPrintable(jpeg.errorString()));
        return {};
    }
    jpeg.setAutoRemove(false);
    return jpeg.fileName();
}
