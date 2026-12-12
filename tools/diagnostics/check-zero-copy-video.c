// Zero-copy video chain, end to end, through the packaged shim and graphics
// shim: GraphicBufferAllocator -> GraphicBufferMapper lock/unlock -> a
// Binder-style handle copy -> importBuffer -> eglCreateImageKHR(EGL_NATIVE_
// BUFFER_ANDROID) -> samplerExternalOES on the GPU -> read back.
//
// Expected colours are BT.601 limited-range YV12 quadrants, in the Android
// external-texture orientation (texture row 0 is the buffer's top row).
//
// usage: check-zero-copy-video GRAPHICS_SHIM LIBUI_FREE   (both unused; the
//        libraries come from LD_LIBRARY_PATH) — the argument list only keeps
//        the trusted loader invocation uniform with the other probes.
#include <dlfcn.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define W 1920
#define H 810
#define HAL_YV12 0x32315659
#define NATIVE_HANDLE_VERSION 12
#define NATIVE_BUFFER_MAGIC 0x5f626672
#define USAGE_SW_WRITE_OFTEN 0x30
#define USAGE_SW_READ_OFTEN 0x03
#define USAGE_HW_TEXTURE 0x100

struct native_handle_view {
    int version;
    int num_fds;
    int num_ints;
    int data[];
};

struct android_ycbcr {
    void *y, *cb, *cr;
    size_t ystride, cstride, chroma_step;
    void *reserved[4];
};

struct native_base {
    int magic;
    int version;
    void *reserved[4];
    void (*inc_ref)(void *);
    void (*dec_ref)(void *);
};

// The C ANativeWindowBuffer ABI of the pinned guest (96 bytes on ARM32).
struct nwb {
    struct native_base common;
    int width, height, stride, format, usage_deprecated;
    size_t layer_count;
    void *reserved;
    const void *handle;
    uint64_t usage;
    void *reserved_proc[6];
};

static int failures;
static double started;

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void expect(int condition, const char *what) {
    printf("%s [%5.2fs] %s\n", condition ? "ok" : "FAIL", now() - started, what);
    fflush(stdout);
    if (!condition) failures++;
}

static void noop_ref(void *base) { (void)base; }

static void *sym(void *handle, const char *name) {
    void *pointer = dlsym(handle, name);
    if (!pointer) {
        fprintf(stderr, "missing %s\n", name);
        exit(4);
    }
    return pointer;
}

#define EGL(func) sym(egl, #func)
#define SHIM(func) sym(shim, #func)

// Every GL entry point through the graphics shim's own eglGetProcAddress: on
// ARM32 it exports only a curated set of forwarders, and mixing them with
// symbols found elsewhere gives two unrelated dispatch states.
static void *(*egl_get_proc_address)(const char *);
static void *gl(const char *name) {
    void *pointer = egl_get_proc_address(name);
    if (!pointer) {
        fprintf(stderr, "missing %s\n", name);
        exit(4);
    }
    return pointer;
}
#define GL(func) gl(#func)

// (Y, Cb, Cr) for top-left, top-right, bottom-left, bottom-right.
static const int quadrants[4][3] = {{235, 128, 128}, {81, 90, 240}, {41, 240, 110}, {145, 54, 34}};
static const unsigned char expected[4][3] = {{255, 255, 255}, {255, 0, 0}, {0, 0, 255}, {0, 255, 0}};
static const int alternate[4][3] = {{16, 128, 128}, {145, 54, 34}, {81, 90, 240}, {235, 128, 128}};
static const unsigned char alternate_rgb[4][3] = {{0, 0, 0}, {0, 255, 0}, {255, 0, 0}, {255, 255, 255}};

static void paint(struct android_ycbcr planes, const int q[4][3]) {
    for (int row = 0; row < H; row++) {
        unsigned char *y = (unsigned char *)planes.y + row * planes.ystride;
        memset(y, q[row < H / 2 ? 0 : 2][0], W / 2);
        memset(y + W / 2, q[row < H / 2 ? 1 : 3][0], W / 2);
    }
    for (int row = 0; row < H / 2; row++) {
        unsigned char *cb = (unsigned char *)planes.cb + row * planes.cstride;
        unsigned char *cr = (unsigned char *)planes.cr + row * planes.cstride;
        int top = row < H / 4;
        for (int x = 0; x < W / 2; x++) {
            int index = top ? (x < W / 4 ? 0 : 1) : (x < W / 4 ? 2 : 3);
            if (planes.chroma_step == 1) {
                cb[x] = (unsigned char)q[index][1];
                cr[x] = (unsigned char)q[index][2];
            } else {
                cb[2 * x] = (unsigned char)q[index][1];
                cr[2 * x] = (unsigned char)q[index][2];
            }
        }
    }
}

static void close_handle_copy(struct native_handle_view *copy) {
    for (int i = 0; i < copy->num_fds; i++) close(copy->data[i]);
    free(copy);
}

static unsigned TEXTURE_2D_g, TRIANGLE_STRIP_g, COLOR_BUFFER_BIT_g, RGBA_g, UNSIGNED_BYTE_g;
static void (*glDrawArrays_g)(unsigned, int, int);
static void (*glFinish_g)(void);
static void (*glReadPixels_g)(int, int, int, int, unsigned, unsigned, void *);
static void (*glClearColor_g)(float, float, float, float);
static void (*glClear_g)(unsigned);

// Draw the image over the 64x64 target and compare the four quadrants with
// `rgb` in either texture orientation.
static int orientation; // 0: GL, 1: Android flip (texture row 0 is the buffer's top row)
static int sample(const unsigned char rgb[4][3], int report) {
    glClearColor_g(0, 0, 1, 1);
    glClear_g(COLOR_BUFFER_BIT_g);
    glDrawArrays_g(TRIANGLE_STRIP_g, 0, 4);
    glFinish_g();
    unsigned char pixels[4][4];
    const int points[4][2] = {{16, 48}, {48, 48}, {16, 16}, {48, 16}}; // top-left, top-right, bottom-left, bottom-right
    for (int i = 0; i < 4; i++) glReadPixels_g(points[i][0], points[i][1], 1, 1, RGBA_g, UNSIGNED_BYTE_g, pixels[i]);
    int gl_order = 1, flipped = 1;
    for (int i = 0; i < 4; i++) {
        for (int c = 0; c < 3; c++) {
            if (abs(pixels[i][c] - rgb[i][c]) > 8) gl_order = 0;
            // With the flip, the top half of the target shows the buffer's bottom quadrants.
            if (abs(pixels[i][c] - rgb[(i + 2) & 3][c]) > 8) flipped = 0;
        }
    }
    orientation = flipped && !gl_order;
    if (report) {
        printf("   pixels TL,TR,BL,BR = (%d,%d,%d) (%d,%d,%d) (%d,%d,%d) (%d,%d,%d)\n",
               pixels[0][0], pixels[0][1], pixels[0][2], pixels[1][0], pixels[1][1], pixels[1][2],
               pixels[2][0], pixels[2][1], pixels[2][2], pixels[3][0], pixels[3][1], pixels[3][2]);
        fflush(stdout);
    }
    return gl_order || flipped;
}

int main(int argc, char **argv) {
    if (argc != 3) return 2;
    (void)argv;
    started = now();
    setvbuf(stdout, NULL, _IOLBF, 0);
    void *egl = dlopen("libEGL.so", RTLD_NOW | RTLD_GLOBAL);
    void *gles = dlopen("libGLESv2.so", RTLD_NOW | RTLD_GLOBAL);
    void *shim = dlopen("libc.so", RTLD_NOW | RTLD_LOCAL);
    if (!egl || !gles || !shim) {
        fprintf(stderr, "dlopen: %s\n", dlerror());
        return 3;
    }
    egl_get_proc_address = EGL(eglGetProcAddress);
    int (*const eglInitialize)(void *, int *, int *) = EGL(eglInitialize);
    void *(*const eglGetDisplay)(void *) = EGL(eglGetDisplay);
    unsigned (*const eglChooseConfig)(void *, const int *, void **, int, int *) = EGL(eglChooseConfig);
    unsigned (*const eglBindAPI)(unsigned) = EGL(eglBindAPI);
    void *(*const eglCreatePbufferSurface)(void *, void *, const int *) = EGL(eglCreatePbufferSurface);
    void *(*const eglCreateContext)(void *, void *, void *, const int *) = EGL(eglCreateContext);
    unsigned (*const eglMakeCurrent)(void *, void *, void *, void *) = EGL(eglMakeCurrent);
    void *(*const eglCreateImageKHR)(void *, void *, unsigned, void *, const int *) = EGL(eglCreateImageKHR);
    unsigned (*const eglDestroyImageKHR)(void *, void *) = EGL(eglDestroyImageKHR);
    void *(*const eglGetProcAddress)(const char *) = EGL(eglGetProcAddress);
    unsigned (*const glGenTextures)(int, unsigned *) = GL(glGenTextures);
    void (*const glBindTexture)(unsigned, unsigned) = GL(glBindTexture);
    void (*const glTexParameteri)(unsigned, unsigned, int) = GL(glTexParameteri);
    void (*const glTexImage2D)(unsigned, int, int, int, int, int, unsigned, unsigned, const void *) = GL(glTexImage2D);
    void (*const glGenFramebuffers)(int, unsigned *) = GL(glGenFramebuffers);
    void (*const glBindFramebuffer)(unsigned, unsigned) = GL(glBindFramebuffer);
    void (*const glFramebufferTexture2D)(unsigned, unsigned, unsigned, unsigned, int) = GL(glFramebufferTexture2D);
    unsigned (*const glCheckFramebufferStatus)(unsigned) = GL(glCheckFramebufferStatus);
    unsigned (*const glCreateShader)(unsigned) = GL(glCreateShader);
    void (*const glShaderSource)(unsigned, int, const char **, const int *) = GL(glShaderSource);
    void (*const glCompileShader)(unsigned) = GL(glCompileShader);
    void (*const glGetShaderiv)(unsigned, unsigned, int *) = GL(glGetShaderiv);
    void (*const glGetShaderInfoLog)(unsigned, int, int *, char *) = GL(glGetShaderInfoLog);
    unsigned (*const glCreateProgram)(void) = GL(glCreateProgram);
    void (*const glAttachShader)(unsigned, unsigned) = GL(glAttachShader);
    void (*const glLinkProgram)(unsigned) = GL(glLinkProgram);
    void (*const glGetProgramiv)(unsigned, unsigned, int *) = GL(glGetProgramiv);
    void (*const glUseProgram)(unsigned) = GL(glUseProgram);
    int (*const glGetUniformLocation)(unsigned, const char *) = GL(glGetUniformLocation);
    void (*const glUniform1i)(int, int) = GL(glUniform1i);
    int (*const glGetAttribLocation)(unsigned, const char *) = GL(glGetAttribLocation);
    void (*const glEnableVertexAttribArray)(unsigned) = GL(glEnableVertexAttribArray);
    void (*const glVertexAttribPointer)(unsigned, int, unsigned, unsigned, int, const void *) = GL(glVertexAttribPointer);
    void (*const glViewport)(int, int, int, int) = GL(glViewport);
    void (*const glClearColor)(float, float, float, float) = GL(glClearColor);
    void (*const glClear)(unsigned) = GL(glClear);
    void (*const glDrawArrays)(unsigned, int, int) = GL(glDrawArrays);
    void (*const glFinish)(void) = GL(glFinish);
    void (*const glReadPixels)(int, int, int, int, unsigned, unsigned, void *) = GL(glReadPixels);
    unsigned (*const glGetError)(void) = GL(glGetError);
    void (*const glDeleteFramebuffers)(int, const unsigned *) = GL(glDeleteFramebuffers);
    void (*const glDeleteTextures)(int, const unsigned *) = GL(glDeleteTextures);
    void (*const glEGLImageTargetTexture2DOES)(unsigned, void *) = eglGetProcAddress("glEGLImageTargetTexture2DOES");

    int (*const allocate)(void *, unsigned, unsigned, int, unsigned, uint64_t, const void **, unsigned *, void *, unsigned char) =
        SHIM(_ZN7android22GraphicBufferAllocator14allocateHelperEjjijyPPK13native_handlePjNSt3__112basic_stringIcNS6_11char_traitsIcEENS6_9allocatorIcEEEEb);
    int (*const lock_ycbcr)(void *, const void *, unsigned, const void *, struct android_ycbcr *, int) =
        SHIM(_ZN7android19GraphicBufferMapper14lockAsyncYCbCrEPK13native_handlejRKNS_4RectEP13android_ycbcri);
    int (*const unlock)(void *, const void *, int *) =
        SHIM(_ZN7android19GraphicBufferMapper11unlockAsyncEPK13native_handlePi);
    int (*const import_buffer)(void *, const void *, const void **) =
        SHIM(_ZN7android19GraphicBufferMapper22importBufferNoValidateEPK13native_handlePS3_);
    int (*const free_buffer)(void *, const void *) =
        SHIM(_ZN7android19GraphicBufferMapper10freeBufferEPK13native_handle);

    void *display = eglGetDisplay(NULL);
    int major = 0, minor = 0;
    expect(display != NULL && eglInitialize(display, &major, &minor) == 1, "host EGL through the graphics shim");
    const int config_attribs[] = {0x3033, 1, 0x3040, 4, 0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3038};
    void *config = NULL;
    int count = 0;
    expect(eglChooseConfig(display, config_attribs, &config, 1, &count) == 1 && count == 1, "EGL config");
    eglBindAPI(0x30A0);
    void *surface = eglCreatePbufferSurface(display, config, (const int[]){0x3057, 64, 0x3056, 64, 0x3038});
    void *context = eglCreateContext(display, config, NULL, (const int[]){0x3098, 2, 0x3038});
    expect(surface && context && eglMakeCurrent(display, surface, surface, context) == 1, "GLES2 context");

    const void *handle = NULL;
    unsigned stride = 0;
    uint64_t usage = USAGE_SW_WRITE_OFTEN | USAGE_SW_READ_OFTEN | USAGE_HW_TEXTURE;
    int status = allocate(NULL, W, H, HAL_YV12, 1, usage, &handle, &stride, NULL, 0);
    struct native_handle_view *view = (struct native_handle_view *)handle;
    expect(status == 0 && handle && view->version == NATIVE_HANDLE_VERSION && view->num_fds >= 2 && view->num_ints >= 8,
           "GraphicBufferAllocator returns a gralloc handle (several descriptors)");
    printf("   handle fds=%d ints=%d stride=%u\n", view ? view->num_fds : -1, view ? view->num_ints : -1, stride);
    fflush(stdout);

    struct android_ycbcr planes;
    memset(&planes, 0, sizeof(planes));
    status = lock_ycbcr(NULL, handle, USAGE_SW_WRITE_OFTEN | USAGE_SW_READ_OFTEN, NULL, &planes, -1);
    expect(status == 0 && planes.y && planes.cb && planes.cr && planes.ystride == stride &&
               planes.cstride == stride / 2 && planes.chroma_step == 1,
           "lockAsyncYCbCr maps the gralloc buffer as linear YV12");
    paint(planes, quadrants);
    int fence = 0;
    status = unlock(NULL, handle, &fence);
    expect(status == 0 && fence == -1, "unlockAsync ends the CPU mapping");

    // A Binder-style copy of the handle, imported the way a GraphicBuffer on
    // the far side of a transaction does.
    struct native_handle_view *copy = malloc(sizeof(*copy) + (view->num_fds + view->num_ints) * sizeof(int));
    copy->version = NATIVE_HANDLE_VERSION;
    copy->num_fds = view->num_fds;
    copy->num_ints = view->num_ints;
    for (int i = 0; i < view->num_fds; i++) copy->data[i] = fcntl(view->data[i], F_DUPFD_CLOEXEC, 0);
    memcpy(copy->data + view->num_fds, view->data + view->num_fds, view->num_ints * sizeof(int));
    const void *imported = NULL;
    status = import_buffer(NULL, copy, &imported);
    expect(status == 0 && imported && imported != handle, "importBufferNoValidate resolves the copy to its buffer");
    close_handle_copy(copy);

    struct nwb buffer;
    memset(&buffer, 0, sizeof(buffer));
    buffer.common.magic = NATIVE_BUFFER_MAGIC;
    buffer.common.version = sizeof(buffer);
    buffer.common.inc_ref = noop_ref;
    buffer.common.dec_ref = noop_ref;
    buffer.width = W;
    buffer.height = H;
    buffer.stride = (int)stride;
    buffer.format = HAL_YV12;
    buffer.usage_deprecated = (int)usage;
    buffer.layer_count = 1;
    buffer.handle = imported;
    buffer.usage = usage;
    void *image = eglCreateImageKHR(display, NULL, 0x3140, &buffer, NULL);
    expect(image != NULL, "eglCreateImageKHR(EGL_NATIVE_BUFFER_ANDROID) over the gralloc buffer");
    if (!image) return 1;

    const unsigned TEXTURE_2D = 0x0DE1, TEXTURE_EXTERNAL_OES = 0x8D65, RGBA = 0x1908, UNSIGNED_BYTE = 0x1401,
                   FLOAT = 0x1406, TRIANGLE_STRIP = 5, FRAMEBUFFER = 0x8D40, COLOR_ATTACHMENT0 = 0x8CE0,
                   RGBA8 = 0x8058, COLOR_BUFFER_BIT = 0x4000, VERTEX_SHADER = 0x8B31, FRAGMENT_SHADER = 0x8B30,
                   COMPILE_STATUS = 0x8B81, LINK_STATUS = 0x8B82;
    unsigned target = 0, fbo = 0, texture = 0;
    glGenFramebuffers(1, &fbo);
    glGenTextures(1, &target);
    glBindTexture(TEXTURE_2D, target);
    glTexImage2D(TEXTURE_2D, 0, RGBA8, 64, 64, 0, RGBA, UNSIGNED_BYTE, NULL);
    glTexParameteri(TEXTURE_2D, 0x2801, 0x2600);
    glTexParameteri(TEXTURE_2D, 0x2800, 0x2600);
    glBindFramebuffer(FRAMEBUFFER, fbo);
    glFramebufferTexture2D(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, target, 0);
    expect(glCheckFramebufferStatus(FRAMEBUFFER) == 0x8CD5, "offscreen framebuffer complete");

    const char *vertex = "attribute vec2 pos; attribute vec2 uv; varying vec2 v;"
                         "void main(){ v = uv; gl_Position = vec4(pos, 0.0, 1.0); }";
    const char *fragment = "#extension GL_OES_EGL_image_external : require\n"
                           "precision mediump float; uniform samplerExternalOES tex; varying vec2 v;"
                           "void main(){ gl_FragColor = texture2D(tex, v); }";
    const char *sources[2] = {vertex, fragment};
    unsigned shaders[2];
    for (int i = 0; i < 2; i++) {
        shaders[i] = glCreateShader(i == 0 ? VERTEX_SHADER : FRAGMENT_SHADER);
        glShaderSource(shaders[i], 1, &sources[i], NULL);
        glCompileShader(shaders[i]);
        int ok = 0;
        glGetShaderiv(shaders[i], COMPILE_STATUS, &ok);
        if (!ok) {
            char log[1024];
            glGetShaderInfoLog(shaders[i], sizeof(log), NULL, log);
            fprintf(stderr, "shader %d: %s\n", i, log);
        }
        expect(ok, i == 0 ? "vertex shader" : "samplerExternalOES fragment shader");
    }
    unsigned program = glCreateProgram();
    glAttachShader(program, shaders[0]);
    glAttachShader(program, shaders[1]);
    glLinkProgram(program);
    int linked = 0;
    glGetProgramiv(program, LINK_STATUS, &linked);
    expect(linked, "program linked");
    glUseProgram(program);
    glUniform1i(glGetUniformLocation(program, "tex"), 0);
    const float vertices[16] = {-1, -1, 0, 0, 1, -1, 1, 0, -1, 1, 0, 1, 1, 1, 1, 1};
    int position = glGetAttribLocation(program, "pos"), texcoord = glGetAttribLocation(program, "uv");
    glEnableVertexAttribArray((unsigned)position);
    glEnableVertexAttribArray((unsigned)texcoord);
    glVertexAttribPointer((unsigned)position, 2, FLOAT, 0, 16, vertices);
    glVertexAttribPointer((unsigned)texcoord, 2, FLOAT, 0, 16, vertices + 2);
    glViewport(0, 0, 64, 64);
    TEXTURE_2D_g = TEXTURE_2D; TRIANGLE_STRIP_g = TRIANGLE_STRIP; COLOR_BUFFER_BIT_g = COLOR_BUFFER_BIT;
    RGBA_g = RGBA; UNSIGNED_BYTE_g = UNSIGNED_BYTE;
    glDrawArrays_g = glDrawArrays; glFinish_g = glFinish; glReadPixels_g = glReadPixels;
    glClearColor_g = glClearColor; glClear_g = glClear;

    glGenTextures(1, &texture);
    glBindTexture(TEXTURE_2D, 0); // a 2D binding on the same unit makes the external sampler incomplete
    glBindTexture(TEXTURE_EXTERNAL_OES, texture);
    glTexParameteri(TEXTURE_EXTERNAL_OES, 0x2802, 0x812F);
    glTexParameteri(TEXTURE_EXTERNAL_OES, 0x2803, 0x812F);
    glTexParameteri(TEXTURE_EXTERNAL_OES, 0x2801, 0x2600);
    glTexParameteri(TEXTURE_EXTERNAL_OES, 0x2800, 0x2600);
    glGetError();
    glEGLImageTargetTexture2DOES(TEXTURE_EXTERNAL_OES, image);
    expect(glGetError() == 0, "glEGLImageTargetTexture2DOES binds the YUV image");

    expect(sample(expected, 1), "GPU converts the CPU-written YV12 to the expected colours");
    printf("   orientation: %s\n", orientation ? "Android flip (as on a real device)" : "GL");
    fflush(stdout);

    memset(&planes, 0, sizeof(planes));
    status = lock_ycbcr(NULL, imported, USAGE_SW_WRITE_OFTEN | USAGE_SW_READ_OFTEN, NULL, &planes, -1);
    expect(status == 0 && planes.y, "lockAsyncYCbCr through the imported copy");
    paint(planes, alternate);
    fence = 0;
    expect(unlock(NULL, imported, &fence) == 0, "unlockAsync through the imported copy");
    expect(sample(alternate_rgb, 1), "rewrite through the copy is visible to the GPU");

    int mismatches = 0;
    for (int frame = 0; frame < 20; frame++) {
        const int (*q)[3] = frame % 2 == 0 ? quadrants : alternate;
        const unsigned char (*rgb)[3] = frame % 2 == 0 ? expected : alternate_rgb;
        memset(&planes, 0, sizeof(planes));
        if (lock_ycbcr(NULL, frame % 2 ? handle : imported, USAGE_SW_WRITE_OFTEN | USAGE_SW_READ_OFTEN, NULL, &planes, -1) != 0) {
            mismatches += 1000;
            break;
        }
        paint(planes, q);
        fence = 0;
        unlock(NULL, frame % 2 ? handle : imported, &fence);
        if (!sample(rgb, 0)) mismatches++;
    }
    expect(mismatches == 0, "20 alternating frames, written through either handle, all match");
    printf("   streaming mismatches=%d\n", mismatches);

    glDeleteTextures(1, &texture);
    glDeleteFramebuffers(1, &fbo);
    glDeleteTextures(1, &target);
    expect(eglDestroyImageKHR(display, image) == 1, "eglDestroyImageKHR");
    expect(free_buffer(NULL, imported) == 0, "freeBuffer of the imported copy");
    expect(free_buffer(NULL, handle) == 0, "freeBuffer of the allocation");
    printf("%s [%5.2fs]\n", failures ? "zero-copy video check FAILED" : "zero-copy video check passed", now() - started);
    return failures ? 1 : 0;
}
