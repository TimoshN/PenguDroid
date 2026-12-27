/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#include "compositoroutput.h"

#include <QOpenGLContext>
#include <QOpenGLFunctions>
#include <QQuickWindow>

QSGTexture *CompositorOutput::render(QQuickWindow *window, const QSize &size,
                                    const std::vector<Layer> &layers)
{
    auto *context = QOpenGLContext::currentContext();
    if (!context || !context->isOpenGLES())
        return nullptr;
    if (m_size != size) {
        for (auto &wrapper : m_wrappers)
            wrapper.reset();
        m_size = size;
    }
    auto *gl = context->functions();
    GLint fbo = 0, viewport[4] = {};
    GLfloat clear[4] = {};
    gl->glGetIntegerv(GL_FRAMEBUFFER_BINDING, &fbo);
    gl->glGetIntegerv(GL_VIEWPORT, viewport);
    gl->glGetFloatv(GL_COLOR_CLEAR_VALUE, clear);
    gl->glActiveTexture(GL_TEXTURE0);
    m_inputs.clear();
    bool video = false;
    for (const Layer &layer : layers) {
        // CPU snapshots may defer upload until bind. EGLImage imports already
        // have linear/clamp sampling and do not need a Qt material or upload.
        if (layer.cpu) {
            layer.texture->setFiltering(QSGTexture::Linear);
            layer.texture->bind();
        }
        m_inputs.push_back({unsigned(layer.texture->textureId()), layer.quad});
        video |= layer.videoReads != nullptr;
    }
    const GLuint id = m_compositor.compose(size.width(), size.height(), m_inputs);
    if (id && video) {
        const auto fence = WindowComposition::fenceReads();
        for (const Layer &layer : layers)
            if (layer.videoReads)
                *layer.videoReads = fence;
    }
    window->resetOpenGLState();
    gl->glBindFramebuffer(GL_FRAMEBUFFER, GLuint(fbo));
    gl->glViewport(viewport[0], viewport[1], viewport[2], viewport[3]);
    gl->glClearColor(clear[0], clear[1], clear[2], clear[3]);
    if (!id) {
        qWarning("PenguDroid compositor: %s", m_compositor.error());
        return nullptr;
    }
    auto &wrapper = m_wrappers[m_compositor.slot()];
    if (!wrapper) {
        // Non-owning: the native ring owns and recycles the GL names.
        wrapper.reset(window->createTextureFromId(id, size, QQuickWindow::TextureHasAlphaChannel));
        if (wrapper && m_compositor.slot() == 0)
            qInfo("PenguDroid compositor: internal GLES %dx%d, layers=%d, Qt textures=1",
                  size.width(), size.height(), int(layers.size()));
    }
    return wrapper.get();
}
