# Popup anchor fixture

Build with `ANDROID_JAR=/path/to/android.jar R8_JAR=/path/to/r8.jar sh build.sh`
(and set `AAPT2` if it isn't on PATH). Launch `build/PopupAnchorProbe.apk`
with the Aurora Qt host. No input, network, or existing guest data is needed.

The activity opens an offset popup and places a marker in a separate full-screen
panel using the screen coordinates of a child in the popup. It then moves the
popup and repeats the check. The guest log should contain
`PopupAnchorProbe: initial PASS` and `PopupAnchorProbe: moved PASS`.
Before the fix, the marker lacks the popup's offset and both cases fail.
