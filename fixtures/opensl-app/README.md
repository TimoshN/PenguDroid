# opensl-app fixture

End-to-end check of the OpenSL ES **buffer-queue player** implemented in
`pengudroid-shim`.

The app is compiled against the **canonical Khronos/AOSP OpenSL ES headers**
vendored under `SLES/` (plus the AOSP `jni.h` that `OpenSLES_Android.h` includes)
and linked directly against `libpengudroid_shim.so`. That matters: because it
uses the real headers, the shim's hand-written `#[repr(C)]` vtables
(`SLObjectItf_`, `SLEngineItf_`, `SLPlayItf_`, `SLAndroidSimpleBufferQueueItf_`)
are checked against the actual ABI rather than against a mirrored guess.

The test runs both standard and Android simple buffer queues. It checks
the volume interface, primes the stopped player with silence, then starts
playback. No callback may run synchronously during priming. At least four
successive completions must refill the queue and advance the playback clock.

```sh
./run-test.sh
```

The shim tries PulseAudio, then `pw-cat` or `aplay`. Completion is paced
even when the sink is unavailable, so this is not a test of audible output.

## Timing regression

Run `./run-cadence.sh` (optionally with `SHIM_DIR` pointing to the release
build). This uses a private fake libpulse-simple that blocks for 80 ms
every eighth write. The AAudio test checks for gaps and bursts in a 10 ms
callback stream. The OpenSL test adds 2 ms of work per refill and compares
100 completions with wall time. Neither test sends audio to the speakers.

## Header provenance

`SLES/OpenSLES.h`, `SLES/OpenSLES_Platform.h`, `SLES/OpenSLES_Android.h`,
`SLES/OpenSLES_AndroidConfiguration.h`, `SLES/OpenSLES_AndroidMetadata.h` and
`jni.h` are the upstream Khronos/AOSP headers, licensed Apache-2.0
(`Copyright (C) The Android Open Source Project`). They are vendored unchanged so
the fixture builds offline.
