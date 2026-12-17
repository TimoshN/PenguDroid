package org.pengudroid.runtime;

import android.os.Binder;
import android.os.IBinder;
import android.os.StrictMode;

/** Runs before BinderProxy.transactNative, where preparation can safely make IPCs. */
public final class LazyWebView implements Binder.ProxyTransactListener {
    private final Binder.ProxyTransactListener previous;
    private final IBinder update;
    private final IBinder packages;
    private final int waitForProvider;
    private final int currentName;
    private final int currentPackage;
    private final int componentState;
    private volatile boolean rendererConfigured;

    public LazyWebView(Binder.ProxyTransactListener previous, IBinder update, IBinder packages,
            int waitForProvider, int currentName, int currentPackage, int componentState) {
        this.previous = previous;
        this.update = update;
        this.packages = packages;
        this.waitForProvider = waitForProvider;
        this.currentName = currentName;
        this.currentPackage = currentPackage;
        this.componentState = componentState;
    }

    private static native boolean prepareProvider();
    private static native boolean configureRenderer();

    @Override public Object onTransactStarted(IBinder binder, int code) {
        return onTransactStarted(binder, code, 0);
    }

    @Override public Object onTransactStarted(IBinder binder, int code, int flags) {
        if (binder == update && (code == waitForProvider || code == currentName
                || code == currentPackage)) {
            StrictMode.ThreadPolicy saved = StrictMode.allowThreadDiskWrites();
            try {
                if (!prepareProvider() && code == waitForProvider) {
                    throw new IllegalStateException("PenguDroid could not prepare the WebView provider");
                }
            } finally {
                StrictMode.setThreadPolicy(saved);
            }
        } else if (componentState != 0 && !rendererConfigured && binder == packages
                && code == componentState && creatingChromiumProvider()) {
            // WebView 145 queries its dev-mode component after appending the
            // renderer switch, but before browser startup. Do not recurse into
            // WebViewFactory.getProvider() from a transaction it issued itself.
            if (!configureRenderer()) {
                throw new IllegalStateException("PenguDroid could not configure the WebView renderer");
            }
            rendererConfigured = true;
        }
        return previous == null ? null : previous.onTransactStarted(binder, code, flags);
    }

    @Override public void onTransactEnded(Object session) {
        if (previous != null) previous.onTransactEnded(session);
    }

    private static boolean creatingChromiumProvider() {
        for (StackTraceElement frame : Thread.currentThread().getStackTrace()) {
            if ("<init>".equals(frame.getMethodName()) &&
                    "com.android.webview.chromium.WebViewChromiumFactoryProvider"
                            .equals(frame.getClassName())) {
                return true;
            }
        }
        return false;
    }
}
