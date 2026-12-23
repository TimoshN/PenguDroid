package org.pengudroid.runtime;

import android.accounts.Account;
import android.accounts.AccountManager;
import android.accounts.AuthenticatorDescription;
import android.content.Context;
import android.content.ContextWrapper;
import android.os.Bundle;
import android.os.IInterface;
import java.io.File;
import java.lang.reflect.InvocationTargetException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.security.KeyStore;
import java.util.Arrays;
import java.util.Collections;
import java.util.UUID;

/** Run against the real framework in a diagnostic build, never against the app's accounts. */
public final class AccountFixture extends ContextWrapper {
    private static final String TYPE = "org.pengudroid.fixture";
    private final String owner = TYPE + ".test" + UUID.randomUUID().toString().replace("-", "");
    private final File directory;
    private final Class<?> api = Class.forName("android.accounts.IAccountManager");
    private IInterface service;

    private AccountFixture(Context context) throws Exception {
        super(context);
        directory = Files.createTempDirectory(context.getCacheDir().toPath(), "account-fixture-").toFile();
    }

    @Override public String getPackageName() { return owner; }
    public String getOpPackageName() { return owner; }
    @Override public File getNoBackupFilesDir() { return directory; }

    private AccountManager reopen() throws Exception {
        AuthenticatorDescription d = new AuthenticatorDescription(TYPE, owner, 0, 0, 0, 0, false);
        service = new AccountBridge(this, new AuthenticatorDescription[] { d },
                new String[] { owner + ".Service" }).service();
        return AccountManager.class.getConstructor(Context.class, api).newInstance(this, service);
    }

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Account fixture failed");
    }

    private void denied(String pkg, int user) throws Exception {
        try {
            api.getMethod("getAccountsAsUser", String.class, int.class, String.class)
                    .invoke(service, TYPE, user, pkg);
            throw new AssertionError("Account scope not enforced");
        } catch (InvocationTargetException e) {
            check(e.getCause() instanceof SecurityException);
        }
    }

    private void test() throws Exception {
        AccountManager am = reopen();
        check(am.getAccounts().length == 0 && am.getAuthenticatorTypes().length == 1);
        Account a = new Account("fixture-only", TYPE);
        Account b = new Account("fixture-two", TYPE);
        Bundle extras = new Bundle();
        extras.putString("label", "тест");
        check(am.addAccountExplicitly(a, "fixture-value", extras));
        check(!am.addAccountExplicitly(a, null, null));
        check(am.addAccountExplicitly(b, null, null, Collections.singletonMap(
                AccountManager.PACKAGE_NAME_KEY_LEGACY_VISIBLE, AccountManager.VISIBILITY_VISIBLE)));
        check(am.getAccounts().length == 2 && am.getAccountsByType(TYPE).length == 2);
        check(am.getAccountsByType("unknown").length == 0);
        check(am.getAccountVisibility(a, owner) == AccountManager.VISIBILITY_VISIBLE);
        check(am.getAccountVisibility(b, AccountManager.PACKAGE_NAME_KEY_LEGACY_VISIBLE)
                == AccountManager.VISIBILITY_VISIBLE);
        denied("foreign", 0);
        denied(owner, 1);
        try {
            am.addAccountExplicitly(new Account("foreign", "unknown"), null, null);
            throw new AssertionError("Undeclared account type accepted");
        } catch (SecurityException expected) { }
        check("тест".equals(am.getUserData(a, "label")));
        am.setUserData(a, "label", "updated");
        check("updated".equals(am.getUserData(a, "label")));
        am.setAuthToken(a, "kind", "fixture-token");
        am.setAuthToken(b, "other", "fixture-token");
        am = reopen();
        check("fixture-value".equals(am.getPassword(a)) && am.getPassword(b) == null);
        check("updated".equals(am.getUserData(a, "label")));
        check("fixture-token".equals(am.peekAuthToken(a, "kind")));
        File file = new File(directory, "pengudroid-accounts-v1");
        check(!new String(Files.readAllBytes(file.toPath()), StandardCharsets.ISO_8859_1).contains("fixture-"));
        am.invalidateAuthToken(TYPE, "fixture-token");
        check(am.peekAuthToken(a, "kind") == null && am.peekAuthToken(b, "other") == null);
        am.setAuthToken(a, "kind", "fixture-token");
        am.clearPassword(a);
        am.setUserData(a, "label", null);
        check(am.getPassword(a) == null && am.peekAuthToken(a, "kind") == null);
        check(am.getUserData(a, "label") == null);
        check(am.removeAccountExplicitly(a) && !am.removeAccountExplicitly(a));
        check(Arrays.equals(reopen().getAccounts(), new Account[] { b }));
        byte[] damaged = Files.readAllBytes(file.toPath());
        damaged[damaged.length - 1] ^= 1;
        Files.write(file.toPath(), damaged);
        try {
            reopen().getAccountsByType(TYPE);
            throw new AssertionError("Damaged store accepted");
        } catch (IllegalStateException expected) { }
        check(Arrays.equals(damaged, Files.readAllBytes(file.toPath())));
    }

    public static void run(Context context) throws Exception {
        AccountFixture fixture = new AccountFixture(context);
        try {
            fixture.test();
        } finally {
            KeyStore keys = KeyStore.getInstance("AndroidKeyStore");
            keys.load(null);
            String alias = "pengudroid.accounts.v1.0." + fixture.owner;
            if (keys.containsAlias(alias)) keys.deleteEntry(alias);
            Files.deleteIfExists(new File(fixture.directory, "pengudroid-accounts-v1").toPath());
            Files.delete(fixture.directory.toPath());
        }
    }
}
