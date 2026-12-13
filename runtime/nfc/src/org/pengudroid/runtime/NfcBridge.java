package org.pengudroid.runtime;

import android.app.PendingIntent;
import android.content.ComponentName;
import android.content.Intent;
import android.content.IntentFilter;
import android.nfc.NfcAdapter;
import android.nfc.Tag;
import android.os.Binder;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.IInterface;
import android.os.Looper;
import android.util.Log;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.Arrays;
import java.util.Collections;
import java.util.Map;
import java.util.WeakHashMap;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;

/** In-process counterparts to the Android 17 service interfaces. The native
 * backend is authoritative for state, tag identity and permissions. */
public final class NfcBridge {
    private static final String LOG = "PenguDroidNfc";
    private static final int NFC_A = 1;
    private static final int CLASSIC = 8;
    private static final int CONNECT = 1, RELEASE = 2, TRANSCEIVE = 3, PRESENT = 4;
    private static final String CLASSIC_NAME = "android.nfc.tech.MifareClassic";
    private static final String NFC_A_NAME = "android.nfc.tech.NfcA";

    private static native byte[] snapshot(boolean scan);
    private static native byte[] command(int handle, int action, byte[] input);
    private static native boolean deliverIntent(Intent intent, String className);

    private final Constructor<Tag> newTag;
    private final Constructor<?> newResult;
    private final Method onTagDiscovered;
    private final Method onTagRemoved;
    private final Method getTechLists;
    private final Method getPendingTarget;
    private final IInterface tagService;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final Map<IBinder, Intent> localTargets = Collections.synchronizedMap(new WeakHashMap<>());
    private volatile int state = NfcAdapter.STATE_OFF;
    private volatile int handle;
    private Object reader;
    private PendingIntent dispatch;
    private IntentFilter[] filters;
    private String[][] techLists;
    private int delivered;
    private boolean deliveringForeground;
    private int ignored;
    private Object removedListener;
    private boolean pollingFaultLogged;

    private NfcBridge() throws Exception {
        Class<?> tagInterface = Class.forName("android.nfc.INfcTag");
        newTag = Tag.class.getConstructor(byte[].class, int[].class, Bundle[].class,
                int.class, long.class, tagInterface);
        newResult = Class.forName("android.nfc.TransceiveResult").getConstructor(int.class, byte[].class);
        onTagDiscovered = Class.forName("android.nfc.IAppCallback").getMethod("onTagDiscovered", Tag.class);
        onTagRemoved = Class.forName("android.nfc.ITagRemovedCallback").getMethod("onTagRemoved");
        getTechLists = Class.forName("android.nfc.TechListParcel").getMethod("getTechLists");
        getPendingTarget = PendingIntent.class.getMethod("getTarget");
        tagService = localBinder(tagInterface, this::tagCall);
        byte[] initial = snapshot(false);
        if (initial != null && initial.length >= 1) state = initial[0];
    }

    public static IBinder create(String packageName) throws Exception {
        NfcBridge bridge = new NfcBridge();
        IInterface adapter = localBinder(Class.forName("android.nfc.INfcAdapter"), bridge::adapterCall);
        bridge.installLocalTargets(packageName);
        Executors.newSingleThreadScheduledExecutor(r -> {
            Thread worker = new Thread(r, "PenguDroid NFC reader");
            worker.setDaemon(true);
            return worker;
        }).scheduleWithFixedDelay(bridge::poll, 0, 250, TimeUnit.MILLISECONDS);
        return adapter.asBinder();
    }

    private interface Call {
        Object run(Method method, Object[] args) throws Exception;
    }

    private static IInterface localBinder(Class<?> api, Call call) {
        Binder binder = new Binder();
        IInterface service = (IInterface) Proxy.newProxyInstance(api.getClassLoader(),
                new Class<?>[] { api }, (proxy, method, args) -> {
            switch (method.getName()) {
                case "asBinder": return binder;
                case "equals": return proxy == args[0];
                case "hashCode": return System.identityHashCode(proxy);
                case "toString": return "PenguDroid " + api.getName();
                default: return call.run(method, args == null ? new Object[0] : args);
            }
        });
        binder.attachInterface(service, api.getName());
        return service;
    }

    /** The hosted manager does not create PendingIntent tokens. Supply only
     * explicit singleTop activity senders for this package, as required by
     * foreground dispatch. All other ActivityManager methods still use the
     * original hosted interface. */
    private void installLocalTargets(String packageName) throws Exception {
        Class<?> am = Class.forName("android.app.ActivityManager");
        Class<?> api = Class.forName("android.app.IActivityManager");
        Class<?> senderApi = Class.forName("android.content.IIntentSender");
        Object original = am.getMethod("getService").invoke(null);
        if (original == null) throw new IllegalStateException("missing hosted ActivityManager");
        Field singleton = am.getDeclaredField("IActivityManagerSingleton");
        singleton.setAccessible(true);
        Field instance = Class.forName("android.util.Singleton").getDeclaredField("mInstance");
        instance.setAccessible(true);
        Object proxy = Proxy.newProxyInstance(api.getClassLoader(), new Class<?>[] { api },
                (self, method, args) -> {
            String name = method.getName();
            if ((name.equals("getIntentSenderWithFeature") || name.equals("getIntentSender"))
                    && args != null && args.length >= 9 && Integer.valueOf(2).equals(args[0])
                    && packageName.equals(args[1])) {
                for (int i = 2; i + 2 < args.length; i++) {
                    if (!(args[i] instanceof Intent[]) || !(args[i + 2] instanceof Integer)) continue;
                    Intent[] intents = (Intent[]) args[i];
                    if (intents.length != 1 || intents[0] == null) break;
                    Intent base = intents[0];
                    ComponentName component = base.getComponent();
                    int flags = (int) args[i + 2];
                    if (component == null || !packageName.equals(component.getPackageName())
                            || (base.getFlags() & Intent.FLAG_ACTIVITY_SINGLE_TOP) == 0
                            || (flags & (PendingIntent.FLAG_NO_CREATE | PendingIntent.FLAG_IMMUTABLE
                                         | PendingIntent.FLAG_ONE_SHOT)) != 0) break;
                    IInterface sender = localBinder(senderApi, (m, values) -> unsupported(m.getReturnType()));
                    localTargets.put(sender.asBinder(), new Intent(base));
                    return sender;
                }
            }
            try {
                return method.invoke(original, args);
            } catch (InvocationTargetException e) {
                throw e.getCause();
            }
        });
        instance.set(singleton.get(null), proxy);
    }

    private synchronized Object adapterCall(Method method, Object[] args) throws Exception {
        switch (method.getName()) {
            case "getState": return state;
            case "getNfcTagInterface": return tagService;
            case "setReaderMode":
                // INfcAdapter(IBinder token, IAppCallback callback, int flags, Bundle extras).
                reader = (((int) args[2]) & 1) != 0 ? args[1] : null;
                if (!deliveringForeground) delivered = 0;
                Log.d(LOG, reader != null ? "Reader mode registered" : "Reader mode cleared");
                return null;
            case "setForegroundDispatch":
                dispatch = (PendingIntent) args[0];
                filters = (IntentFilter[]) args[1];
                techLists = args[2] == null ? null : (String[][]) getTechLists.invoke(args[2]);
                if (!deliveringForeground) delivered = 0;
                Log.d(LOG, dispatch != null ? "Foreground dispatch registered" : "Foreground dispatch cleared");
                return null;
            case "ignore":
                if (handle == 0 || !Integer.valueOf(handle).equals(args[0])) return false;
                ignored = handle;
                removedListener = args[2];
                return true;
            default:
                return unsupported(method.getReturnType());
        }
    }

    private Object tagCall(Method method, Object[] args) throws Exception {
        int current = handle;
        if (method.getName().equals("isTagUpToDate")) {
            return current != 0 && ((long) args[0]) == current && command(current, PRESENT, null) != null;
        }
        int requested = args.length > 0 && args[0] instanceof Integer ? (int) args[0] : 0;
        boolean valid = current != 0 && requested == current;
        switch (method.getName()) {
            case "connect":
                return valid && ((int) args[1] == CLASSIC || (int) args[1] == NFC_A)
                        && command(current, CONNECT, null) != null ? 0 : -5;
            case "reconnect":
                // Android's close() also calls reconnect(). Drop the reservation;
                // a later operation will reacquire this same, still-live tag.
                return valid && command(current, RELEASE, null) != null ? 0 : -5;
            case "getTechList": return valid ? new int[] { NFC_A, CLASSIC } : new int[0];
            case "isPresent": return valid && command(current, PRESENT, null) != null;
            case "getMaxTransceiveLength": return 12;
            case "getTimeout": return 650;
            case "transceive":
                if (!valid) return newResult.newInstance(2, null);
                byte[] response = command(current, TRANSCEIVE, (byte[]) args[1]);
                if (response != null) return newResult.newInstance(0, response);
                return newResult.newInstance(command(current, PRESENT, null) == null ? 2 : 1, null);
            default:
                return unsupported(method.getReturnType());
        }
    }

    private static Object unsupported(Class<?> type) {
        if (type == boolean.class) return false;
        if (type == int.class) return -1;
        if (type == long.class) return -1L;
        if (type == byte.class) return (byte) -1;
        return null;
    }

    private void poll() {
        try {
            boolean scan;
            synchronized (this) { scan = reader != null || dispatch != null || deliveringForeground; }
            byte[] data = snapshot(scan);
            state = data != null && data.length > 0 ? data[0] : NfcAdapter.STATE_OFF;
            if (data == null || data.length < 8) {
                Object listener;
                synchronized (this) {
                    handle = delivered = ignored = 0;
                    listener = removedListener;
                    removedListener = null;
                }
                if (listener != null) onTagRemoved.invoke(listener);
                return;
            }
            int next = ByteBuffer.wrap(data, 1, 4).order(ByteOrder.LITTLE_ENDIAN).getInt();
            int uidLen = data[6] & 0xff, atqaLen = data[7] & 0xff;
            if (data.length != 8 + uidLen + atqaLen) return;
            Object callback;
            PendingIntent pending;
            String action;
            synchronized (this) {
                handle = next;
                if (next == delivered || next == ignored) return;
                callback = reader;
                pending = dispatch;
                action = dispatchAction();
                if (callback == null && (pending == null || action == null)) return;
                delivered = next;
            }
            Bundle extraA = new Bundle();
            extraA.putShort("sak", (short) (data[5] & 0xff));
            extraA.putByteArray("atqa", Arrays.copyOfRange(data, 8 + uidLen, data.length));
            byte[] id = Arrays.copyOfRange(data, 8, 8 + uidLen);
            Tag tag = newTag.newInstance(id, new int[] { NFC_A, CLASSIC },
                    new Bundle[] { extraA, new Bundle() }, next, (long) next, tagService);
            if (command(next, PRESENT, null) == null) return;
            if (callback != null) {
                onTagDiscovered.invoke(callback, tag);
            } else {
                Intent intent = new Intent(action).putExtra(NfcAdapter.EXTRA_TAG, tag)
                        .putExtra(NfcAdapter.EXTRA_ID, id);
                IInterface sender = (IInterface) getPendingTarget.invoke(pending);
                Intent base = sender == null ? null : localTargets.get(sender.asBinder());
                if (base == null) {
                    pending.send(null, 0, intent);
                } else {
                    Intent delivery = new Intent(base).setAction(action).putExtras(intent);
                    String target = delivery.getComponent().getClassName();
                    main.post(() -> deliverForeground(next, pending, delivery, target));
                }
            }
        } catch (Exception e) {
            if (!pollingFaultLogged) {
                pollingFaultLogged = true;
                Log.w(LOG, "Reader dispatch failed: " + e.getClass().getSimpleName());
            }
        }
    }

    private void deliverForeground(int tag, PendingIntent pending, Intent intent, String target) {
        synchronized (this) {
            if (handle != tag || dispatch != pending) return;
            deliveringForeground = true;
        }
        try {
            // Foreground dispatch pauses and resumes the activity. Its onPause
            // may temporarily unregister NFC; keep this tag alive, without
            // dispatching it twice when onResume re-registers.
            deliverIntent(intent, target);
        } finally {
            synchronized (this) { deliveringForeground = false; }
        }
    }

    private String dispatchAction() {
        if (techLists != null) {
            for (String[] list : techLists) {
                if (list.length > 0 && Arrays.stream(list).allMatch(
                        name -> CLASSIC_NAME.equals(name) || NFC_A_NAME.equals(name))) {
                    return NfcAdapter.ACTION_TECH_DISCOVERED;
                }
            }
        }
        if (filters == null && techLists == null) return NfcAdapter.ACTION_TAG_DISCOVERED;
        if (filters != null) {
            for (IntentFilter filter : filters) {
                if (filter.hasAction(NfcAdapter.ACTION_TAG_DISCOVERED)) return NfcAdapter.ACTION_TAG_DISCOVERED;
            }
        }
        return null;
    }
}
