package org.pengudroid.runtime;

import android.accounts.Account;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.security.KeyStore;
import java.util.Arrays;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.Map;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/** One guest process per app/user. Access is serialized by AccountBridge. */
final class AccountStore {
    private static final int NONCE = 12;
    private static final int MAX_BYTES = 512 * 1024;
    private final File file;
    private final String alias;
    private Map<Account, Record> accounts;

    static final class Record {
        String password;
        String previousName;
        final Map<String, String> data = new LinkedHashMap<>();
        final Map<String, String> tokens = new LinkedHashMap<>();
        final Map<String, Integer> visibility = new LinkedHashMap<>();

        Record(String password) { this.password = password; }

        JSONObject encode(Account a) throws JSONException {
            return new JSONObject().put("name", a.name).put("type", a.type)
                    .put("password", password).put("previous", previousName)
                    .put("data", new JSONObject(data)).put("tokens", new JSONObject(tokens))
                    .put("visibility", new JSONObject(visibility));
        }

        static Record decode(JSONObject src) throws JSONException {
            Record r = new Record(src.optString("password", null));
            r.previousName = src.optString("previous", null);
            JSONObject data = src.getJSONObject("data");
            for (Iterator<String> it = data.keys(); it.hasNext();) {
                String key = it.next();
                r.data.put(key, data.getString(key));
            }
            JSONObject tokens = src.getJSONObject("tokens");
            for (Iterator<String> it = tokens.keys(); it.hasNext();) {
                String key = it.next();
                r.tokens.put(key, tokens.getString(key));
            }
            JSONObject visibility = src.getJSONObject("visibility");
            for (Iterator<String> it = visibility.keys(); it.hasNext();) {
                String key = it.next();
                r.visibility.put(key, visibility.getInt(key));
            }
            return r;
        }
    }

    AccountStore(File directory, String scope) {
        file = new File(directory, "pengudroid-accounts-v1");
        alias = "pengudroid.accounts.v1." + scope;
    }

    private SecretKey key(boolean create) throws Exception {
        KeyStore keys = KeyStore.getInstance("AndroidKeyStore");
        keys.load(null);
        SecretKey existing = (SecretKey) keys.getKey(alias, null);
        if (existing != null) return existing;
        // Never replace a lost key for an existing vault or downgrade to cleartext.
        if (!create) throw new IOException();
        KeyGenerator generator = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(alias,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256).setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build());
        return generator.generateKey();
    }

    Map<Account, Record> read() {
        if (accounts != null) return accounts;
        Map<Account, Record> loaded = new LinkedHashMap<>();
        try {
            if (!Files.notExists(file.toPath())) {
                long size = Files.size(file.toPath());
                if (size < NONCE + 16 || size > MAX_BYTES) throw new IOException();
                byte[] bytes = Files.readAllBytes(file.toPath());
                Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
                cipher.init(Cipher.DECRYPT_MODE, key(false), new GCMParameterSpec(128, bytes, 0, NONCE));
                cipher.updateAAD(alias.getBytes(StandardCharsets.UTF_8));
                byte[] clear = cipher.doFinal(bytes, NONCE, bytes.length - NONCE);
                try {
                    JSONArray rows = new JSONArray(new String(clear, StandardCharsets.UTF_8));
                    for (int i = 0; i < rows.length(); ++i) {
                        JSONObject row = rows.getJSONObject(i);
                        Account a = new Account(row.getString("name"), row.getString("type"));
                        if (loaded.put(a, Record.decode(row)) != null) throw new IOException();
                    }
                } finally {
                    Arrays.fill(clear, (byte) 0);
                }
            }
        } catch (Exception failure) {
            // Parser and provider exceptions can include sensitive data.
            throw new IllegalStateException("Cannot open private account storage");
        }
        accounts = loaded;
        return accounts;
    }

    /** Commit before reporting success. On failure discard uncommitted in-memory changes. */
    void commit() {
        File tmp = null;
        try {
            JSONArray rows = new JSONArray();
            for (Map.Entry<Account, Record> e : accounts.entrySet()) {
                rows.put(e.getValue().encode(e.getKey()));
            }
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.ENCRYPT_MODE, key(Files.notExists(file.toPath())));
            cipher.updateAAD(alias.getBytes(StandardCharsets.UTF_8));
            byte[] nonce = cipher.getIV();
            byte[] clear = rows.toString().getBytes(StandardCharsets.UTF_8);
            byte[] sealed;
            try {
                if (nonce.length != NONCE || clear.length > MAX_BYTES - NONCE - 16) throw new IOException();
                sealed = cipher.doFinal(clear);
            } finally {
                Arrays.fill(clear, (byte) 0);
            }
            tmp = File.createTempFile("accounts-", ".tmp", file.getParentFile());
            try (FileOutputStream out = new FileOutputStream(tmp)) {
                out.write(nonce);
                out.write(sealed);
                out.getFD().sync();
            }
            Files.move(tmp.toPath(), file.toPath(), StandardCopyOption.ATOMIC_MOVE,
                    StandardCopyOption.REPLACE_EXISTING);
            tmp = null;
        } catch (Exception failure) {
            accounts = null;
            throw new IllegalStateException("Cannot commit private account storage");
        } finally {
            if (tmp != null) tmp.delete();
        }
    }
}
