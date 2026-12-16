# Software window and modal input probe (ARMv7)

Build with `ANDROID_JAR`, `R8_JAR`, `JAVA`, `JAVAC` and `AAPT2` as for
`../media-route`; `CC` defaults to `arm-linux-gnueabihf-gcc`. Run
`./build.sh`. This is a PenguDroid fixture, not a standalone Android app:
the native library resolves the NDK functions from the preloaded shim.
In an Aurora test package include the generated `libwindowprobe.so` in
the provisioned native library directory as well as the test APK.

The activity shows a type-99 viewer, posts 24 synthetic 720×1280 YV12
buffers with four cycling BT.601 color patterns to its SurfaceView, then adds a type-2 dialog. Tap the button or set
`PENGUDROID_SYNTH_CLICK=360,720@7500` for a 720×1440 host. Look for:

- `WindowProbe: POST PASS` **and** `[blast] YV12 direct import #1` (or
  `[blast] video: first software frame submitted` for memfd) with a 720×1280
  crop. A successful post alone does not prove delivery.
- With `PENGUDROID_TRACE_VIDEO=1`, 24 imports. The first frame shows white
  and red above blue and green. XOR the quadrant index with `frame & 3`
  for subsequent frames; cached textures should show fresh pixels.
- With `PENGUDROID_QT_DISABLE_YV12=1` on the Qt host, expect one rejection
  followed by a switch to SHM, still showing the same patterns.
- `keyboard_root selected ... type=2 index=2 among 3`, then
  `WindowProbe: DIALOG PASS` and removal of the dialog, not the viewer.

No codec, network, chat or personal data is needed. This tests the output
path and input routing, not playback performance or audio synchronization.
