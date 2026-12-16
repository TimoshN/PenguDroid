/* No NDK sysroot required. These are the public ANativeWindow ABI and the
 * short JNI entry point for the fixture's single native method. */
typedef struct {
    int width, height, stride, format;
    void *bits;
    unsigned reserved[6];
} Buffer;
extern void *ANativeWindow_fromSurface(void *env, void *surface);
extern void ANativeWindow_release(void *window);
extern int ANativeWindow_setBuffersGeometry(void *window, int w, int h, int format);
extern int ANativeWindow_lock(void *window, Buffer *out, void *dirty);
extern int ANativeWindow_unlockAndPost(void *window);

int Java_org_pengudroid_windowprobe_MainActivity_draw(
    void *env, void *clazz, void *surface, int frame) {
    (void)clazz;
    void *w = ANativeWindow_fromSurface(env, surface);
    if (!w) return -100;
    const int yv12 = 0x32315659;
    int rc = frame ? 0 : ANativeWindow_setBuffersGeometry(w, 720, 1280, yv12);
    Buffer b = {0};
    if (!rc) rc = ANativeWindow_lock(w, &b, 0);
    if (!rc) {
        if (!b.bits || b.format != yv12 || b.width != 720 || b.height != 1280 ||
            b.stride < b.width || b.stride > 4096) {
            rc = -101;
        } else {
            volatile unsigned char *p = b.bits;
            int y = b.stride * b.height;
            int pitch = (b.stride / 2 + 15) & ~15;
            int plane = pitch * (b.height / 2);
            // BT.601 limited-range white, red, blue and green. Cycle all
            // four orientations to detect stale double/triple-buffer imports.
            static const unsigned char colors[4][3] = {
                {235, 128, 128}, {81, 240, 90}, {41, 110, 240}, {145, 34, 54}
            };
            for (int row = 0; row < b.height; ++row) {
                for (int x = 0; x < b.width; ++x) {
                    int q = ((row >= b.height / 2) * 2 + (x >= b.width / 2)) ^ (frame & 3);
                    p[row * b.stride + x] = colors[q][0];
                    if (!((row | x) & 1)) {
                        int c = y + row / 2 * pitch + x / 2;
                        p[c] = colors[q][1];
                        p[c + plane] = colors[q][2];
                    }
                }
            }
        }
        int post = ANativeWindow_unlockAndPost(w);
        if (!rc) rc = post;
    }
    ANativeWindow_release(w);
    return rc;
}
