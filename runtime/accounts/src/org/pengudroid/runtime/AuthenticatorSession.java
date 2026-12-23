package org.pengudroid.runtime;

import static android.accounts.AccountManager.*;

import android.accounts.Account;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.Binder;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.IInterface;
import android.os.Looper;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;

/** A single asynchronous call to the guest's own declared authenticator. */
final class AuthenticatorSession implements ServiceConnection, InvocationHandler {
    private static final String MANAGER_RESPONSE = "android.accounts.IAccountManagerResponse";
    private static final String AUTHENTICATOR = "android.accounts.IAccountAuthenticator";
    private final Context context;
    private final AccountBridge bridge;
    private final Object response;
    private final String operation;
    private final boolean expectActivity;
    private final Object[] params;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final Binder binder = new Binder();
    private final Runnable timeout = () -> fail(ERROR_CODE_REMOTE_EXCEPTION);
    private boolean bound;
    private boolean done;

    AuthenticatorSession(Context context, AccountBridge bridge, Object response, String operation,
            boolean expectActivity, Object[] params) {
        this.context = context;
        this.bridge = bridge;
        this.response = response;
        this.operation = operation;
        this.expectActivity = expectActivity;
        this.params = params;
    }

    static Bundle identity(Account account) {
        Bundle result = new Bundle();
        result.putString(KEY_ACCOUNT_NAME, account.name);
        result.putString(KEY_ACCOUNT_TYPE, account.type);
        return result;
    }

    static void result(Object response, Bundle result) throws ReflectiveOperationException {
        Class.forName(MANAGER_RESPONSE).getMethod("onResult", Bundle.class).invoke(response, result);
    }

    static void error(Object response, int code) throws ReflectiveOperationException {
        Class.forName(MANAGER_RESPONSE).getMethod("onError", int.class, String.class)
                .invoke(response, code, "Account operation unavailable");
    }

    void start(String service) {
        // Never block the calling thread or hold the store lock across a bind.
        main.post(() -> {
            Intent intent = new Intent(ACTION_AUTHENTICATOR_INTENT).setClassName(context, service);
            try {
                bound = context.bindService(intent, this, Context.BIND_AUTO_CREATE);
            } catch (RuntimeException unavailable) {
                bound = false;
            }
            if (bound) main.postDelayed(timeout, 60000);
            else fail(ERROR_CODE_REMOTE_EXCEPTION);
        });
    }

    @Override public void onServiceConnected(ComponentName name, IBinder service) {
        if (done) return;
        try {
            IInterface target = service.queryLocalInterface(AUTHENTICATOR);
            if (target == null || !context.getPackageName().equals(name.getPackageName())) {
                fail(ERROR_CODE_REMOTE_EXCEPTION);
                return;
            }
            Class<?> api = Class.forName(AUTHENTICATOR + "Response");
            IInterface callback = (IInterface) Proxy.newProxyInstance(api.getClassLoader(),
                    new Class<?>[] { api }, this);
            binder.attachInterface(callback, api.getName());
            Object[] call = new Object[params.length + 1];
            call[0] = callback;
            System.arraycopy(params, 0, call, 1, params.length);
            for (Method method : Class.forName(AUTHENTICATOR).getMethods()) {
                if (method.getName().equals(operation) && method.getParameterCount() == call.length) {
                    method.invoke(target, call);
                    return;
                }
            }
            fail(ERROR_CODE_UNSUPPORTED_OPERATION);
        } catch (ReflectiveOperationException | RuntimeException unavailable) {
            fail(ERROR_CODE_REMOTE_EXCEPTION);
        }
    }

    @Override public void onServiceDisconnected(ComponentName name) { fail(ERROR_CODE_REMOTE_EXCEPTION); }
    @Override public void onBindingDied(ComponentName name) { fail(ERROR_CODE_REMOTE_EXCEPTION); }
    @Override public void onNullBinding(ComponentName name) { fail(ERROR_CODE_REMOTE_EXCEPTION); }

    @Override public Object invoke(Object proxy, Method method, Object[] args) {
        switch (method.getName()) {
            case "asBinder": return binder;
            case "equals": return proxy == args[0];
            case "hashCode": return System.identityHashCode(proxy);
            case "toString": return "PenguDroid authenticator response";
            case "onRequestContinued": return null;
            case "onError": {
                int code = (int) args[0];
                main.post(() -> fail(code));
                return null;
            }
            case "onResult": {
                Bundle answer = args[0] == null ? null : new Bundle((Bundle) args[0]);
                main.post(() -> complete(answer));
                return null;
            }
            default: throw new UnsupportedOperationException();
        }
    }

    private void complete(Bundle answer) {
        if (done) return;
        if (answer == null) { fail(ERROR_CODE_INVALID_RESPONSE); return; }
        try {
            boolean launching = answer.getParcelable(KEY_INTENT) != null;
            if (!launching && answer.getInt(KEY_ERROR_CODE) > 0) {
                fail(answer.getInt(KEY_ERROR_CODE));
                return;
            }
            if (!"getAuthToken".equals(operation)) answer.remove(KEY_AUTHTOKEN);
            if (!launching && "getAccountRemovalAllowed".equals(operation)) {
                if (!answer.containsKey(KEY_BOOLEAN_RESULT)) { fail(ERROR_CODE_INVALID_RESPONSE); return; }
                boolean removed = answer.getBoolean(KEY_BOOLEAN_RESULT) && bridge.remove((Account) params[0]);
                answer = new Bundle();
                answer.putBoolean(KEY_BOOLEAN_RESULT, removed);
            } else if (!launching && "getAuthToken".equals(operation)) {
                Account a = (Account) params[0];
                String token = answer.getString(KEY_AUTHTOKEN);
                if (token == null || !a.type.equals(answer.getString(KEY_ACCOUNT_TYPE))
                        || !a.name.equals(answer.getString(KEY_ACCOUNT_NAME))) {
                    fail(ERROR_CODE_INVALID_RESPONSE);
                    return;
                }
                if (!bridge.customTokens(a.type)) bridge.cacheToken(a, (String) params[1], token);
            }
            if (!launching || !expectActivity) close();
            result(response, answer);
        } catch (ReflectiveOperationException | RuntimeException invalid) {
            fail(ERROR_CODE_INVALID_RESPONSE);
        }
    }

    private void fail(int code) {
        if (done) return;
        close();
        try { error(response, code); } catch (ReflectiveOperationException ignored) { }
    }

    private void close() {
        done = true;
        main.removeCallbacks(timeout);
        if (bound) {
            bound = false;
            try { context.unbindService(this); } catch (IllegalArgumentException ignored) { }
        }
    }
}
