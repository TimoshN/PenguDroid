package org.pengudroid.components;

import android.app.*;
import android.content.*;
import android.content.pm.*;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.widget.TextView;

// Always-on checks: instrumentation must not silently bypass the manifest factory.
public final class Components extends Application {
    private static String order = "";
    private static native int bits();
    private static native int nativeTarget();
    private static native boolean hasNdk();
    private static native int niceValue();
    private static native int pathChecks(String path);

    @Override protected void attachBaseContext(Context base) {
        super.attachBaseContext(base);
        System.loadLibrary("components");
        if (getString(android.R.string.ok).isEmpty() ||
                !"android".equals(getResources().getResourcePackageName(android.R.string.ok)))
            throw new AssertionError("framework resources");
        android.hardware.display.DisplayManager displays =
                getSystemService(android.hardware.display.DisplayManager.class);
        android.os.UserManager users = getSystemService(android.os.UserManager.class);
        if (displays == null || displays.getDisplay(android.view.Display.DEFAULT_DISPLAY) == null ||
                users == null || !users.isUserUnlocked())
            throw new AssertionError("display or user service");
        System.out.println("components: framework resources, display and user services OK");
        // Probe service availability without reading any actual settings.
        try (ContentProviderClient settings = getContentResolver()
                .acquireUnstableContentProviderClient("settings")) {
            System.out.println("components: settings provider available=" + (settings != null));
        }
        boolean ok = true;
        for (String path : new String[]{"/system/framework/framework-res.apk",
                "/system/framework/framework.jar", "/apex/com.android.art/javalib/core-oj.jar",
                "/system/etc/fonts.xml", "/apex/com.android.tzdata/etc/tz/tzdata"}) {
            int mask = pathChecks(path);
            try (java.io.FileInputStream stream = new java.io.FileInputStream(path)) {
                if (stream.read() >= 0) mask |= 256;
                if (android.system.Os.stat(path).st_size > 0) mask |= 512;
            } catch (java.io.IOException | android.system.ErrnoException ignored) {
                // Report all failed paths before failing the fixture.
            }
            System.out.println("components: path=" + path + " checks=" + mask);
            if (mask != 1023) ok = false;
        }
        for (String absent : new String[]{"/apex/missing/javalib/core-oj.jar",
                "/system/framework/core-oj.jar", "/system/framework/missing/../framework.jar"}) {
            if (pathChecks(absent) != 0) {
                System.out.println("components: unexpected alias " + absent);
                ok = false;
            }
        }
        if (!ok) throw new AssertionError("inconsistent platform file access");
    }

    public static final class Factory extends AppComponentFactory {
        @Override public ClassLoader instantiateClassLoader(ClassLoader cl, ApplicationInfo info) {
            order += "loader ";
            return cl;
        }
        @Override public Application instantiateApplication(ClassLoader cl, String name)
                throws InstantiationException, IllegalAccessException, ClassNotFoundException {
            order += "factory ";
            return super.instantiateApplication(cl, name);
        }
        @Override public Activity instantiateActivity(ClassLoader cl, String name, Intent intent)
                throws InstantiationException, IllegalAccessException, ClassNotFoundException {
            order += "activity ";
            return super.instantiateActivity(cl, name, intent);
        }
    }

    public static abstract class Marker extends ContentProvider {
        @Override public String getType(Uri uri) { return null; }
        @Override public Cursor query(Uri u, String[] p, String s, String[] a, String o) { return null; }
        @Override public Uri insert(Uri u, ContentValues v) { return null; }
        @Override public int delete(Uri u, String s, String[] a) { return 0; }
        @Override public int update(Uri u, ContentValues v, String s, String[] a) { return 0; }
    }
    public static final class First extends Marker {
        @Override public boolean onCreate() { order += "first "; return true; }
    }
    public static final class Second extends Marker {
        @Override public boolean onCreate() { order += "second "; return true; }
    }
    public static final class Remote extends Marker {
        @Override public boolean onCreate() { throw new AssertionError("wrong process"); }
    }
    private void checkEnvironment() {
        PackageManager pm = getPackageManager();
        String name = getPackageName();
        int uid = android.os.Process.myUid();
        try {
            ApplicationInfo info = pm.getApplicationInfo(name, 0);
            if (info.uid != uid || getApplicationInfo().uid != uid ||
                    !name.equals(pm.getNameForUid(uid)) ||
                    !java.util.Arrays.asList(pm.getPackagesForUid(uid)).contains(name) ||
                    pm.getPackageUid(name, 0) != uid)
                throw new AssertionError("inconsistent package UID");
            try {
                pm.getPackageUid(name + ".absent", 0);
                throw new AssertionError("unknown package returned a UID");
            } catch (PackageManager.NameNotFoundException expected) {
                // A missing package is not UID 0, even when testing as UID 0.
            }
            if (android.os.Build.VERSION.SDK_INT >= 33) {
                InstallSourceInfo source = pm.getInstallSourceInfo(name);
                if (source.getPackageSource() != PackageInstaller.PACKAGE_SOURCE_LOCAL_FILE ||
                        source.getInstallingPackageName() != null ||
                        source.getInitiatingPackageName() != null)
                    throw new AssertionError("incorrect local install source");
                try {
                    pm.getInstallSourceInfo(name + ".absent");
                    throw new AssertionError("install source returned for missing package");
                } catch (PackageManager.NameNotFoundException expected) {
                    // Unknown package and unknown installer are distinct results.
                }
            }
            android.app.job.JobScheduler jobs = getSystemService(android.app.job.JobScheduler.class);
            if (jobs == null || !jobs.getAllPendingJobs().isEmpty())
                throw new AssertionError("expected an empty job list");
            System.out.println("components: install source and pending jobs OK");
            Context device = createDeviceProtectedStorageContext();
            if (isDeviceProtectedStorage() || !device.isDeviceProtectedStorage() ||
                    !getDataDir().equals(new java.io.File(info.dataDir)) ||
                    !device.getDataDir().equals(new java.io.File(info.deviceProtectedDataDir)) ||
                    getDataDir().equals(device.getDataDir()) ||
                    !getFilesDir().isDirectory() || !device.getFilesDir().isDirectory())
                throw new AssertionError("storage context mismatch");
            java.io.File marker = java.io.File.createTempFile("check-", ".tmp", getFilesDir());
            try {
                if (new java.io.File(device.getFilesDir(), marker.getName()).exists())
                    throw new AssertionError("storage contexts alias");
            } finally {
                if (!marker.delete()) throw new AssertionError("cannot remove marker");
            }
        } catch (PackageManager.NameNotFoundException | java.io.IOException e) {
            throw new AssertionError(e);
        }
        android.os.StatFs volume = new android.os.StatFs("/data");
        android.os.StatFs actual = new android.os.StatFs(getDataDir().getAbsolutePath());
        if (volume.getBlockSizeLong() != actual.getBlockSizeLong() ||
                volume.getBlockCountLong() != actual.getBlockCountLong())
            throw new AssertionError("incorrect data filesystem");
        try (android.database.sqlite.SQLiteDatabase db =
                     openOrCreateDatabase("probe.db", MODE_PRIVATE, null)) {
            db.execSQL("CREATE TABLE IF NOT EXISTS probe (id INTEGER PRIMARY KEY)");
        } finally {
            deleteDatabase("probe.db");
        }
        System.out.println("components: package UID, storage contexts and SQLite OK");
    }

    @Override public void onCreate() {
        super.onCreate();
        checkEnvironment();
        order += "app ";
        if (nativeTarget() != getApplicationInfo().targetSdkVersion)
            throw new AssertionError("native target SDK=" + nativeTarget());
        if (!hasNdk()) throw new AssertionError("public graphics or audio DSO unavailable");
        try {
            java.security.KeyStore store = java.security.KeyStore.getInstance("AndroidKeyStore");
            store.load(null);
            if (store.containsAlias("org.pengudroid.components.never-created"))
                throw new AssertionError("unexpected key");
        } catch (java.security.GeneralSecurityException | java.io.IOException e) {
            throw new AssertionError(e);
        }
        NotificationManager notifications = getSystemService(NotificationManager.class);
        if (notifications.getNotificationChannels() == null ||
                notifications.getNotificationChannel("never-created") != null)
            throw new AssertionError("notification channel lookup");

        // A foreground request on a worker must respect the host's limits.
        // Framework and public NDK reads must both reflect the real priority.
        android.os.HandlerThread worker = new android.os.HandlerThread("foreground",
                android.os.Process.THREAD_PRIORITY_FOREGROUND);
        worker.start();
        try {
            java.util.concurrent.FutureTask<Boolean> check = new java.util.concurrent.FutureTask<>(
                    () -> android.os.Process.getThreadPriority(android.os.Process.myTid()) == niceValue());
            if (!new android.os.Handler(worker.getLooper()).post(check) ||
                    !check.get(5, java.util.concurrent.TimeUnit.SECONDS))
                throw new AssertionError("thread priority mismatch");
        } catch (Exception e) {
            throw new AssertionError(e);
        } finally {
            worker.quitSafely();
        }
        System.out.println("components: keystore, channels, scheduling and public DSOs OK");
    }
    public static final class Other extends Activity {}
    public static final class Main extends Activity implements android.view.View.OnAttachStateChangeListener {
        private boolean attached, detached;

        @Override public void onViewAttachedToWindow(android.view.View v) {
            if (v.getWindowToken() == null || v.getHandler() == null || attached)
                throw new AssertionError("invalid attachment");
            attached = true;
        }

        @Override public void onViewDetachedFromWindow(android.view.View v) {
            if (!attached || detached) throw new AssertionError("invalid detachment");
            detached = true;
        }

        @Override protected void onDestroy() {
            if (!attached || !detached) throw new AssertionError("missing window callbacks");
            super.onDestroy();
        }

        @Override protected void onCreate(Bundle state) {
            super.onCreate(state);
            if (!"loader factory first second app activity ".equals(order))
                throw new AssertionError(order);
            if (bits() != (android.os.Process.is64Bit() ? 64 : 32))
                throw new AssertionError("wrong ABI");
            try {
                PackageManager pm = getPackageManager();
                PackageInfo plain = pm.getPackageInfo(getPackageName(), 0);
                PackageInfo signed = pm.getPackageInfo(getPackageName(),
                        PackageManager.GET_SIGNATURES | PackageManager.GET_SIGNING_CERTIFICATES);
                if (plain.signingInfo != null || plain.signatures != null ||
                        signed.signingInfo == null || signed.signatures == null ||
                        !signed.signatures[0].equals(signed.signingInfo.getApkContentsSigners()[0]))
                    throw new AssertionError("package signing projection");
                if (pm.resolveContentProvider("org.pengudroid.components.first", 0) == null)
                    throw new AssertionError("missing provider");
            } catch (PackageManager.NameNotFoundException e) {
                throw new AssertionError(e);
            }
            TextView view = new TextView(this);
            view.addOnAttachStateChangeListener(this);
            view.setText("Components: " + bits() + "-bit OK");
            setContentView(view);
            System.out.println("components: factory, providers, alias, JNI and package queries OK");
        }
    }
}
