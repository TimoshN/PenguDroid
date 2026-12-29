// Android NDK library loaded by the DEX class loader, not the supervisor.
#include <jni.h>
#include <pthread.h>
#include <sys/system_properties.h>
#include <unistd.h>

static JavaVM *owner;
static _Thread_local int calls;

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *reserved)
{
    JNIEnv *env = NULL;
    if (reserved || (*vm)->GetEnv(vm, (void **)&env, JNI_VERSION_1_6) != JNI_OK || !env)
        return JNI_ERR;
    owner = vm;
    return JNI_VERSION_1_6;
}

JNIEXPORT jstring JNICALL Java_PortableMain_readSdk(JNIEnv *env, jclass type, jint visit)
{
    JavaVM *vm = NULL;
    char sdk[PROP_VALUE_MAX];
    if (!type || (*env)->GetJavaVM(env, &vm) != JNI_OK || !owner || vm != owner ||
        visit != ++calls || pthread_gettid_np(pthread_self()) != gettid() ||
        __system_property_get("ro.build.version.sdk", sdk) <= 0)
        return NULL;
    return (*env)->NewStringUTF(env, sdk);
}
