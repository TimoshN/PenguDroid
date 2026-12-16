# MediaCodec AVC → SurfaceView

Build with `ANDROID_JAR`, `R8_JAR`, `JAVA`, `JAVAC` and `AAPT2` as for
`../media-route`; set `FFMPEG` to a host ffmpeg with libx264 if needed.
Run `./build.sh` and package `build/AvcSurface.apk` with the Qt host,
ARMv7 player runtime and `--media-codec2`. No camera, microphone, network or
storage permission is required.

The fixture feeds 24 synthetic 720×1280 AVC access units with SPS/PPS in
`csd-0` and `csd-1` only. It also checks AAC discovery. Look for:

- `AvcSurface: video=c2.android.avc.decoder audio=c2.android.aac.decoder`;
- `[avc-streamcamera] decoder opened (720x1280)`, no software fallback;
- `[blast] YV12 direct import #1` and `AvcSurface: sent=25 rendered=24 eos=true`
  (the last input is EOS), then `AvcSurface: PASS`.

The app checks output timestamps, not display timing. It deliberately slows
output to observe four alternating quadrant patterns. In reading order the
first frame is white/red/blue/green; XOR the quadrant with `frame & 3`
on subsequent frames. The fixture does not test AAC playback or measure FPS.
