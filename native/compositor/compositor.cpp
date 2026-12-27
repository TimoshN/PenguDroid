/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#include "compositor.h"

#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <cstdio>
#include <cstring>

namespace WindowComposition {
namespace {

constexpr char vertex[] = R"(
    attribute vec2 corner;
    uniform vec4 dst;
    uniform vec4 uv;
#ifdef GL_FRAGMENT_PRECISION_HIGH
    varying highp vec2 coord;
#else
    varying mediump vec2 coord;
#endif
    void main() {
        gl_Position = vec4(2.0 * (dst.xy + corner * dst.zw) - 1.0, 0.0, 1.0);
        coord = uv.xy + corner * uv.zw;
    }
)";
constexpr char fragment[] = R"(
    uniform sampler2D image;
    uniform lowp float alpha;
#ifdef GL_FRAGMENT_PRECISION_HIGH
    varying highp vec2 coord;
#else
    varying mediump vec2 coord;
#endif
    void main() {
        gl_FragColor = texture2D(image, coord) * alpha;
    }
)";

bool attach(GLuint program, GLenum stage, const char *source)
{
    const GLuint shader = glCreateShader(stage);
    if (!shader)
        return false;
    glShaderSource(shader, 1, &source, nullptr);
    glCompileShader(shader);
    GLint ok = 0;
    glGetShaderiv(shader, GL_COMPILE_STATUS, &ok);
    if (ok) {
        glAttachShader(program, shader);
    } else {
        char log[512] = {};
        glGetShaderInfoLog(shader, sizeof(log), nullptr, log);
        std::fprintf(stderr, "PenguDroid compositor shader: %s\n", log);
    }
    glDeleteShader(shader);
    return ok;
}

void setRect(GLint location, const Rect &rect)
{
    glUniform4f(location, rect.x, rect.y, rect.width, rect.height);
}

void setSampling()
{
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
}

} // namespace

struct ReadFence {
    EGLDisplay display;
    EGLSyncKHR sync;
    PFNEGLCLIENTWAITSYNCKHRPROC wait;
    PFNEGLDESTROYSYNCKHRPROC destroy;
    ~ReadFence() { destroy(display, sync); }
};

Fence fenceReads()
{
    const EGLDisplay display = eglGetCurrentDisplay();
    if (display == EGL_NO_DISPLAY)
        return {};
    static const auto create = reinterpret_cast<PFNEGLCREATESYNCKHRPROC>(eglGetProcAddress("eglCreateSyncKHR"));
    static const auto wait = reinterpret_cast<PFNEGLCLIENTWAITSYNCKHRPROC>(eglGetProcAddress("eglClientWaitSyncKHR"));
    static const auto destroy = reinterpret_cast<PFNEGLDESTROYSYNCKHRPROC>(eglGetProcAddress("eglDestroySyncKHR"));
    const char *extensions = eglQueryString(display, EGL_EXTENSIONS);
    if (!create || !wait || !destroy || !extensions || !std::strstr(extensions, "EGL_KHR_fence_sync"))
        return {};
    const EGLSyncKHR sync = create(display, EGL_SYNC_FENCE_KHR, nullptr);
    if (sync == EGL_NO_SYNC_KHR)
        return {};
    return Fence(new ReadFence{display, sync, wait, destroy});
}

void waitForReads(const Fence &fence)
{
    if (fence && fence->wait(fence->display, fence->sync, EGL_SYNC_FLUSH_COMMANDS_BIT_KHR,
                             EGL_FOREVER_KHR) == EGL_CONDITION_SATISFIED_KHR)
        return;
    // Legacy Hybris stacks may lack fences. Never return a leased decoder
    // allocation to its producer while this context could still sample it.
    if (eglGetCurrentContext() != EGL_NO_CONTEXT)
        glFinish();
}

bool Compositor::initialize()
{
    m_context = eglGetCurrentContext();
    m_program = glCreateProgram();
    if (!m_program || !attach(m_program, GL_VERTEX_SHADER, vertex)
                   || !attach(m_program, GL_FRAGMENT_SHADER, fragment))
        return false;
    glBindAttribLocation(m_program, 0, "corner");
    glLinkProgram(m_program);
    GLint linked = 0;
    glGetProgramiv(m_program, GL_LINK_STATUS, &linked);
    if (!linked)
        return false;
    m_dst = glGetUniformLocation(m_program, "dst");
    m_uv = glGetUniformLocation(m_program, "uv");
    m_alpha = glGetUniformLocation(m_program, "alpha");
    // Sampler uniforms default to texture unit zero.
    constexpr GLfloat corners[] = {0, 0, 1, 0, 0, 1, 1, 1};
    glGenBuffers(1, &m_vertices);
    glBindBuffer(GL_ARRAY_BUFFER, m_vertices);
    glBufferData(GL_ARRAY_BUFFER, sizeof(corners), corners, GL_STATIC_DRAW);
    glGenFramebuffers(1, &m_fbo);
    return m_fbo && m_vertices && glGetError() == GL_NO_ERROR;
}

void Compositor::dropTargets()
{
    glDeleteTextures(Slots, m_outputs);
    for (auto &id : m_outputs)
        id = 0;
}

Compositor::~Compositor()
{
    if (!m_context || m_context != eglGetCurrentContext())
        return;
    glDeleteFramebuffers(1, &m_fbo);
    dropTargets();
    glDeleteBuffers(1, &m_vertices);
    if (m_program)
        glDeleteProgram(m_program);
}

unsigned Compositor::compose(int width, int height, const std::vector<Input> &layers)
{
    if (m_error)
        return 0;
    if (width <= 0 || height <= 0 || layers.empty()) {
        m_error = "empty scene or invalid dimensions";
        return 0;
    }
    const auto context = eglGetCurrentContext();
    if (!context || (m_context && context != m_context)) {
        m_error = "missing or changed EGL context";
        return 0;
    }
    glGetError(); // Do not attribute an earlier host error to this pass.
    if (!m_program && !initialize()) {
        m_error = "GLES initialization failed";
        return 0;
    }
    glActiveTexture(GL_TEXTURE0);
    glBindFramebuffer(GL_FRAMEBUFFER, m_fbo);
    if (width != m_width || height != m_height) {
        dropTargets();
        m_width = width;
        m_height = height;
    }
    // GL command ordering protects reuse against earlier presentation draws.
    // The ring avoids a write-after-read stall without cross-context copies.
    m_slot = (m_slot + 1) % Slots;
    GLuint &output = m_outputs[m_slot];
    if (!output) {
        glGenTextures(1, &output);
        glBindTexture(GL_TEXTURE_2D, output);
        setSampling();
        glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, width, height, 0, GL_RGBA, GL_UNSIGNED_BYTE, nullptr);
    }
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, output, 0);
    const GLenum status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
    if (glGetError() != GL_NO_ERROR || !output || status != GL_FRAMEBUFFER_COMPLETE) {
        m_error = "cannot allocate RGBA framebuffer";
        return 0;
    }
    for (const Input &input : layers) {
        if (!input.texture || input.texture == output) {
            m_error = "invalid input texture";
            return 0;
        }
    }
    glViewport(0, 0, width, height);
    glDisable(GL_SCISSOR_TEST);
    glDisable(GL_STENCIL_TEST);
    glDisable(GL_DEPTH_TEST);
    glDisable(GL_CULL_FACE);
    glColorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
    glClearColor(0, 0, 0, 0);
    glClear(GL_COLOR_BUFFER_BIT);
    glEnable(GL_BLEND);
    glBlendEquation(GL_FUNC_ADD);
    glBlendFunc(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
    glUseProgram(m_program);
    glBindBuffer(GL_ARRAY_BUFFER, m_vertices);
    glEnableVertexAttribArray(0);
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, nullptr);
    for (const Input &input : layers) {
        glBindTexture(GL_TEXTURE_2D, input.texture);
        setRect(m_dst, input.quad.dst);
        setRect(m_uv, input.quad.uv);
        glUniform1f(m_alpha, input.quad.opacity / 255.f);
        glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    }
    glDisableVertexAttribArray(0);
    glBindBuffer(GL_ARRAY_BUFFER, 0);
    glUseProgram(0);
    if (glGetError() != GL_NO_ERROR) {
        m_error = "GLES draw failed";
        return 0;
    }
    return output;
}

} // namespace WindowComposition
