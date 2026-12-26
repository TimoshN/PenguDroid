package org.pengudroid.webtest;

import android.app.Activity;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.os.Bundle;
import android.os.SystemClock;
import android.view.MotionEvent;
import android.webkit.JavascriptInterface;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.LinearLayout;
import android.widget.TextView;

/** No PenguDroid-specific APIs. Exercises the platform WebView and Android Canvas. */
public class MainActivity extends Activity {
    private WebView web;
    private TextView status;
    private int loads;

    public class Callback {
        @JavascriptInterface public int increment(int x) { return x + 1; }
        public void notExposed() { throw new AssertionError("unannotated method"); }
        @JavascriptInterface public void answer(String text) {
            System.err.println("web-fixture: interface=" + text);
            runOnUiThread(() -> status.setText("Page sent: " + text));
        }
    }

    @Override public void onCreate(Bundle saved) {
        super.onCreate(saved);
        System.err.println("web-fixture: starting");
        LinearLayout layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        status = new TextView(this);
        status.setTextSize(20);
        status.setText("Android WebView");
        layout.addView(status);
        web = new WebView(this);
        WebSettings settings = web.getSettings();
        String ua = WebSettings.getDefaultUserAgent(this);
        boolean valid = ua != null && ua.equals(settings.getUserAgentString())
                && ua.contains("; wv)") && ua.contains("Version/4.0 Chrome/");
        for (String reset : new String[]{null, ""}) {
            settings.setUserAgentString("Fixture/1.0");
            valid &= "Fixture/1.0".equals(settings.getUserAgentString());
            settings.setUserAgentString(reset);
            valid &= ua != null && ua.equals(settings.getUserAgentString());
        }
        System.err.println("web-fixture: ua-settings=" + valid);
        settings.setJavaScriptEnabled(true);
        web.addJavascriptInterface(new Callback(), "Host");
        web.setWebViewClient(new WebViewClient() {
            @Override public void onPageCommitVisible(WebView view, String url) {
                System.err.println("web-fixture: commit");
                view.postVisualStateCallback(0x100000001L, new WebView.VisualStateCallback() {
                    @Override public void onComplete(long id) {
                        System.err.println("web-fixture: visual=" + id);
                    }
                });
            }

            @Override public void onPageFinished(WebView view, String url) {
                System.err.println("web-fixture: loaded title=" + view.getTitle());
                if (++loads > 1) {
                    view.postDelayed(() -> {
                        if (web == null) return;
                        sample();
                        view.evaluateJavascript("window.n", value -> {
                            System.err.println("web-fixture: restored=" + value);
                            dispose();
                        });
                    }, 1800);
                    return;
                }
                view.evaluateJavascript("navigator.userAgent===" +
                        org.json.JSONObject.quote(view.getSettings().getUserAgentString()), result ->
                        System.err.println("web-fixture: ua-page=" + result));
                view.evaluateJavascript("window.n + 2", result -> {
                    System.err.println("web-fixture: result=" + result);
                    status.setText("JavaScript: " + result);
                });
                view.evaluateJavascript("typeof Host.notExposed", result ->
                        System.err.println("web-fixture: hidden=" + result));
                view.evaluateJavascript("typeof Host.increment==='function'?Host.increment(44):'async-only'", result ->
                        System.err.println("web-fixture: sync=" + result));
                view.postDelayed(() -> {
                    if (web == null) return;
                    sample();
                    tap(MotionEvent.ACTION_DOWN);
                    view.postDelayed(() -> tap(MotionEvent.ACTION_UP), 80);
                    view.postDelayed(() -> {
                        if (web == null) return;
                        sample();
                        view.evaluateJavascript("window.n", value -> {
                            System.err.println("web-fixture: after=" + value);
                            // Leave the Activity alive with a cached but hidden WebView.
                            view.setVisibility(android.view.View.GONE);
                            System.err.println("web-fixture: hidden-view");
                            status.postDelayed(() -> {
                                if (web == null) return;
                                System.err.println("web-fixture: reshow");
                                web.setVisibility(android.view.View.VISIBLE);
                            }, 6000);
                        });
                    }, 1700);
                }, 1800);
            }
        });
        layout.addView(web, new LinearLayout.LayoutParams(-1, 0, 1));
        setContentView(layout);
        web.loadDataWithBaseURL(null, "<!doctype html><meta name='viewport' content='width=device-width'>" +
                "<title>Local probe</title><body style='background:#2156ad;color:white'>Tap the blue area" +
                "<script>window.n=40;document.onclick=function(){window.n=43;" +
                "document.body.style.background='#14b86a';Host.answer('tap');};</script></body>",
                "text/html", "UTF-8", null);
    }

    private void sample() {
        Bitmap image = Bitmap.createBitmap(1, 1, Bitmap.Config.ARGB_8888);
        Canvas canvas = new Canvas(image);
        // Exercise ViewGroup.drawChild, including Android's PFLAG_SKIP_DRAW.
        // Calling web.draw() directly would mask a blank embedded WebView.
        canvas.translate(-web.getLeft() - web.getWidth()/2, -web.getTop() - web.getHeight()/2);
        ((LinearLayout)web.getParent()).draw(canvas);
        System.err.println("web-fixture: pixel=" + Integer.toHexString(image.getPixel(0,0)));
    }

    private void tap(int action) {
        if (web == null) return;
        long now = SystemClock.uptimeMillis();
        MotionEvent e = MotionEvent.obtain(now, now, action, web.getWidth()/2, web.getHeight()/2, 0);
        web.dispatchTouchEvent(e);
        e.recycle();
    }

    private void dispose() {
        if (web == null) return;
        ((LinearLayout)web.getParent()).removeView(web);
        web.destroy();
        web = null;
        System.err.println("web-fixture: destroyed");
    }

    @Override public void onDestroy() {
        dispose();
        super.onDestroy();
    }
}
