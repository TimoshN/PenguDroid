package org.pengudroid.runtime;

import android.os.Binder;
import android.os.IBinder;
import android.os.IInterface;
import android.os.PowerManager;
import android.view.View;
import android.view.WindowManager;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.Collections;
import java.util.IdentityHashMap;
import java.util.Map;
import java.util.Set;

/** Guest-side bookkeeping only; Android's WakeLock handles refcounts and timeouts. */
public final class PowerBridge implements InvocationHandler {
    private static final int WAKE_LOCK_LEVEL_MASK = 0xffff;
    private static final int MAX_TOKENS = 256;
    private final Binder binder = new Binder();
    private final String appPackage;
    private final Object original;
    private final boolean declaresWakeLock;
    private final Set<IBinder> partialLocks = Collections.newSetFromMap(new IdentityHashMap<>());

    private PowerBridge(String appPackage, Object original, boolean declaresWakeLock) {
        this.appPackage = appPackage;
        this.original = original;
        this.declaresWakeLock = declaresWakeLock;
    }

    private static native void partialChanged(boolean held);

    @SuppressWarnings("unchecked")
    public static void installWakeLock(String appPackage, boolean declaresWakeLock)
            throws ReflectiveOperationException {
        Class<?> manager = Class.forName("android.os.ServiceManager");
        Class<?> api = Class.forName("android.os.IPowerManager");
        IBinder previous = (IBinder) manager.getMethod("getService", String.class).invoke(null, "power");
        Object original = Class.forName(api.getName() + "$Stub")
                .getMethod("asInterface", IBinder.class).invoke(null, previous);
        if (original == null) throw new IllegalStateException("missing hosted power service");
        PowerBridge bridge = new PowerBridge(appPackage, original, declaresWakeLock);
        IInterface local = (IInterface) Proxy.newProxyInstance(api.getClassLoader(),
                new Class<?>[] { api }, bridge);
        bridge.binder.attachInterface(local, api.getName());
        Map<String, IBinder> cache = (Map<String, IBinder>) field(manager, "sCache").get(null);
        cache.put("power", bridge.binder);
    }

    @Override public synchronized Object invoke(Object proxy, Method method, Object[] args) throws Throwable {
        switch (method.getName()) {
            case "asBinder": return binder;
            case "equals": return proxy == args[0];
            case "hashCode": return System.identityHashCode(proxy);
            case "toString": return "PenguDroid IPowerManager";
            case "isWakeLockLevelSupported":
                if ((int) args[0] == PowerManager.PARTIAL_WAKE_LOCK) return true;
                break;
            case "acquireWakeLock":
            case "acquireWakeLockAsync":
            case "acquireWakeLockWithUid":
                if (((int) args[1] & WAKE_LOCK_LEVEL_MASK) == PowerManager.PARTIAL_WAKE_LOCK) {
                    if (!declaresWakeLock || !appPackage.equals(args[3])) {
                        throw new SecurityException("android.permission.WAKE_LOCK is required");
                    }
                    IBinder token = (IBinder) args[0];
                    if (token == null) throw new IllegalArgumentException("missing WakeLock token");
                    if (partialLocks.size() >= MAX_TOKENS && !partialLocks.contains(token)) {
                        throw new IllegalStateException("too many guest WakeLocks");
                    }
                    if (partialLocks.add(token) && partialLocks.size() == 1) partialChanged(true);
                    return null;
                }
                break;
            case "releaseWakeLock":
            case "releaseWakeLockAsync":
                if (partialLocks.remove(args[0])) {
                    if (partialLocks.isEmpty()) partialChanged(false);
                    return null;
                }
                break;
        }
        try {
            return method.invoke(original, args);
        } catch (InvocationTargetException e) {
            throw e.getCause();
        }
    }

    private static Field field(Class<?> owner, String name) throws ReflectiveOperationException {
        Field result = owner.getDeclaredField(name);
        result.setAccessible(true);
        return result;
    }

    private static ScreenWindows screenWindows;

    public static void installScreenObserver() throws ReflectiveOperationException {
        screenWindows = new ScreenWindows();
    }

    /** Called after main-Looper dispatch; traversal already folds View.keepScreenOn into flags. */
    public static boolean keepScreenOn() throws ReflectiveOperationException {
        return screenWindows.requested();
    }

    private static final class ScreenWindows {
        final Object lock;
        final ArrayList<?> roots;
        final Field attributes;
        final Field added;
        final Field stopped;
        final Method visibility;

        ScreenWindows() throws ReflectiveOperationException {
            Class<?> global = Class.forName("android.view.WindowManagerGlobal");
            Object instance = global.getMethod("getInstance").invoke(null);
            lock = field(global, "mLock").get(instance);
            roots = (ArrayList<?>) field(global, "mRoots").get(instance);
            Class<?> root = Class.forName("android.view.ViewRootImpl");
            attributes = field(root, "mWindowAttributes");
            added = field(root, "mAdded");
            stopped = field(root, "mStopped");
            visibility = root.getDeclaredMethod("getHostVisibility");
            visibility.setAccessible(true);
        }

        boolean requested() throws ReflectiveOperationException {
            synchronized (lock) {
                for (int i = 0; i < roots.size(); i++) {
                    Object root = roots.get(i);
                    WindowManager.LayoutParams params = (WindowManager.LayoutParams) attributes.get(root);
                    if (params != null && (params.flags & WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON) != 0
                            && added.getBoolean(root) && !stopped.getBoolean(root)
                            && (int) visibility.invoke(root) == View.VISIBLE) {
                        return true;
                    }
                }
            }
            return false;
        }
    }
}
