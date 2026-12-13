# PenguDroid Camera2 probes

A test RPM can opt into discovery, preview, or JPEG stills:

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
- **`--camera2-preview`:** For a foreground launch, `connectDevice` can provide
  one physical camera for a repeating preview request on a PRIVATE display
  surface. A JPEG/YUV ImageReader can be registered but stays idle.
- **`--camera2-photo`:** The guest also accepts a non-repeating still request
  to a configured JPEG ImageReader.
  It encodes one frame in memory, applies the requested JPEG quality and EXIF
  orientation, and queues the JPEG with the same timestamp as its capture
  result. The app decides what to do with the delivered image; PenguDroid
  doesn't create an attachment or send it.

The guest starts StreamCamera only when it needs a frame, not during discovery
or `connectDevice`. Camera frames travel over an anonymous socketpair. The
launcher enables the hosted `TextureView` import for the authorized ART
process so its renderer samples the CPU-written preview buffers, rather than
allocating an empty EGL texture. Preview frames go directly into RGBA
ImageWriter buffers; their BufferQueue transform carries rotation and
mirroring separately from the I420 pixels and JPEG orientation.
Recording, image analysis, torch, capture bursts and shared camera sessions
are not implemented.

The inherited socket is a one-launch grant; the host shuts it down on leaving
the foreground, hiding the guest surface, losing the runtime connection, or
exiting. Relaunch to grant again. No public socket listens for camera clients.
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
