// SPDX-License-Identifier: Apache-2.0

import android.app.Service;
import android.content.ContextWrapper;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.res.AssetManager;
import android.os.Binder;
import android.os.IBinder;
import android.os.Looper;
import android.os.Parcel;
import android.os.RemoteException;
import dalvik.system.PathClassLoader;

import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/** Start only Telegram 13.4.6 build 74219's non-zygote service, never ApplicationLoader. */
public final class WidgetEngineProbe {
    private static final String DESCRIPTOR = "org.telegram.utils.twidget.IWidgetEngine";
    private static final String PKG = "org.telegram.messenger.web";
    private static final String SERVICE = "org.telegram.utils.twidget.WidgetEngineService";
    // Fixed diagnostic frames only: no guest requests, parcels, or FDs over the stream.
    private static final int READY = 0x57444701;
    private static final int QUERY = 0x57444702;
    private static final int CALLBACK = 0x57444703;
    private static final int ACK = 0x57444704;
    private static final int RESULT = 0x57444705;
    private static final int CREATE = 0x57444706;
    private static final int RECORD = 0x57444707;
    private static final int RECORD_ACK = 0x57444708;
    private static final int DONE = 0x57444709;
    private static final int NONCE = 41;
    private static final int MAX_DISPLAY_LIST = 256 * 1024;
    private static final byte[] HTML = utf8("<!doctype html><html><body style='margin:0'>"
            + "<div style='width:100px;height:40px;background-color:#3478ef'></div></body></html>");
    private static final int ENGINE = 1; // Wire ID for the one permitted interface descriptor.

    private static native int probeSendmsg();
    private static native int probePpoll();
    private static native void writeFrame(int socket, int opcode, int value) throws IOException;
    private static native long readFrame(int socket) throws IOException;
    private static native void closeSocket(int socket);

    private static void transportFacts(String phase) {
        stage("WIDGET_TRANSPORT_" + phase + " sendmsg_badfd_errno=" + probeSendmsg()
                + " ppoll_zero_errno=" + probePpoll());
    }

    private static void stage(String message) {
        System.out.println(message);
        System.out.flush();
    }

    private static final class WidgetContext extends ContextWrapper {
        private final AssetManager assets;
        private final ApplicationInfo info;
        private final ClassLoader loader;

        WidgetContext(AssetManager assets, ApplicationInfo info, ClassLoader loader) {
            super(null);
            this.assets = assets;
            this.info = info;
            this.loader = loader;
        }

        @Override public AssetManager getAssets() { return assets; }
        @Override public ApplicationInfo getApplicationInfo() { return info; }
        @Override public ClassLoader getClassLoader() { return loader; }
        @Override public String getPackageName() { return PKG; }
        @Override public WidgetContext getApplicationContext() { return this; }
    }

    private static IBinder startWidget(Session session) throws Exception {
        String apk = System.getenv("PENGUDROID_PROBE_WIDGET_APK");
        String libraries = System.getenv("PENGUDROID_PROBE_WIDGET_LIBS");
        if (apk == null || libraries == null) {
            throw new IllegalStateException("missing packaged widget fixture");
        }
        Looper.prepareMainLooper();
        AssetManager assets = AssetManager.class.getDeclaredConstructor().newInstance();
        Method addAssetPath = AssetManager.class.getDeclaredMethod("addAssetPath", String.class);
        if (((Integer) addAssetPath.invoke(assets, apk)) == 0) {
            throw new IllegalStateException("cannot add the packaged Telegram APK assets");
        }
        try (InputStream manifest = assets.open("WidgetSandbox/manifest.txt")) {
            if (manifest.read() < 0) {
                throw new IllegalStateException("widget assets are empty");
            }
        }
        stage("WIDGET_APK_ASSETS_OK");

        ClassLoader loader = new PathClassLoader(apk, libraries, WidgetEngineProbe.class.getClassLoader());
        ApplicationInfo info = new ApplicationInfo();
        info.packageName = PKG;
        info.sourceDir = apk;
        info.publicSourceDir = apk;
        info.nativeLibraryDir = libraries;
        // This is the companion's private scratch, never Telegram's dataDir.
        info.dataDir = System.getenv("TMPDIR");
        info.targetSdkVersion = 36;

        Class<?> clazz = Class.forName(SERVICE, true, loader);
        session.prepare(loader);
        Service service = (Service) clazz.getDeclaredConstructor().newInstance();
        Method attach = ContextWrapper.class.getDeclaredMethod("attachBaseContext", android.content.Context.class);
        attach.setAccessible(true);
        attach.invoke(service, new WidgetContext(assets, info, loader));
        stage("WIDGET_ON_CREATE_ENTER");
        service.onCreate();
        Class<?> widgetNative = Class.forName("org.telegram.utils.twidget.WidgetSandboxNative", true, loader);
        Method available = widgetNative.getDeclaredMethod("available");
        available.setAccessible(true);
        if (!Boolean.TRUE.equals(available.invoke(null))) {
            throw new IllegalStateException("Telegram's widget native library did not load");
        }
        stage("WIDGET_NATIVE_OK");

        // The build script pins the unmodified APK. In this build, `f` is
        // filterDone and `e` is unfiltered (checked against onBind's DEX).
        Field filterDone = clazz.getDeclaredField("f");
        Field unfiltered = clazz.getDeclaredField("e");
        filterDone.setAccessible(true);
        unfiltered.setAccessible(true);
        Intent bind = new Intent().setClassName(PKG, SERVICE).putExtra("shared", true);
        transportFacts("BEFORE");
        stage("WIDGET_ON_BIND_ENTER");
        IBinder serviceBinder = service.onBind(bind);
        stage("WIDGET_ON_BIND_RETURNED");
        if (serviceBinder == null || !filterDone.getBoolean(null) || unfiltered.getBoolean(null)) {
            throw new IllegalStateException("widget Binder/filter not ready");
        }
        stage("WIDGET_FILTER_READY");
        transportFacts("AFTER");
        return serviceBinder;
    }

    private static void expectFrame(int socket, int opcode, int value) throws IOException {
        long frame = readFrame(socket);
        if ((int) (frame >>> 32) != opcode || (int) frame != value) {
            throw new IOException("unexpected widget stream frame");
        }
    }

    private static byte[] utf8(String value) {
        return value.getBytes(StandardCharsets.UTF_8);
    }

    /** Adapter for this pinned APK only. Never forwards file, image, or bot requests. */
    private static final class Session {
        private final int socket;
        private final CountDownLatch record = new CountDownLatch(1);
        private Object callback;
        private Method create;
        private Method tick;
        private Method destroy;
        private boolean ended;

        Session(int socket) {
            this.socket = socket;
        }

        void prepare(ClassLoader loader) throws ReflectiveOperationException {
            // Obfuscated names in the pinned build: IWidgetEngineCallback and the service Stub.
            Class<?> type = Class.forName("zh5", true, loader);
            Class<?> engine = Class.forName("org.telegram.utils.twidget.n", true, loader);
            create = engine.getMethod("G", byte[].class, byte[].class, float.class, float.class, int.class,
                    byte[].class, byte[].class, byte[].class, byte[].class, boolean.class, type);
            tick = engine.getMethod("k", long.class, float.class, boolean.class, boolean.class, boolean.class);
            destroy = engine.getMethod("r", long.class);
            callback = Proxy.newProxyInstance(loader, new Class<?>[] {type}, (proxy, method, args) -> {
                // WidgetEngineBackend calls p() for record(), B() for signal(), J() for state().
                // With a text-free fixture no font is required; fixed dummy metrics are sufficient if requested.
                switch (method.getName()) {
                    case "p":
                        forwardRecord((byte[]) args[0]);
                        return null;
                    case "B":
                        stage("WIDGET_SESSION_SIGNAL=" + args[0] + " bytes=" + ((byte[]) args[1]).length);
                        return null;
                    case "q":
                        return new float[] {1, -8, 2, -10, 3, 0};
                    case "y":
                        return 0f;
                    case "n":
                        return new byte[0];
                    default:
                        if (method.getReturnType() == void.class) {
                            return null;
                        }
                        throw new UnsupportedOperationException("unexpected engine callback: " + method.getName());
                }
            });
        }

        private synchronized void forwardRecord(byte[] displayList) {
            if (ended || record.getCount() == 0 || displayList == null || displayList.length == 0
                    || displayList.length > MAX_DISPLAY_LIST) {
                return;
            }
            try {
                // Relay a bounded summary from the real engine; never interpret the display list in the controller.
                writeFrame(socket, RECORD, displayList.length);
                expectFrame(socket, RECORD_ACK, displayList.length);
                stage("WIDGET_SESSION_RECORD_ACK bytes=" + displayList.length);
                record.countDown();
            } catch (IOException error) {
                throw new IllegalStateException("failed to relay engine record", error);
            }
        }

        void run(IBinder engine) throws Exception {
            expectFrame(socket, CREATE, 0);
            stage("WIDGET_SESSION_CREATE_ENTER");
            long id = (Long) create.invoke(engine, HTML, utf8("{}"), 160f, 1f, 1,
                    utf8("en"), utf8("{}"), utf8("{}"), utf8("Stopped"), true, callback);
            if (id == 0) {
                throw new IllegalStateException("Telegram create returned no session");
            }
            stage("WIDGET_SESSION_CREATE_OK");
            try {
                for (int i = 0; i < 40 && record.getCount() != 0; i++) {
                    tick.invoke(engine, id, i * 16f, true, true, true);
                    record.await(125, TimeUnit.MILLISECONDS);
                }
                if (record.getCount() != 0) {
                    throw new IllegalStateException("no engine display list callback");
                }
            } finally {
                synchronized (this) {
                    ended = true;
                }
                destroy.invoke(engine, id);
            }
            writeFrame(socket, DONE, 0);
        }
    }

    static void runServer(int socket) throws Exception {
        try {
            ArtIsolationProbe.main(new String[0]);
            Session session = new Session(socket);
            IBinder engine = startWidget(session);
            // No call to the transport occurs before the stock filter is active.
            writeFrame(socket, READY, 0);
            expectFrame(socket, QUERY, NONCE);
            stage("WIDGET_STREAM_QUERY_RECEIVED");
            Parcel request = Parcel.obtain();
            Parcel reply = Parcel.obtain();
            try {
                if (!engine.transact(IBinder.INTERFACE_TRANSACTION, request, reply, 0)
                        || !DESCRIPTOR.equals(reply.readString())) {
                    throw new IllegalStateException("unexpected original widget Binder descriptor");
                }
            } finally {
                reply.recycle();
                request.recycle();
            }
            stage("WIDGET_STREAM_LOCAL_DESCRIPTOR_OK");
            // Synthetic callback to test a nested exchange, not a Telegram widget callback.
            writeFrame(socket, CALLBACK, NONCE + 1);
            expectFrame(socket, ACK, NONCE + 2);
            stage("WIDGET_STREAM_CALLBACK_ACK");
            writeFrame(socket, RESULT, ENGINE);
            session.run(engine);
        } finally {
            closeSocket(socket);
        }
    }

    static void runClient(int socket) throws Exception {
        try {
            expectFrame(socket, READY, 0);
            // Deliberately expose only the descriptor query, not arbitrary Binder calls.
            Binder proxy = new Binder() {
                @Override
                protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                        throws RemoteException {
                    if (code != IBinder.INTERFACE_TRANSACTION || reply == null || flags != 0) {
                        return false;
                    }
                    try {
                        writeFrame(socket, QUERY, NONCE);
                        expectFrame(socket, CALLBACK, NONCE + 1);
                        stage("WIDGET_STREAM_CALLBACK_RECEIVED");
                        writeFrame(socket, ACK, NONCE + 2);
                        expectFrame(socket, RESULT, ENGINE);
                        reply.writeString(DESCRIPTOR);
                        return true;
                    } catch (IOException error) {
                        throw new IllegalStateException("widget stream exchange failed", error);
                    }
                }
            };
            Parcel request = Parcel.obtain();
            Parcel reply = Parcel.obtain();
            try {
                if (!proxy.transact(IBinder.INTERFACE_TRANSACTION, request, reply, 0)
                        || !DESCRIPTOR.equals(reply.readString())) {
                    throw new IllegalStateException("no widget descriptor through the stream shim");
                }
                stage("WIDGET_STREAM_DESCRIPTOR=org.telegram.utils.twidget.IWidgetEngine");
            } finally {
                reply.recycle();
                request.recycle();
            }
            writeFrame(socket, CREATE, 0);
            long frame = readFrame(socket);
            int bytes = (int) frame;
            if ((int) (frame >>> 32) != RECORD || bytes <= 0 || bytes > MAX_DISPLAY_LIST) {
                throw new IOException("invalid engine display list metadata");
            }
            writeFrame(socket, RECORD_ACK, bytes);
            stage("WIDGET_SESSION_RECORD_RECEIVED bytes=" + bytes);
            expectFrame(socket, DONE, 0);
            stage("WIDGET_SESSION_DONE");
        } finally {
            closeSocket(socket);
        }
    }
}
