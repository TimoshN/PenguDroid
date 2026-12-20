package org.pengudroid.runtime;

import android.app.Application;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.content.BroadcastReceiver;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.content.pm.PackageInstaller.SessionInfo;
import android.content.pm.PackageInstaller.SessionParams;
import android.os.Binder;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.util.Log;
import java.io.IOException;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.Map;

/** Export-only PackageInstaller in the hosted RuStore process, before Application.onCreate. */
public final class RuStoreExport implements InvocationHandler {
    private static final String STORE = "ru.vk.store";
    private static final String RECEIVER = STORE + ".lib.installer.session.SessionInstallerBroadcastReceiver";
    private static final String TAG = "RuStoreExport";
    private final Path downloads;
    private final Object original;
    private final Map<Integer, Session> sessions = new HashMap<>();
    // Don't hand a new session the ID of a stale WorkManager request on restart.
    private int next = java.util.concurrent.ThreadLocalRandom.current().nextInt(1, 1 << 30);

    private RuStoreExport(Path downloads, Object original) {
        this.downloads = downloads;
        this.original = original;
    }

    private static Object proxy(String api, InvocationHandler handler) throws Exception {
        Class<?> type = Class.forName("android.content.pm." + api);
        return Proxy.newProxyInstance(type.getClassLoader(), new Class<?>[] {type}, handler);
    }

    private static Object forward(Object target, Method method, Object[] args) throws Throwable {
        try {
            return method.invoke(target, args);
        } catch (InvocationTargetException e) {
            throw e.getCause();
        }
    }

    public static void install(String directory) throws Exception {
        // Session.openWrite must use its regular fd path, not the FileBridge socket protocol.
        if (!PackageInstaller.class.getField("ENABLE_REVOCABLE_FD").getBoolean(null)) {
            throw new IllegalStateException("PackageInstaller requires direct file descriptors");
        }
        Class<?> thread = Class.forName("android.app.ActivityThread");
        Object manager = thread.getMethod("getPackageManager").invoke(null);
        Class<?> pm = Class.forName("android.content.pm.IPackageManager");
        Object original = pm.getMethod("getPackageInstaller").invoke(manager);
        Object installer = proxy("IPackageInstaller", new RuStoreExport(Paths.get(directory), original));
        Field field = thread.getDeclaredField("sPackageManager");
        field.setAccessible(true);
        field.set(null, proxy("IPackageManager", (self, method, args) -> {
            if (method.getName().equals("getPackageInstaller")) return installer;
            if (method.getName().equals("equals")) return self == args[0];
            return forward(manager, method, args);
        }));
    }

    @Override public synchronized Object invoke(Object self, Method method, Object[] args) throws Throwable {
        switch (method.getName()) {
            case "equals": return self == args[0];
            case "createSession": {
                SessionParams params = (SessionParams) args[0];
                if (!STORE.equals(args[1]) || sessions.size() >= 64
                        || SessionParams.class.getField("mode").getInt(params) != SessionParams.MODE_FULL_INSTALL) {
                    throw new UnsupportedOperationException("Only RuStore APK exports are supported");
                }
                String name = (String) SessionParams.class.getField("appPackageName").get(params);
                int id = next++;
                sessions.put(id, new Session(id, new ApkExport(downloads, name)));
                Log.i(TAG, "Created export session " + id);
                return id;
            }
            case "getSessionInfo": {
                Session session = sessions.get((int) args[0]);
                return session == null ? null : session.info();
            }
            case "getAllSessions":
            case "getMySessions": {
                ArrayList<SessionInfo> result = new ArrayList<>();
                for (Session session : sessions.values()) result.add(session.info());
                return method.getReturnType().getConstructor(java.util.List.class).newInstance(result);
            }
            case "openSession": {
                Session session = sessions.get((int) args[0]);
                if (session == null) throw new IllegalStateException("Unknown export session");
                return proxy("IPackageInstallerSession", session);
            }
            case "abandonSession": {
                Session session = sessions.remove((int) args[0]);
                if (session != null) session.export.discard();
                return null;
            }
            default:
                // The hosted service supports queries and callbacks only. Never invoke a host installer.
                return forward(original, method, args);
        }
    }

    private final class Session implements InvocationHandler {
        final int id;
        final ApkExport export;
        final Binder binder = new Binder();
        final ArrayList<ParcelFileDescriptor> writers = new ArrayList<>();

        Session(int id, ApkExport export) {
            this.id = id;
            this.export = export;
        }

        SessionInfo info() throws Exception {
            SessionInfo info = SessionInfo.class.getConstructor().newInstance();
            SessionInfo.class.getField("sessionId").setInt(info, id);
            SessionInfo.class.getField("appPackageName").set(info, export.packageName);
            SessionInfo.class.getField("installerPackageName").set(info, STORE);
            SessionInfo.class.getField("installerUid").setInt(info, Binder.getCallingUid());
            SessionInfo.class.getField("mode").setInt(info, SessionParams.MODE_FULL_INSTALL);
            return info;
        }

        @Override public Object invoke(Object self, Method method, Object[] args) throws Throwable {
            String op = method.getName();
            switch (op) {
                case "asBinder": return binder;
                case "equals": return self == args[0];
                case "hashCode": return System.identityHashCode(self);
                case "toString": return "RuStore export " + id;
                case "close": return null; // closing a client does not abandon the session
            }
            synchronized (RuStoreExport.this) {
                if (sessions.get(id) != this) throw new IllegalStateException("Export session closed");
                try {
                    switch (op) {
                        case "openWrite": {
                            Path file = export.create((String) args[0], (long) args[1], (long) args[2]);
                            ParcelFileDescriptor fd = ParcelFileDescriptor.open(file.toFile(),
                                    ParcelFileDescriptor.MODE_WRITE_ONLY);
                            writers.add(fd);
                            return fd;
                        }
                        case "abandon":
                            sessions.remove(id);
                            export.discard();
                            return null;
                        case "commit":
                            for (ParcelFileDescriptor writer : writers) {
                                if (writer.getFileDescriptor().valid()) throw new IOException("Unclosed APK writer");
                            }
                            sessions.remove(id);
                            break;
                        default: throw new UnsupportedOperationException(op);
                    }
                } catch (IOException e) {
                    sessions.remove(id);
                    export.discard();
                    Log.e(TAG, "Export write failed", e);
                    throw new IllegalStateException("APK export failed", e);
                }
            }
            // Publish only after all writes succeeded, outside the session registry lock.
            try {
                Path saved = export.publish();
                Log.i(TAG, "Saved " + saved);
                new Handler(Looper.getMainLooper()).post(() -> report(id, export.packageName, saved));
            } catch (IOException e) {
                Log.e(TAG, "Export commit failed", e);
                throw new IllegalStateException("APK export failed", e);
            } finally {
                export.discard();
            }
            return null;
        }
    }

    private static void report(int id, String name, Path saved) {
        String message = "Сохранено в Downloads/RuStore/" + saved.getFileName();
        try {
            Application app = (Application) Class.forName("android.app.ActivityThread")
                    .getMethod("currentApplication").invoke(null);
            // The hosted PendingIntent is an identity only. Deliver the terminal
            // result to RuStore's own receiver, never to an arbitrary component.
            // Installation is unavailable by policy, not cancelled by the user.
            // RuStore retries STATUS_FAILURE_ABORTED before a confirmation dialog
            // and can leave the task stuck in Installing after the APK was saved.
            // STATUS_SUCCESS would incorrectly claim the app was installed.
            BroadcastReceiver receiver = (BroadcastReceiver) app.getClassLoader().loadClass(RECEIVER)
                    .getConstructor().newInstance();
            receiver.onReceive(app, new Intent().setClassName(STORE, RECEIVER)
                    .putExtra(PackageInstaller.EXTRA_SESSION_ID, id)
                    .putExtra(PackageInstaller.EXTRA_PACKAGE_NAME, name)
                    .putExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE_BLOCKED)
                    .putExtra(PackageInstaller.EXTRA_STATUS_MESSAGE,
                            "Установка отключена в режиме экспорта. " + message));
            Log.i(TAG, "Reported export-only result for session " + id);
            NotificationManager notifications = app.getSystemService(NotificationManager.class);
            String channel = "pengudroid.apk.exports";
            notifications.createNotificationChannel(new NotificationChannel(channel, "Сохранённые APK",
                    NotificationManager.IMPORTANCE_DEFAULT));
            notifications.notify(TAG, id, new Notification.Builder(app, channel)
                    .setSmallIcon(android.R.drawable.stat_sys_download_done)
                    .setContentTitle("RuStore: APK сохранён без установки")
                    .setContentText(message).build());
        } catch (Exception e) {
            Log.w(TAG, "Could not report completed export", e);
        }
    }
}
