# Embedded Aurora WebView (experimental)

The alternate Qt host starts without a running browser. A private helper
re-executes the same signed executable in `--pengudroid-web-engine` mode and
initializes the Aurora browser subprocess context before its own QGuiApplication.
Only the supervised Android launcher receives the other
end of an unnamed, connected Unix socketpair. The launcher and art-test set
CLOEXEC on entry and pass it only into their intended child. The normal daemon,
browser helper processes and camera use no copy of this endpoint. See
[Packager](../../docs/PACKAGER.md#experimental-aurora-webview-no-android-chromium-in-the-app-rpm)
for selection and SDK requirements.

Before ActivityThread.handleBindApplication, the opt-in Android 17 adapter
publishes an in-memory implementation of the framework's WebViewFactoryProvider.
It uses the actual boot-class-path View, ViewDelegate and ScrollDelegate
interfaces via Java proxies; no APK rewriting, Android provider impersonation,
TLS exceptions or per-application hooks. It does not publish an Android WebView
package or Chromium-specific support APIs.

## HTTPS on a sandboxed device

Before the first CEF process is created, the host sets an otherwise unset
`CPRO_VAR_PATH` to a private `csp-var` directory in the Aurora app data root.
This is specific to the system WebView host, not the Android Chromium path.
On Aurora 5.1.5 the system WebView can load CryptoPro even for an ordinary
HTTPS URL. In a sandbox without PublicDir, CSP's default attempt to create
`~/Public/.config` aborted the host (signal 6). An independent HTTPS probe
reproduced this with both the default and BuiltIn provider settings; using
the private storage path returned HTTP 200 without changing the provider,
granting access to Public, or overriding certificate verification.

The launch profile reports `webview=aurora` for the inherited Qt channel.
In ui.log, `aurora-webview:` start, finish, error and first-frame events include
only the view ID, numeric status/error or frame dimensions. A successful load
does not by itself prove that the page's application logic completed.

For one local diagnostic run put an empty `webview-trace-once` in the Qt
application's `QStandardPaths::CacheLocation` (on .50 this was the package
cache root, not its `cache/` subdirectory). It is consumed at startup. The
extra WebView diagnostics report dimensions, presence of pixel variation,
visual callbacks, arity and JS execution status, not page text, script bodies,
arguments or URLs. A one-shot check of a script-enabled document reports
five flags: load complete, nonempty body structure, scripts present, nonzero
viewport width and height. Do not equate any of these flags with visibility.

### Paired navigation diagnostics (both providers)

For an explicit local A/B test, create `webview-compare-once` under the
runtime's cache root (`$XDG_CACHE_HOME/pengudroid`, not the Qt marker
location) before each launch. Use the same fresh 32 random bytes encoded as
64 hex characters, no newline, mode 0600, for just that pair. The file is
consumed at startup. Discard any copy of the value after the comparison.
This mode prepares Android Chromium eagerly instead of lazily; do not use
it for startup timings. It does not replace the application's WebViewClient.

`web-compare:` records at most eight `loadUrl` requests over three minutes.
Origin and encoded path are represented by pair-specific HMAC tags; query
and fragment report presence only. During the first 11 seconds the probe
samples `getUrl`, `getOriginalUrl`, progress and, if JS is enabled, numeric
metrics at about 3 and 11 seconds: Navigation Timing redirect count, ready,
UA markers (wv, Aurora, Android), CSS viewport width/height, device pixel
ratio, script and stylesheet counts, prefers-dark. A zero count can hide
cross-origin redirects, and polling may miss short-lived URLs. Matching
tags do not imply matching parameters, session, response body or page state.

## Browser lifetime

`WebEngineHost` owns the persistent guest connection. The first page or cookie
operation starts the helper over a second socketpair. The helper uses
`QQuickRenderControl` and an offscreen GL framebuffer, not a second application
window. The parent forwards complete packets, including frames, so a stopped
helper cannot leave part of a frame on the guest connection. The ordinary Qt
host, ART and unrelated apps are not part of the helper's process group.

`destroy()` releases a session immediately. A detached View, or a previously
displayed View hidden in the foreground window, has a short grace period for
transitions and reparenting. Initial hidden loads can still complete visual
callbacks. Loss of Qt focus stops captures, not the browser session. Once the
last session is released the host closes the helper channel after an idle
delay and reaps its child. A hung helper has a bounded shutdown deadline.
`ui.log` records session counts and engine start/stop, without page addresses.

A cached View shown after eviction gets a fresh session ID and reloads its
last explicit GET or inline HTML. No input, POST, evaluated script or redirect
is replayed by the adapter. In-memory history, JS state and unsaved form data
are not preserved by eviction. Do not equate loss of a session with clearing
the persistent browser profile.

## Rendering and IPC

* Positive big-endian int32 length: up to 4 MiB UTF-8 JSON with view ID and
  operation. Negative length: that many RGBA bytes (absolute value), preceded
  by three big-endian int32s: view ID, width and height. Zero is invalid.
  ID 0 is reserved for the app's cookie jar.
* The Qt object is offscreen. Each WebView is drawn as a Bitmap by the Android
  Canvas, so the Android view hierarchy owns cropping, scrolling of the parent,
  transforms and overlays. Press/move/release/cancel use WebView-local coordinates.
  This first end-to-end implementation uses readback, not the standalone
  [gralloc transport experiment](../../tools/diagnostics/aurora-webview-probe/).
  It caps frames at 1024 pixels on the long side and roughly 10 fps. One frame
  per view may be outstanding. Identical images are suppressed before conversion
  and transmission; polling backs off to 2 Hz on a static page. Ordinary
  capture stops when the guest is hidden or the Qt application loses focus.
  The provider sets `setWillNotDraw(false)` at initialization. Otherwise
  WebView's ViewGroup parent can skip onDraw despite direct calls to draw()
  succeeding in a test. The fixture samples through the parent layout.
* `onPageCommitVisible` and `postVisualStateCallback` must not wait for
  `onDraw`: a client can intentionally hide its View until the callback.
  A per-view serial requests a new capture even when the View is hidden,
  provided the app is in the foreground and the View has a size. The host
  reports the serial after sending the corresponding pixels, or after verifying
  they match the previous image. ART posts updates and callbacks in that order
  to the View's looper. The caller's long request ID never crosses QML.
* Up to four views; CEF preferences are application-wide. The bridge rejects a
  conflicting JavaScript policy on load. The app must enable JavaScript via
  WebSettings. The settings adapter also stores compatibility properties which
  are not all implemented by the engine.
* The mobile UA uses the reduced Android WebView platform (`Android 10; K; wv`)
  and `Version/4.0` with the host's actual Chromium version from CEF, not
  the version of the separately packaged Android provider. Older Qt hosts
  without version reporting use `126.0.0.0`. `WebSettings.getDefaultUserAgent`,
  the initial per-view setting and the browser use the same string. An app's
  own UA overrides it until reset with `null` or an empty string. This does not
  emulate Android client hints, JS APIs or browser storage.
* Tested: loadDataWithBaseURL with a null base, title/page-finished callbacks,
  evaluateJavascript, annotated JS calls, Android touch dispatch and drawing.
  HTTP(S) URL navigation and basic settings are wired, but arbitrary sites,
  redirects, network security configuration parity, keyboard/IME, permissions,
  popups, downloads, file pickers, WebRTC and authentication are not validated.
  Non-null HTTP(S) base URLs for HTML set a base element, **not** an equivalent
  security origin. Do not rely on this for origin-sensitive content. File and
  content URLs, custom headers, POST, private browsing and full history are not
  supported. History actions depend on the device API.
* Only public non-static methods explicitly annotated with JavascriptInterface
  are considered. Void calls use JSON messages on a per-view bridge thread.
  The optional 5.2 JavaScriptHandler implements simple synchronous returns
  (String, boolean, int, double) with a 500 ms wait; 5.1 exposes only the
  asynchronous subset. `evaluateJavascript` passes commands directly to
  the system browser and JSON-encodes the result in Qt; the page need not
  support a second eval. No general Java object serialization or overload
  resolution. Never register privileged interfaces in a view with untrusted
  content. The bridge does not add origin authentication.
* Aurora's CookieManager is connected lazily. URL lookup and deletion requests
  go to the sandbox's own jar, with bounded waits because an empty lookup can
  generate no signal. Native insertion, session-only deletion and per-view
  third-party policy are not implemented. Test of the native Qt cookie API
  is separate from the Android fixture. Use the Android Chromium backend
  for sites depending on these contracts.

## Reproduce the offline Android test

Build [the Activity](../../fixtures/webview/aurora/) with a JDK, Android platform
jar (SDK 34 used), D8, aapt2, apksigner and a development signing key:

    ANDROID_JAR=… R8_JAR=… fixtures/webview/aurora/build.sh

Package target/webview-aurora/apk/WebTest.apk with the alternate host, keeping
network permissions off. Sign/validate the Aurora RPM, install it under a new
test ID and launch via RuntimeManager. Copy just that session's launch log.
Check via the following commands (sync refers to the OS WebView capability,
not the CPU architecture):

    python3 fixtures/webview/aurora/check.py armv7.log
    python3 fixtures/webview/aurora/check.py --sync arm64.log

For the lifecycle check combine only the current run's `ui.log` and the
Android launch log (in that order) and use `--lifecycle`. The fixture hides
the View for six seconds, shows it again, samples the newly loaded document
and calls `destroy()` while leaving the Activity alive. Expect two distinct
engine starts and matching stops. Also verify in `/proc` that the engine
and its children disappear, not merely that the Activity loses focus.
Engine PIDs in `ui.log` are local to the sandbox PID namespace.

On both R570E (.50, ARMv7, 5.1) and Dialog-S (.110, AArch64, 5.2) the
independent Activity got 42 from JS, the unannotated method was undefined,
a timed Android MotionEvent tap called Java with "tap", a sampled pixel
changed from blue to green and JS returned 43. The optional Java method
returned 45 on .110; .50 used the async-only path. The current fixture also
requires the commit callback followed by a visual-state callback with the
original 64-bit request ID (4294967297) on an unchanged page. This tests the real
Android API rather than a host-only QML page. It does not test MAX login.
