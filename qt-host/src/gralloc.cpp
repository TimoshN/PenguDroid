/*
 * Hybris gralloc + EGL-image import, C++ twin of the daemon's egl.rs.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "gralloc.h"

#include <cstdlib>
#include <dlfcn.h>
#include <fcntl.h>
#include <string.h>
#include <unistd.h>

#include <QDebug>

#include <QtGui/qopenglfunctions.h>

namespace {

// EGL constants (kept local so the EGL headers do not have to agree with
// the PSDK's extension prototypes).
const unsigned kEglNativeBufferAndroid = 0x3140;
const unsigned kGlTexture2D = 0x0DE1;
const int kGlTextureMinFilter = 0x2801;
const int kGlTextureMagFilter = 0x2800;
const int kGlTextureWrapS = 0x2802;
const int kGlTextureWrapT = 0x2803;
const int kGlLinear = 0x2601;
const int kGlClampToEdge = 0x812F;

// HAL_PIXEL_FORMAT_BGRA_8888 and the linear-texture usage set the guest
// graphics shim allocates with.
const int kFormatBgra8888 = 5;
const quint32 kUsageLinearTexture = 0x303;

/** Rebuild an Android native_handle_t from the wire parts. */
int *buildNativeHandleWords(const QList<int> &fds, const QList<qint32> &ints, bool retain)
{
    // [version, numFds, numInts, fds..., ints...]; version 12 matches what
    // libhybris' native_handle_* and the daemon both write.
    const int total = 3 + fds.size() + ints.size();
    int *words = static_cast<int *>(std::malloc(sizeof(int) * total));
    if (!words)
        return nullptr;
    words[0] = 12;
    words[1] = int(fds.size());
    words[2] = int(ints.size());
    for (int i = 0; i < fds.size(); ++i) {
        // Unlike import_buffer, retain registers these exact descriptors.
        // The frame queue closes its copies at the end of this call.
        const int fd = retain ? ::fcntl(fds.at(i), F_DUPFD_CLOEXEC, 0) : fds.at(i);
        if (fd < 0) {
            if (retain) {
                while (i > 0)
                    ::close(words[3 + --i]);
            }
            std::free(words);
            return nullptr;
        }
        words[3 + i] = fd;
    }
    for (int i = 0; i < ints.size(); ++i)
        words[3 + fds.size() + i] = int(ints.at(i));
    return words;
}

/** libEGL loaded explicitly: the app itself does not link it directly. */
void *eglLibrary()
{
    static void *library = dlopen("libEGL.so.1", RTLD_LAZY | RTLD_GLOBAL);
    return library;
}

void *eglSymbol(const char *name)
{
    void *library = eglLibrary();
    return library ? dlsym(library, name) : nullptr;
}

} // namespace

GrallocImporter::GrallocImporter()
{
    m_gralloc = dlopen("libgralloc.so.1", RTLD_NOW | RTLD_LOCAL);
    if (!m_gralloc) {
        // Older ARM32 libhybris images only resolve the gralloc graph after
        // the Wayland EGL platform module is loaded; mirror the daemon's
        // fallback (egl.rs GrallocApi::load).
        const char *const preload[] = {
            "/usr/lib64/libhybris/eglplatform_wayland.so",
            "/usr/lib/libhybris/eglplatform_wayland.so",
            "libhybris-eglplatformcommon.so.1",
        };
        for (const char *name : preload) {
            void *loaded = dlopen(name, RTLD_NOW | RTLD_GLOBAL);
            if (!loaded)
                continue;
            m_preloadedPlatform = true;
            m_gralloc = dlopen("libgralloc.so.1", RTLD_NOW | RTLD_LOCAL);
            if (m_gralloc)
                break;
        }
    }
    if (!m_gralloc) {
        m_lastError = QString::fromLatin1("libgralloc.so.1 unavailable");
        return;
    }

    m_initialize = reinterpret_cast<decltype(m_initialize)>(resolve("hybris_gralloc_initialize"));
    m_allocate = reinterpret_cast<decltype(m_allocate)>(resolve("hybris_gralloc_allocate"));
    m_release = reinterpret_cast<decltype(m_release)>(resolve("hybris_gralloc_release"));
    m_importBuffer = reinterpret_cast<decltype(m_importBuffer)>(resolve("hybris_gralloc_import_buffer"));
    m_retain = reinterpret_cast<decltype(m_retain)>(resolve("hybris_gralloc_retain"));
    m_deinitialize = reinterpret_cast<decltype(m_deinitialize)>(resolve("hybris_gralloc_deinitialize"));
    m_lock = reinterpret_cast<decltype(m_lock)>(resolve("hybris_gralloc_lock"));
    m_unlock = reinterpret_cast<decltype(m_unlock)>(resolve("hybris_gralloc_unlock"));

    if (!m_initialize || !m_allocate || !m_release) {
        m_lastError = QString::fromLatin1("libgralloc.so.1 is missing the hybris entry points");
        return;
    }
    m_initialize(0);
    m_valid = true;
}

void *GrallocImporter::resolve(const char *name)
{
    return dlsym(m_gralloc, name);
}

unsigned GrallocImporter::importTexture(const GuestFrame &frame, unsigned reuseTexture,
                                       void **outGrallocHandle)
{
    if (!m_valid) {
        m_lastError = QString::fromLatin1("gralloc importer is unavailable");
        return 0;
    }

    // eglCreateImageKHR / glEGLImageTargetTexture2DOES come from the current
    // context: resolve them lazily on the render thread.
    if (!m_eglCreateImageKHR || !m_glImageTargetTexture2DOES) {
        typedef void *(*GetProc)(const char *);
        GetProc getProcAddress = reinterpret_cast<GetProc>(eglSymbol("eglGetProcAddress"));
        if (!getProcAddress || !eglSymbol("eglGetCurrentDisplay")) {
            m_lastError = QString::fromLatin1("libEGL.so.1 is unavailable");
            return 0;
        }
        m_eglCreateImageKHR = reinterpret_cast<decltype(m_eglCreateImageKHR)>(
            getProcAddress("eglCreateImageKHR"));
        m_eglDestroyImageKHR = reinterpret_cast<decltype(m_eglDestroyImageKHR)>(
            getProcAddress("eglDestroyImageKHR"));
        m_glImageTargetTexture2DOES = reinterpret_cast<decltype(m_glImageTargetTexture2DOES)>(
            getProcAddress("glEGLImageTargetTexture2DOES"));
        if (!m_eglCreateImageKHR || !m_glImageTargetTexture2DOES) {
            m_lastError = QString::fromLatin1("EGL_KHR_image / GL_OES_EGL_image unavailable");
            return 0;
        }
    }
    void *display = nullptr;
    {
        typedef void *(*CurrentDisplay)();
        CurrentDisplay currentDisplay =
            reinterpret_cast<CurrentDisplay>(eglSymbol("eglGetCurrentDisplay"));
        if (!currentDisplay || !(display = currentDisplay())) {
            m_lastError = QString::fromLatin1("no current EGL display on the render thread");
            return 0;
        }
    }

    if (frame.fds.isEmpty() || frame.fds.size() > 64 || frame.ints.size() > 1024) {
        m_lastError = QString::fromLatin1("invalid native handle: fds=%1 ints=%2")
                          .arg(frame.fds.size()).arg(frame.ints.size());
        return 0;
    }

    // Register the handle with this process's gralloc module. On the
    // modern import path we leave the source allocation to Hybris (as in
    // the daemon's ManuallyDrop). On the legacy retain path the handle and
    // its duplicated FDs survive until hybris_gralloc_release.
    int *words = buildNativeHandleWords(frame.fds, frame.ints, !m_importBuffer);
    if (!words) {
        m_lastError = QString::fromLatin1("cannot clone native handle");
        return 0;
    }
    void *grallocHandle = nullptr;
    if (m_importBuffer) {
        const int rc = m_importBuffer(words, &grallocHandle);
        if (rc != 0 || !grallocHandle) {
            m_lastError = QString::fromLatin1("hybris_gralloc_import_buffer failed: rc=%1").arg(rc);
            return 0;
        }
    } else if (m_retain) {
        grallocHandle = words;
#if defined(Q_PROCESSOR_ARM_32)
        // The older ARMv7 Hybris API (without import_buffer) dereferences
        // its retain argument before passing the handle to registerBuffer.
        const int rc = m_retain(&grallocHandle);
#else
        const int rc = m_retain(grallocHandle);
#endif
        if (rc != 0) {
            for (int i = 0; i < frame.fds.size(); ++i)
                ::close(words[3 + i]);
            std::free(words);
            m_lastError = QString::fromLatin1("hybris_gralloc_retain failed: rc=%1").arg(rc);
            return 0;
        }
    } else {
        for (int i = 0; i < frame.fds.size(); ++i)
            ::close(words[3 + i]);
        std::free(words);
        m_lastError = QString::fromLatin1("no gralloc import/retain entry point");
        return 0;
    }
    // The descriptor must outlive the import: Mali can call dec_ref
    // when the imported texture is released, possibly much later. Leaking it
    // for the process lifetime matches the daemon's Box::leak.
    NativeWindowBufferShim *native = new NativeWindowBufferShim(
        grallocHandle, frame.width, frame.height, frame.stride,
        int(frame.format), int(frame.usage));

    void *image = m_eglCreateImageKHR(display, nullptr, kEglNativeBufferAndroid,
                                      native, nullptr);
    if (!image) {
        m_lastError = QString::fromLatin1("eglCreateImageKHR(EGL_NATIVE_BUFFER_ANDROID) failed");
        m_release(grallocHandle, 0);
        return 0;
    }

    unsigned texture = reuseTexture;
    QOpenGLFunctions gl;
    gl.initializeOpenGLFunctions();
    if (!texture) {
        texture = 0;
        gl.glGenTextures(1, &texture);
        if (!texture) {
            m_eglDestroyImageKHR(display, image);
            m_release(grallocHandle, 0);
            m_lastError = QString::fromLatin1("glGenTextures returned 0");
            return 0;
        }
    }
    gl.glBindTexture(kGlTexture2D, texture);
    gl.glTexParameteri(kGlTexture2D, kGlTextureMinFilter, kGlLinear);
    gl.glTexParameteri(kGlTexture2D, kGlTextureMagFilter, kGlLinear);
    gl.glTexParameteri(kGlTexture2D, kGlTextureWrapS, kGlClampToEdge);
    gl.glTexParameteri(kGlTexture2D, kGlTextureWrapT, kGlClampToEdge);
    m_glImageTargetTexture2DOES(kGlTexture2D, image);
    const unsigned glError = gl.glGetError();
    m_eglDestroyImageKHR(display, image);
    if (glError != 0) {
        if (!reuseTexture)
            gl.glDeleteTextures(1, &texture);
        m_release(grallocHandle, 0);
        m_lastError = QString::fromLatin1("glEGLImageTargetTexture2DOES failed: GL error 0x%1")
                          .arg(glError, 0, 16);
        return 0;
    }
    if (outGrallocHandle)
        *outGrallocHandle = grallocHandle;
    return texture;
}

void GrallocImporter::releaseImport(void *grallocHandle)
{
    if (grallocHandle && m_release)
        m_release(grallocHandle, 0);
}

bool GrallocImporter::allocateSelfTestBuffer(quint32 width, quint32 height)
{
    if (!m_valid || !m_allocate) {
        m_lastError = QString::fromLatin1("gralloc allocator unavailable");
        return false;
    }
    if (m_selfTestHandle) {
        m_lastError = QString::fromLatin1("self-test buffer already allocated");
        return false;
    }
    quint32 stride = 0;
    void *handle = nullptr;
    const int rc = m_allocate(width, height, kFormatBgra8888, kUsageLinearTexture,
                              &handle, &stride);
    if (rc != 0 || !handle) {
        m_lastError = QString::fromLatin1("hybris_gralloc_allocate(%1x%2) failed: rc=%3")
                          .arg(width).arg(height).arg(rc);
        return false;
    }
    m_selfTestHandle = handle;
    m_selfTestStride = stride;
    return true;
}

bool GrallocImporter::lockSelfTestBuffer(void **out, quint32 *outStride)
{
    if (!m_selfTestHandle || !m_lock || m_selfTestLocked) {
        m_lastError = QString::fromLatin1("self-test buffer cannot be locked");
        return false;
    }
    void *mapping = nullptr;
    const int rc = m_lock(m_selfTestHandle, 0 /* usage: CPU write */,
                          0, 0, 0, 0, &mapping);
    if (rc != 0 || !mapping) {
        m_lastError = QString::fromLatin1("gralloc lock failed: rc=%1").arg(rc);
        return false;
    }
    m_selfTestLocked = true;
    *out = mapping;
    *outStride = m_selfTestStride;
    return true;
}

void GrallocImporter::unlockSelfTestBuffer()
{
    if (m_selfTestHandle && m_unlock && m_selfTestLocked) {
        m_unlock(m_selfTestHandle);
        m_selfTestLocked = false;
    }
}

void GrallocImporter::selfTestHandle(QList<int> *fds, QList<qint32> *ints) const
{
    fds->clear();
    ints->clear();
    if (!m_selfTestHandle)
        return;
    // native_handle_t: [version, numFds, numInts, fds..., ints...]
    const int *header = reinterpret_cast<const int *>(m_selfTestHandle);
    const int numFds = header[1];
    const int numInts = header[2];
    for (int i = 0; i < numFds; ++i)
        fds->append(header[3 + i]);
    for (int i = 0; i < numInts; ++i)
        ints->append(header[3 + numFds + i]);
}

void GrallocImporter::releaseSelfTestBuffer()
{
    if (m_selfTestHandle) {
        unlockSelfTestBuffer();
        m_release(m_selfTestHandle, 1);
        m_selfTestHandle = nullptr;
        m_selfTestStride = 0;
    }
}
