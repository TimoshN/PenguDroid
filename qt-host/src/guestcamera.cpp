#include "guestcamera.h"
#include "cameraimport.h"

#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <QDir>
#include <QLibrary>
#include <QOpenGLContext>
#include <QOpenGLFramebufferObject>
#include <QOpenGLFunctions>
#include <QOpenGLShaderProgram>
#include <QQuickWindow>
#include <QSGSimpleTextureNode>
#include <QSGTexture>
#include <QStandardPaths>
#include <QTemporaryFile>
#include <QTransform>
#include <atomic>
#include <cstdint>
#include <cstring>
#include <utility>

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
struct GraphicData {
    uint16_t width, height;
    uint64_t timestamp;
    int format;
    const void *handle;
    int handleType;
};
struct Callbacks {
    void (*frame)(Buffer *, void *);
    void (*error)(const char *, void *);
    void (*parameterChanged)(int, const char *, void *);
};

constexpr int Front = 1;
constexpr int Rear = 2;
constexpr int HandleTypeEgl = 1; // SC_HANDLE_TYPE_EGL (ANativeWindowBuffer)
constexpr int HandleTypeGbm = 2; // SC_HANDLE_TYPE_GBM_IMPORT_DATA, since the newer compat ABI
constexpr EGLenum NativeBufferAndroid = 0x3140;
constexpr GLenum TextureExternal = 0x8d65;
using ImageTarget = void (*)(GLenum, EGLImageKHR);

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

// Owns a host RGB texture, not the camera buffer. One GPU draw converts
// external YUV and applies the mount angle; the capture slot can then be
// returned even if Qt redraws this item without receiving another frame.
class CameraNode : public QSGSimpleTextureNode
{
public:
    explicit CameraNode(unsigned generation) : generation(generation) { setFiltering(QSGTexture::Linear); }

    bool setImage(QQuickWindow *window, const QImage &image)
    {
        std::unique_ptr<QSGTexture> texture(window->createTextureFromImage(image));
        if (!texture)
            return false;
        setTexture(texture.get());
        m_texture = std::move(texture);
        m_fbo.reset();
        setTextureCoordinatesTransform(NoTransform);
        return true;
    }

    bool copyFromEgl(QQuickWindow *window, const GraphicData &data, int angle)
    {
        auto *context = QOpenGLContext::currentContext();
        const auto display = eglGetCurrentDisplay();
        if (!context || !context->isOpenGLES() || display == EGL_NO_DISPLAY ||
            !context->hasExtension(QByteArrayLiteral("GL_OES_EGL_image_external")))
            return false;
        const auto create = reinterpret_cast<PFNEGLCREATEIMAGEKHRPROC>(eglGetProcAddress("eglCreateImageKHR"));
        const auto destroy = reinterpret_cast<PFNEGLDESTROYIMAGEKHRPROC>(eglGetProcAddress("eglDestroyImageKHR"));
        const auto bindImage = reinterpret_cast<ImageTarget>(context->getProcAddress("glEGLImageTargetTexture2DOES"));
        if (!create || !destroy || !bindImage || !prepareShader())
            return false;
        EGLImageKHR image = EGL_NO_IMAGE_KHR;
        if (data.handleType == HandleTypeGbm) {
            const auto extensions = QByteArray(eglQueryString(display, EGL_EXTENSIONS)).split(' ');
            if (!extensions.contains("EGL_EXT_image_dma_buf_import"))
                return false;
            cameraImport::GbmImportData gbm;
            std::memcpy(&gbm, data.handle, sizeof(gbm));
            const auto attributes = cameraImport::dmaBufAttributes(gbm, data.width, data.height,
                    extensions.contains("EGL_EXT_image_dma_buf_import_modifiers"));
            if (!attributes.empty())
                image = create(display, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, nullptr, attributes.data());
        } else if (data.handleType == HandleTypeEgl) {
            image = create(display, EGL_NO_CONTEXT, NativeBufferAndroid,
                           const_cast<void *>(data.handle), nullptr);
        }
        if (image == EGL_NO_IMAGE_KHR)
            return false;

        auto *gl = context->functions();
        GLint previousFbo = 0, viewport[4] = {};
        gl->glGetIntegerv(GL_FRAMEBUFFER_BINDING, &previousFbo);
        gl->glGetIntegerv(GL_VIEWPORT, viewport);
        const QSize size = angle % 180 ? QSize(data.height, data.width) : QSize(data.width, data.height);
        std::unique_ptr<QOpenGLFramebufferObject> replacement;
        auto *fbo = m_fbo.get();
        if (!fbo || size != fbo->size()) {
            replacement.reset(new QOpenGLFramebufferObject(size));
            fbo = replacement.get();
        }
        gl->glGetError(); // Do not attribute an earlier Qt error to this import.
        const bool ok = fbo->isValid() && fbo->bind() && draw(gl, image, bindImage, size, angle);
        destroy(display, image);
        window->resetOpenGLState();
        gl->glBindFramebuffer(GL_FRAMEBUFFER, GLuint(previousFbo));
        gl->glViewport(viewport[0], viewport[1], viewport[2], viewport[3]);
        if (!ok)
            return false;
        if (replacement) {
            std::unique_ptr<QSGTexture> texture(window->createTextureFromId(fbo->texture(), size));
            if (!texture)
                return false;
            setTexture(texture.get());
            m_texture = std::move(texture);
            m_fbo = std::move(replacement);
        }
        setTextureCoordinatesTransform(MirrorVertically);
        markDirty(QSGNode::DirtyMaterial);
        return true;
    }

    QSize frameSize() const { return m_texture ? m_texture->textureSize() : QSize(); }
    QImage snapshot() const { return m_fbo ? m_fbo->toImage() : QImage(); }
    const unsigned generation;

private:
    bool prepareShader()
    {
        if (m_shader)
            return true;
        std::unique_ptr<QOpenGLShaderProgram> shader(new QOpenGLShaderProgram);
        if (!shader->addShaderFromSourceCode(QOpenGLShader::Vertex,
                "attribute vec2 pos; attribute vec2 uv; varying mediump vec2 tc;"
                "void main() { gl_Position = vec4(pos, 0.0, 1.0); tc = uv; }") ||
            !shader->addShaderFromSourceCode(QOpenGLShader::Fragment,
                "#extension GL_OES_EGL_image_external : require\n"
                "varying mediump vec2 tc; uniform lowp samplerExternalOES frame;"
                "void main() { gl_FragColor = vec4(texture2D(frame, tc).rgb, 1.0); }"))
            return false;
        shader->bindAttributeLocation("pos", 0);
        shader->bindAttributeLocation("uv", 1);
        if (!shader->link())
            return false;
        m_shader = std::move(shader);
        return true;
    }

    bool draw(QOpenGLFunctions *gl, EGLImageKHR image, ImageTarget bindImage, QSize size, int angle)
    {
        if (!m_shader->bind())
            return false;
        const auto rotate = QTransform().rotate(-angle);
        GLfloat vertices[16];
        for (int i = 0; i < 4; ++i) {
            const GLfloat x = i & 1 ? 1 : -1;
            const GLfloat y = i & 2 ? 1 : -1;
            const QPointF uv = rotate.map(QPointF(x * 0.5, -y * 0.5));
            vertices[i * 4] = x;
            vertices[i * 4 + 1] = y;
            vertices[i * 4 + 2] = uv.x() + 0.5;
            vertices[i * 4 + 3] = uv.y() + 0.5;
        }
        GLuint external = 0, vbo = 0;
        gl->glGenTextures(1, &external);
        gl->glGenBuffers(1, &vbo);
        if (external && vbo) {
            gl->glActiveTexture(GL_TEXTURE0);
            gl->glBindTexture(TextureExternal, external);
            bindImage(TextureExternal, image);
            gl->glTexParameteri(TextureExternal, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            gl->glTexParameteri(TextureExternal, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            gl->glTexParameteri(TextureExternal, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            gl->glTexParameteri(TextureExternal, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            m_shader->setUniformValue("frame", 0);
            gl->glBindBuffer(GL_ARRAY_BUFFER, vbo);
            gl->glBufferData(GL_ARRAY_BUFFER, sizeof(vertices), vertices, GL_STREAM_DRAW);
            gl->glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 4 * sizeof(GLfloat), nullptr);
            gl->glVertexAttribPointer(1, 2, GL_FLOAT, GL_FALSE, 4 * sizeof(GLfloat),
                                      reinterpret_cast<const void *>(2 * sizeof(GLfloat)));
            gl->glEnableVertexAttribArray(0);
            gl->glEnableVertexAttribArray(1);
            gl->glDisable(GL_BLEND);
            gl->glDisable(GL_SCISSOR_TEST);
            gl->glDisable(GL_DEPTH_TEST);
            gl->glDisable(GL_STENCIL_TEST);
            gl->glDisable(GL_CULL_FACE);
            gl->glColorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
            gl->glViewport(0, 0, size.width(), size.height());
            gl->glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
            // No camera acquire/release fence is exposed by this API. Never
            // return the capture slot while it can still be sampled by GL.
            gl->glFinish();
            gl->glDisableVertexAttribArray(0);
            gl->glDisableVertexAttribArray(1);
            gl->glBindTexture(TextureExternal, 0);
            gl->glBindBuffer(GL_ARRAY_BUFFER, 0);
        }
        gl->glDeleteBuffers(1, &vbo);
        gl->glDeleteTextures(1, &external);
        m_shader->release();
        const GLenum error = gl->glGetError();
        return external && vbo && error == GL_NO_ERROR;
    }

    std::unique_ptr<QOpenGLShaderProgram> m_shader;
    std::unique_ptr<QOpenGLFramebufferObject> m_fbo;
    std::unique_ptr<QSGTexture> m_texture;
};
}

struct GuestCamera::Frame {
    QImage image;
    GraphicData graphic{};
    std::unique_ptr<Buffer, void (*)(Buffer *)> native{nullptr, nullptr};
};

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
    std::atomic<bool> useEgl{qgetenv("PENGUDROID_CAMERA_EGL") == "1"};
    std::atomic<bool> loggedType{false};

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
    void (*sc_graphic_buffer_get_data)(Buffer *, GraphicData *) = nullptr;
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
        sc_graphic_buffer_get_data = reinterpret_cast<decltype(sc_graphic_buffer_get_data)>(
                library.resolve("sc_graphic_buffer_get_data"));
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

    QImage mapImage(Buffer *buffer) const
    {
        auto *mapped = sc_graphic_buffer_map_ycbcr(buffer);
        if (!mapped)
            return {};
        YuvData data{};
        sc_ycbcr_frame_get_data(mapped, &data);
        auto image = toImage(data);
        sc_ycbcr_frame_unref(mapped);
        return angle && !image.isNull() ? image.transformed(QTransform().rotate(angle)) : image;
    }

    static void frame(Buffer *buffer, void *context)
    {
        if (!buffer)
            return;
        auto &stream = *static_cast<Stream *>(context);
        auto frame = std::make_unique<Frame>();
        frame->native = decltype(frame->native)(buffer, stream.sc_graphic_buffer_unref);
        if (stream.useEgl.load(std::memory_order_relaxed) && stream.sc_graphic_buffer_get_data) {
            stream.sc_graphic_buffer_get_data(buffer, &frame->graphic);
            const auto &data = frame->graphic;
            if (!stream.loggedType.exchange(true, std::memory_order_relaxed))
                qInfo("StreamCamera photo: capture handle type=%d format=%d", data.handleType, data.format);
            if ((data.handleType == HandleTypeEgl || data.handleType == HandleTypeGbm) &&
                    data.handle && stream.angle % 90 == 0 &&
                    data.width && data.width <= 1920 && data.height && data.height <= 1920) {
                stream.item->receiveFrame(std::move(frame));
                return;
            }
        }
        // No usable handle (or opt-in off): copy while the map is live.
        frame->image = stream.mapImage(buffer);
        frame->native.reset();
        if (!frame->image.isNull())
            stream.item->receiveFrame(std::move(frame));
    }

    static void error(const char *error, void *context)
    {
        qWarning("StreamCamera photo error: %s", error);
        auto *item = static_cast<Stream *>(context)->item;
        QMetaObject::invokeMethod(item, "cameraError", Qt::QueuedConnection);
    }
};

GuestCamera::GuestCamera(QQuickItem *parent) : QQuickItem(parent)
{
    setFlag(ItemHasContents, true);
}
GuestCamera::~GuestCamera() { releaseStream(); }

bool GuestCamera::start(bool front)
{
    stop();
    {
        QMutexLocker lock(&m_imageMutex);
        m_acceptFrames = true;
    }
    m_stream.reset(new Stream(this));
    if (m_stream->open(front))
        return true;
    stop();
    return false;
}

void GuestCamera::releaseStream()
{
    std::unique_ptr<Frame> pending;
    {
        QMutexLocker lock(&m_imageMutex);
        m_acceptFrames = false;
        pending = std::move(m_pending);
    }
    pending.reset();
    m_stream.reset();
}

void GuestCamera::stop()
{
    releaseStream();
    {
        QMutexLocker lock(&m_imageMutex);
        ++m_generation;
        m_image = QImage();
        m_presented = m_freezeRequested = m_frozen = false;
    }
    setReady(false);
    update();
}

void GuestCamera::receiveFrame(std::unique_ptr<Frame> frame)
{
    {
        QMutexLocker lock(&m_imageMutex);
        if (!m_acceptFrames || m_freezeRequested || m_frozen)
            return;
        // Latest-only mailbox. Release a superseded slot outside the mutex.
        m_pending.swap(frame);
        if (!m_updateQueued) {
            m_updateQueued = true;
            QMetaObject::invokeMethod(this, "requestUpdate", Qt::QueuedConnection);
        }
    }
}

void GuestCamera::requestUpdate()
{
    {
        QMutexLocker lock(&m_imageMutex);
        m_updateQueued = false;
    }
    update();
}

void GuestCamera::publishReady()
{
    bool ready;
    {
        QMutexLocker lock(&m_imageMutex);
        ready = m_presented;
    }
    setReady(ready);
}

void GuestCamera::finishFreeze()
{
    {
        QMutexLocker lock(&m_imageMutex);
        if (!m_frozen || !m_stream)
            return;
    }
    releaseStream();
    emit photoFrozen();
}

void GuestCamera::setReady(bool ready)
{
    if (m_ready != ready) {
        m_ready = ready;
        emit readyChanged();
    }
}

QSGNode *GuestCamera::updatePaintNode(QSGNode *oldNode, UpdatePaintNodeData *)
{
    // Qt blocks the GUI thread during sync. The stream can be stopped on the
    // GUI thread only after we have dropped the current capture reference.
    std::unique_ptr<CameraNode> node(static_cast<CameraNode *>(oldNode));
    if (!node || node->generation != m_generation)
        node.reset(new CameraNode(m_generation));
    std::unique_ptr<Frame> frame;
    QImage previous;
    bool freeze;
    {
        QMutexLocker lock(&m_imageMutex);
        frame = std::move(m_pending);
        previous = m_image;
        freeze = m_freezeRequested;
    }
    if (freeze) {
        frame.reset();
        auto image = node->snapshot(); // The only GPU readback, on Take Photo.
        QMutexLocker lock(&m_imageMutex);
        m_freezeRequested = false;
        if (!image.isNull()) {
            m_image = std::move(image);
            m_frozen = true;
            QMetaObject::invokeMethod(this, "finishFreeze", Qt::QueuedConnection);
        } else {
            qWarning("StreamCamera photo: EGL preview snapshot failed");
        }
    } else if (frame) {
        bool rendered = false;
        if (frame->native) {
            rendered = node->copyFromEgl(window(), frame->graphic, m_stream->angle);
            if (!rendered) {
                if (m_stream->useEgl.exchange(false, std::memory_order_relaxed))
                    qWarning("StreamCamera photo: EGL import failed; falling back to CPU mapping");
                frame->image = m_stream->mapImage(frame->native.get());
            }
            frame->native.reset();
        }
        if (!rendered && !frame->image.isNull())
            rendered = node->setImage(window(), frame->image);
        if (rendered) {
            QMutexLocker lock(&m_imageMutex);
            m_image = std::move(frame->image);
        }
    }
    if (node->frameSize().isEmpty() && !previous.isNull())
        node->setImage(window(), previous);
    const QSize size = node->frameSize();
    {
        QMutexLocker lock(&m_imageMutex);
        if (m_presented != !size.isEmpty()) {
            m_presented = !size.isEmpty();
            QMetaObject::invokeMethod(this, "publishReady", Qt::QueuedConnection);
        }
    }
    if (size.isEmpty())
        return nullptr;
    const QSizeF fitted = size.scaled(boundingRect().size().toSize(), Qt::KeepAspectRatio);
    QRectF target(QPointF(), fitted);
    target.moveCenter(boundingRect().center());
    node->setRect(target);
    return node.release();
}

bool GuestCamera::freeze()
{
    {
        QMutexLocker lock(&m_imageMutex);
        if (m_frozen || !m_presented || m_freezeRequested)
            return false;
        if (m_image.isNull()) {
            m_freezeRequested = true;
            update();
            return false;
        }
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
