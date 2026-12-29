// Trusted bootstrap JAR for the API-37 app_process probe. The application
// DEX stays in its APK and is loaded by the framework's own LoadedApk.
import android.app.Activity;
import android.app.Application;
import android.app.Instrumentation;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.ProviderInfo;
import android.content.pm.Signature;
import android.content.pm.SigningInfo;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import android.content.res.Configuration;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.os.Binder;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Parcel;
import android.os.Parcelable;
import android.view.View;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.os.SystemClock;

import java.io.File;
import java.io.FileOutputStream;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.Collection;
import java.util.Collections;

public final class FrameworkMain {
    private static native boolean install(int[] codes);
    private static native boolean display(byte[] display);
    private static native boolean serviceReply(String service, int code, byte[] body);
    private static native boolean publish(String name, byte[][] variants, byte[] activity);
    private static native boolean provider(String key, String authority, byte[] info);
    private static native long[] compat(int sdk);
    private static native int request(int[] event);
    private static native boolean submit(int[] pixels);

    private static Field field(Class<?> type, String name) throws ReflectiveOperationException {
        Field f = type.getDeclaredField(name);
        f.setAccessible(true);
        return f;
    }

    private static void set(Object obj, String name, Object value) throws ReflectiveOperationException {
        field(obj.getClass(), name).set(obj, value);
    }

    private static Object construct(Class<?> type) throws ReflectiveOperationException {
        Constructor<?> ctor = type.getDeclaredConstructor();
        ctor.setAccessible(true);
        return ctor.newInstance();
    }

    private static int code(String type, String method) throws ReflectiveOperationException {
        return field(Class.forName("android." + type + "$Stub"), "TRANSACTION_" + method).getInt(null);
    }

    private static byte[] marshal(Parcelable value) {
        Parcel p = Parcel.obtain();
        try {
            value.writeToParcel(p, 0);
            return p.marshall();
        } finally {
            p.recycle();
        }
    }

    private static void typedReply(String service, String type, String method, Parcelable value)
            throws ReflectiveOperationException {
        Parcel p = Parcel.obtain();
        try {
            p.writeTypedObject(value, 0);
            if (!serviceReply(service, code(type, method), p.marshall()))
                throw new IllegalStateException("cannot publish " + method);
        } finally {
            p.recycle();
        }
    }

    // BaseParceledListSlice can only be written once, even when empty.
    private static Parcelable emptySlice() throws ReflectiveOperationException {
        return (Parcelable)Class.forName("android.content.pm.ParceledListSlice")
                .getConstructor(java.util.List.class).newInstance(Collections.emptyList());
    }

    private static void installServices() throws ReflectiveOperationException {
        System.loadLibrary("pdframework");
        if (code("content.pm.IPackageManager", "getPackageUid") != 5 ||
                code("content.pm.IPackageManager", "getPackagesForUid") != 20 ||
                code("content.pm.IPackageManager", "getNameForUid") != 21 ||
                code("content.pm.IPackageManager", "getInstallSourceInfo") != 55)
            throw new IllegalStateException("IPackageManager ABI mismatch");
        if (!install(new int[] {
            code("os.IServiceManager", "getService"), code("os.IServiceManager", "checkService"),
            code("os.IServiceManager", "getService2"), code("os.IServiceManager", "checkService2"),
            code("app.IActivityTaskManager", "getActivityClientController"),
            code("app.IActivityManager", "getContentProvider"), code("app.IActivityManager", "startService"),
            code("app.IActivityManager", "bindService"), code("app.IActivityManager", "bindServiceInstance"),
            code("os.IUserManager", "isUserUnlocked"), code("os.IUserManager", "isUserUnlockingOrUnlocked")
        })) throw new IllegalStateException("IServiceManager ABI mismatch");

        // These caches expect a typed result even when the service has no
        // entries. Use the running framework to serialize each AIDL body.
        typedReply("notification", "app.INotificationManager", "getNotificationChannels", emptySlice());
        typedReply("jobscheduler", "app.job.IJobScheduler", "getAllPendingJobsInNamespace", emptySlice());
        typedReply("jobscheduler", "app.job.IJobScheduler", "getAllJobSnapshots", emptySlice());
        typedReply("display", "hardware.display.IDisplayManager", "getWifiDisplayStatus",
                (Parcelable)construct(Class.forName("android.hardware.display.WifiDisplayStatus")));

        // This offscreen test has no hardware feature providers.
        Class<?> features = Class.forName("android.content.pm.SystemFeaturesCache");
        Object cache = features.getConstructor(Collection.class).newInstance(Collections.emptyList());
        features.getMethod("setInstance", features).invoke(null, cache);
        Class<?> shared = Class.forName("com.android.internal.os.ApplicationSharedMemory");
        Object block = shared.getMethod("create").invoke(null);
        shared.getMethod("writeSystemFeaturesCache", int[].class)
                .invoke(block, features.getMethod("getSdkFeatureVersions").invoke(cache));
        shared.getMethod("setInstance", shared).invoke(null, block);
    }

    private static void installDisplay(int width, int height) throws ReflectiveOperationException {
        Object d = construct(Class.forName("android.view.DisplayInfo"));
        set(d, "name", "PenguDroid");
        set(d, "uniqueId", "virtual:0");
        for (String prefix : new String[]{"app", "logical", "largestNominalApp", "smallestNominalApp"}) {
            set(d, prefix + "Width", width);
            set(d, prefix + "Height", height);
        }
        set(d, "logicalDensityDpi", 160);
        set(d, "type", 5); // TYPE_VIRTUAL
        set(d, "state", 2);
        set(d, "committedState", 2);
        set(d, "modeId", 1);
        set(d, "defaultModeId", 1);
        set(d, "userPreferredModeId", 1);
        Class<?> mode = Class.forName("android.view.Display$Mode");
        Object modes = java.lang.reflect.Array.newInstance(mode, 1);
        java.lang.reflect.Array.set(modes, 0, mode.getConstructor(int.class, int.class, int.class, float.class)
                .newInstance(1, width, height, 60f));
        set(d, "supportedModes", modes);
        set(d, "frameRateVelocityMapping", new ArrayList<>());
        if (!display(marshal((Parcelable)d))) throw new IllegalStateException("DisplayInfo");
    }

    // Verify APK contents independently of manifest parsing before running any app code.
    private static SigningInfo verify(String apk, int sdk) throws Exception {
        Class<?> verifier = Class.forName("android.util.apk.ApkSignatureVerifier");
        Class<?> input = Class.forName("android.content.pm.parsing.result.ParseInput");
        Class<?> result = Class.forName("android.content.pm.parsing.result.ParseResult");
        Object parser = Class.forName("android.content.pm.parsing.result.ParseTypeImpl")
                .getMethod("forDefaultParsing").invoke(null);
        int minimum = (Integer)verifier.getMethod("getMinimumSignatureSchemeVersionForTargetSdk",
                int.class).invoke(null, sdk);
        Object parsed = verifier.getMethod("verify", input, String.class, int.class)
                .invoke(null, parser, apk, minimum);
        if ((Boolean)result.getMethod("isError").invoke(parsed))
            throw new SecurityException("APK signature verification failed");
        Object details = result.getMethod("getResult").invoke(parsed);
        return SigningInfo.class.getConstructor(Class.forName("android.content.pm.SigningDetails"))
                .newInstance(details);
    }

    // A standalone app_process has no zygote specialization step. Configure
    // ART before LoadedApk builds the application class loader or runs JNI.
    private static void setTargetSdk(int target) throws ReflectiveOperationException {
        Class<?> runtime = Class.forName("dalvik.system.VMRuntime");
        Object vm = runtime.getMethod("getRuntime").invoke(null);
        runtime.getMethod("setTargetSdkVersion", int.class).invoke(vm, target);
        int actual = nativeTarget();
        if (actual != target) throw new IllegalStateException("native target SDK mismatch: " + actual);
        System.out.println("framework: native target SDK=" + actual);
    }

    private static native int nativeTarget();

    private static void publishPackage(PackageInfo pkg, ActivityInfo activity, SigningInfo signing) {
        Signature[] legacy = null;
        if (signing != null) {
            Signature[] history = signing.getSigningCertificateHistory();
            legacy = history != null && history.length > 0
                    ? new Signature[]{ history[0] } : signing.getApkContentsSigners();
            if (legacy == null || legacy.length == 0) throw new SecurityException("missing signer");
        }
        // Same order as pengudroid_proto::package_query. Preserve the full
        // ApplicationInfo and all component metadata for bind.
        byte[][] views = new byte[10][];
        Parcel parcel = Parcel.obtain();
        PackageInfo copy;
        try {
            pkg.writeToParcel(parcel, 0);
            parcel.setDataPosition(0);
            copy = PackageInfo.CREATOR.createFromParcel(parcel);
        } finally {
            parcel.recycle();
        }
        copy.activities = null;
        copy.providers = null;
        Bundle metadata = copy.applicationInfo.metaData;
        for (int i = 0; i < 8; ++i) {
            copy.applicationInfo.metaData = (i & 1) != 0 ? metadata : null;
            copy.signatures = (i & 2) != 0 ? legacy : null;
            copy.signingInfo = (i & 4) != 0 ? signing : null;
            views[i] = marshal(copy);
            if (i < 2) views[8 + i] = marshal(copy.applicationInfo);
        }
        if (!publish(pkg.packageName, views, marshal(activity)))
            throw new IllegalStateException("package publication failed");
    }

    private static ArrayList<ProviderInfo> providers(PackageInfo pkg, String process) {
        ArrayList<ProviderInfo> list = new ArrayList<>();
        if (pkg.providers != null) for (ProviderInfo info : pkg.providers) {
            if (!info.enabled) continue;
            info.applicationInfo = pkg.applicationInfo;
            byte[] data = marshal(info);
            if (!provider(info.name, info.authority, data))
                throw new IllegalStateException("provider publication failed");
            for (String authority : info.authority.split(";"))
                if (!authority.isEmpty() && !provider("auth:" + authority, null, data))
                    throw new IllegalStateException("provider authority publication failed");
            if (process.equals(info.processName) || info.multiprocess) list.add(info);
        }
        list.sort((a, b) -> Integer.compare(b.initOrder, a.initOrder));
        return list;
    }

    private static void render(Object thread, ActivityInfo info, int width, int height, File output)
            throws Exception {
        Application app = (Application)thread.getClass().getMethod("currentApplication").invoke(null);
        if (app == null || !info.packageName.equals(app.getPackageName()))
            throw new IllegalStateException("application bind failed");
        System.out.println("framework: bound " + app.getPackageName());
        Instrumentation instrumentation = (Instrumentation)field(thread.getClass(), "mInstrumentation").get(thread);
        Intent intent = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
                .setClassName(info.packageName, info.name)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED);
        // Framework launch resolves the alias, uses the installed factory
        // and calls onCreate with an Activity context.
        Class<?> recordType = Class.forName("android.app.ActivityThread$ActivityClientRecord");
        Object record = construct(recordType);
        Object bind = field(thread.getClass(), "mBoundApplication").get(thread);
        Object loaded = field(bind.getClass(), "info").get(bind);
        set(record, "activityInfo", info);
        set(record, "intent", intent);
        set(record, "packageInfo", loaded);
        set(record, "token", new Binder());
        Method launch = thread.getClass().getDeclaredMethod("performLaunchActivity", recordType, Intent.class);
        launch.setAccessible(true);
        Activity activity = (Activity)launch.invoke(thread, record, intent);
        if (activity == null || activity.isFinishing())
            throw new IllegalStateException("no active launcher after onCreate");
        instrumentation.callActivityOnStart(activity);
        instrumentation.callActivityOnResume(activity);
        System.out.println("framework: resumed " + activity.getClass().getName());

        View decor = activity.getWindow().getDecorView();
        attachDecor(activity, decor);
        decor.measure(View.MeasureSpec.makeMeasureSpec(width, View.MeasureSpec.EXACTLY),
                      View.MeasureSpec.makeMeasureSpec(height, View.MeasureSpec.EXACTLY));
        decor.layout(0, 0, width, height);
        Bitmap frame = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888);
        decor.draw(new Canvas(frame));
        File tmp = File.createTempFile("frame-", ".png", output.getParentFile());
        try {
            try (FileOutputStream stream = new FileOutputStream(tmp)) {
                if (!frame.compress(Bitmap.CompressFormat.PNG, 100, stream))
                    throw new java.io.IOException("PNG encoding failed");
            }
            if (!tmp.renameTo(output)) throw new java.io.IOException("publish frame");
        } finally {
            tmp.delete();
        }
        System.out.println("framework: frame " + width + "x" + height + " OK");
        if ("1".equals(System.getenv("PD_PROBE_WINDOW"))) {
            Handler handler = new Handler(Looper.getMainLooper());
            handler.post(new Runnable() {
                private final int[] pixels = new int[width * height];
                private final int[] input = new int[4];
                private long down = -1;
                private int touches;

                private void touch() {
                    int action = input[0];
                    long now = SystemClock.uptimeMillis();
                    long time = now - Integer.toUnsignedLong((int)now - input[3]);
                    if (action == MotionEvent.ACTION_DOWN) down = time;
                    if (down < 0) return;
                    MotionEvent event = MotionEvent.obtain(down, Math.max(time, down), action,
                            input[1], input[2], 0);
                    event.setSource(InputDevice.SOURCE_TOUCHSCREEN);
                    try {
                        activity.dispatchTouchEvent(event);
                        ++touches;
                    } finally {
                        event.recycle();
                    }
                    if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL)
                        down = -1;
                }

                @Override public void run() {
                    int state = request(input);
                    for (int count = 0; state == 2 && count < 32; ++count) {
                        touch();
                        if (count == 31) {
                            handler.post(this);
                            return;
                        }
                        state = request(input);
                    }
                    if (state == -1) {
                        System.out.println("framework: dispatched pointer events=" + touches);
                        finish(instrumentation, activity, frame);
                        return;
                    }
                    if (state < 0) throw new IllegalStateException("display channel");
                    if (state == 1) {
                        decor.draw(new Canvas(frame));
                        frame.getPixels(pixels, 0, width, 0, 0, width, height);
                        if (!submit(pixels)) throw new IllegalStateException("display submission");
                    }
                    handler.postDelayed(this, 32);
                }
            });
        } else {
            finish(instrumentation, activity, frame);
        }
    }

    // The software window has no SurfaceFlinger traversal. Use the actual
    // framework root/session and dispatch the same attachment callbacks
    // before measure, so children can use their window token and handlers.
    private static void attachDecor(Activity activity, View decor) throws ReflectiveOperationException {
        Class<?> type = Class.forName("android.view.ViewRootImpl");
        // API 37 unconditionally schedules a one-time speculative gralloc
        // warm-up in this constructor. This CPU-only host has no mapper HAL;
        // even probing it aborts HWUI. Skip that prefetch, not allocations.
        field(type, "sPreInitializedBufferAllocator").setBoolean(null, true);
        Object root = type.getConstructor(Context.class, android.view.Display.class)
                .newInstance(activity, activity.getWindowManager().getDefaultDisplay());
        Object info = field(type, "mAttachInfo").get(root);
        set(info, "mRootView", decor);
        set(info, "mWindowVisibility", View.VISIBLE);
        set(root, "mView", decor);
        Method attach = View.class.getDeclaredMethod("dispatchAttachedToWindow", info.getClass(), int.class);
        attach.setAccessible(true);
        attach.invoke(decor, info, View.VISIBLE);
    }

    private static void finish(Instrumentation instrumentation, Activity activity, Bitmap frame) {
        System.out.println("framework: stopping activity");
        instrumentation.callActivityOnPause(activity);
        instrumentation.callActivityOnStop(activity);
        try {
            Method detach = View.class.getDeclaredMethod("dispatchDetachedFromWindow");
            detach.setAccessible(true);
            detach.invoke(activity.getWindow().getDecorView());
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException("software window detachment failed", e);
        }
        instrumentation.callActivityOnDestroy(activity);
        frame.recycle();
        System.out.println("framework: activity destroyed");
        // One-shot diagnostic. Do not return through RuntimeInit while
        // the main Looper and Binder pool still own live threads.
        System.exit(0);
    }

    private static void reportFailure(Throwable error) {
        for (int i = 0; i < 8 && error != null; ++i, error = error.getCause()) {
            System.err.println("framework: failure depth=" + i + " type=" + error.getClass().getName());
            // Only report the platform's numeric JNI status. Never call
            // Throwable.toString() or print arbitrary application messages.
            if (error.getClass() == UnsatisfiedLinkError.class) {
                String s = error.getMessage();
                if (s != null && s.startsWith("Bad JNI version returned from JNI_OnLoad in ")) {
                    String status = s.substring(s.lastIndexOf(':') + 1).trim();
                    if (status.matches("-?[0-9]{1,10}"))
                        System.err.println("framework: JNI_OnLoad status=" + status);
                }
            }
        }
    }

    public static void main(String[] args) throws Exception {
        if (Build.VERSION.SDK_INT != 37) throw new IllegalStateException("requires Android 17");
        final int width = 480, height = 720;
        System.out.println("framework: app_process API 37");
        Looper.prepareMainLooper();
        installServices();
        installDisplay(width, height);
        Class<?> type = Class.forName("android.app.ActivityThread");
        Object thread = construct(type);
        Method attach = type.getDeclaredMethod("attach", boolean.class, long.class);
        attach.setAccessible(true);
        attach.invoke(thread, false, 0L);
        Handler handler = (Handler)field(type, "mH").get(thread);
        field(type, "sMainThreadHandler").set(null, handler);
        Context system = (Context)type.getMethod("getSystemContext").invoke(thread);
        File install = new File(System.getenv("ANDROID_ROOT"), "app");
        String apk = new File(install, "base.apk").getAbsolutePath();
        String component = new String(Files.readAllBytes(new File(install, "launcher").toPath()),
                StandardCharsets.UTF_8);
        PackageInfo pkg = system.getPackageManager().getPackageArchiveInfo(apk,
                PackageManager.GET_ACTIVITIES | PackageManager.GET_PROVIDERS | PackageManager.GET_META_DATA);
        if (pkg == null || pkg.activities == null || !pkg.applicationInfo.enabled)
            throw new IllegalArgumentException("cannot load enabled APK");
        ApplicationInfo ai = pkg.applicationInfo;
        SigningInfo signing = ProbeBuild.UNSIGNED_FIXTURE ? null : verify(apk, ai.targetSdkVersion);
        setTargetSdk(ai.targetSdkVersion);
        ai.sourceDir = ai.publicSourceDir = apk;
        ai.uid = android.os.Process.myUid();
        // A probe RPM may be updated to a different payload. Never share
        // per-app files between package names or between the two ABIs.
        // Keep the existing default data directory across upgrades. The
        // alternate storage context gets a sibling, never a subdirectory
        // visible through the other context. This does not implement FBE.
        File root = new File(System.getenv("ANDROID_DATA"));
        File primary = new File(root, pkg.packageName);
        File alternate = new File(root, ".alternate-" + pkg.packageName);
        for (File dir : new File[]{primary, alternate}) {
            if (!dir.mkdir() && !Files.isDirectory(dir.toPath(), java.nio.file.LinkOption.NOFOLLOW_LINKS))
                throw new java.io.IOException("cannot create private application directory");
        }
        int flags = field(ApplicationInfo.class, "privateFlags").getInt(ai);
        int deviceDefault = field(ApplicationInfo.class,
                "PRIVATE_FLAG_DEFAULT_TO_DEVICE_PROTECTED_STORAGE").getInt(null);
        boolean useDevice = (flags & deviceDefault) != 0;
        ai.dataDir = primary.getAbsolutePath();
        ai.deviceProtectedDataDir = (useDevice ? primary : alternate).getAbsolutePath();
        set(ai, "credentialProtectedDataDir", (useDevice ? alternate : primary).getAbsolutePath());
        String abi = android.os.Process.is64Bit() ? "arm64-v8a" : "armeabi-v7a";
        File lib = new File(install, abi);
        if (!lib.isDirectory()) throw new IllegalStateException("missing native library directory");
        ai.nativeLibraryDir = lib.getAbsolutePath();
        set(ai, "nativeLibraryRootDir", ai.nativeLibraryDir);
        set(ai, "primaryCpuAbi", abi);
        ai.flags |= ApplicationInfo.FLAG_INSTALLED;
        // A standalone app_process has not run ZygoteInit.warmUpJcaProviders.
        // Scope the hosted software Keystore2 store to this package, not the
        // parent ANDROID_DATA directory shared by probe payloads.
        android.system.Os.setenv("PENGUDROID_PREFIX", ai.dataDir, true);
        Class.forName("android.security.keystore2.AndroidKeyStoreProvider")
                .getMethod("install").invoke(null);
        ActivityInfo info = null;
        for (ActivityInfo candidate : pkg.activities) {
            if (component.equals(candidate.name) && candidate.enabled && candidate.exported) {
                info = candidate;
                break;
            }
        }
        if (info == null) throw new IllegalStateException("unavailable launcher component");
        final ActivityInfo launcher = info;
        launcher.applicationInfo = ai;
        publishPackage(pkg, launcher, signing);
        // The payload is a local file, not installed by an Android package.
        // The Binder broker checks the queried package and user.
        Parcelable source = (Parcelable)Class.forName("android.content.pm.InstallSourceInfo")
                .getConstructor(String.class, SigningInfo.class, String.class, String.class,
                        String.class, int.class)
                .newInstance(null, null, null, null, null,
                        android.content.pm.PackageInstaller.PACKAGE_SOURCE_LOCAL_FILE);
        typedReply("package", "content.pm.IPackageManager", "getInstallSourceInfo", source);
        ArrayList<ProviderInfo> local = providers(pkg, launcher.processName);
        System.out.println("framework: archive target=" + ai.targetSdkVersion + " verified=" +
                (signing != null) + " activities=" + pkg.activities.length + " providers=" + local.size()
                + " factory=" + (ai.appComponentFactory != null) + " abi=" + abi);

        Configuration cfg = new Configuration(system.getResources().getConfiguration());
        cfg.densityDpi = 160;
        cfg.screenWidthDp = width;
        cfg.screenHeightDp = height;
        cfg.orientation = Configuration.ORIENTATION_PORTRAIT;
        Object data = construct(Class.forName("android.app.ActivityThread$AppBindData"));
        set(data, "processName", launcher.processName);
        set(data, "appInfo", ai);
        set(data, "providers", local);
        set(data, "config", cfg);
        set(data, "compatInfo", Class.forName("android.content.res.CompatibilityInfo")
                .getField("DEFAULT_COMPATIBILITY_INFO").get(null));
        long[] changes = compat(ai.targetSdkVersion);
        if (changes == null) throw new IllegalStateException("compat policy unavailable");
        set(data, "disabledCompatChanges", changes);
        Bundle core = new Bundle();
        core.putBundle("0", new Bundle());
        set(thread, "mCoreSettings", core);
        int bind = field(handler.getClass(), "BIND_APPLICATION").getInt(null);
        if (!handler.sendMessage(handler.obtainMessage(bind, data))) throw new IllegalStateException("bind");
        if (!handler.post(() -> {
            try {
                render(thread, launcher, width, height, new File(ai.dataDir, "frame.png"));
            } catch (Exception e) {
                throw new RuntimeException(e);
            }
        })) throw new IllegalStateException("render");
        try {
            Looper.loop();
        } catch (RuntimeException | Error failure) {
            if (ProbeBuild.TRACE_STARTUP) reportFailure(failure);
            throw failure;
        }
        throw new IllegalStateException("unexpected end of main Looper");
    }
}
