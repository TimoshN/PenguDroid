/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
// Standalone EGL/GLES pixel fixture. See docs/AURORA_QT_HOST.md.
#include "../../native/compositor/compositor.h"

#include <EGL/egl.h>
#include <GLES2/gl2.h>
#include <array>
#include <cassert>
#include <cstdio>
#include <cstdlib>
#include <cstring>

using namespace WindowComposition;
using Pixel = std::array<GLubyte, 4>;

static GLuint texture(int w, int h, std::initializer_list<Pixel> pixels)
{
    assert(int(pixels.size()) == w * h);
    GLuint result = 0;
    glGenTextures(1, &result);
    glBindTexture(GL_TEXTURE_2D, result);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
    glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, w, h, 0, GL_RGBA, GL_UNSIGNED_BYTE, pixels.begin());
    return result;
}

static void check(int x, int y, Pixel expected)
{
    Pixel actual{};
    glReadPixels(x, y, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, actual.data());
    assert(glGetError() == GL_NO_ERROR);
    for (unsigned i = 0; i < actual.size(); ++i)
        assert(std::abs(actual[i] - expected[i]) <= 1);
}

static void exercise()
{
    const Pixel red{255,0,0,255}, green{0,255,0,255}, blue{0,0,255,255};
    const GLuint base = texture(1, 2, {blue, red}); // GL bottom up
    const GLuint child = texture(4, 1, {blue, green, red, blue});
    const GLuint popup = texture(1, 1, {{0,0,128,128}}); // premultiplied
    Compositor compositor;
    Quad crop{{}, {0.25, 0, 0.5, 1}, 255};
    // The owner clips away the left half, leaving only red, not blue padding.
    assert(place(crop, {-1, 0, 2, 1}, {1, 1, 2, 1}, 4, 2));
    std::vector<Input> layers = {
        {base, {{}, {0, 1, 1, -1}, 255}},
        {child, crop},
        {popup, {{0, 0, 0.5, 1}, {}, 128}},
    };
    GLuint readback = 0;
    glGenFramebuffers(1, &readback);
    GLuint ring[Compositor::Slots] = {};
    for (unsigned i = 0; i < 9; ++i) {
        // Ambient host clipping and colour masks must not leak into composition.
        glEnable(GL_SCISSOR_TEST);
        glScissor(0, 0, 0, 0);
        glColorMask(GL_FALSE, GL_FALSE, GL_FALSE, GL_FALSE);
        const GLuint id = compositor.compose(4, 2, layers);
        if (!id)
            std::fprintf(stderr, "%s\n", compositor.error());
        assert(id && compositor.slot() == i % Compositor::Slots);
        auto &slot = ring[compositor.slot()];
        assert(!slot || slot == id);
        slot = id;
        auto fence = fenceReads();
        if (std::strstr(eglQueryString(eglGetCurrentDisplay(), EGL_EXTENSIONS), "EGL_KHR_fence_sync"))
            assert(fence);
        waitForReads(fence);
        glBindFramebuffer(GL_FRAMEBUFFER, readback);
        glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, id, 0);
        check(0, 0, {191,0,64,255});
        check(0, 1, blue);
        check(1, 1, {191,0,64,255});
        check(3, 0, red);
        check(3, 1, blue);
    }
    assert(ring[0] != ring[1] && ring[1] != ring[2] && ring[2] != ring[0]);
    // Recycle and then resize: neither operation may retain earlier pixels.
    for (int w : {4, 2}) {
        const GLuint id = compositor.compose(w, 2, {layers.back()});
        assert(id);
        glBindFramebuffer(GL_FRAMEBUFFER, readback);
        glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, id, 0);
        check(0, 0, {0,0,64,64});
        check(w - 1, 1, {0,0,0,0});
    }
    assert(!compositor.compose(4, 2, {{0, crop}}) && compositor.error());
    glDeleteFramebuffers(1, &readback);
    const GLuint inputs[] = {base, child, popup};
    glDeleteTextures(3, inputs);
}

int main()
{
    const EGLDisplay display = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    assert(eglInitialize(display, nullptr, nullptr));
    const EGLint options[] = {EGL_SURFACE_TYPE, EGL_PBUFFER_BIT,
                              EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_NONE};
    EGLConfig config;
    EGLint count;
    assert(eglChooseConfig(display, options, &config, 1, &count) && count == 1);
    const EGLint size[] = {EGL_WIDTH, 4, EGL_HEIGHT, 2, EGL_NONE};
    const EGLSurface surface = eglCreatePbufferSurface(display, config, size);
    const EGLint version[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    const EGLContext context = eglCreateContext(display, config, EGL_NO_CONTEXT, version);
    assert(context && surface && eglMakeCurrent(display, surface, surface, context));
    std::printf("Compositor pixel test: %s (%s)\n", glGetString(GL_RENDERER), glGetString(GL_VERSION));
    exercise();
    eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(display, context);
    eglDestroySurface(display, surface);
    eglTerminate(display);
}
