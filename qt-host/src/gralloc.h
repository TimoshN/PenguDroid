/*
 * Hybris gralloc + EGL-image import for the PenguDroid Qt host.
 *
 * This is the C++ twin of crates/pengudroid-daemon/src/egl.rs: it turns the
 * native handle the guest sent (fds + int words) into a GL texture through
 * `hybris_gralloc_import_buffer` -> `ANativeWindowBuffer` ->
 * `eglCreateImageKHR(EGL_NATIVE_BUFFER_ANDROID)` ->
 * `glEGLImageTargetTexture2DOES`, with the same texture recycling the daemon
 * uses to survive Mali's glDeleteTextures crash during root replacement.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef QTHOST_GRALLOC_H
#define QTHOST_GRALLOC_H

#include "qthostprotocol.h"

#include <QString>
#include <QVector>

class GrallocImporter
{
public:
    GrallocImporter();

    bool isValid() const { return m_valid; }
    QString lastError() const { return m_lastError; }

    /**
     * Import one native handle and produce a GL texture name sampling it.
     * Must be called with a current GL context (the scene-graph render
     * thread). `reuseTexture` optionally rebinds an existing texture name
     * instead of allocating a new one. On success `outGrallocHandle` receives
     * the reference to pass later to `releaseImport`. Returns 0 on failure.
     */
    unsigned importTexture(const GuestFrame &frame, unsigned reuseTexture,
                           void **outGrallocHandle);

    /** Drop the gralloc reference of an earlier import. */
    void releaseImport(void *grallocHandle);

    /**
     * Allocate a linear BGRA gralloc buffer for the self-test. The buffer
     * stays owned by this importer until releaseSelfTestBuffer().
     */
    bool allocateSelfTestBuffer(quint32 width, quint32 height);
    // GPU-only users need the stride without mapping the buffer on the CPU.
    quint32 selfTestStride() const { return m_selfTestStride; }
    bool lockSelfTestBuffer(void **out, quint32 *outStride);
    void unlockSelfTestBuffer();
    /** The handle's fds and int words, for submitting frames. */
    void selfTestHandle(QList<int> *fds, QList<qint32> *ints) const;
    void releaseSelfTestBuffer();

private:
    void *resolve(const char *name);

    void *m_gralloc = nullptr;
    bool m_preloadedPlatform = false;

    // hybris gralloc entry points
    int (*m_initialize)(int) = nullptr;
    int (*m_allocate)(quint32, quint32, int, quint32, void **, quint32 *) = nullptr;
    int (*m_release)(void *, int) = nullptr;
    int (*m_importBuffer)(void *, void **) = nullptr;
    int (*m_retain)(void *) = nullptr;
    void (*m_deinitialize)() = nullptr;
    int (*m_lock)(void *, int, int, int, int, int, void **) = nullptr;
    int (*m_unlock)(void *) = nullptr;

    // EGL extensions
    void *(*m_eglCreateImageKHR)(void *display, void *context, unsigned target,
                                 void *buffer, const int *attribs) = nullptr;
    unsigned (*m_eglDestroyImageKHR)(void *display, void *image) = nullptr;
    void (*m_glImageTargetTexture2DOES)(unsigned target, void *image) = nullptr;

    // Self-test allocation state.
    void *m_selfTestHandle = nullptr;
    quint32 m_selfTestStride = 0;
    bool m_selfTestLocked = false;

    bool m_valid = false;
    QString m_lastError;
};

/**
 * The Android `ANativeWindowBuffer` layout hybris EGL expects, mirroring
 * NativeWindowBuffer in the daemon. Allocated for the process lifetime
 * (leaked on purpose): Mali calls `dec_ref` long after the frame returned,
 * so a stack temporary would be a use-after-return.
 */
struct NativeWindowBufferShim
{
    int magic;
    int version;
    void *reserved[4];
    void (*incRef)(void *);
    void (*decRef)(void *);
    int width;
    int height;
    int stride;
    int format;
    int usageDeprecated;
    size_t layerCount;
    void *reservedPtr;
    const void *handle;
    quint64 usage;
    void *reservedProc[7];

    static const int kMagic = 0x5f626672; // "_bfr" in network byte order

    NativeWindowBufferShim(const void *handle, quint32 width, quint32 height,
                           quint32 stride, int format, int usage)
    {
        magic = kMagic;
        version = int(sizeof(NativeWindowBufferShim));
        for (size_t i = 0; i < 4; ++i)
            reserved[i] = nullptr;
        incRef = &noRef;
        decRef = &noRef;
        this->width = int(width);
        this->height = int(height);
        this->stride = int(stride);
        this->format = format;
        usageDeprecated = usage;
        layerCount = 1;
        reservedPtr = nullptr;
        this->handle = handle;
        this->usage = quint64(quint32(usage));
        for (size_t i = 0; i < 7; ++i)
            reservedProc[i] = nullptr;
    }

    static void noRef(void *) { }
};

#endif // QTHOST_GRALLOC_H
