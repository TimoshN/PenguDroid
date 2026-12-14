// SPDX-License-Identifier: Apache-2.0
// C ABI subset of the bundled Android Binder RPC and NDK libraries.
// This diagnostic borrows a private connected socket, never /dev/binder.
#include <jni.h>
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

typedef struct AIBinder AIBinder;
typedef struct ARpcServer ARpcServer;
typedef struct ARpcSession ARpcSession;
enum { TRANSPORT_UNIX = 1 };

struct api {
    AIBinder *(*from_java)(JNIEnv *, jobject);
    jobject (*to_java)(JNIEnv *, AIBinder *);
    void (*release_binder)(AIBinder *);
    ARpcServer *(*make_server)(AIBinder *, int);
    void (*server_fd_modes)(ARpcServer *, const int *, size_t);
    void (*server_start)(ARpcServer *);
    void (*server_free)(ARpcServer *);
    ARpcSession *(*make_session)(void);
    void (*session_fd_mode)(ARpcSession *, int);
    void (*session_incoming)(ARpcSession *, size_t);
    AIBinder *(*session_connect)(ARpcSession *, int);
    void (*session_free)(ARpcSession *);
};

static struct api binder_api;

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *reserved)
{
    (void)vm;
    (void)reserved;
    // These are already in the package's ART search path, not host libraries.
    void *ndk = dlopen("libbinder_ndk.so", RTLD_NOW | RTLD_LOCAL);
    void *rpc = dlopen("libbinder_rpc_unstable.so", RTLD_NOW | RTLD_LOCAL);
    if (!ndk || !rpc)
        return JNI_ERR;
#define LOAD(lib, member, symbol)                                  \
    do {                                                           \
        binder_api.member = (__typeof__(binder_api.member))dlsym(lib, symbol); \
        if (!binder_api.member) return JNI_ERR;                    \
    } while (0)
    LOAD(ndk, from_java, "AIBinder_fromJavaBinder");
    LOAD(ndk, to_java, "AIBinder_toJavaBinder");
    LOAD(ndk, release_binder, "AIBinder_decStrong");
    LOAD(rpc, make_server, "ARpcServer_newUnixDomainBootstrap");
    LOAD(rpc, server_fd_modes, "ARpcServer_setSupportedFileDescriptorTransportModes");
    LOAD(rpc, server_start, "ARpcServer_start");
    LOAD(rpc, server_free, "ARpcServer_free");
    LOAD(rpc, make_session, "ARpcSession_new");
    LOAD(rpc, session_fd_mode, "ARpcSession_setFileDescriptorTransportMode");
    LOAD(rpc, session_incoming, "ARpcSession_setMaxIncomingThreads");
    LOAD(rpc, session_connect, "ARpcSession_setupUnixDomainBootstrapClient");
    LOAD(rpc, session_free, "ARpcSession_free");
#undef LOAD
    return JNI_VERSION_1_6;
}

JNIEXPORT jlong JNICALL Java_BinderIsolationProbe_startServer(JNIEnv *env, jclass type,
                                                              jint fd, jobject root)
{
    (void)type;
    AIBinder *binder = binder_api.from_java(env, root);
    if (!binder)
        return 0;
    // The server constructor takes ownership even on failure. Keep the
    // inherited descriptor's ownership with the caller until then.
    const int owned = fcntl(fd, F_DUPFD_CLOEXEC, 3);
    close(fd);
    ARpcServer *server = owned < 0 ? NULL : binder_api.make_server(binder, owned);
    binder_api.release_binder(binder);
    if (!server)
        return 0;
    const int mode = TRANSPORT_UNIX;
    binder_api.server_fd_modes(server, &mode, 1);
    binder_api.server_start(server);
    return (jlong)(intptr_t)server;
}

JNIEXPORT void JNICALL Java_BinderIsolationProbe_stopServer(JNIEnv *env, jclass type, jlong handle)
{
    (void)env;
    (void)type;
    if (handle)
        binder_api.server_free((ARpcServer *)(intptr_t)handle);
}

// Harmless before/after observations: invalid socket, no bytes or FDs.
// A seccomp denial occurs before the kernel validates the descriptor.
JNIEXPORT jint JNICALL Java_WidgetEngineProbe_probeSendmsg(JNIEnv *env, jclass type)
{
    (void)env;
    (void)type;
    const struct msghdr empty = {0};
    const long result = syscall(SYS_sendmsg, -1, &empty, 0);
    return result < 0 ? errno : 0;
}

JNIEXPORT jint JNICALL Java_WidgetEngineProbe_probePpoll(JNIEnv *env, jclass type)
{
    (void)env;
    (void)type;
    struct timespec zero = {0};
    const long result = syscall(SYS_ppoll, NULL, 0, &zero, NULL, 0);
    return result < 0 ? errno : 0;
}

// Fixed stream frames for the isolated widget probe: no ancillary data.
static int stream_frame(int fd, uint32_t frame[2], int sending)
{
    unsigned char *next = (unsigned char *)frame;
    size_t left = 2 * sizeof(*frame);
    while (left) {
        const ssize_t n = sending ? write(fd, next, left) : read(fd, next, left);
        if (n < 0 && errno == EINTR)
            continue;
        if (n <= 0)
            return -1;
        left -= (size_t)n;
        next += n;
    }
    return 0;
}

static void stream_error(JNIEnv *env, const char *description)
{
    jclass exception = (*env)->FindClass(env, "java/io/IOException");
    if (exception)
        (*env)->ThrowNew(env, exception, description);
}

JNIEXPORT void JNICALL Java_WidgetEngineProbe_writeFrame(JNIEnv *env, jclass type, jint fd,
                                                        jint opcode, jint value)
{
    (void)type;
    uint32_t frame[] = {htonl((uint32_t)opcode), htonl((uint32_t)value)};
    if (stream_frame(fd, frame, 1) != 0)
        stream_error(env, "widget stream write failed");
}

JNIEXPORT jlong JNICALL Java_WidgetEngineProbe_readFrame(JNIEnv *env, jclass type, jint fd)
{
    (void)type;
    uint32_t frame[2];
    if (stream_frame(fd, frame, 0) != 0) {
        stream_error(env, "widget stream read failed or peer closed");
        return 0;
    }
    return (jlong)(((uint64_t)ntohl(frame[0]) << 32) | ntohl(frame[1]));
}

JNIEXPORT void JNICALL Java_WidgetEngineProbe_closeSocket(JNIEnv *env, jclass type, jint fd)
{
    (void)env;
    (void)type;
    close(fd);
}

JNIEXPORT jobject JNICALL Java_BinderIsolationProbe_connect(JNIEnv *env, jclass type, jint fd)
{
    (void)type;
    ARpcSession *session = binder_api.make_session();
    if (!session)
        return NULL;
    binder_api.session_fd_mode(session, TRANSPORT_UNIX);
    binder_api.session_incoming(session, 1);
    AIBinder *binder = binder_api.session_connect(session, fd);
    close(fd);
    jobject proxy = binder ? binder_api.to_java(env, binder) : NULL;
    if (binder)
        binder_api.release_binder(binder);
    // The returned Java BinderProxy owns a strong reference to its RpcSession.
    binder_api.session_free(session);
    return proxy;
}
