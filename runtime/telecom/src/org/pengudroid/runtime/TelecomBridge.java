package org.pengudroid.runtime;

import android.content.ComponentName;
import android.net.Uri;
import android.os.Binder;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.IInterface;
import android.os.Looper;
import android.os.ResultReceiver;
import android.util.Log;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.Set;

/** Android 17 self-managed VoIP only. No SIM, emergency or default dialler operations. */
public final class TelecomBridge {
    private static final String LOG = "PenguDroidTelecom";
    private static final String TELECOM = "com.android.internal.telecom.";
    private static final String EXTRA = "android.telecom.extra.";
    private static final int DISCONNECTED = 1, DIALING = 2, RINGING = 3, ACTIVE = 6, HELD = 7;
    private static final int ANSWER = 1, END = 2, HOLD = 3, RESUME = 4;
    private static final int MAX_CALLS = 4, MAX_ACCOUNTS = 16;
    private static native boolean ready();
    private static native boolean update(int id, int state, boolean incoming, boolean holdable, String name);
    private static native long pollAction();
    private static native boolean requestBind(String name);
    private static volatile TelecomBridge installed;

    private final String appPackage;
    private final Set<String> connectionServices;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final Class<?> phoneAccount = Class.forName("android.telecom.PhoneAccount");
    private final Class<?> handle = Class.forName("android.telecom.PhoneAccountHandle");
    private final Class<?> request = Class.forName("android.telecom.ConnectionRequest");
    private final Class<?> requestBuilder = Class.forName("android.telecom.ConnectionRequest$Builder");
    private final Class<?> parcelConnection = Class.forName("android.telecom.ParcelableConnection");
    private final Class<?> session = Class.forName("android.telecom.Logging.Session$Info");
    private final Class<?> connection = Class.forName(TELECOM + "IConnectionService");
    private final Class<?> adapter = Class.forName(TELECOM + "IConnectionServiceAdapter");
    private final Class<?> remoteServices = Class.forName(TELECOM + "RemoteServiceCallback");
    private final Class<?> attributes = Class.forName("android.telecom.CallAttributes");
    private final Class<?> callEvent = Class.forName(TELECOM + "ICallEventCallback");
    private final Class<?> callControl = Class.forName(TELECOM + "ICallControl");
    private final Class<?> callException = Class.forName("android.telecom.CallException");
    private final Class<?> disconnectCause = Class.forName("android.telecom.DisconnectCause");
    private final int selfManaged = phoneAccount.getField("CAPABILITY_SELF_MANAGED").getInt(null);
    private final int transactional = phoneAccount.getField("CAPABILITY_SUPPORTS_TRANSACTIONAL_OPERATIONS").getInt(null);
    private final int incomingDirection = attributes.getField("DIRECTION_INCOMING").getInt(null);
    private final int canHold = attributes.getField("SUPPORTS_SET_INACTIVE").getInt(null);
    private final Map<Object, Object> accounts = new HashMap<>();
    private final Map<Integer, Call> calls = new HashMap<>();
    private final Map<ComponentName, Binding> bindings = new HashMap<>();
    private int nextId = 1;
    private boolean polling;

    private TelecomBridge(String appPackage, String services) throws ReflectiveOperationException {
        this.appPackage = appPackage;
        connectionServices = new HashSet<>(Arrays.asList(services.split("\n")));
    }

    public static void install(String appPackage, String services) throws ReflectiveOperationException {
        TelecomBridge bridge = new TelecomBridge(appPackage, services);
        Field service = Class.forName("android.telecom.TelecomManager").getDeclaredField("sTelecomService");
        service.setAccessible(true);
        service.set(null, localInterface(Class.forName(TELECOM + "ITelecomService"), bridge::telecom));
        installed = bridge;
    }

    /** Called by PenguDroid's ActivityThread service host, not by an APK. */
    private static void bound(String name, IBinder binder) {
        TelecomBridge bridge = installed;
        if (bridge != null) bridge.main.post(() -> bridge.boundService(name, binder));
    }

    // A real local Binder backs these interfaces. ConnectionServiceAdapter
    // links to its death and calls it just as it would the system-server stub.
    private static IInterface localInterface(Class<?> api, InvocationHandler handler) {
        Binder binder = new Binder();
        IInterface local = (IInterface) Proxy.newProxyInstance(api.getClassLoader(),
                new Class<?>[] { api }, (proxy, method, args) -> {
            switch (method.getName()) {
                case "asBinder": return binder;
                case "equals": return proxy == args[0];
                case "hashCode": return System.identityHashCode(proxy);
                case "toString": return "PenguDroid " + api.getName();
                default: return handler.invoke(proxy, method, args == null ? new Object[0] : args);
            }
        });
        binder.attachInterface(local, api.getName());
        return local;
    }

    private synchronized Object telecom(Object proxy, Method method, Object[] args) throws Exception {
        switch (method.getName()) {
            case "registerPhoneAccount": {
                checkPackage(args[1]);
                Object account = args[0];
                Object key = phoneAccount.getMethod("getAccountHandle").invoke(account);
                int caps = (int) phoneAccount.getMethod("getCapabilities").invoke(account);
                ComponentName component = component(key);
                if ((caps & (selfManaged | transactional)) == 0 || !appPackage.equals(component.getPackageName())
                        || (!connectionServices.contains(component.getClassName()) && (caps & transactional) == 0)) {
                    throw new SecurityException("only the guest's own VoIP accounts can be registered");
                }
                if (accounts.size() >= MAX_ACCOUNTS && !accounts.containsKey(key))
                    throw new SecurityException("too many VoIP accounts");
                accounts.put(key, account);
                return null;
            }
            case "unregisterPhoneAccount": checkPackage(args[1]); accounts.remove(args[0]); return null;
            case "getPhoneAccount": checkPackage(args[1]); return accounts.get(args[0]);
            case "getOwnSelfManagedPhoneAccounts":
                checkPackage(args[0]);
                return method.getReturnType().getConstructor(List.class).newInstance(new ArrayList<>(accounts.keySet()));
            case "isIncomingCallPermitted":
            case "isOutgoingCallPermitted":
                checkPackage(args[1]);
                return allowsLegacy(args[0]) && calls.size() < MAX_CALLS && ready();
            case "isInCall":
            case "isInSelfManagedCall": return !calls.isEmpty();
            case "isRinging":
                for (Call call : calls.values()) if (call.state == RINGING) return true;
                return false;
            case "addNewIncomingCall":
                checkPackage(args[2]);
                startLegacy(args[0], null, (Bundle) args[1], true);
                return null;
            case "placeCall":
                checkPackage(args[2]);
                Bundle extras = (Bundle) args[1];
                startLegacy(extras.getParcelable(EXTRA + "PHONE_ACCOUNT_HANDLE"), (Uri) args[0], extras, false);
                return null;
            case "addCall":
                checkPackage(args[3]);
                startTransactional(args[0], args[1], (String) args[2]);
                return null;
            case "getCallCapablePhoneAccounts":
            case "getSelfManagedPhoneAccounts":
            case "getAllPhoneAccounts":
            case "getAllPhoneAccountHandles":
                return method.getReturnType().getConstructor(List.class).newInstance(Collections.emptyList());
            default:
                Class<?> result = method.getReturnType();
                if (result == boolean.class) return false;
                if (result == int.class) return 0;
                if (result == long.class) return 0L;
                if (result == void.class) throw new UnsupportedOperationException("not a hosted Telecom operation");
                return null;
        }
    }

    private void checkPackage(Object pkg) {
        if (!appPackage.equals(pkg)) throw new SecurityException("not the hosted Android package");
    }

    private ComponentName component(Object key) throws ReflectiveOperationException {
        if (!handle.isInstance(key)) throw new SecurityException("missing self-managed PhoneAccountHandle");
        return (ComponentName) handle.getMethod("getComponentName").invoke(key);
    }

    private boolean allowsLegacy(Object key) throws ReflectiveOperationException {
        return key != null && accounts.containsKey(key) && connectionServices.contains(component(key).getClassName());
    }

    private final class Call {
        final int id = nextId++;
        final boolean incoming;
        final String androidId;
        final Object account;
        final Object event;
        Binding binding;
        Object requestObject;
        int state;
        int videoState;
        boolean created;
        boolean creating;
        boolean holdable;
        boolean awaitingAction;
        String name;

        Call(boolean incoming, Object account, String androidId, Object event, String name) {
            this.incoming = incoming;
            this.account = account;
            this.androidId = androidId == null ? "pd-" + Integer.toUnsignedString(id) : androidId;
            this.event = event;
            this.name = name;
            state = incoming ? RINGING : DIALING;
        }
    }

    private void startLegacy(Object account, Uri address, Bundle args, boolean incoming) throws Exception {
        if (!allowsLegacy(account) || calls.size() >= MAX_CALLS || !ready())
            throw new SecurityException("Aurora cannot service this VoIP call");
        Bundle extras = args == null ? new Bundle() : new Bundle(args);
        if (address == null) address = extras.getParcelable(EXTRA + "INCOMING_CALL_ADDRESS");
        Call call = new Call(incoming, account, null, null, "");
        call.videoState = extras.getInt(EXTRA + "START_CALL_WITH_VIDEO_STATE", 0);
        Object builder = requestBuilder.getConstructor().newInstance();
        requestBuilder.getMethod("setAccountHandle", handle).invoke(builder, account);
        requestBuilder.getMethod("setAddress", Uri.class).invoke(builder, address);
        requestBuilder.getMethod("setExtras", Bundle.class).invoke(builder, extras);
        requestBuilder.getMethod("setTelecomCallId", String.class).invoke(builder, call.androidId);
        requestBuilder.getMethod("setVideoState", int.class).invoke(builder, call.videoState);
        call.requestObject = requestBuilder.getMethod("build").invoke(builder);
        ComponentName service = component(account);
        calls.put(call.id, call);
        main.post(() -> bind(call, service));
        main.postDelayed(() -> connectionTimeout(call), 5000);
    }

    private static final class Binding {
        final ComponentName component;
        Object endpoint;

        Binding(ComponentName component) { this.component = component; }
    }

    private synchronized void boundService(String name, IBinder binder) {
        Binding binding = bindings.get(new ComponentName(appPackage, name));
        if (binding == null || binding.endpoint != null) return;
        try {
            Class<?> stub = Class.forName(TELECOM + "IConnectionService$Stub");
            binding.endpoint = stub.getMethod("asInterface", IBinder.class).invoke(null, binder);
            if (binding.endpoint == null) throw new IllegalStateException("missing IConnectionService");
            Object callback = localInterface(adapter, (p, method, args) -> connectionEvent(binding, method, args));
            connection.getMethod("addConnectionServiceAdapter", adapter, session)
                    .invoke(binding.endpoint, callback, null);
            for (Call call : new ArrayList<>(calls.values())) {
                if (call.binding == binding) createConnection(call);
            }
        } catch (Exception failure) {
            connectionLost(binding);
        }
    }

    private synchronized void bind(Call call, ComponentName component) {
        if (!calls.containsKey(call.id)) return;
        Binding binding = bindings.get(component);
        if (binding == null) {
            binding = new Binding(component);
            call.binding = binding;
            bindings.put(component, binding);
            if (!requestBind(component.getClassName())) connectionLost(binding);
        } else {
            call.binding = binding;
            try {
                if (binding.endpoint != null) createConnection(call);
            } catch (Exception failure) {
                connectionLost(binding);
            }
        }
    }

    private void createConnection(Call call) throws Exception {
        if (call.creating) return;
        call.creating = true;
        connection.getMethod("createConnection", handle, String.class, request, boolean.class,
                boolean.class, session).invoke(call.binding.endpoint, call.account, call.androidId,
                call.requestObject, call.incoming, false, null);
    }

    private void connectionLost(Binding binding) {
        bindings.remove(binding.component);
        for (Call call : new ArrayList<>(calls.values())) {
            if (call.binding == binding) finish(call);
        }
        Log.w(LOG, "VoIP ConnectionService unavailable");
    }

    private synchronized void connectionTimeout(Call call) {
        if (calls.get(call.id) != call || call.created) return;
        if (call.binding != null && call.binding.endpoint != null) {
            try {
                connection.getMethod("createConnectionFailed", handle, String.class, request,
                        boolean.class, session).invoke(call.binding.endpoint, call.account, call.androidId,
                        call.requestObject, call.incoming, null);
            } catch (Exception ignored) { }
        }
        finish(call);
    }

    private synchronized Object connectionEvent(Binding binding, Method method, Object[] args) throws Exception {
        if (method.getName().equals("queryRemoteConnectionServices")) {
            // No out-of-package transport is exposed to a hosted APK.
            remoteServices.getMethod("onResult", List.class, List.class).invoke(args[0],
                    Collections.emptyList(), Collections.emptyList());
            return null;
        }
        if (args.length == 0 || !(args[0] instanceof String)) return null;
        Call call = null;
        for (Call candidate : calls.values()) {
            if (candidate.binding == binding && candidate.androidId.equals(args[0])) { call = candidate; break; }
        }
        if (call == null) return null;
        switch (method.getName()) {
            case "handleCreateConnectionComplete": {
                Object snapshot = args[2];
                int androidState = (int) parcelConnection.getMethod("getState").invoke(snapshot);
                if (androidState == 6) { finish(call); break; } // Connection.STATE_DISCONNECTED
                int presentation = (int) parcelConnection.getMethod("getCallerDisplayNamePresentation").invoke(snapshot);
                if (presentation == 1) call.name = bounded((CharSequence) parcelConnection.getMethod("getCallerDisplayName").invoke(snapshot));
                if (call.name.isEmpty() && (int) parcelConnection.getMethod("getHandlePresentation").invoke(snapshot) == 1)
                    call.name = addressName((Uri) parcelConnection.getMethod("getHandle").invoke(snapshot));
                call.holdable = ((int) parcelConnection.getMethod("getConnectionCapabilities").invoke(snapshot) & 3) != 0;
                call.created = true;
                connection.getMethod("createConnectionComplete", String.class, session)
                        .invoke(binding.endpoint, call.androidId, null);
                publish(call, androidState == 4 ? ACTIVE : androidState == 5 ? HELD : call.state);
                break;
            }
            case "setActive": publish(call, ACTIVE); break;
            case "setDialing": if (!call.incoming) publish(call, DIALING); break;
            case "setRinging": if (call.incoming) publish(call, RINGING); break;
            case "setOnHold": publish(call, HELD); break;
            case "setDisconnected":
            case "removeCall": finish(call); break;
            case "setConnectionCapabilities":
                call.holdable = ((int) args[1] & 3) != 0;
                publish(call, call.state);
                break;
            case "setCallerDisplayName":
                call.name = (int) args[2] == 1 ? bounded((String) args[1]) : "";
                publish(call, call.state);
                break;
        }
        return null;
    }

    private void startTransactional(Object attrs, Object event, String androidId) throws Exception {
        Object account = attributes.getMethod("getPhoneAccountHandle").invoke(attrs);
        if (!accounts.containsKey(account) || calls.size() >= MAX_CALLS || !ready()) {
            Object error = callException.getConstructor(String.class, int.class).newInstance("Aurora Call API unavailable", 1);
            callEvent.getMethod("onAddCallControl", String.class, int.class, callControl, callException)
                    .invoke(event, androidId, 1, null, error);
            return;
        }
        boolean incoming = (int) attributes.getMethod("getDirection").invoke(attrs) == incomingDirection;
        String name = bounded((CharSequence) attributes.getMethod("getDisplayName").invoke(attrs));
        Call call = new Call(incoming, account, androidId, event, name);
        call.videoState = (int) attributes.getMethod("getCallType").invoke(attrs) == 2 ? 3 : 0;
        call.holdable = ((int) attributes.getMethod("getCallCapabilities").invoke(attrs) & canHold) != 0;
        Object control = localInterface(callControl, (p, method, args) -> transactionControl(call, method, args));
        calls.put(call.id, call);
        main.post(() -> completeTransaction(call, control));
    }

    private synchronized void completeTransaction(Call call, Object control) {
        try {
            call.created = true;
            callEvent.getMethod("onAddCallControl", String.class, int.class, callControl, callException)
                    .invoke(call.event, call.androidId, 0, control, null);
            publish(call, call.state);
        } catch (Exception failure) {
            finish(call);
        }
    }

    private synchronized Object transactionControl(Call call, Method method, Object[] args) throws Exception {
        boolean known = call == calls.get(call.id);
        boolean success = known && args.length != 0 && call.androidId.equals(args[method.getName().equals("answer") ? 1 : 0]);
        if (success) {
            switch (method.getName()) {
                case "answer":
                case "setActive": publish(call, ACTIVE); break;
                case "setInactive": publish(call, HELD); break;
                case "disconnect": finish(call); break;
                default: success = false;
            }
        }
        if (args.length != 0 && args[args.length - 1] instanceof ResultReceiver) {
            Bundle error = null;
            if (!success) {
                error = new Bundle();
                error.putParcelable("TelecomTransactionalExceptionKey", (android.os.Parcelable)
                        callException.getConstructor(String.class, int.class).newInstance("Unsupported call control", 1));
            }
            ((ResultReceiver) args[args.length - 1]).send(success ? 0 : 1, error);
        }
        return null;
    }

    private void finish(Call call) {
        if (calls.remove(call.id) != null && call.created)
            update(call.id, DISCONNECTED, call.incoming, false, "");
    }

    private void publish(Call call, int state) {
        call.state = state;
        if (!call.created || calls.get(call.id) != call) return;
        if (update(call.id, state, call.incoming, call.holdable, call.name) && !polling) {
            polling = true;
            main.post(this::poll);
        }
    }

    private synchronized void poll() {
        polling = false;
        for (int i = 0; i < 16; i++) {
            long event = pollAction();
            if (event < 0) return;
            if (event == 0) break;
            Call call = calls.get((int) (event >>> 8));
            if (call != null && call.created) control(call, (int) (event & 255));
        }
        if (!calls.isEmpty()) {
            polling = true;
            main.postDelayed(this::poll, 80);
        }
    }

    private void control(Call call, int action) {
        try {
            if (call.event != null) {
                controlTransaction(call, action);
            } else {
                Object endpoint = call.binding.endpoint;
                String operation;
                switch (action) {
                    case ANSWER: operation = "answer"; break;
                    case END: operation = call.state == RINGING ? "reject" : "disconnect"; break;
                    case HOLD: operation = "hold"; break;
                    case RESUME: operation = "unhold"; break;
                    default: return;
                }
                connection.getMethod(operation, String.class, session).invoke(endpoint, call.androidId, null);
            }
        } catch (Exception failure) {
            Log.w(LOG, "VoIP control could not reach the guest");
        }
    }

    private void controlTransaction(Call call, int action) throws Exception {
        if (call.awaitingAction) return;
        ResultReceiver result = new ResultReceiver(main) {
            @Override protected void onReceiveResult(int code, Bundle data) {
                synchronized (TelecomBridge.this) {
                    call.awaitingAction = false;
                    if (calls.get(call.id) != call) return;
                    if (code != 0) { publish(call, call.state); return; }
                    if (action == END) finish(call);
                    else publish(call, action == HOLD ? HELD : ACTIVE);
                }
            }
        };
        call.awaitingAction = true;
        switch (action) {
            case ANSWER:
                callEvent.getMethod("onAnswer", String.class, int.class, ResultReceiver.class)
                        .invoke(call.event, call.androidId, call.videoState == 0 ? 1 : 2, result);
                break;
            case END: {
                Object reason = disconnectCause.getConstructor(int.class).newInstance(call.state == RINGING ? 6 : 2);
                callEvent.getMethod("onDisconnect", String.class, disconnectCause, ResultReceiver.class)
                        .invoke(call.event, call.androidId, reason, result);
                break;
            }
            case HOLD:
            case RESUME:
                callEvent.getMethod(action == HOLD ? "onSetInactive" : "onSetActive", String.class, ResultReceiver.class)
                        .invoke(call.event, call.androidId, result);
                break;
            default: call.awaitingAction = false;
        }
    }

    private static String bounded(CharSequence value) {
        if (value == null) return "";
        int end = Math.min(value.length(), 512);
        if (end > 0 && end < value.length() && Character.isHighSurrogate(value.charAt(end - 1))) end--;
        return value.subSequence(0, end).toString();
    }

    private static String addressName(Uri address) {
        return address == null ? "" : bounded(address.getSchemeSpecificPart());
    }
}
