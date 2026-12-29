// No host headers or CRT: all calls link to the Android image. JNI's opaque
// reference arguments are pointers on both supported ABIs.
extern int gettid(void);
extern long pthread_self(void);
extern int pthread_gettid_np(long);
extern double pd_sum(double, double);
static __thread int visits;
static int loaded;

int JNI_OnLoad(void *vm, void *reserved) {
    loaded = vm != 0 && reserved == 0;
    return 0x00010006;
}

int Java_BionicSmoke_visit(void *env, void *cls, int expected) {
    if (!env || !cls || !loaded || ++visits != expected) return -1;
    int tid = gettid();
    return pthread_gettid_np(pthread_self()) == tid ? tid : -1;
}

double Java_BionicSmoke_add(void *env, void *cls, double x, double y) {
    return pd_sum(x, y);
}
