package org.pengudroid.runtime;

import android.location.GnssCapabilities;
import android.location.Location;
import android.location.LocationManager;
import android.location.LocationRequest;
import android.location.provider.ProviderProperties;
import android.os.Binder;
import android.os.CancellationSignal;
import android.os.IBinder;
import android.os.IInterface;
import android.os.SystemClock;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.TimeUnit;

/** A local ILocationManager: the normal framework LocationManager owns listener transport. */
public final class LocationBridge implements InvocationHandler {
    private static final String GPS = LocationManager.GPS_PROVIDER;
    private static final String FUSED = "fused";
    private static final String PASSIVE = LocationManager.PASSIVE_PROVIDER;
    private static final long POLL_MS = 1000;
    private static final long LAST_FIX_MS = 30_000;
    private static final long CURRENT_FIX_MS = 2_000;
    private static final int MAX_REQUESTS = 64;

    private final Binder binder = new Binder();
    private final String appPackage;
    private final boolean authorized;
    private final boolean trace = "1".equals(System.getenv("PENGUDROID_TRACE_LOCATION"));
    private boolean reportedSample, reportedDelivery;
    private final Method locationChanged, currentLocation, flushComplete, createTransport, fromTransport;
    private final ScheduledThreadPoolExecutor worker = new ScheduledThreadPoolExecutor(1, task -> {
        Thread thread = new Thread(task, "Aurora location");
        thread.setDaemon(true);
        return thread;
    });
    private final Map<Object, Request> requests = new LinkedHashMap<>();
    private ScheduledFuture<?> poll;
    private Location last;

    private LocationBridge(String appPackage, boolean authorized) throws ReflectiveOperationException {
        this.appPackage = appPackage;
        this.authorized = authorized;
        Class<?> listener = Class.forName("android.location.ILocationListener");
        locationChanged = listener.getMethod("onLocationChanged", java.util.List.class,
                Class.forName("android.os.IRemoteCallback"));
        flushComplete = listener.getMethod("onFlushComplete", int.class);
        currentLocation = Class.forName("android.location.ILocationCallback")
                .getMethod("onLocation", Location.class);
        createTransport = CancellationSignal.class.getMethod("createTransport");
        fromTransport = CancellationSignal.class.getMethod("fromTransport", createTransport.getReturnType());
        worker.setRemoveOnCancelPolicy(true);
    }

    private static native boolean hostActive();
    private static native Location readFix();
    private static native void stopSource();

    @SuppressWarnings("unchecked")
    public static void install(String appPackage, boolean authorized) throws ReflectiveOperationException {
        Class<?> manager = Class.forName("android.os.ServiceManager");
        Class<?> api = Class.forName("android.location.ILocationManager");
        LocationBridge bridge = new LocationBridge(appPackage, authorized);
        IInterface local = (IInterface) Proxy.newProxyInstance(api.getClassLoader(),
                new Class<?>[] { api }, bridge);
        bridge.binder.attachInterface(local, api.getName());
        Field cache = manager.getDeclaredField("sCache");
        cache.setAccessible(true);
        ((Map<String, IBinder>) cache.get(null)).put("location", bridge.binder);
    }

    /** Called by JNI with a validated GeoClue fix, not a synthetic position. */
    private static Location makeFix(long time, double latitude, double longitude, double altitude,
                                    double accuracy, double verticalAccuracy, double speed, double bearing) {
        long age = System.currentTimeMillis() - time;
        long elapsed = SystemClock.elapsedRealtimeNanos();
        if (age < -2000 || age > LAST_FIX_MS || elapsed <= 0) return null;
        Location fix = new Location(GPS);
        fix.setTime(time);
        // GeoClue reports Unix seconds, not elapsed time. Preserve the age instead
        // of making a cached fix look as if it was acquired on this poll.
        fix.setElapsedRealtimeNanos(Math.max(1, elapsed - Math.max(0, age) * 1_000_000L));
        fix.setLatitude(latitude);
        fix.setLongitude(longitude);
        fix.setAccuracy((float) accuracy);
        if (Double.isFinite(altitude)) fix.setAltitude(altitude);
        if (Double.isFinite(verticalAccuracy)) fix.setVerticalAccuracyMeters((float) verticalAccuracy);
        if (Double.isFinite(speed)) fix.setSpeed((float) speed);
        if (Double.isFinite(bearing)) fix.setBearing((float) bearing);
        return fix;
    }

    private static boolean provider(Object name) {
        return GPS.equals(name) || FUSED.equals(name) || PASSIVE.equals(name);
    }

    private static long now() { return SystemClock.elapsedRealtime(); }

    private void enforceCaller(Object caller) {
        if (!appPackage.equals(caller) || !authorized) {
            throw new SecurityException("Aurora Location permission is required");
        }
    }

    private void enforce(String name, Object caller) {
        enforceCaller(caller);
        if (!provider(name)) throw new IllegalArgumentException("unknown location provider");
    }

    private synchronized Location last(String name, long maxAge) {
        return !hostActive() || last == null || now() - last.getElapsedRealtimeNanos() / 1_000_000L > maxAge
                ? null : copyAs(last, name);
    }

    private static Location copyAs(Location fix, String name) {
        Location result = new Location(fix);
        result.setProvider(name);
        return result;
    }

    @Override public Object invoke(Object proxy, Method method, Object[] args) throws Throwable {
        switch (method.getName()) {
            case "asBinder": return binder;
            case "equals": return proxy == args[0];
            case "hashCode": return System.identityHashCode(proxy);
            case "toString": return "PenguDroid ILocationManager";
            case "isLocationEnabledForUser": return authorized && (int) args[0] == 0;
            case "isProviderEnabledForUser": return authorized && (int) args[1] == 0 && provider(args[0]);
            case "hasProvider": return provider(args[0]);
            case "getAllProviders": return Arrays.asList(GPS, FUSED, PASSIVE);
            case "getProviders":
                return (boolean) args[1] && !authorized ? Collections.emptyList()
                        : Arrays.asList(GPS, FUSED, PASSIVE);
            case "getBestProvider": return (boolean) args[1] && !authorized ? null : GPS;
            case "getProviderProperties":
                return !provider(args[0]) ? null : new ProviderProperties.Builder()
                        .setHasSatelliteRequirement(GPS.equals(args[0]))
                        .setHasAltitudeSupport(true).setHasSpeedSupport(true).setHasBearingSupport(true)
                        .setAccuracy(ProviderProperties.ACCURACY_FINE)
                        .setPowerUsage(PASSIVE.equals(args[0]) ? ProviderProperties.POWER_USAGE_LOW
                                : ProviderProperties.POWER_USAGE_HIGH).build();
            case "getLastLocation": {
                String name = (String) args[0];
                // Clients may probe both GPS and network without enumerating
                // providers. GeoClue supplies no separate network fix. Do not
                // relabel a GPS fix or advertise network update support.
                if (LocationManager.NETWORK_PROVIDER.equals(name)) {
                    enforceCaller(args[2]);
                    return null;
                }
                enforce(name, args[2]);
                return last(name, LAST_FIX_MS);
            }
            case "getCurrentLocation": {
                String name = (String) args[0];
                enforce(name, args[3]);
                Object token = createTransport.invoke(null);
                CancellationSignal cancel = (CancellationSignal) fromTransport.invoke(null, token);
                Request request = new Request(name, (LocationRequest) args[1], args[2], cancel);
                synchronized (this) { add(request, request); }
                cancel.setOnCancelListener(() -> remove(request));
                return token;
            }
            case "registerLocationListener": {
                String name = (String) args[0];
                enforce(name, args[3]);
                Object callback = args[2];
                synchronized (this) {
                    add(((IInterface) callback).asBinder(), new Request(name, (LocationRequest) args[1], callback, null));
                }
                return null;
            }
            case "unregisterLocationListener":
                remove(((IInterface) args[0]).asBinder());
                return null;
            case "requestListenerFlush": {
                Object callback = args[1];
                int code = (int) args[2];
                synchronized (this) {
                    if (!requests.containsKey(((IInterface) callback).asBinder())) {
                        throw new IllegalArgumentException("location listener not registered");
                    }
                }
                worker.execute(() -> deliver(flushComplete, callback, code));
                return null;
            }
            case "isGeocodeAvailable":
            case "isAdasGnssLocationEnabledForUser":
            case "isAutomotiveGnssSuspended":
            case "isExtraLocationControllerPackageEnabled":
            case "isProviderPackage": return false;
            case "sendExtraCommand": return null;
            case "getProviderPackages":
            case "getGnssAntennaInfos": return Collections.emptyList();
            case "getGnssCapabilities": return new GnssCapabilities.Builder().build();
            case "getGnssYearOfHardware":
            case "getGnssBatchSize": return 0;
            case "getGnssHardwareModelName":
            case "getGnssTimeMillis":
            case "getExtraLocationControllerPackage": return null;
            // Position fixes are available, but this backend does not relay raw
            // satellites, NMEA or measurements. Never manufacture GNSS events.
            case "registerGnssStatusCallback": case "unregisterGnssStatusCallback":
            case "registerGnssNmeaCallback": case "unregisterGnssNmeaCallback":
            case "addGnssMeasurementsListener": case "removeGnssMeasurementsListener":
            case "addGnssNavigationMessageListener": case "removeGnssNavigationMessageListener":
            case "addGnssAntennaInfoListener": case "removeGnssAntennaInfoListener":
                return null;
            default: throw new UnsupportedOperationException("LocationManager: " + method.getName());
        }
    }

    private void add(Object key, Request request) {
        if (requests.size() >= MAX_REQUESTS && !requests.containsKey(key)) {
            throw new IllegalStateException("too many location requests");
        }
        requests.put(key, request);
        if (poll == null) poll = worker.scheduleWithFixedDelay(this::tick, 0, POLL_MS, TimeUnit.MILLISECONDS);
    }

    private synchronized void remove(Object key) { requests.remove(key); }

    private static final class Request {
        final String provider;
        final Object callback;
        final CancellationSignal cancel;
        final long deadline, interval;
        final float displacement;
        int remaining;
        Location previous;
        Request(String provider, LocationRequest config, Object callback, CancellationSignal cancel) {
            this.provider = provider;
            this.callback = callback;
            this.cancel = cancel;
            long duration = config.getDurationMillis();
            if (cancel != null) duration = Math.min(duration, 30_000);
            long start = now();
            deadline = start + Math.min(duration, Long.MAX_VALUE - start);
            interval = Math.max(POLL_MS, config.getIntervalMillis() == Long.MAX_VALUE
                    ? config.getMinUpdateIntervalMillis() : config.getIntervalMillis());
            displacement = config.getMinUpdateDistanceMeters();
            remaining = config.getMaxUpdates();
        }
        boolean current() { return cancel != null; }
    }

    private void tick() {
        boolean sample, idle;
        synchronized (this) {
            idle = requests.isEmpty();
            if (idle) {
                poll.cancel(false);
                poll = null;
            }
            long now = now();
            if (!hostActive()) last = null;
            sample = hostActive() && requests.values().stream().anyMatch(r -> !PASSIVE.equals(r.provider)
                    && now < r.deadline && (r.cancel == null || !r.cancel.isCanceled()));
        }
        // The socket has a single owning worker. Disconnect when the last
        // active request disappears; a passive listener never starts GNSS.
        Location fix = null;
        if (sample) {
            fix = readFix();
            if (trace && !reportedSample) {
                android.util.Log.i("PenguDroid", fix == null ? "Location: waiting for GPS fix"
                        : "Location: first GPS sample valid");
                reportedSample = true;
            }
        } else {
            stopSource();
            reportedSample = reportedDelivery = false;
        }
        if (idle) return;

        ArrayList<Runnable> callbacks = new ArrayList<>();
        synchronized (this) {
            if (fix != null && (last == null || fix.getTime() > last.getTime())) last = fix;
            long now = now();
            requests.values().removeIf(request -> {
                if (request.current() && request.cancel.isCanceled()) return true;
                if (now >= request.deadline) {
                    if (request.current()) callbacks.add(() -> notifyCurrent(request, null));
                    return true;
                }
                if (request.current()) {
                    Location current = last(request.provider, CURRENT_FIX_MS);
                    if (current == null) return false;
                    callbacks.add(() -> notifyCurrent(request, current));
                    return true;
                }
                // Ignore older, repeated or coalesced GeoClue fixes. A delayed
                // request still receives a fresh initial fix on its next poll.
                Location next = last(request.provider, CURRENT_FIX_MS);
                Location prev = request.previous;
                if (next == null || (prev != null && (next.getTime() - prev.getTime() < request.interval
                        || prev.distanceTo(next) < request.displacement))) return false;
                request.previous = new Location(next);
                callbacks.add(() -> {
                    if (hostActive()) deliver(locationChanged, request.callback, Collections.singletonList(next), null);
                });
                return --request.remaining <= 0;
            });
        }
        for (Runnable send : callbacks) send.run();
    }

    private void notifyCurrent(Request request, Location fix) {
        if (!request.cancel.isCanceled()) deliver(currentLocation, request.callback, hostActive() ? fix : null);
    }

    private void deliver(Method callback, Object listener, Object... args) {
        try {
            callback.invoke(listener, args);
            // Only report a successful non-null position callback, never its contents.
            if (trace && !reportedDelivery && (callback == locationChanged
                    || (callback == currentLocation && args[0] != null))) {
                android.util.Log.i("PenguDroid", "Location: GPS fix delivered to Android listener");
                reportedDelivery = true;
            }
        } catch (IllegalAccessException | InvocationTargetException e) {
            // The caller can unregister, die or throw in a direct Executor.
            // Do not let one callback stop other listeners' updates.
            android.util.Log.w("PenguDroid", "Location callback failed");
        }
    }
}
