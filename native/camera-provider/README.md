# PenguDroid AIDL camera HAL

This library implements the stable AOSP
`android.hardware.camera.provider.ICameraProvider` V3 interface with generated
NDK Binder bindings. It takes an inventory of already implemented
`ICameraDevice` binders, enumerates fixed built-in cameras, and resolves exact
device names without opening them. No vendor tags, torch, hotplug, or
concurrent capture are advertised. No device binders are fabricated when the
inventory is empty.

The separate device library implements `ICameraDevice` and
`ICameraDeviceSession` V3 for one fixed mode. Supply an authorized
[`FrameSource`](camera_device.h) that returns tightly packed I420 frames with
capture timestamps. A session can send those frames to one gralloc
`YCBCR_420_888` stream, one JPEG BLOB stream, or both. It uses inline camera
metadata, caches imported gralloc buffers by stream and buffer ID, and
returns shutter and buffer status callbacks from a capture worker. Close and
flush drain the queue, return unfilled buffers as errors, and stop the source.

This subset does not support opaque/PRIVATE streams, camera controls,
high-speed capture, or offline/reprocessing sessions. It does not claim
Android's `BACKWARD_COMPATIBLE` capability; YUV I/O is not a claim that
CameraX preview works.

## Build and contract tests

Place this directory under a configured AOSP tree with the frozen camera
provider and device V3 modules (e.g. `external/pengudroid-camera-provider`).
After `lunch`, build with `m libpengudroid_camera_provider`. Run
`atest --host pengudroid_camera_provider_test`, or run
`atest pengudroid_camera_provider_test` on an Android build/device. The test
includes a local Binder proxy/stub round trip; it does not start
`cameraserver` or access a camera.

Build the device library with `m libpengudroid_camera_device` and run
`atest pengudroid_camera_device_test` on an Android device with gralloc.
The test creates the provider from a socketpair with a test broker, submits
YUV/JPEG requests over local Binder, checks buffer contents and the JPEG
footer, and exercises cache reuse, capture failure, flush, and reopen.

## Aurora StreamCamera source

The host broker loads `libstreamcamera-compat.so.0` on Aurora. It enumerates
one real rear and one real front mode when available (prefers VGA); it never
opens a camera for discovery and excludes the screen-capture source. For each
mapped frame it copies the Y/U/V planes to tightly packed I420, handling
padding and interleaved chroma, and releases the vendor buffers before
transport. It keeps only the latest frame and timestamps it at host delivery
on the monotonic clock, not with a converted vendor sensor timestamp.

Build the host on Aurora or using its SDK and run the explicit diagnostic:

```sh
sh tools/diagnostics/build-camera-hal-bridge.sh
target/camera-hal/pengudroid-streamcamera-host --probe rear  # or --probe front
```

The diagnostic opens the requested physical camera, checks three frames over
the broker transport, and prints sizes, not pixels. It needs the Aurora
session's camera permission. On a development machine,
`sh tools/diagnostics/test-camera-hal-bridge.sh` exercises both facings,
strided NV12 byte conversion, partial socket writes, teardown, and a real
inherited descriptor across exec using a test StreamCamera shared library.

On Android, build `m libpengudroid_camera_streamcamera` and call
[`createStreamCameraProvider(connectedFd)`](camera_streamcamera.h). A trusted
launcher must create an anonymous `socketpair(AF_UNIX, SOCK_STREAM, ...)`,
pass one endpoint to the Aurora broker as `--serve-fd FD`, and pass only the
other endpoint to the HAL process. Both ends take ownership. The provider
uses the reported modes for camera metadata and the frame source. There is no
path-based listener, and the launcher must not pass the fd to APKs. Grant it
only after host consent and revoke it when the authorized guest leaves the
foreground or exits. The broker stops on explicit stop, disconnect, transport
error, or two seconds without a frame request.

## What is not wired up yet

There is no automatic launcher, camera grant UI, or service registration in
PenguDroid. The bridge is not in the default Aurora RPM. To expose it to
Camera2, PenguDroid still needs:

1. A trusted host lifecycle/permission integration and a guest
   `cameraserver` path, including Binder object/callback transport and service
   discovery of `android.hardware.camera.provider.ICameraProvider/internal/0`.
   Do not declare the instance until discovery and startup work.
2. Verify the physical StreamCamera modes, orientation, and pixels on a phone,
   and verify the gralloc importer with PenguDroid's guest buffer handles.
3. Test an independent Camera2 APK, and support PRIVATE preview buffers
   before switching off the MAX-specific photo adapter.
