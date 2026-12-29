// Framework-to-hosted-Binder bootstrap. All transaction IDs come from live
// framework Stubs. No JNI hooks or ART/AndroidRuntime private field changes.
#include <jni.h>
#include <android/api-level.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>

JNIEXPORT jint JNICALL Java_FrameworkMain_nativeTarget(JNIEnv *env, jclass cls)
{
    (void)env;
    (void)cls;
    return android_get_application_target_sdk_version();
}

// One producer on the Java main Looper. The Qt parent grants one write
// at a time; it copies the frame before requesting the next one.
JNIEXPORT jint JNICALL Java_FrameworkMain_request(JNIEnv *env, jclass cls, jintArray event)
{
    (void)cls;
    jint packet[4] = {0};
    ssize_t n = recv(197, packet, sizeof(packet), MSG_DONTWAIT | MSG_TRUNC);
    if (n < 0 && (errno == EAGAIN || errno == EINTR)) return 0;
    if (n == 0 || (n == 1 && packet[0] == 'Q')) return -1;
    if (n == 1 && packet[0] == 'N') return 1;
    if (n != sizeof(packet) || (*env)->GetArrayLength(env, event) != 4 ||
        (unsigned)packet[0] > 3 || (unsigned)packet[1] >= 480 || (unsigned)packet[2] >= 720)
        return -2;
    (*env)->SetIntArrayRegion(env, event, 0, 4, packet);
    return 2;
}

JNIEXPORT jboolean JNICALL Java_FrameworkMain_submit(JNIEnv *env, jclass cls, jintArray pixels)
{
    (void)cls;
    jsize count = (*env)->GetArrayLength(env, pixels);
    size_t size = (size_t)count * sizeof(jint);
    struct stat st;
    if (count != 480 * 720 || fstat(196, &st) || (size_t)st.st_size != size)
        return JNI_FALSE;
    void *buf = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, 196, 0);
    if (buf == MAP_FAILED) return JNI_FALSE;
    (*env)->GetIntArrayRegion(env, pixels, 0, count, buf);
    munmap(buf, size);
    return !(*env)->ExceptionCheck(env) && send(197, "F", 1, MSG_NOSIGNAL) == 1;
}

extern bool __pengudroid_binder_set_service_manager_codes(uint32_t, uint32_t, uint32_t, uint32_t);
extern bool __pengudroid_binder_set_application_transactions(uint32_t, uint32_t, uint32_t, uint32_t, uint32_t);
extern bool __pengudroid_binder_set_user_transactions(const uint32_t *, size_t);
extern bool __pengudroid_binder_set_hosted_package(const char *, size_t);
// Same borrowed in-process ABI as pengudroid_proto::package_query::Parcel.
struct view { const uint8_t *data; size_t len; };
extern bool __pengudroid_binder_set_package_queries_v1(const char *, size_t, const struct view *, size_t);
extern bool __pengudroid_binder_set_provider_authority(const char *, size_t, const char *, size_t);
extern void __pengudroid_binder_set_provider_entry(const char *, size_t, const uint8_t *, size_t);
extern void __pengudroid_binder_set_activity_info(const uint8_t *, size_t);
extern void __pengudroid_binder_set_display_info(const uint8_t *, size_t);
extern int32_t pd_compat_changes(uint32_t, int64_t *, size_t);

JNIEXPORT jboolean JNICALL Java_FrameworkMain_install(JNIEnv *env, jclass cls, jintArray array)
{
    (void)cls;
    if ((*env)->GetArrayLength(env, array) != 11) return JNI_FALSE;
    jint codes[11];
    (*env)->GetIntArrayRegion(env, array, 0, 11, codes);
    if ((*env)->ExceptionCheck(env)) return JNI_FALSE;
    uint32_t user[] = {codes[9], codes[10]};
    return __pengudroid_binder_set_service_manager_codes(codes[0], codes[1], codes[2], codes[3]) &&
           __pengudroid_binder_set_application_transactions(codes[4], codes[5], codes[6], codes[7], codes[8]) &&
           __pengudroid_binder_set_user_transactions(user, 2);
}

JNIEXPORT jlongArray JNICALL Java_FrameworkMain_compat(JNIEnv *env, jclass cls, jint target)
{
    (void)cls;
    int count = pd_compat_changes(target, NULL, 0);
    if (count < 0 || count > 65536) return NULL;
    jlongArray result = (*env)->NewLongArray(env, count);
    if (!result || !count) return result;
    jlong *values = (*env)->GetLongArrayElements(env, result, NULL);
    if (!values) return NULL;
    int copied = pd_compat_changes(target, (int64_t *)values, count);
    (*env)->ReleaseLongArrayElements(env, result, values, 0);
    return copied == count ? result : NULL;
}

static bool publish(JNIEnv *env, jbyteArray parcel, void (*set)(const uint8_t *, size_t))
{
    jsize size = (*env)->GetArrayLength(env, parcel);
    jbyte *data = (*env)->GetByteArrayElements(env, parcel, NULL);
    if (!data) return false;
    set((const uint8_t *)data, size);
    (*env)->ReleaseByteArrayElements(env, parcel, data, JNI_ABORT);
    return true;
}

extern bool __pengudroid_binder_set_reply(const char *, size_t, uint32_t, const uint8_t *, size_t);

JNIEXPORT jboolean JNICALL Java_FrameworkMain_serviceReply(JNIEnv *env, jclass cls,
                                                           jstring service, jint code, jbyteArray body)
{
    (void)cls;
    jsize size = (*env)->GetArrayLength(env, body);
    const char *name = (*env)->GetStringUTFChars(env, service, NULL);
    if (!name) return JNI_FALSE;
    jbyte *data = (*env)->GetByteArrayElements(env, body, NULL);
    bool ok = data && __pengudroid_binder_set_reply(name, strlen(name), code, (const uint8_t *)data, size);
    if (data) (*env)->ReleaseByteArrayElements(env, body, data, JNI_ABORT);
    (*env)->ReleaseStringUTFChars(env, service, name);
    return ok;
}

JNIEXPORT jboolean JNICALL Java_FrameworkMain_display(JNIEnv *env, jclass cls, jbyteArray info)
{
    (void)cls;
    return publish(env, info, __pengudroid_binder_set_display_info);
}

JNIEXPORT jboolean JNICALL Java_FrameworkMain_publish(JNIEnv *env, jclass cls, jstring pkg,
                                                      jobjectArray variants, jbyteArray activity)
{
    (void)cls;
    enum { COUNT = 10 };
    if ((*env)->GetArrayLength(env, variants) != COUNT) return JNI_FALSE;
    const char *name = (*env)->GetStringUTFChars(env, pkg, NULL);
    if (!name) return JNI_FALSE;
    struct view parcels[COUNT] = {0};
    jbyteArray refs[COUNT] = {0};
    bool ok = false;
    for (int i = 0; i < COUNT; ++i) {
        refs[i] = (*env)->GetObjectArrayElement(env, variants, i);
        if (!refs[i]) goto done;
        parcels[i].len = (*env)->GetArrayLength(env, refs[i]);
        parcels[i].data = (const uint8_t *)(*env)->GetByteArrayElements(env, refs[i], NULL);
        if (!parcels[i].data) goto done;
    }
    ok = __pengudroid_binder_set_package_queries_v1(name, strlen(name), parcels, COUNT) &&
         __pengudroid_binder_set_hosted_package(name, strlen(name)) &&
         publish(env, activity, __pengudroid_binder_set_activity_info);
done:
    for (int i = 0; i < COUNT; ++i) {
        if (parcels[i].data)
            (*env)->ReleaseByteArrayElements(env, refs[i], (jbyte *)parcels[i].data, JNI_ABORT);
    }
    (*env)->ReleaseStringUTFChars(env, pkg, name);
    return ok;
}

JNIEXPORT jboolean JNICALL Java_FrameworkMain_provider(JNIEnv *env, jclass cls, jstring key,
                                                       jstring authority, jbyteArray parcel)
{
    (void)cls;
    const char *name = (*env)->GetStringUTFChars(env, key, NULL);
    if (!name) return JNI_FALSE;
    bool ok = true;
    if (authority) {
        const char *auth = (*env)->GetStringUTFChars(env, authority, NULL);
        ok = auth && __pengudroid_binder_set_provider_authority(name, strlen(name), auth, strlen(auth));
        if (auth) (*env)->ReleaseStringUTFChars(env, authority, auth);
    }
    if (ok) {
        jsize size = (*env)->GetArrayLength(env, parcel);
        jbyte *data = (*env)->GetByteArrayElements(env, parcel, NULL);
        if (data) {
            __pengudroid_binder_set_provider_entry(name, strlen(name), (const uint8_t *)data, size);
            (*env)->ReleaseByteArrayElements(env, parcel, data, JNI_ABORT);
        } else {
            ok = false;
        }
    }
    (*env)->ReleaseStringUTFChars(env, key, name);
    return ok;
}
