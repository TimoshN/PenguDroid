package org.pengudroid.runtime;

import java.lang.reflect.Field;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.HashMap;

/** Pair each hosted bind with its actual API-37 IServiceConnection. */
public final class ServiceConnections implements InvocationHandler {
    private static final HashMap<Integer, Object> pending = new HashMap<>();
    private static int next;
    private final Object delegate;
    private final Class<?> connectionType;

    private ServiceConnections(Object delegate, Class<?> connectionType) {
        this.delegate = delegate;
        this.connectionType = connectionType;
    }

    public static void install() throws Exception {
        Class<?> manager = Class.forName("android.app.ActivityManager");
        Class<?> api = Class.forName("android.app.IActivityManager");
        Object original = manager.getMethod("getService").invoke(null);
        if (original == null) throw new IllegalStateException("missing ActivityManager");
        Field singleton = manager.getDeclaredField("IActivityManagerSingleton");
        singleton.setAccessible(true);
        Field instance = Class.forName("android.util.Singleton").getDeclaredField("mInstance");
        instance.setAccessible(true);
        // Wrap, rather than replace, any other hosted ActivityManager bridges.
        Object proxy = Proxy.newProxyInstance(api.getClassLoader(), new Class<?>[] { api },
                new ServiceConnections(original, Class.forName("android.app.IServiceConnection")));
        instance.set(singleton.get(null), proxy);
    }

    // Only the integer crosses the synchronous in-process Binder driver. Never
    // retain pointers from a recycled Parcel or a thread-local JNI reference.
    private static native int swapRoute(int route);

    private static synchronized int reserve(Object connection) {
        do { ++next; } while (next == 0 || pending.containsKey(next));
        pending.put(next, connection);
        return next;
    }

    /** Called once by the service worker, even when creation or onBind failed. */
    public static synchronized Object take(int route) {
        return pending.remove(route);
    }

    private static synchronized void cancel(Object connection) {
        pending.values().removeIf(value -> value == connection);
    }

    private Object forward(Method method, Object[] args) throws Throwable {
        try {
            return method.invoke(delegate, args);
        } catch (InvocationTargetException e) {
            throw e.getCause();
        }
    }

    @Override public Object invoke(Object proxy, Method method, Object[] args) throws Throwable {
        String name = method.getName();
        if (name.equals("unbindService")) {
            cancel(args[0]);
        } else if (name.equals("bindService") || name.equals("bindServiceInstance")) {
            // API 37: caller, token, Intent, resolved type, IServiceConnection, flags, ...
            if (args == null || args.length < 5 || !connectionType.isInstance(args[4])) return 0;
            int route = reserve(args[4]);
            int previous = swapRoute(route);
            boolean accepted = false;
            try {
                Object result = forward(method, args);
                accepted = (Integer) result > 0;
                return result;
            } finally {
                // No worker will consume a failed bind, or a call handled
                // locally without ever reaching the Binder driver.
                int unused = swapRoute(previous);
                if (!accepted || unused == route) take(route);
            }
        }
        return forward(method, args);
    }
}
