/*
 * Import immutable DRM dma-buf snapshots into the current Qt Quick GL context.
 * No gralloc, Hybris, or Wayland buffer object is involved in this import.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "dmabuf.h"
#include "qthostprotocol.h"

#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <QByteArray>
#include <QDebug>
#include <QOpenGLContext>
#include <QOpenGLFunctions>
#include <limits>

namespace {
// Older SDK headers do not all declare the modifier attributes.
const EGLint kModifierLo = 0x3443; // EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT
const EGLint kModifierHi = 0x3444; // EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT
const quint64 kDrmModifierInvalid = Q_UINT64_C(0x00ffffffffffffff);
using ImageTarget = void (*)(GLenum, EGLImageKHR);
}

unsigned importDmabufTexture(const GuestFrame &frame)
{
    const quint32 max = quint32(std::numeric_limits<EGLint>::max());
    if (frame.fds.size() != 1 || frame.fds.first() < 0 || !frame.format ||
        !frame.width || frame.width > max || !frame.height || frame.height > max ||
        !frame.stride || frame.stride > max || frame.offset > max) {
        qWarning("dma-buf: invalid plane metadata");
        return 0;
    }
    auto *context = QOpenGLContext::currentContext();
    const EGLDisplay display = eglGetCurrentDisplay();
    if (!context || display == EGL_NO_DISPLAY) {
        qWarning("dma-buf: Qt scene graph has no current EGL context");
        return 0;
    }
    const auto extensions = QByteArray(eglQueryString(display, EGL_EXTENSIONS)).split(' ');
    if (!extensions.contains("EGL_EXT_image_dma_buf_import") ||
        !context->hasExtension(QByteArrayLiteral("GL_OES_EGL_image"))) {
        qWarning("dma-buf: Qt context lacks EGL_EXT_image_dma_buf_import or GL_OES_EGL_image");
        return 0;
    }
    const bool modifiers = extensions.contains("EGL_EXT_image_dma_buf_import_modifiers");
    if (!modifiers && frame.modifier != 0 && frame.modifier != kDrmModifierInvalid) {
        qWarning("dma-buf: Qt EGL cannot import an explicit non-linear modifier");
        return 0;
    }
    auto create = reinterpret_cast<PFNEGLCREATEIMAGEKHRPROC>(eglGetProcAddress("eglCreateImageKHR"));
    auto destroy = reinterpret_cast<PFNEGLDESTROYIMAGEKHRPROC>(eglGetProcAddress("eglDestroyImageKHR"));
    auto target = reinterpret_cast<ImageTarget>(context->getProcAddress("glEGLImageTargetTexture2DOES"));
    if (!create || !destroy || !target) {
        qWarning("dma-buf: EGLImage entry points unavailable");
        return 0;
    }
    QList<EGLint> parts = {EGL_WIDTH, EGLint(frame.width), EGL_HEIGHT, EGLint(frame.height),
        EGL_LINUX_DRM_FOURCC_EXT, EGLint(frame.format), EGL_DMA_BUF_PLANE0_FD_EXT, frame.fds.first(),
        EGL_DMA_BUF_PLANE0_OFFSET_EXT, EGLint(frame.offset), EGL_DMA_BUF_PLANE0_PITCH_EXT, EGLint(frame.stride)};
    if (modifiers && frame.modifier != kDrmModifierInvalid) {
        parts << kModifierLo << EGLint(frame.modifier & 0xffffffffu)
              << kModifierHi << EGLint(frame.modifier >> 32);
    }
    parts << EGL_NONE;
    const auto attributes = parts.toVector();
    const EGLImageKHR image = create(display, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT,
                                     nullptr, attributes.constData());
    if (image == EGL_NO_IMAGE_KHR) {
        qWarning("dma-buf: eglCreateImageKHR failed (0x%x, fourcc=0x%x modifier=0x%llx)",
                 eglGetError(), frame.format, static_cast<unsigned long long>(frame.modifier));
        return 0;
    }
    // The fd still belongs to the caller. On success the GL texture retains
    // its image storage even after eglDestroyImageKHR and close(fd).
    QOpenGLFunctions *gl = context->functions();
    gl->glGetError(); // Do not attribute a previous scene-graph error to this import.
    GLint previous = 0;
    gl->glGetIntegerv(GL_TEXTURE_BINDING_2D, &previous);
    GLuint texture = 0;
    gl->glGenTextures(1, &texture);
    if (texture) {
        gl->glBindTexture(GL_TEXTURE_2D, texture);
        target(GL_TEXTURE_2D, image);
        gl->glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        gl->glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        gl->glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        gl->glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        gl->glBindTexture(GL_TEXTURE_2D, GLuint(previous));
    }
    const GLenum error = gl->glGetError();
    destroy(display, image);
    if (!texture || error != GL_NO_ERROR) {
        qWarning("dma-buf: cannot bind EGLImage as GL_TEXTURE_2D (0x%x)", error);
        if (texture)
            gl->glDeleteTextures(1, &texture);
        return 0;
    }
    return texture;
}
