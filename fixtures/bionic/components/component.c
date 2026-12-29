#include <jni.h>
#include <android/api-level.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <unistd.h>

static int readable(FILE *stream)
{
    if (!stream) return 0;
    int ok = fgetc(stream) != EOF;
    fclose(stream);
    return ok;
}

// Test the same logical paths from an APK namespace, not just app_process.
JNIEXPORT jint JNICALL Java_org_pengudroid_components_Components_pathChecks(
        JNIEnv *env, jclass type, jstring name)
{
    (void)type;
    const char *path = (*env)->GetStringUTFChars(env, name, NULL);
    if (!path) return 0;
    struct stat s;
    struct stat64 wide;
    int checks = 0;
    if (access(path, R_OK) == 0) checks |= 1;
    if (faccessat(AT_FDCWD, path, R_OK, 0) == 0) checks |= 2;
    if (stat(path, &s) == 0 && S_ISREG(s.st_mode)) checks |= 4;
    if (lstat(path, &s) == 0 && S_ISREG(s.st_mode)) checks |= 8;
    if (fstatat(AT_FDCWD, path, &s, 0) == 0 && s.st_size > 0) checks |= 16;
    if (fstatat64(AT_FDCWD, path, &wide, 0) == 0 && wide.st_size > 0) checks |= 32;
    if (readable(fopen(path, "rb"))) checks |= 64;
    if (readable(fopen64(path, "rb"))) checks |= 128;
    (*env)->ReleaseStringUTFChars(env, name, path);
    return checks;
}

JNIEXPORT jint JNICALL Java_org_pengudroid_components_Components_bits(JNIEnv *env, jclass type)
{
    (void)env;
    (void)type;
    return sizeof(void *) * 8;
}

JNIEXPORT jint JNICALL Java_org_pengudroid_components_Components_nativeTarget(JNIEnv *env, jclass type)
{
    (void)env;
    (void)type;
    return android_get_application_target_sdk_version();
}

JNIEXPORT jint JNICALL Java_org_pengudroid_components_Components_niceValue(JNIEnv *env, jclass type)
{
    (void)env;
    (void)type;
    return getpriority(PRIO_PROCESS, 0);
}

static int available(const char *name, const char *symbol)
{
    void *lib = dlopen(name, RTLD_NOW | RTLD_LOCAL);
    if (!lib) return 0;
    int ok = dlsym(lib, symbol) != NULL;
    dlclose(lib);
    return ok;
}

JNIEXPORT jboolean JNICALL Java_org_pengudroid_components_Components_hasNdk(JNIEnv *env, jclass type)
{
    (void)env;
    (void)type;
    return available("libandroid.so", "ANativeWindow_getWidth") &&
           available("libjnigraphics.so", "AndroidBitmap_getInfo") &&
           available("libOpenSLES.so", "slCreateEngine");
}
