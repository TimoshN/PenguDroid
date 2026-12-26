package org.pengudroid.runtime;

import android.net.Uri;
import android.os.Handler;
import android.webkit.WebView;

import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.nio.charset.StandardCharsets;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicInteger;
import javax.crypto.Mac;
import javax.crypto.spec.SecretKeySpec;

/** Short-lived, opt-in comparison of two providers. Never log page strings. */
public final class NavigationProbe {
    private final SecretKeySpec key;
    private final AtomicInteger requests = new AtomicInteger();
    private final long deadline = android.os.SystemClock.uptimeMillis() + 180000;

    private NavigationProbe(String nonce) {
        key = new SecretKeySpec(nonce.getBytes(StandardCharsets.US_ASCII), "HmacSHA256");
    }

    private String tag(String value) throws Exception {
        Mac mac = Mac.getInstance("HmacSHA256");
        mac.init(key);
        byte[] digest = mac.doFinal(value.getBytes(StandardCharsets.UTF_8));
        return android.util.Base64.encodeToString(digest, 0, 12,
                android.util.Base64.URL_SAFE | android.util.Base64.NO_WRAP);
    }

    // Ignore credentials, query and fragment values, including in the tags.
    private String route(String input) {
        if (input == null || input.isEmpty()) return "empty";
        try {
            Uri uri = Uri.parse(input);
            boolean tls = "https".equalsIgnoreCase(uri.getScheme());
            if ((!tls && !"http".equalsIgnoreCase(uri.getScheme())) || uri.getHost() == null)
                return "other";
            int port = uri.getPort();
            String origin = (tls ? "https" : "http") + "://" + uri.getHost().toLowerCase(Locale.ROOT)
                    + ":" + (port == -1 ? (tls ? 443 : 80) : port);
            String path = uri.getEncodedPath();
            if (path == null || path.isEmpty()) path = "/";
            return (tls ? "https" : "http") + " origin=" + tag(origin) + " path=" + tag(origin + path)
                    + " query=" + (uri.getEncodedQuery() != null) + " fragment=" + (uri.getEncodedFragment() != null);
        } catch (Exception ignored) { return "unavailable"; }
    }

    private static Object forward(Object target, Method method, Object[] args) throws Throwable {
        try { return method.invoke(target, args); }
        catch (InvocationTargetException e) { throw e.getCause(); }
    }

    public static Object wrap(Object factory, String nonce) throws Exception {
        NavigationProbe probe = new NavigationProbe(nonce);
        Class<?> api = Class.forName("android.webkit.WebViewFactoryProvider");
        return Proxy.newProxyInstance(api.getClassLoader(), new Class<?>[]{api}, (self, m, args) -> {
            Object result = forward(factory, m, args);
            if (!m.getName().equals("createWebView") || result == null) return result;
            return probe.observe((WebView)args[0], m.getReturnType(), result);
        });
    }

    private Object observe(WebView view, Class<?> api, Object provider) {
        AtomicInteger generation = new AtomicInteger();
        return Proxy.newProxyInstance(api.getClassLoader(), new Class<?>[]{api}, (self, m, args) -> {
            if (m.getName().equals("destroy")) generation.incrementAndGet();
            Object result = forward(provider, m, args);
            if (m.getName().equals("loadUrl") && android.os.SystemClock.uptimeMillis() < deadline) {
                String url = (String)args[0];
                if (url != null && !url.regionMatches(true, 0, "javascript:", 0, 11)) {
                    int n = requests.incrementAndGet();
                    if (n <= 8) {
                        generation.set(n);
                        String prefix = "web-compare: n=" + n + " ";
                        System.err.println(prefix + "request " + route(url));
                        new Handler(view.getWebViewLooper()).post(new Sample(view, generation, n, prefix));
                    }
                }
            }
            return result;
        });
    }

    // Navigation Timing can hide cross-origin redirects. Observe the visible
    // top-level URL separately. Do not interpose on the app's WebViewClient.
    private static final String METRICS = "(function(){var n=performance.getEntriesByType('navigation')[0],"
            + "u=navigator.userAgent;return [n?n.redirectCount:-1,Number(document.readyState==='complete'),"
            + "Number(/; wv\\)/.test(u)),Number(/Aurora/.test(u)),Number(/Android/.test(u)),"
            + "innerWidth,innerHeight,devicePixelRatio,document.scripts.length,document.styleSheets.length,"
            + "Number(matchMedia('(prefers-color-scheme: dark)').matches)].join(',')})()";

    private final class Sample implements Runnable {
        final WebView view;
        final AtomicInteger generation;
        final int request;
        final String prefix;
        String previous;
        int tick;
        Sample(WebView view, AtomicInteger generation, int request, String prefix) {
            this.view = view; this.generation = generation; this.request = request; this.prefix = prefix;
        }
        @Override public void run() {
            if (generation.get() != request || android.os.SystemClock.uptimeMillis() >= deadline) return;
            try {
                String current = route(view.getUrl());
                if (!current.equals(previous)) System.err.println(prefix + "visible " + current);
                previous = current;
                if (tick == 30 || tick == 70) {
                    System.err.println(prefix + "original " + route(view.getOriginalUrl()));
                    System.err.println(prefix + "sample " + current + " progress=" + view.getProgress());
                    if (view.getSettings().getJavaScriptEnabled()) view.evaluateJavascript(METRICS, result -> {
                        if (generation.get() == request && result != null && result.length() < 90
                                && result.matches("\"-?[0-9]{1,4}(,[0-9]{1,5}(\\.[0-9]{1,6})?){10}\""))
                            System.err.println(prefix + "metrics=" + result.substring(1, result.length()-1));
                    });
                }
                if (++tick <= 70) new Handler(view.getWebViewLooper()).postDelayed(this, tick <= 20 ? 50 : 200);
            } catch (RuntimeException ignored) { System.err.println(prefix + "unavailable"); }
        }
    }
}
