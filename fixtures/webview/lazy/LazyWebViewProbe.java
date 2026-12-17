package org.pengudroid.webviewprobe;

import android.app.Application;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.util.Log;
import android.webkit.CookieManager;
import android.webkit.WebView;

public class LazyWebViewProbe extends Application {
    private static void require(boolean passed, String message) {
        if (!passed) throw new AssertionError(message);
    }

    @Override public void onCreate() {
        super.onCreate();
        PackageManager pm = getPackageManager();
        require(pm.hasSystemFeature(PackageManager.FEATURE_WEBVIEW),
                "WebView feature not advertised before provider request");
        Log.i("LazyWebViewProbe", "PASS: feature available before provider request");
        if (this instanceof Rejected) {
            require(WebView.getCurrentWebViewPackage() == null, "unverified provider was published");
            require(!pm.hasSystemFeature(PackageManager.FEATURE_WEBVIEW),
                    "WebView feature not withdrawn after rejection");
            Log.i("LazyWebViewProbe", "PASS: rejected provider was never published");
            return;
        }
        if (!(this instanceof Provider)) return;
        if (this instanceof Cookies) {
            require(CookieManager.getInstance() != null, "CookieManager failed");
            Log.i("LazyWebViewProbe", "PASS: CookieManager initialized on first request");
        }
        for (int i = 0; i < 2; i++) {
            PackageInfo provider = WebView.getCurrentWebViewPackage();
            require(provider != null && "com.android.webview".equals(provider.packageName),
                    "provider not available during Application.onCreate");
        }
        Log.i("LazyWebViewProbe", "PASS: both provider queries returned the package");
    }

    public static class Provider extends LazyWebViewProbe {}
    public static final class Cookies extends Provider {}
    public static final class Rejected extends LazyWebViewProbe {}
}
