# Offline Aurora WebView probe

A standalone Qt Quick application, not an Android WebView provider. No APK or
MAX profile. The upper half is a native WebView and the lower half a live
ShaderEffectSource of the same item. The app samples only its own scene and
exits after 25 seconds. It saves no screenshots. The cookie test requires
Aurora's Internet permission for a short-lived 127.0.0.1 HTTP origin; it does
not contact remote sites. Use only a dedicated test package and profile.

Build probe.pro in the Aurora SDK with qmake and make. Set the qmake variable
WEBVIEW_HEADERS to a directory containing the public webenginecontext.h and
ieglcontextdelegate.h. For this test both targets used the two declarations
from the 5.1.3.85 SDK (the 5.2 target only had the runtime libraries). Link to
each target's own libaurorawebview and libcef. Stage the resulting binary in
/usr/bin, probe.desktop in /usr/share/applications under the target name,
and matching icons. Sign and validate a regular RPM for the corresponding
architecture. Launch via RuntimeManager, with the screen unlocked for
reproducible timing. Read only the test app's log:

    ~/.cache/io.github.denizomer10/PenguWebProbe/probe.log

## Extended test (0.1-11)

- A second instance of the same signed executable receives a gralloc buffer's
  descriptors via SCM_RIGHTS over a private Unix socketpair. The parent sends
  the handle metadata once, then a one-byte notification after each GPU copy.
  It waits for the child's colour report before reuse. The producer uses the Qt
  host's gralloc importer and copies the 256×256 ShaderEffectSource texture
  into the shared EGL image on the render thread. The receiver imports it in
  its own offscreen GL context, reads the centre pixel, and acknowledges via
  stdout. No CPU lock on the graphics buffer is required. grabToImage is a
  separate control measurement, not the transport. This tests one shared
  buffer with glFinish, not a production ring, throughput or zero-copy.
- A timed Qt press/release on the replica passes through MouseArea and
  WebView TouchInput, not JS click(). The expected page reports touchstart
  on the button and a trusted click. The three centre samples should be blue
  (#2156ad), green (#14b86a) after JSON exchange, then yellow (#ecad13).
- The optional sync.qml component uses the QML JavaScriptHandler extension.
  If supported, JS calls executeNative('probeSync','41') and must receive 42
  from a fixed C++ function before returning. This is not a call into ART.
- The local HTTP response sets a synthetic HttpOnly cookie. JS writes a
  separate cookie, and fetch requests the test URL again. The test compares
  the server, document.cookie and CookieManager views, then requests deletion
  of only those two names. A second HTTP request checks deletion independently:
  an empty query need not trigger a CookieManager signal. Only after that
  check does the server expire both test cookies with Max-Age=0. The checker
  does not accept this cleanup as evidence of native deletion. Cookie values
  from the profile are not logged.

Copy the complete log after exit, including the consumer exit status. Check
with `python3 check.py probe.log`. Use `--skip-cookies` to check just graphics,
input and JS when the loopback origin is unavailable. Check the timestamp:
a pending Aurora permission prompt leaves the *previous* log untouched.

## ARMv7 cookie retest (0.1-10 and 0.1-11)

On .50 (ru.auroraos.webview 1.153.2), the first online run delivered both
cookies to the server and hid HttpOnly from JS. However, with an eager QML
Connections target, retrieveUrlCookies and deleteCookies returned false.
In 0.1-11 the Connections target stays null until the inline page and graphics
checks have finished and the loopback origin is ready. Both launches passed:
one cookie without HttpOnly, two with it, two deletion callbacks and no
cookies in either JS or the follow-up HTTP request before server cleanup.
Use lazy access on this release. These observations do not test site login,
persistence across launches, or setting arbitrary cookies via Android JNI.
0.1-11 was also built for AArch64; the device result on .110 below is 0.1-9.

## Device results for 0.1-9

On both .50 (ARMv7) and .110 (AArch64), the independent GL consumer saw the
three expected colours in order, and exited with status 0. Two descriptors
were passed on .50 and three on .110. The translated tap produced a DOM
touchstart and a trusted click at (180,180) and (180,205), respectively.
The input was generated inside the Qt window, not by a physical finger.
The JSON round trip worked on both; only .110 exposed the synchronous
extension and returned 42 directly to JS.

On .110 the server received both test cookies, JS saw only pd_js, and
CookieManager returned one or two according to includeHttpOnly. Both delete
callbacks reported one deletion, and the next request contained neither
cookie. On .50 the audb permission worker timed out. The 0.1-9 ARMv7 RPM
had an empty Permissions= line instead of Internet; check with --skip-cookies.
The localhost listener failing in that configuration is expected, not a
cookie compatibility result. No app login or real Android provider was tested.

## Results for 0.1-3

Physical ARMv7 (.50, ru.auroraos.webview 1.153.2) and AArch64 (.110, 1.239.2)
both had CEF 126.0.6478.183. Both produced the following results:

- loadHtml, inline script, JavaScriptString at ON_MAIN_FRAME_DOCUMENT_AVAILABLE,
  and runJavaScript callback worked (page 40 + 2 = 42; injected value 37).
- The page called sendAsyncMessage. With a JS object the name arrived but
  the QML payload was undefined. With JSON.stringify the host received
  request 7 with value 41. The host called a fixed page function through
  runJavaScript, and received the page's Promise acknowledgement for 7 / 42.
  The separate QML sendAsyncMessage test did not trigger the page's
  window.recvAsyncMessage hook. Do not rely on that return path.
- Initial samples: direct=#2156ad texture=#2156ad. After the response:
  direct=#14b86a texture=#14b86a. This tests live Qt compositing, **not**
  cross-process graphics buffers, input routing or a zero-copy Android View.
- executeNative was visible only on .110; no synchronous native calls tested.
  WebAssembly, WebSocket and RTCPeerConnection were present as JS globals.
  No network, media session, cookies, site login or AndroidX compatibility
  was tested.

The injected script is deliberately limited to a fixed local document. Never
expose arbitrary native operations to untrusted pages. An Android bridge
would have to enforce origin, frame, document lifetime and object boundaries,
and asynchronous JSON is not a substitute for synchronous Java return values.
