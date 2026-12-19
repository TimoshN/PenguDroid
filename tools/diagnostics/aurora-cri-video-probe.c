/* Optional AArch64 LD_PRELOAD probe, only for the Genshin/CRI investigation.
 * Observe, then return the real result. No APK changes, video dumps, or
 * copies of compressed data. Never load a VPX DSO on behalf of the guest.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

#define PUBLIC __attribute__((visibility("default")))
#define FMT_RED 0x1903u
#define TYPE_UBYTE 0x1401u
#define TEX_2D 0x0de1u
#define YV12 0x301
#define I420 0x102
#define OWNER "libcri_mana_vpx.so"

/* Stable vpx_image descriptor prefix, checked against this AArch64 plugin's
 * reads of planes at +48/+56/+64 and row strides at +80/+84/+88. */
struct image {
    int fmt, cs, range;
    unsigned w, h, depth, dw, dh, rw, rh, xshift, yshift;
    uint8_t *plane[4];
    int stride[4];
};
_Static_assert(offsetof(struct image, plane) == 48 && offsetof(struct image, stride) == 80,
               "expected AArch64 libvpx image ABI");

static _Atomic(void *) decode_real, frame_real, image_real, sub_real, gpa_real, integer_real;
static atomic_uint decode_calls, decode_errs, frame_calls, images, uploads, log_count;
static _Thread_local int resolving_gl;

#ifdef CRI_QUEUE_PROBE
void pd_cri_note_vpx(const void *real);
#endif

static int log_slot(void) { return atomic_fetch_add(&log_count, 1) < 720; }
static uint64_t ms(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t)) return 0;
    return (uint64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static const char *leaf(const char *file) {
    const char *slash = strrchr(file, '/');
    return slash ? slash + 1 : file;
}

static void *vpx_next(_Atomic(void *) *slot, const char *name, const void *caller) {
    void *p = atomic_load(slot);
    if (p) return p;
    Dl_info info = {0};
    if (!dladdr(caller, &info) || !info.dli_fname || strcmp(leaf(info.dli_fname), OWNER))
        return dlsym(RTLD_NEXT, name);
    /* The caller is already inside this object. Cache a reference so the
     * typed real pointer stays valid, even if the guest closes its handle.
     * Only the first call needs to walk the loader's state. */
    void *loaded = dlopen(info.dli_fname, RTLD_NOLOAD | RTLD_NOW);
    if (!loaded) return NULL;
    p = dlsym(loaded, name);
    if (p) atomic_store(slot, p);
    return p;
}

struct stats { unsigned min, max, sum, center; uint32_t grid; int ok; };
static const unsigned sites[3] = {2, 5, 8};

/* Nine bytes only. For uploads, read the guest's own address space with a
 * fault-reporting syscall instead of dereferencing client GL / PBO pointers.
 * This cannot expose unrelated guest memory: only supported single-channel
 * layouts and geometry already passed to the actual GLES upload are sampled. */
static struct stats summarize(const uint8_t *data, unsigned w, unsigned h, unsigned pitch,
                              size_t offset, int client) {
    struct stats s = {0};
    if (!data || !w || !h || w > 8192 || h > 8192 || pitch < w || pitch > 65536) return s;
    uint8_t grid[9];
    struct iovec ours[9], theirs[9];
    for (unsigned i = 0; i < 9; ++i) {
        size_t pos = offset + (h * sites[i / 3] / 10) * (size_t)pitch + w * sites[i % 3] / 10;
        if ((uintptr_t)data > UINTPTR_MAX - pos) return s;
        const uint8_t *at = (const uint8_t *)((uintptr_t)data + pos);
        if (client) {
            ours[i] = (struct iovec){ &grid[i], 1 };
            theirs[i] = (struct iovec){ (void *)at, 1 };
        } else {
            grid[i] = *at; /* vpx_image is live until next decode */
        }
    }
    if (client) {
        int saved = errno;
        long n = syscall(SYS_process_vm_readv, getpid(), ours, 9ul, theirs, 9ul, 0ul);
        errno = saved;
        if (n != 9) return s;
    }
    s.min = 255;
    s.center = grid[4];
    s.grid = 0x811c9dc5u;
    s.ok = 1;
    for (unsigned i = 0; i < 9; ++i) {
        unsigned b = grid[i];
        if (b < s.min) s.min = b;
        if (b > s.max) s.max = b;
        s.sum += b;
        s.grid = (s.grid ^ b) * 0x01000193u;
    }
    return s;
}

static void statstr(char out[64], struct stats s) {
    if (!s.ok) { strcpy(out, "na"); return; }
    snprintf(out, 64, "%u:%u:%u:%u:%08x", s.min, s.max, s.sum, s.center, s.grid);
}

PUBLIC int vpx_codec_decode(void *ctx, const uint8_t *bytes, unsigned size, void *priv, long deadline) {
    typedef int (*decode_fn)(void *, const uint8_t *, unsigned, void *, long);
    decode_fn real = (decode_fn)vpx_next(&decode_real, "vpx_codec_decode", __builtin_return_address(0));
    if (!real) return 1;
#ifdef CRI_QUEUE_PROBE
    pd_cri_note_vpx((const void *)real);
#endif
    int rc = real(ctx, bytes, size, priv, deadline);
    int saved = errno;
    unsigned n = atomic_fetch_add(&decode_calls, 1) + 1;
    if (rc) atomic_fetch_add(&decode_errs, 1);
    static _Thread_local uint64_t last;
    uint64_t now = ms();
    if ((n <= 8 || now - last >= 1000) && log_slot()) {
        last = now;
        fprintf(stderr, "[cri-probe] decode ms=%llu calls=%u last=%d errors=%u bytes=%u frames=%u images=%u\n",
                (unsigned long long)now, n, rc, atomic_load(&decode_errs), size, atomic_load(&frame_calls), atomic_load(&images));
    }
    errno = saved;
    return rc;
}

PUBLIC struct image *vpx_codec_get_frame(void *ctx, const void **iter) {
    typedef struct image *(*frame_fn)(void *, const void **);
    frame_fn real = (frame_fn)vpx_next(&frame_real, "vpx_codec_get_frame", __builtin_return_address(0));
    if (!real) return NULL;
    struct image *frame = real(ctx, iter);
    int saved = errno;
    unsigned n = atomic_fetch_add(&frame_calls, 1) + 1;
    if (frame) atomic_fetch_add(&images, 1);
    static _Thread_local uint64_t last;
    uint64_t now = ms();
    if ((n <= 8 || now - last >= 1000) && log_slot()) {
        last = now;
        char y[64] = "na", u[64] = "na", v[64] = "na";
        if (frame && (frame->fmt == I420 || frame->fmt == YV12) && frame->depth == 8
            && frame->xshift == 1 && frame->yshift == 1 && frame->dw <= frame->w && frame->dh <= frame->h) {
            unsigned w = frame->dw, h = frame->dh;
            statstr(y, summarize(frame->plane[0], w, h, frame->stride[0], 0, 0));
            statstr(u, summarize(frame->plane[1], (w + 1) / 2, (h + 1) / 2, frame->stride[1], 0, 0));
            statstr(v, summarize(frame->plane[2], (w + 1) / 2, (h + 1) / 2, frame->stride[2], 0, 0));
        }
        fprintf(stderr, "[cri-probe] frame ms=%llu calls=%u images=%u ready=%d size=%ux%u fmt=%x y=%s u=%s v=%s\n",
                (unsigned long long)now, n, atomic_load(&images), !!frame, frame ? frame->dw : 0,
                frame ? frame->dh : 0, frame ? frame->fmt : 0, y, u, v);
    }
    errno = saved;
    return frame;
}

typedef void *(*gpa_fn)(const char *);
typedef void (*get_fn)(unsigned, int *);
typedef void (*image_fn)(unsigned,int,int,int,int,int,unsigned,unsigned,const void *);
typedef void (*sub_fn)(unsigned,int,int,int,int,int,unsigned,unsigned,const void *);

static gpa_fn get_gpa(void) {
    void *p = atomic_load(&gpa_real);
    if (!p) {
        p = dlsym(RTLD_NEXT, "eglGetProcAddress");
        if (p) atomic_store(&gpa_real, p);
    }
    return (gpa_fn)p;
}

static void *graphics_real(_Atomic(void *) *slot, const char *symbol) {
    void *p = atomic_load(slot);
    if (p) return p;
    gpa_fn gpa = get_gpa();
    if (gpa) p = gpa(symbol);
    if (p) atomic_store(slot, p);
    return p;
}

static int video_size(int w, int h) {
    return (w == 1280 && h == 720) || (w == 640 && h == 360);
}

static void upload(int sub, unsigned tex_target, int level, int x, int y, int w, int h, int internal,
                   unsigned fmt, unsigned type, const void *data, const char *via, const void *caller) {
    if (tex_target != TEX_2D || level != 0 || !video_size(w, h) || type != TYPE_UBYTE || fmt != FMT_RED)
        return;
    get_fn get = (get_fn)graphics_real(&integer_real, "glGetIntegerv");
    if (!get) return;
    int tex = 0;
    get(0x8069, &tex); /* GL_TEXTURE_BINDING_2D */
    if (tex <= 0) return;
    unsigned n = atomic_fetch_add(&uploads, 1) + 1;
    struct bucket { int id; unsigned total; uint64_t last; };
    static _Thread_local struct bucket tracked[48];
    struct bucket *b = &tracked[((unsigned)tex * 2 + !!sub) % 48];
    uint64_t now = ms();
    if (b->id != tex) *b = (struct bucket){ .id = tex };
    ++b->total;
    if (b->total != 1 && now - b->last < 1000) return;
    if (!log_slot()) return;
    b->last = now;
    int pbo = -1, row = -1, align = 0, skip_y = -1, skip_x = -1;
    get(0x88ef, &pbo);
    get(0x0cf2, &row);
    get(0x0cf5, &align);
    get(0x0cf3, &skip_y);
    get(0x0cf4, &skip_x);
    char pixels[64] = "na";
    if (data && pbo == 0 && row >= 0 && row <= 65536 && skip_x >= 0 && skip_x <= 65536
        && skip_y >= 0 && skip_y <= 65536 && (align == 1 || align == 2 || align == 4 || align == 8)) {
        unsigned pitch = ((row ? (unsigned)row : (unsigned)w) + align - 1) & ~(unsigned)(align - 1);
        statstr(pixels, summarize(data, w, h, pitch, (size_t)skip_y * pitch + skip_x, 1));
    }
    Dl_info info = {0};
    const char *file = dladdr(caller, &info) && info.dli_fname ? leaf(info.dli_fname) : "unknown";
    /* Only name the known graphics/video callers, never arbitrary paths. */
    const char *owner = !strcmp(file,"libcri_ware_unity.so") ? "cri-ware" :
                        !strcmp(file,"libcri_vip_unity.so") ? "cri-vip" :
                        !strcmp(file,"libyuanshen.so") ? "yuanshen" : "other";
    fprintf(stderr, "[cri-probe] upload ms=%llu tex=%d op=%s via=%s caller=%s size=%dx%d at=%d,%d internal=%x count=%u total=%u source=%s row=%d align=%d skip=%d,%d grid=%s\n",
            (unsigned long long)now, tex, sub ? "sub" : "image", via, owner, w,h,x,y,internal,b->total,n,
            pbo > 0 ? "pbo" : !data ? "null" : "cpu", row,align,skip_x,skip_y,pixels);
}

#define IMG_ARGS unsigned target,int level,int internal,int w,int h,int border,unsigned format,unsigned type,const void *data
#define SUB_ARGS unsigned target,int level,int x,int y,int w,int h,unsigned format,unsigned type,const void *data
#define IMG_CALL target,level,internal,w,h,border,format,type,data
#define SUB_CALL target,level,x,y,w,h,format,type,data

static void call_image(IMG_ARGS, const char *via, const void *caller) {
    image_fn real = (image_fn)graphics_real(&image_real, "glTexImage2D");
    if (!real) return;
    real(IMG_CALL);
    int saved = errno;
    upload(0,target,level,0,0,w,h,internal,format,type,data,via,caller);
    errno = saved;
}
static void call_sub(SUB_ARGS, const char *via, const void *caller) {
    sub_fn real = (sub_fn)graphics_real(&sub_real, "glTexSubImage2D");
    if (!real) return;
    real(SUB_CALL);
    int saved = errno;
    upload(1,target,level,x,y,w,h,0,format,type,data,via,caller);
    errno = saved;
}
PUBLIC void glTexImage2D(IMG_ARGS) { call_image(IMG_CALL, "direct", __builtin_return_address(0)); }
PUBLIC void glTexSubImage2D(SUB_ARGS) { call_sub(SUB_CALL, "direct", __builtin_return_address(0)); }
static void gpa_image(IMG_ARGS) { call_image(IMG_CALL, "gpa", __builtin_return_address(0)); }
static void gpa_sub(SUB_ARGS) { call_sub(SUB_CALL, "gpa", __builtin_return_address(0)); }

PUBLIC void *eglGetProcAddress(const char *symbol) {
    gpa_fn next = get_gpa();
    if (!next || resolving_gl) return NULL;
    resolving_gl = 1;
    void *p = next(symbol);
    resolving_gl = 0;
    if (!p || !symbol) return p;
    if (!strcmp(symbol, "glTexImage2D") && p != (void *)glTexImage2D && p != (void *)gpa_image) {
        atomic_store(&image_real, p);
        return (void *)gpa_image;
    }
    if (!strcmp(symbol, "glTexSubImage2D") && p != (void *)glTexSubImage2D && p != (void *)gpa_sub) {
        atomic_store(&sub_real, p);
        return (void *)gpa_sub;
    }
    return p;
}

__attribute__((constructor)) static void enabled(void) { fputs("[cri-probe] active VPX PLT and GLES upload hooks\n", stderr); }
