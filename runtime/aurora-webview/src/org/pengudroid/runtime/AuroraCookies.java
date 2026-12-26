// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

import android.os.Handler;
import android.webkit.CookieManager;
import android.webkit.ValueCallback;
import android.webkit.WebView;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import org.json.JSONObject;

/** CEF owns the cookie jar. Never emulate HttpOnly cookies through document.cookie. */
@SuppressWarnings("deprecation")
final class AuroraCookies extends CookieManager {
    private final WebChannel channel;
    private final AtomicInteger next = new AtomicInteger();
    private final ConcurrentHashMap<Integer, Query> pending = new ConcurrentHashMap<>();
    private static final class Query {
        final CountDownLatch done = new CountDownLatch(1);
        String result;
    }

    AuroraCookies(WebChannel channel) { this.channel = channel; }

    // Called on the socket reader, not the requesting Android looper.
    void receive(JSONObject message) {
        Query request = pending.get(message.optInt("request"));
        if (request != null) {
            request.result = message.optString("value", null);
            request.done.countDown();
        }
    }

    private String query(String op, String url) {
        int id = next.incrementAndGet();
        Query request = new Query();
        pending.put(id, request);
        try {
            if (channel.send(AuroraWebView.message(0, op, "request", id, "url", url))
                    && request.done.await(700, TimeUnit.MILLISECONDS)) return request.result;
        } catch (InterruptedException error) {
            Thread.currentThread().interrupt();
        } finally {
            pending.remove(id);
        }
        return null;
    }

    @Override public String getCookie(String url) {
        if (url == null || !(url.startsWith("https://") || url.startsWith("http://"))) return null;
        String value = query("cookies", url);
        return value == null || value.isEmpty() ? null : value;
    }
    @Override public boolean hasCookies() { return "true".equals(query("hasCookies", "")); }
    @Override public void removeAllCookie() { query("clearCookies", ""); }
    @Override public void removeAllCookies(ValueCallback<Boolean> callback) {
        Handler handler = callback == null ? null : new Handler();
        new Thread(() -> {
            boolean removed = "true".equals(query("clearCookies", ""));
            if (handler != null) handler.post(() -> callback.onReceiveValue(removed));
        }, "Aurora cookie removal").start();
    }

    // Aurora 5.1/5.2 exposes retrieval and deletion, not native insertion or
    // session filtering. Fail these operations rather than claiming success.
    @Override public void setCookie(String url, String value) { setCookie(url, value, null); }
    @Override public void setCookie(String url, String value, ValueCallback<Boolean> callback) {
        if (callback != null) new Handler().post(() -> callback.onReceiveValue(false));
    }
    @Override public void removeSessionCookie() {}
    @Override public void removeSessionCookies(ValueCallback<Boolean> callback) {
        if (callback != null) new Handler().post(() -> callback.onReceiveValue(false));
    }
    @Override public boolean acceptCookie() { return true; }
    @Override public void setAcceptCookie(boolean accept) {
        if (!accept) throw new UnsupportedOperationException("Aurora cannot disable the cookie jar");
    }
    @Override public boolean acceptThirdPartyCookies(WebView view) { return false; }
    @Override public void setAcceptThirdPartyCookies(WebView view, boolean accept) {}
    @Override public void removeExpiredCookie() {}
    @Override public void flush() {}
}
