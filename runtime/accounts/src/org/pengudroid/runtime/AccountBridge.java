package org.pengudroid.runtime;

import static android.accounts.AccountManager.*;

import android.accounts.Account;
import android.accounts.AccountManager;
import android.accounts.AuthenticatorDescription;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.os.Binder;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.IInterface;
import android.os.Looper;
import android.os.Process;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.Objects;
import org.pengudroid.runtime.AccountStore.Record;

/** Local API-37 service. Only user 0 and authenticators owned by this guest exist. */
public final class AccountBridge implements InvocationHandler {
    private final Binder binder = new Binder();
    private final Context context;
    private final String owner;
    private final Map<String, AuthenticatorDescription> types = new LinkedHashMap<>();
    private final Map<String, String> services = new HashMap<>();
    private final Handler main = new Handler(Looper.getMainLooper());
    private AccountStore store;
    private int listeners;

    AccountBridge(Context context, AuthenticatorDescription[] declared, String[] names) {
        this.context = context;
        owner = context.getPackageName();
        for (int i = 0; i < declared.length; ++i) {
            AuthenticatorDescription d = declared[i];
            if (d == null || !owner.equals(d.packageName) || types.containsKey(d.type)) continue;
            types.put(d.type, d);
            services.put(d.type, names[i]);
        }
    }

    IInterface service() throws ReflectiveOperationException {
        Class<?> api = Class.forName("android.accounts.IAccountManager");
        IInterface local = (IInterface) Proxy.newProxyInstance(api.getClassLoader(),
                new Class<?>[] { api }, this);
        binder.attachInterface(local, api.getName());
        return local;
    }

    @SuppressWarnings("unchecked")
    public static void install(Context context, AuthenticatorDescription[] declared, String[] names)
            throws ReflectiveOperationException {
        IInterface local = new AccountBridge(context, declared, names).service();
        Field cache = Class.forName("android.os.ServiceManager").getDeclaredField("sCache");
        cache.setAccessible(true);
        ((Map<String, IBinder>) cache.get(null)).put(Context.ACCOUNT_SERVICE, local.asBinder());
    }

    private void caller(Object pkg) {
        if (!owner.equals(pkg)) throw new SecurityException("Not the hosted package");
    }

    private static void user(Object id) {
        if (!Integer.valueOf(0).equals(id)) throw new SecurityException("Cross-user account access");
    }

    private void enforceType(String type) {
        if (!types.containsKey(type)) throw new SecurityException("Not the account authenticator");
    }

    private Map<Account, Record> accounts() {
        if (store == null) {
            store = new AccountStore(Objects.requireNonNull(context.getNoBackupFilesDir()), "0." + owner);
        }
        return store.read();
    }

    private Record record(Account account) {
        enforceType(account.type);
        return accounts().get(account);
    }

    private Account[] list(String type) {
        if (types.isEmpty() || (type != null && !types.containsKey(type))) return new Account[0];
        ArrayList<Account> result = new ArrayList<>();
        for (Account a : accounts().keySet()) {
            if (types.containsKey(a.type) && (type == null || type.equals(a.type))) result.add(a);
        }
        return result.toArray(new Account[0]);
    }

    private void commit(boolean changed) {
        store.commit();
        // AccountManager uses two PropertyInvalidatedCaches even for a local service.
        try {
            AccountManager.class.getMethod("invalidateLocalAccountUserDataCaches").invoke(null);
            if (changed) AccountManager.class.getMethod("invalidateLocalAccountsDataCaches").invoke(null);
        } catch (ReflectiveOperationException ignored) {
            // Older framework versions do not cache these calls.
        }
        if (changed && listeners > 0) main.post(this::notifyListeners);
    }

    // There is no system broadcast dispatcher. Deliver only to AccountManager's
    // own registered receivers, which filter types and post to the caller's Handler.
    private void notifyListeners() {
        try {
            Field info = Class.forName("android.app.ContextImpl").getDeclaredField("mPackageInfo");
            info.setAccessible(true);
            Object apk = info.get(context instanceof android.app.Application
                    ? ((android.app.Application) context).getBaseContext() : context);
            Field field = apk.getClass().getDeclaredField("mReceivers");
            field.setAccessible(true);
            Map<?, ?> registered = (Map<?, ?>) field.get(apk);
            Map<BroadcastReceiver, Context> targets = new LinkedHashMap<>();
            synchronized (registered) {
                for (Map.Entry<?, ?> entry : registered.entrySet()) {
                    for (Object receiver : ((Map<?, ?>) entry.getValue()).keySet()) {
                        if (receiver.getClass().getEnclosingClass() == AccountManager.class) {
                            targets.put((BroadcastReceiver) receiver, (Context) entry.getKey());
                        }
                    }
                }
            }
            for (Map.Entry<BroadcastReceiver, Context> entry : targets.entrySet()) {
                entry.getKey().onReceive(entry.getValue(), new Intent(LOGIN_ACCOUNTS_CHANGED_ACTION));
            }
        } catch (ReflectiveOperationException ignored) {
            // Registration layout is framework-specific; never broadcast to unrelated receivers.
        }
    }

    private boolean visibilityTarget(String pkg) {
        return owner.equals(pkg) || PACKAGE_NAME_KEY_LEGACY_VISIBLE.equals(pkg)
                || PACKAGE_NAME_KEY_LEGACY_NOT_VISIBLE.equals(pkg);
    }

    private static void visibility(Record r, String pkg, int value) {
        if (value == VISIBILITY_UNDEFINED) r.visibility.remove(pkg);
        else if (value == VISIBILITY_VISIBLE || value == VISIBILITY_NOT_VISIBLE
                || value == VISIBILITY_USER_MANAGED_VISIBLE || value == VISIBILITY_USER_MANAGED_NOT_VISIBLE) {
            r.visibility.put(pkg, value);
        } else throw new IllegalArgumentException("Invalid visibility");
    }

    private boolean add(Account a, String password, Bundle data, Map<?, ?> visibility) {
        enforceType(a.type);
        Record r = new Record(password);
        if (data != null) {
            for (String key : data.keySet()) {
                Object value = data.get(key);
                if (key != null && value instanceof String) r.data.put(key, (String) value);
            }
        }
        if (visibility != null) {
            for (Map.Entry<?, ?> e : visibility.entrySet()) {
                String pkg = (String) e.getKey();
                if (visibilityTarget(pkg)) visibility(r, pkg, (Integer) e.getValue());
            }
        }
        if (accounts().putIfAbsent(new Account(a.name, a.type), r) != null) return false;
        commit(true);
        return true;
    }

    synchronized boolean remove(Account a) {
        enforceType(a.type);
        if (accounts().remove(a) == null) return false;
        commit(true);
        return true;
    }

    private static boolean update(Map<String, String> map, String key, String value) {
        Objects.requireNonNull(key);
        return !Objects.equals(value, value == null ? map.remove(key) : map.put(key, value));
    }

    synchronized void cacheToken(Account a, String kind, String token) {
        Record r = record(a);
        if (r != null && update(r.tokens, kind, token)) commit(false);
    }

    private void invalidate(String type, String token) {
        boolean changed = false;
        for (Account a : list(type)) {
            changed |= record(a).tokens.values().removeIf(token::equals);
        }
        if (changed) commit(false);
    }

    private void request(Object response, String type, String operation, boolean expectActivity,
            Object... params) throws Exception {
        String service = services.get(type);
        if (service == null) {
            AuthenticatorSession.error(response, ERROR_CODE_BAD_ARGUMENTS);
            return;
        }
        new AuthenticatorSession(context, this, response, operation, expectActivity, params).start(service);
    }

    private Bundle options(Object supplied) {
        Bundle result = supplied == null ? new Bundle() : new Bundle((Bundle) supplied);
        result.putString(KEY_ANDROID_PACKAGE_NAME, owner);
        result.putInt(KEY_CALLER_UID, context.getApplicationInfo().uid);
        result.putInt(KEY_CALLER_PID, Process.myPid());
        return result;
    }

    @Override public synchronized Object invoke(Object proxy, Method method, Object[] args) throws Exception {
        String op = method.getName();
        switch (op) {
            case "asBinder": return binder;
            case "toString": return "PenguDroid IAccountManager";
            case "hashCode": return System.identityHashCode(proxy);
            case "equals": return proxy == args[0];
            case "getAuthenticatorTypes":
                user(args[0]);
                return types.values().toArray(new AuthenticatorDescription[0]);
            case "getAccountsAsUser":
                user(args[1]); caller(args[2]);
                return list((String) args[0]);
            case "getAccountsForPackage":
                caller(args[2]);
                return owner.equals(args[0]) && (int) args[1] == context.getApplicationInfo().uid
                        ? list(null) : new Account[0];
            case "getAccountsByTypeForPackage":
                caller(args[2]);
                return owner.equals(args[1]) ? list((String) args[0]) : new Account[0];
            case "getAccountsAndVisibilityForPackage": {
                Map<Account, Integer> result = new LinkedHashMap<>();
                if (owner.equals(args[0])) {
                    for (Account a : list((String) args[1])) result.put(a, VISIBILITY_VISIBLE);
                }
                return result;
            }
            case "registerAccountListener":
                caller(args[1]); ++listeners; return null;
            case "unregisterAccountListener":
                caller(args[1]); if (listeners > 0) --listeners; return null;
            case "onAccountAccessed": return null;
            case "addAccountExplicitly": case "addAccountExplicitlyWithVisibility":
                caller(args[args.length - 1]);
                return add((Account) args[0], (String) args[1], (Bundle) args[2],
                        args.length == 5 ? (Map<?, ?>) args[3] : null);
            case "removeAccountExplicitly": return remove((Account) args[0]);
            case "accountAuthenticated": case "someUserHasAccount": return record((Account) args[0]) != null;
            case "hasAccountAccess":
                return owner.equals(args[1]) && Process.myUserHandle().equals(args[2])
                        && record((Account) args[0]) != null;
            case "getPassword": case "getPreviousName": case "getUserData": case "peekAuthToken": {
                Record r = record((Account) args[0]);
                if (r == null) return null;
                switch (op) {
                    case "getPassword": return r.password;
                    case "getPreviousName": return r.previousName;
                    case "getUserData": return r.data.get(args[1]);
                    default: return r.tokens.get(args[1]);
                }
            }
            case "setPassword": case "clearPassword": {
                Record r = record((Account) args[0]);
                if (r != null) {
                    r.password = args.length == 1 ? null : (String) args[1];
                    r.tokens.clear();
                    commit(true);
                }
                return null;
            }
            case "setUserData": {
                Record r = record((Account) args[0]);
                if (r != null && update(r.data, (String) args[1], (String) args[2])) commit(false);
                return null;
            }
            case "setAuthToken":
                cacheToken((Account) args[0], (String) args[1], (String) args[2]); return null;
            case "invalidateAuthToken":
                invalidate((String) Objects.requireNonNull(args[0]), (String) Objects.requireNonNull(args[1]));
                return null;
            case "getPackagesAndVisibilityForAccount": {
                Record r = record((Account) args[0]);
                return r == null ? new HashMap<>() : new HashMap<>(r.visibility);
            }
            case "getAccountVisibility": {
                Record r = record((Account) args[0]);
                String pkg = (String) args[1];
                if (r == null) return VISIBILITY_UNDEFINED;
                if (owner.equals(pkg)) return VISIBILITY_VISIBLE;
                if (!visibilityTarget(pkg)) return VISIBILITY_NOT_VISIBLE;
                return r.visibility.getOrDefault(pkg, PACKAGE_NAME_KEY_LEGACY_VISIBLE.equals(pkg)
                        ? VISIBILITY_USER_MANAGED_VISIBLE : VISIBILITY_USER_MANAGED_NOT_VISIBLE);
            }
            case "setAccountVisibility": {
                Record r = record((Account) args[0]);
                String pkg = (String) args[1];
                if (r == null || !visibilityTarget(pkg)) return false;
                visibility(r, pkg, (int) args[2]);
                commit(true); return true;
            }
            case "renameAccount": {
                Account old = (Account) args[1];
                Account renamed = new Account((String) args[2], old.type);
                Record r = record(old);
                if (r == null || accounts().containsKey(renamed)) {
                    AuthenticatorSession.error(args[0], ERROR_CODE_BAD_ARGUMENTS);
                } else {
                    accounts().remove(old);
                    r.previousName = old.name;
                    accounts().put(renamed, r);
                    commit(true);
                    AuthenticatorSession.result(args[0], AuthenticatorSession.identity(renamed));
                }
                return null;
            }
            case "getAccountsByFeatures": case "getAccountByTypeAndFeatures": {
                caller(args[3]);
                Account[] matches = list((String) args[1]);
                String[] features = (String[]) args[2];
                if (matches.length > 0 && features != null && features.length != 0) {
                    AuthenticatorSession.error(args[0], ERROR_CODE_UNSUPPORTED_OPERATION);
                } else {
                    Bundle result = new Bundle();
                    if (op.equals("getAccountsByFeatures")) result.putParcelableArray(KEY_ACCOUNTS, matches);
                    else if (matches.length == 1) result = AuthenticatorSession.identity(matches[0]);
                    AuthenticatorSession.result(args[0], result);
                }
                return null;
            }
            case "getAuthToken": {
                Account a = (Account) args[1];
                String kind = (String) args[2];
                Record r = record(a);
                if (r == null) AuthenticatorSession.error(args[0], ERROR_CODE_BAD_ARGUMENTS);
                else if (!types.get(a.type).customTokens && r.tokens.containsKey(kind)) {
                    Bundle result = AuthenticatorSession.identity(a);
                    result.putString(KEY_AUTHTOKEN, r.tokens.get(kind));
                    AuthenticatorSession.result(args[0], result);
                } else request(args[0], a.type, op, (boolean) args[4], a, kind, options(args[5]));
                return null;
            }
            case "addAccount": case "addAccountAsUser":
                if (args.length == 7) user(args[6]);
                request(args[0], (String) args[1], "addAccount", (boolean) args[4],
                        args[1], args[2], args[3], options(args[5])); return null;
            case "removeAccountAsUser":
                user(args[3]);
                request(args[0], ((Account) args[1]).type, "getAccountRemovalAllowed", (boolean) args[2], args[1]);
                return null;
            case "hasFeatures":
                user(args[3]); caller(args[4]);
                request(args[0], ((Account) args[1]).type, op, false, args[1], args[2]); return null;
            case "confirmCredentialsAsUser":
                user(args[4]);
                request(args[0], ((Account) args[1]).type, "confirmCredentials", (boolean) args[3],
                        args[1], options(args[2])); return null;
            case "updateCredentials":
                request(args[0], ((Account) args[1]).type, op, (boolean) args[3],
                        args[1], args[2], options(args[4])); return null;
            case "editProperties":
                request(args[0], (String) args[1], op, (boolean) args[2], args[1]); return null;
            case "getAuthTokenLabel":
                request(args[0], (String) args[1], op, false, args[2]); return null;
            default:
                if (args != null && args.length > 0 && method.getParameterTypes()[0].getName()
                        .equals("android.accounts.IAccountManagerResponse")) {
                    AuthenticatorSession.error(args[0], ERROR_CODE_UNSUPPORTED_OPERATION);
                    return null;
                }
                throw new UnsupportedOperationException("Unsupported account operation: " + op);
        }
    }

    boolean customTokens(String type) { return types.get(type).customTokens; }
}
