// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Rect;
import android.net.Uri;
import android.os.Handler;
import android.os.Looper;
import android.security.NetworkSecurityPolicy;
import android.util.Base64;
import android.view.MotionEvent;
import android.view.View;
import android.webkit.JavascriptInterface;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import java.io.IOException;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Modifier;
import java.lang.reflect.Proxy;
import java.nio.charset.StandardCharsets;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicInteger;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/** Android 17 WebViewFactoryProvider. Hidden framework interfaces are resolved
 * from the boot class loader, never from the application's class path. */
public final class AuroraWebView implements InvocationHandler, WebChannel.Listener {
    private final WebChannel channel;
    private final AuroraCookies cookies;
    private final AtomicInteger next = new AtomicInteger();
    private final ConcurrentHashMap<Integer, Page> pages = new ConcurrentHashMap<>();

    public static Object create(int fd) throws Exception {
        AuroraWebView factory = new AuroraWebView(fd);
        Object provider = proxy(Class.forName("android.webkit.WebViewFactoryProvider"), factory);
        factory.channel.start();
        return provider;
    }

    private AuroraWebView(int fd) throws IOException {
        channel = new WebChannel(fd, this);
        cookies = new AuroraCookies(channel);
    }

    static JSONObject message(int id, String op, Object... fields) {
        try {
            JSONObject json = new JSONObject().put("id", id).put("op", op);
            for (int i = 0; i < fields.length; i += 2) json.put((String)fields[i], fields[i+1]);
            return json;
        } catch (JSONException e) { throw new IllegalArgumentException(e); }
    }

    private static Object proxy(Class<?> type, InvocationHandler handler) {
        return Proxy.newProxyInstance(type.getClassLoader(), new Class<?>[]{type}, handler);
    }

    private static Object fallback(Object self, Method method, Object[] args) {
        switch (method.getName()) {
            case "hashCode": return System.identityHashCode(self);
            case "equals": return self == args[0];
            case "toString": return "PenguDroid Aurora " + method.getDeclaringClass().getSimpleName();
        }
        Class<?> type = method.getReturnType();
        if (type == boolean.class) return false;
        if (type == int.class) return 0;
        if (type == long.class) return 0L;
        if (type == float.class) return 0f;
        return null;
    }

    @Override public Object invoke(Object self, Method method, Object[] args) {
        switch (method.getName()) {
            case "createWebView":
                Page page = new Page((WebView)args[0], args[1]);
                return proxy(method.getReturnType(), page);
            case "getStatics": return proxy(method.getReturnType(), this);
            case "getDefaultUserAgent": return AuroraSettings.DEFAULT_UA;
            case "getCookieManager": return cookies;
            case "getWebViewClassLoader": return AuroraWebView.class.getClassLoader();
            default: return fallback(self, method, args);
        }
    }

    @Override public void event(JSONObject event) {
        if (event.optInt("id") == 0) { cookies.receive(event); return; }
        Page page = pages.get(event.optInt("id"));
        if (page != null) page.handler.post(() -> {
            if (page.id == event.optInt("id")) page.event(event);
        });
    }

    @Override public void frame(int id, Bitmap bitmap) {
        Page page = pages.get(id);
        if (page != null) page.handler.post(() -> {
            if (page.destroyed || page.id != id) return;
            if (page.trace && page.image == null)
                System.err.println("aurora-webview: bitmap id=" + id + " skip=" + page.view.willNotDraw()
                        + " shown=" + page.view.isShown() + " transparent=" + (page.view.getAlpha() == 0));
            page.image = bitmap;
            page.view.invalidate();
            page.send("ack");
        });
    }

    @Override public void disconnected() {
        for (Page page : pages.values()) page.handler.post(() -> {
            page.release(false);
            page.fail("Aurora WebView disconnected");
        });
    }

    private final class Page implements InvocationHandler {
        // A View may survive several browser sessions. Never route a late
        // frame, JS result or ACK to a reused session.
        volatile int id;
        final Handler handler = new Handler(Looper.myLooper());
        final WebView view;
        final Object access;
        final AuroraSettings settings = new AuroraSettings(this::preferences);
        final Paint paint = new Paint(Paint.FILTER_BITMAP_FLAG);
        final Map<Integer, ValueCallback<String>> results = new HashMap<>();
        final LinkedHashMap<Integer, Runnable> visual = new LinkedHashMap<>();
        int fence, navigation;
        final Map<String, Object> interfaces = new HashMap<>();
        final Map<String, Object> activeInterfaces = new HashMap<>();
        Object delegate, scroll;
        WebViewClient client = new WebViewClient();
        WebChromeClient chrome;
        Bitmap image;
        boolean destroyed, attached, paused, displayed, sleeping, finished;
        String url, original, title, sourceHtml;
        final Rect bounds = new Rect();
        long hiddenSince;
        int progress, generation;
        boolean trace;
        int drawn, calls;
        boolean back, forward;

        Page(WebView view, Object access) { this.view = view; this.access = access; }

        boolean send(String op, Object... values) {
            return !destroyed && id != 0 && channel.send(message(id, op, values));
        }

        boolean open() {
            if (destroyed) return false;
            if (id != 0) return true;
            id = next.incrementAndGet();
            pages.put(id, this);
            if (!send("create")) {
                pages.remove(id);
                id = 0;
                return false;
            }
            preferences();
            resize(view.getWidth(), view.getHeight());
            visible();
            return true;
        }

        boolean onScreen() {
            if (!attached || !view.isShown() || !view.getGlobalVisibleRect(bounds)) return false;
            for (View v = view; v != null; v = v.getParent() instanceof View ? (View)v.getParent() : null)
                if (v.getAlpha() == 0) return false;
            return true;
        }

        // Do not discard a hidden initial load waiting for onPageCommitVisible.
        // Once displayed, a View can be cached outside its parent's viewport
        // without ever receiving destroy() or a visibility change.
        final Runnable checkHidden = new Runnable() {
            @Override public void run() {
                if (id == 0 || destroyed) return;
                boolean hidden = !attached || (finished && displayed && view.getWindowVisibility() == View.VISIBLE && !onScreen());
                long now = android.os.SystemClock.uptimeMillis();
                if (!hidden) hiddenSince = 0;
                else if (hiddenSince == 0) hiddenSince = now;
                else if (now - hiddenSince >= (displayed ? 1500 : 10000)) {
                    System.err.println("aurora-webview: idle id=" + id + " attached=" + attached);
                    release(true);
                    return;
                }
                handler.postDelayed(this, 500);
            }
        };

        void release(boolean cache) {
            if (id == 0) return;
            handler.removeCallbacks(checkHidden);
            send("destroy");
            pages.remove(id);
            id = 0;
            generation++;
            finished = displayed = false;
            sleeping = cache && original != null;
            hiddenSince = 0;
            image = null;
            back = forward = false;
            visual.clear();
            if (worker != null) worker.quit();
            worker = null;
            bridge = null;
            Map<Integer, ValueCallback<String>> pending = new HashMap<>(results);
            results.clear();
            if (!destroyed) for (ValueCallback<String> cb : pending.values())
                handler.post(() -> cb.onReceiveValue("null"));
        }

        void watch() {
            handler.removeCallbacks(checkHidden);
            handler.postDelayed(checkHidden, 500);
        }

        void preferences() {
            if (id != 0) send("settings", "js", settings.getJavaScriptEnabled(),
                    "images", settings.getLoadsImagesAutomatically(), "ua", settings.getUserAgentString());
        }

        void resize(int width, int height) {
            send("size", "width", width, "height", height, "density", view.getResources().getDisplayMetrics().density);
        }

        void visible() {
            boolean shown = attached && !paused && view.isShown() && view.getWindowVisibility() == View.VISIBLE;
            if (sleeping && shown && onScreen()) wake();
            send("visible", "value", shown);
        }

        void wake() {
            if (!sleeping || destroyed) return;
            sleeping = false;
            // Restore only the last explicit GET or inline document, never a
            // redirect, POST, JS command or touch from the previous session.
            navigate(original, sourceHtml, true);
        }

        void fail(String reason) {
            if (destroyed) return;
            client.onReceivedError(view, WebViewClient.ERROR_UNKNOWN, reason, url == null ? "" : url);
        }

        // A load event alone is not a visual commit. Wait for a capture
        // started after this request, then run on the owning View's looper.
        void afterCapture(Runnable action) {
            if (open() && send("fence", "request", ++fence)) visual.put(fence, action);
        }

        void present(int serial) {
            while (!destroyed && !visual.isEmpty()) {
                int first = visual.keySet().iterator().next();
                if (first > serial) return;
                visual.remove(first).run();
            }
        }

        void event(JSONObject e) {
            if (destroyed) return;
            String value = e.optString("value", "");
            switch (e.optString("op")) {
                case "engineLost": release(false); fail("Aurora browser stopped"); break;
                case "trace": trace = true; break;
                case "start": navigation++; client.onPageStarted(view, url, null); break;
                case "present": present(e.optInt("request")); break;
                case "url":
                    if (value.startsWith("https://") || value.startsWith("http://")) url = value;
                    break;
                case "title": title = value; if (chrome != null) chrome.onReceivedTitle(view, title); break;
                case "progress":
                    progress = Math.max(0, Math.min(100, e.optInt("value")));
                    if (chrome != null) chrome.onProgressChanged(view, progress);
                    break;
                case "finish":
                    finished = true;
                    progress = 100;
                    back = e.optBoolean("back"); forward = e.optBoolean("forward");
                    int current = navigation;
                    afterCapture(() -> {
                        if (current != navigation) return;
                        if (trace) System.err.println("aurora-webview: commit id=" + id);
                        client.onPageCommitVisible(view, url);
                    });
                    client.onPageFinished(view, url);
                    break;
                case "error": fail(value); break;
                case "result":
                    ValueCallback<String> result = results.remove(e.optInt("request"));
                    if (result != null) result.onReceiveValue(value);
                    break;
                case "interface": dispatch(value, e.optInt("request")); break;
            }
        }

        // Aurora 5.1 supports one-way calls only. Qt publishes non-void
        // methods only when the runtime also has JavaScriptHandler.
        JSONArray bindings(boolean restoring) {
            JSONArray methods = new JSONArray();
            if (!restoring) activeInterfaces.clear();
            if (!settings.getJavaScriptEnabled()) return methods;
            if (!restoring) activeInterfaces.putAll(interfaces);
            else activeInterfaces.entrySet().removeIf(e -> interfaces.get(e.getKey()) != e.getValue());
            for (Map.Entry<String, Object> item : activeInterfaces.entrySet()) {
                for (Method method : item.getValue().getClass().getMethods()) {
                    if (exposed(method)) methods.put(new JSONArray().put(item.getKey()).put(method.getName())
                            .put(method.getReturnType() != void.class));
                }
            }
            return methods;
        }

        boolean exposed(Method method) {
            Class<?> type = method.getReturnType();
            return method.isAnnotationPresent(JavascriptInterface.class)
                    && (type == void.class || type == String.class || type == int.class
                        || type == boolean.class || type == double.class)
                    && !Modifier.isStatic(method.getModifiers()) && Modifier.isPublic(method.getModifiers());
        }

        void dispatch(String value, int request) {
            if (!settings.getJavaScriptEnabled() || value.length() > 65536) return;
            try {
                JSONArray call = new JSONArray(value);
                if (call.getInt(0) != generation) return;
                Object target = activeInterfaces.get(call.getString(1));
                if (target == null) return;
                JSONArray args = call.getJSONArray(3);
                for (Method m : target.getClass().getMethods()) {
                    if (!exposed(m) || !m.getName().equals(call.getString(2)) ||
                            m.getParameterCount() != args.length() || (m.getReturnType() == void.class) != (request == 0)) continue;
                    Object[] values = new Object[args.length()];
                    Class<?>[] types = m.getParameterTypes();
                    for (int i = 0; i < values.length; i++) {
                        if (types[i] == String.class) values[i] = args.isNull(i) ? null : args.getString(i);
                        else if (types[i] == int.class) values[i] = args.getInt(i);
                        else if (types[i] == long.class) values[i] = args.getLong(i);
                        else if (types[i] == boolean.class) values[i] = args.getBoolean(i);
                        else if (types[i] == double.class) values[i] = args.getDouble(i);
                        else return;
                    }
                    m.setAccessible(true);
                    final int session = id;
                    javascript().post(() -> {
                        if (id != session) return;
                        String reply = "[null]";
                        try {
                            Object result = m.invoke(target, values);
                            if (trace && ++calls <= 8)
                                System.err.println("aurora-webview: call id=" + id + " argc=" + values.length);
                            if (request != 0) reply = new JSONArray().put(result).toString();
                        } catch (ReflectiveOperationException | RuntimeException error) {
                            System.err.println("aurora-webview: interface call failed");
                        }
                        if (request != 0) channel.send(message(session, "return", "request", request, "value", reply));
                    });
                    return;
                }
            } catch (JSONException ignored) { }
        }

        android.os.HandlerThread worker;
        Handler bridge;
        Handler javascript() {
            if (worker == null) {
                worker = new android.os.HandlerThread("Aurora JavaBridge");
                worker.start();
                bridge = new Handler(worker.getLooper());
            }
            return bridge;
        }

        void navigate(String location, String html) { navigate(location, html, false); }

        void navigate(String location, String html, boolean restoring) {
            if (destroyed) return;
            if (html == null && location != null && location.startsWith("javascript:")) {
                evaluate(location.substring(11), null);
                return;
            }
            sleeping = false;
            original = url = location == null ? "about:blank" : location;
            sourceHtml = html;
            if (!url.equals("about:blank")) {
                Uri uri = Uri.parse(url);
                boolean clear = "http".equalsIgnoreCase(uri.getScheme());
                if ((!clear && !"https".equalsIgnoreCase(uri.getScheme())) || uri.getHost() == null
                        || settings.getBlockNetworkLoads()
                        || (clear && !NetworkSecurityPolicy.getInstance().isCleartextTrafficPermitted(uri.getHost()))) {
                    fail("Unsupported or disallowed URL"); return;
                }
            }
            progress = 0;
            finished = displayed = false;
            if (!open() || !send("load", "url", url, "html", html, "generation", ++generation,
                    "bindings", bindings(restoring))) fail("Cannot send WebView request");
        }

        void evaluate(String script, ValueCallback<String> result) {
            int request = next.incrementAndGet();
            if (settings.getJavaScriptEnabled() && send("eval", "script", script, "request", request,
                    "result", result != null)) {
                if (result != null) {
                    results.put(request, result);
                    handler.postDelayed(() -> {
                        ValueCallback<String> pending = results.remove(request);
                        if (pending != null) pending.onReceiveValue("null");
                    }, 10000);
                }
            } else if (result != null) handler.post(() -> result.onReceiveValue("null"));
        }

        Object parent(Method method, String name, Object[] args) throws Exception {
            return access.getClass().getMethod(name, method.getParameterTypes()).invoke(access, args);
        }

        @Override @SuppressWarnings("unchecked")
        public Object invoke(Object self, Method method, Object[] args) throws Exception {
            String name = method.getName();
            switch (name) {
                case "getViewDelegate":
                    if (delegate == null) delegate = proxy(method.getReturnType(), this);
                    return delegate;
                case "getScrollDelegate":
                    if (scroll == null) scroll = proxy(method.getReturnType(), this);
                    return scroll;
                case "init":
                    if (args != null && args.length > 1 && Boolean.TRUE.equals(args[1]))
                        throw new UnsupportedOperationException("Private browsing is unavailable");
                    // WebView inherits ViewGroup's skip-draw optimization.
                    // A direct view.draw(canvas) can work even while the parent
                    // omits onDraw entirely during a real window traversal.
                    view.setWillNotDraw(false);
                    view.setFocusableInTouchMode(true);
                    return null;
                case "getSettings": return settings;
                case "getHandler": case "findFocus": return args[0];
                case "setFrame": case "setLayoutParams": case "dispatchKeyEvent": case "requestFocus":
                case "onApplyWindowInsets": case "onGenericMotionEvent": case "onHoverEvent":
                case "performAccessibilityAction": case "performLongClick": case "computeScroll":
                    return parent(method, "super_" + name, args);
                case "onMeasure":
                    access.getClass().getMethod("setMeasuredDimension", int.class, int.class).invoke(access,
                            View.getDefaultSize(view.getMinimumWidth(), (int)args[0]),
                            View.getDefaultSize(view.getMinimumHeight(), (int)args[1]));
                    return null;
                case "onSizeChanged": resize((int)args[0], (int)args[1]); return null;
                case "onAttachedToWindow": attached = true; hiddenSince = 0; visible(); return null;
                case "onDetachedFromWindow":
                    attached = false; visible();
                    if (id != 0) watch();
                    return null;
                case "onWindowVisibilityChanged": case "onVisibilityChanged": visible(); return null;
                case "onDraw":
                    if (sleeping && !paused && onScreen()) wake();
                    if (id != 0 && finished && image != null && !displayed && onScreen()) {
                        displayed = true;
                        watch();
                    }
                    if (image != null) {
                        Canvas canvas = (Canvas)args[0];
                        canvas.drawBitmap(image, null, new Rect(0, 0, view.getWidth(), view.getHeight()), paint);
                        if (trace && ++drawn <= 3)
                            System.err.println("aurora-webview: draw id=" + id + " size=" + view.getWidth() + "x" + view.getHeight()
                                    + " hardware=" + canvas.isHardwareAccelerated());
                    }
                    return null;
                case "onTouchEvent":
                    MotionEvent event = (MotionEvent)args[0];
                    int action = event.getActionMasked();
                    if (action == MotionEvent.ACTION_DOWN) view.requestFocus();
                    for (int i = 0; i < event.getPointerCount(); i++) {
                        if (action != MotionEvent.ACTION_MOVE && action != MotionEvent.ACTION_CANCEL && i != event.getActionIndex()) continue;
                        send("touch", "action", action, "pointer", event.getPointerId(i), "x", event.getX(i), "y", event.getY(i));
                    }
                    return true;
                case "setWebViewClient": client = args[0] == null ? new WebViewClient() : (WebViewClient)args[0]; return null;
                case "getWebViewClient": return client;
                case "setWebChromeClient": chrome = (WebChromeClient)args[0]; return null;
                case "getWebChromeClient": return chrome;
                case "getUrl": return url;
                case "getOriginalUrl": return original;
                case "getTitle": return title;
                case "getProgress": return progress;
                case "insertVisualStateCallback":
                    long requestId = (long)args[0];
                    WebView.VisualStateCallback callback = (WebView.VisualStateCallback)args[1];
                    afterCapture(() -> {
                        if (trace) System.err.println("aurora-webview: visual id=" + id);
                        callback.onComplete(requestId);
                    });
                    return null;
                case "getScale": return view.getResources().getDisplayMetrics().density;
                case "canGoBack": return back;
                case "canGoForward": return forward;
                case "loadUrl":
                    if (args.length > 1 && args[1] != null && !((Map<?,?>)args[1]).isEmpty()) fail("Custom headers unsupported");
                    else navigate((String)args[0], null);
                    return null;
                case "loadData": case "loadDataWithBaseURL":
                    int i = name.equals("loadData") ? 0 : 1;
                    String html = (String)args[i];
                    if (args[i+1] != null && !"text/html".equalsIgnoreCase((String)args[i+1])) { fail("Unsupported MIME type"); return null; }
                    if (i == 0 || (args[0] != null && ((String)args[0]).startsWith("data:"))) {
                        html = "base64".equalsIgnoreCase((String)args[i+2]) ? new String(Base64.decode(html, Base64.DEFAULT), StandardCharsets.UTF_8) : Uri.decode(html);
                    }
                    navigate(i == 0 ? null : (String)args[0], html);
                    return null;
                case "evaluateJavaScript": evaluate((String)args[0], (ValueCallback<String>)args[1]); return null;
                case "addJavascriptInterface": if (args[0] != null) interfaces.put((String)args[1], args[0]); return null;
                case "removeJavascriptInterface": interfaces.remove((String)args[0]); return null;
                case "onPause": case "onResume": paused = name.equals("onPause"); visible(); return null;
                case "postUrl": fail("POST is not supported by this Aurora WebView"); return null;
                case "isPaused": return paused;
                case "reload": case "stopLoading": case "goBack": case "goForward": send(name); return null;
                case "destroy":
                    if (id != 0) System.err.println("aurora-webview: destroy id=" + id);
                    release(false);
                    destroyed = true; sleeping = false;
                    sourceHtml = original = url = null;
                    activeInterfaces.clear(); interfaces.clear();
                    return null;
                default: return fallback(self, method, args);
            }
        }
    }
}
