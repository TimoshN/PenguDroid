# PenguDroid Camera2 probes

A test RPM can opt into discovery, preview, JPEG stills, or video messages:

```sh
bash tools/build-aurora-qt-host.sh --release N --camera2-photo
```

The builder puts the selected switch in the signed desktop `Exec` and requests
Aurora's `Camera` permission for that test RPM. The selected profile is the
opt-in; there is no additional startup dialog in the Qt host. Regular RPMs
do not enable Camera2 preview or still capture.

These profiles enumerate Aurora's built-in StreamCamera modes without opening a
camera. They publish an in-process Java `media.camera` for Camera2 without a
separate AOSP `cameraserver`. An existing cached service is not replaced;
package-manager feature flags are unchanged. This path does not rely on a
MAX-specific attachment adapter.

- **`--camera2-discovery`:** Camera2 can list IDs and read characteristics.
  Opens are denied.
- **`--camera2-preview`:** While the host is in the foreground, `connectDevice` can provide
  one physical camera for a repeating preview request on a PRIVATE display
  surface. A JPEG/YUV ImageReader can be registered but stays idle.
- **`--camera2-photo`:** The guest also accepts a non-repeating still request
  to a configured JPEG ImageReader.
  It encodes one frame in memory, applies the requested JPEG quality and EXIF
  orientation, and queues the JPEG with the same timestamp as its capture
  result. The app decides what to do with the delivered image; PenguDroid
  doesn't create an attachment or send it.
- **`--camera2-video` (AArch64 or ARMv7 with recording plugins):** The RPM
  also requests microphone access. ARMv7 needs the [updated Codec2 store
  and AVC/AAC encoders](../../docs/PACKAGER.md#armv7-multimedia); if either
  encoder fails to register, the guest retains only photo and preview.
  The guest exposes the physical modes as AVC/AAC camcorder profiles. An app
  such as MAX can render its PRIVATE camera stream to a MediaCodec input
  surface and mux the resulting video and captured audio itself. With a
  foreground video grant the Camera2 device reports the legacy hardware
  level so CameraX uses its compatible `TextureView` preview, which follows
  the app's clipping and layout. The legacy Camera1 API remains disabled.

For a one-launch timing comparison, create an empty `camera-profile-once`
in the Qt host's cache directory while the app is closed, then launch it
from the icon. Only a preview-capable profile consumes this file. Tap
**Начать тест** to drain the front camera through the normal foreground
broker for ten seconds before ART starts, or **Пропустить** to skip this step.
The probe does not open a microphone or save images. Leaving the foreground
revokes its socket. After startup, record a front-camera clip in the same
light. In `ui.log`, compare `camera-profile phase=baseline` and `phase=guest`
at identical modes. For each roughly two-second interval, `in` counts
driver callbacks before mapping, `packed` and `failed` describe conversion,
`replaced` counts discarded frames in the single-slot mailbox, and `out`
counts broker reads, **not** guest presentations. Counts can straddle
adjacent windows; exclude startup and partial final windows for steady FPS.
`pack_ms` and `wait_ms` are averages per packed frame and successful read.
Correlate `mono_ms` (end of window) with the output of
`python3 tools/diagnostics/aurora-camera-load.py HOST_PACKAGE ANDROID_PACKAGE`
running on the device as the app user. The latter reports CPU per process
and thread group, and device-wide GPU counters if exposed by MTK GED.
A callback interval includes driver and host scheduling, not just exposure.

The guest starts StreamCamera only when it needs a frame, not during discovery
or `connectDevice`. Camera frames travel over an anonymous socketpair. The
launcher enables the hosted `TextureView` import for the authorized ART
process so its renderer samples the CPU-written preview buffers, rather than
allocating an empty EGL texture. Preview frames go directly into RGBA
ImageWriter buffers; their BufferQueue transform carries rotation and
mirroring separately from the I420 pixels and JPEG orientation.

Frame production and ImageWriter release callbacks share a dedicated camera
looper. At most two preview buffers are outstanding; when both are busy the
worker resumes on the next release rather than polling the UI looper. A
cancelled request is rechecked before it can pull another camera frame.
The preview uses the packaged libyuv I420ToABGR (RGBA bytes on little-endian
ARM) when present and retains the scalar fallback. The JPEG path is separate.

For an offline queue check, compile `tools/diagnostics/CameraQueueProbe.java`
with `PreviewSlots.java` and D8. Run the read-only jar in standalone ART with
`PENGUDROID_PROBE_MAIN_THREAD=1` and main class
`org.pengudroid.runtime.CameraQueueProbe`. It connects an ImageWriter to
an ImageReader, not to the physical camera. The check requires all 24
synthetic frames to return while the main thread is blocked, including a
period with exhausted producer credits.
Direct Camera2 encoder outputs, image analysis, torch, capture bursts and
shared camera sessions are not implemented.

On early Qt launches, the inherited window socket initially carries only a
[window-ready record](../../docs/AURORA_QT_HOST.md#early-art-startup-on-phones).
An explicit preview-capable profile with a valid inventory gets a broker
independently of initial focus. ART consumes exactly the startup record,
restores blocking I/O and hands the same socket to Camera2 only if granted.
Other profiles close it after startup. The serial launch path still passes
a separate preview descriptor. In both paths the broker begins with capture
disabled, uses the host's current exposure state and tracks subsequent changes.
A delayed activation doesn't require a new socket or an app restart.

The granted socket is good for one launch. Losing focus stops physical
acquisition even if the guest never requests another frame. If the window
remains visible, the host may answer START or NEXT with FOCUS_PAUSED (13).
The Camera2 worker keeps the same repeating request and checks RESUME (14)
every 100 ms for up to 10 seconds. Only the broker can reopen the same mode,
and only after focus returns with no intervening hide. Focus alone never
opens a camera. Cancellation, STOP, an expired retry or hiding the guest
invalidates the retry. A hidden window cannot start capture. After SUSPENDED
(11) the app must explicitly start a new session. Still shots are not retried.
A broken transport still requires a relaunch. No public socket listens for
camera clients. Update the host and guest together.

For underexposed sources set `PENGUDROID_CAMERA_SHADOWS` in the app prefix's
`pengudroid.env` and restart the app. The setting affects the preview luma
before RGBA conversion, both for local display and for video sinks using
that preview. It is a software curve, not a sensor exposure setting.

- `auto` meters the 60th percentile of a sparse grid in the central two
  thirds of each frame. Dark scenes can receive a stronger lift than the
  fixed mode. Gain changes are smoothed, with faster recovery in brighter
  light. Levels at or below 16 and at or above 208 are unchanged. Only the
  gain and time of the previous frame are retained for metering.
- `1..100` selects a fixed strength, as in r36.
- `0`, unset or invalid values disable correction (default).

Neither mode changes chroma or the original I420 data used for stills.
Correction can make sensor noise more visible; it cannot recover clipped data.

The APK shares the guest process: the grant is to the whole hosted app, not a
security boundary against its in-process code. The service does not save or log image contents. In the logs, `first physical
frame queued to Android Surface` confirms preview production; `queued JPEG to
Android ImageReader` confirms that the still buffer was submitted. An app's
own capture callback is needed to verify consumption.

Rebuild the embedded DEX with a JDK and Android SDK:

```sh
ANDROID_JAR="$ANDROID_HOME/platforms/android-35/android.jar" \
R8_JAR="$ANDROID_HOME/build-tools/34.0.0/lib/d8.jar" runtime/camera/build.sh
```
