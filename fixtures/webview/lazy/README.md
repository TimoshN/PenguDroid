# Lazy system WebView regression probe

Build unsigned test APKs with `ANDROID_JAR`, `R8_JAR`, `JAVA`, `JAVAC` and `AAPT2` as in [simple-activity](../../simple-activity/). Run from the repository root with a matching Android 17 sysroot and its signed WebView APK:

```sh
out="$PWD/target/lazy-webview-probe"
fixtures/webview/lazy/build.sh "$out"
for mode in Feature Provider Cookies; do
  PENGUDROID_DATA_ROOT="$out/data" PENGUDROID_PREFIX="$out/prefix" \
  PENGUDROID_WEBVIEW=1 PENGUDROID_WEBVIEW_LAZY=1 \
  PENGUDROID_WEBVIEW_SINGLE_PROCESS=1 PENGUDROID_FRAMEWORK_LOOPER=1 \
  timeout 60 target/debug/pengudroid art-test --sysroot "$SYSROOT" \
    --classpath "$out/$mode.apk" --main android.app.ActivityThread --bind-app \
    --register-natives libandroid_runtime.so,libhwui.so \
    --vm-option -Xint --vm-option -Xcheck:jni >"$out/$mode.log" 2>&1 || break
done
```

- **Feature:** the `PASS: feature available` line appears, with no `webview: framework verified` or Chromium initialization.
- **Provider:** both calls to `getCurrentWebViewPackage()` in `Application.onCreate` return the provider; the framework verifies its APK once, and Chromium does not initialize.
- **Cookies:** the first provider access is `CookieManager.getInstance()` during `Application.onCreate`. Expect one verification, the in-process renderer switch, and `PASS: CookieManager initialized on first request`.
- **Rejected:** run only against a *private test copy* of a sysroot with a deliberately invalid provider APK at the same path. Expect `PASS: rejected provider was never published`, no loader or renderer setup, and the feature to be withdrawn after the first request. Never modify the installed provider.

These are headless tests; they don't verify rendering or Aurora first-frame timing. Use the existing `PENGUDROID_PROBE_WEBVIEW=1` HTML/JavaScript probe on the device for a render test.
