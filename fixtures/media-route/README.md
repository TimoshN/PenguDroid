# Media route and touch regression

Build with `ANDROID_JAR`, `R8_JAR` and the Android build tools as in
`fixtures/popup-anchor`. Launch `build/MediaRouteProbe.apk` in the Qt host
with the ART backend. Tap once, hold for a second, then tap again.

Expect `MediaRouteProbe: TAP PASS`, `LONG`, `TAP PASS` in order. The first
tap constructs the framework MediaRouter. A null Wi-Fi display status
breaks this step even when the only route is local. No account, media
file, network access or external display is needed.
