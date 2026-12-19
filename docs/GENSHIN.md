# Genshin Impact: where the target stands

**Current evidence — 2026-11-15:** Genshin Impact 7.2.0 reaches in-world gameplay on an NVIDIA RTX 3080 Founders Edition and Intel Core i3-12100F using the ARM64 Digitalis bridge. See the [gameplay screenshot](screenshots/genshin-impact-7.2.0-rtx3080.png) and the [README](../README.md) for the release path. The checklist below is the historical engineering plan; its “missing” and “not yet run” labels describe the earlier investigation, not the current demonstrated gameplay. General compatibility and performance remain hardware/version dependent.

**Aurora test — 2026-12-18:** The ARM64 Genshin 7.3.0 XAPK (version code 1278)
was packaged and installed on a KVADRA_T running Aurora 5.2.1.200. The three
original APKs were carried unchanged and ART loaded the base plus the
`AssetBundles` and `config.arm64_v8a` splits. Android bound the application and
entered `MainActivity` startup, but the native process aborted with an uncaught
`Poco::SystemException` before the first guest frame. The abort backtrace
identified Poco's static mutex constructor in `libyuanshen.so`. On the Aurora
SDK's glibc, explicitly setting `PTHREAD_MUTEX_NORMAL` stores a private
no-elision bit (`0x200`); round-tripping the raw integer as a public mutex
kind failed in the shim. The shim now uses `pthread_mutexattr_gettype` to
recover the public type and propagates pthread errors directly, not stale
`errno`. The constructor's sequence reproduces the failure with the old shim
and succeeds with the fixed one under AArch64 QEMU. On the same KVADRA_T,
Genshin then completed `MainActivity.onCreate`, resumed and presented its
first guest frame without the Poco exception. The next failure in `UnityMain`
was a null handle passed to glibc's `_dl_close`, which dereferenced it. The
shim now returns Android's `dlclose`/`dlerror` failure instead. With the new
shim installed as RPM `1278-4`, the same device rendered the Genshin splash
screen and opened the HoYoverse login activity. The base APK and both
installed split APKs retained their original hashes. Account authentication
and in-world gameplay on Aurora have not been verified.

The apparent freeze at the dimmed title screen was not another process exit.
The login activity received input but its HWUI framebuffer contained only the
horizontal dividers before Qt import. Shared-memory presentation, forced
traversal and vsync changes, HWUI full updates, and a software layer inside
HWUI did not restore the form. Drawing the whole secondary window with the
software Canvas exposed a separate format mismatch: Android passed logical
`PixelFormat.TRANSLUCENT` (`-3`) to BLAST. The unsigned wire representation
also set the native-buffer flag, so the daemon waited for a nonexistent
second packet. Normalizing only the allocated handle enabled transport but
left Canvas with the wrong buffer format. Resolving the format to RGBA8888 at
BLAST update as well enabled drawing and transport. Diagnostic RPM `1278-8`
with `PENGUDROID_SECONDARY_VIEW_SOFTWARE=window` displayed the complete
HoYoverse login form on the KVADRA_T; Unity's main window still used its
GPU renderer. The original HWUI drawing fault is not fixed, and the software
window mode is opt-in.

The first software-window build lost input when Android destroyed its last
EGL window: the Qt root still received touches but the EGL-owned daemon
subscription had stopped. The hosted input pump now holds its own reference
to the root subscription until the pump exits. On the KVADRA_T, RPM `1278-9`
dispatched taps to the software login window after that EGL destruction, and
focusing the fields opened the Aurora keyboard.

Closing the registration WebView exposed a separate lifecycle bug: Android
reported the previous activity resumed, but its existing `ViewRootImpl`
stayed stopped. The hosted resume path now calls `setWindowStopped(false)`
only on that activity's decor root. On RPM `1278-10`, opening and closing
registration restored a visible login frame and dispatched touches to it
again. The registration page displayed content despite logged Chromium
shader compilation errors; no account was created during the test.

A later crash reproduced without any touches on RPM `1278-10`. The native
stack showed the system BoringSSL `OPENSSL_realloc` called by the game's
`libMiHoYoMTRSDK.so` through its `CRYPTO_realloc` relocation, followed by glibc
`free(): invalid pointer` and `SIGABRT`. The SDK defines its own OpenSSL
allocation functions. The Android loader shim now prefers private symbols for
that DSO in the app's native-library directory. An ARM64 QEMU probe using the
actual SDK and system crypto DSOs reproduced the abort before the change and
grew and freed the SDK hash table afterwards without the wrong binding. A
signed in-place update to `1278-11` on the KVADRA_T launched normally and the
Android guest was still running after more than three minutes, including real
touches; the three original APKs were unchanged. This check did not establish
whether the resource download completed or gameplay worked.

The resource download subsequently stalled with two open `AssetBundles`
`.blk.*.tmp` files unchanged and unread data queued on two established TCP
sockets. Diagnostic RPM `1278-13` sampled `DownloadWebProc` and
`DownloadManager` in the guest: both the working phase and the last samples
before the stall showed `libyuanshen.so+0x44e5e00` calling
`pthread_cond_timedwait`. After files stopped growing, the three threads and
the sampler itself were in a kernel futex wait; no later native frame chain
was captured. Restarting resumed from completed blocks, but the reason the
workers stop consuming data is still unknown.

The follow-up `1278-14`/`1278-15` condition-variable probe narrowed it down.
The host condition variables were correctly initialized with `CLOCK_MONOTONIC`
and ordinary timeouts returned before the stall. In the stall, the manager and
one worker were both in an untimed `FUTEX_WAIT_PRIVATE` on the same address,
not on either condition variable or its corresponding host mutex (both those
mutexes were unlocked). The address is `libyuanshen.so` BSS offset
`0x1605cb30`. The game's signal handler parks threads there until the resume
path sets the flag and calls `FUTEX_WAKE_PRIVATE`. The `1278-17`/`1278-18` probes observed all 25/26
requested threads parked; the SIGPWR sender was waiting on the Noelle GC
completion event (`libyuanshen.so+0x1625d594`). `Noelle Main` called the
Bionic `pthread_mutex_lock` shim and blocked in `dlsym(RTLD_NEXT, ...)` before
reaching the actual mutex. Its futex address matched glibc's dynamic-loader
lock (`_rtld_global+0xa88`). The lock holder was not identified. The shim now
caches the host pthread entry points in its constructor so the collector does
not enter the loader during a stop-the-world pause. The
[`pthread-loader-lock`](../fixtures/pthread-loader-lock/) fixture reproduced
the hang with the old shim on AArch64 and passed with the fixed shim on both
Aurora ARM SDKs under QEMU. The probes for `1278-17`/`1278-18` were enabled
only for those launches and the persistent Genshin profile was restored
byte-for-byte after each one. On `.119`, `1278-19` with ordinary launch options
wrote another 1.13 GB of complete blocks in under two minutes, then stalled
again. A second `1278-19` run with the gate probe reproduced the stall after
another 0.76 GB of complete blocks. The sender waited for Noelle with 28
threads parked. This time `Noelle Main` passed the host symbol lookup and
blocked in `host_mutex_parts` on the shim's own `HOST_MUTEXES` table lock.
The futex matches the address of that lock in the running shim, not the
loader or the guest mutex. The `1278-20` owner probe confirmed the cycle on
`.119`: IL2CPP Threadpool TID 423 held `HOST_MUTEXES` during a lookup and was
parked on the game's stop-the-world futex (`libyuanshen.so+0x1605cb30`).
`Noelle Main` (TID 172) waited on that exact table lock, while IL2CPP
Threadpool TID 435 waited for Noelle's completion event with 29 threads
parked. Two video threads and `UnityChoreographer` were also waiting for
the table lock. Resource writes stopped in the same interval.

The `1278-21` shim arms a guard when a guest registers a SIGPWR handler. It
blocks just SIGPWR around the internal mutex/condvar table critical sections
and restores that bit after unlocking. It does not suppress delivery, change
the caller's other signal bits or hold the mask while waiting on a guest
mutex or condition variable. Guests without a SIGPWR handler don't change
their signal masks. The AArch64 and ARMv7 SDK tests exercise pending signal
delivery, nested sections and preservation of pre-existing signal masks.
Installed in place on `.119` with the original APKs and profile unchanged,
`1278-21` activated the guard on a normal launch and wrote another 2.78 GB
of complete blocks in just over five minutes, past the previous observed
stall by both time and bytes. In the same launch the game later logged
`CheckAllFinish`; 1,181 AssetBundles files (23.74 GB on disk) remained with
no temporary blocks. Afterward the guest viewport was solid white and
unchanged across 6+ seconds, although `UnityMain` consumed 4.8 CPU seconds
in a 6-second sample and CRI's video-decode thread was active. No sampled
thread was parked with SIGPWR blocked. This is distinct from the earlier
stop-the-world stall; the white screen's cause and gameplay remain unverified.
The old `__android_log_vprint` path emitted Unity's format strings verbatim;
the C `va_list` fix passed the ABI fixture on both Aurora ARM SDKs.
On `1278-22` the white viewport recurred after user interaction. Unity's
repeated `GfxDevice::QueueResetCameraThreadInfo ... is not implemented`
message began before the viewport turned white and is not sufficient to
explain the color. The last logged Android popup was retired and hidden,
leaving one root. A separate `1278-22` launch with EGL present tracing
terminated before the on-demand framebuffer sample: ART logged a
7,259,864,536-byte allocation attempt (512 MiB growth limit), then the
application called `System.exit(1)`. The preceding white run had no OOM or
exit marker. Do not equate the two outcomes or raise the heap to mask the
large allocation; the allocation's caller is still unknown.

For the white screen, forced SHM and forced SHM with forced Android
traversal disabled both reproduced the symptom. Each run captured six
identical frames before the Qt transfer. The latter was the game's
`SurfaceView` (control 84, surface 9); every fully opaque pixel was white,
with the opaque rectangle 225×135 of a 250×150 downscaled capture. The
login popups were already hidden. This rules out the Qt dma-buf import as
the source of the white pixels in these runs.

`1278-23` adds an opt-in GLES 3 swap-state check. `eglSwapBuffers` presents
from a synthetic FBO; the test variant restores the caller's separate draw
and read FBO bindings and viewport afterward, including the distinction
between a private FBO and a rotating emulated default. The selection logic
passed on both Aurora ARM SDKs; the separate read/draw FBO and viewport
restore was also exercised on a real GLES 3 context with desktop software
Mesa. The signed `1278-23` activated the guard on `.119`, but again produced
six identical pre-transport frames with every opaque pixel white, at the
same 225×135 bounds. This state fix is not a fix for the Genshin symptom.
The diagnostic profile was restored byte-for-byte; the 1,181 resource
files (23.74 GB) and all original APK hashes were preserved.

`1278-25` (`PENGUDROID_TRACE_GL_CALLS=1`) sampled GLES 3 calls and pixels
before presentation on `.119`. On the same game `SurfaceView` (control 82,
surface 7, context 5), there were 17 consecutive all-white center samples
spanning 12.692 s, with six identical full-viewport captures inside that
interval. The viewport remained 1800×1080 in a 2000×1200 buffer; the host
read, draw and presented FBO were all 2 both before and after the pixels
turned white. One steady 11-swap interval had 77 observed draws to guest
framebuffer zero and 1,667 to named FBOs, with no observed white color
clear or blit. No errors were returned by observed guest `glGetError`
queries in the interval; calls outside the traced entry points and errors
the guest did not query aren't covered. The render loop continued. This
narrows the next probe to the final draws and their inputs rather than
swap delivery or an observed white clear. The profile and APK hashes
were unchanged, all 1,181 resource blocks remained, and raw frames were
removed. No in-world gameplay was verified.

`1278-26` (`PENGUDROID_TRACE_GL_DRAW_PASS=1` with the call trace) sampled
five points before and after each window draw in a bounded set of frames.
In 16 complete white-screen probe frames, draw #5 (program 150) still
produced nonwhite points from `_MainTex` (900×540). Draw #6
(`glDrawElementsBaseVertex`, program 218) made all five points opaque
white. Draw #7 left them white. In the trace closest to the six identical
pre-transport frames, #6 used `_TextureY` (texture 197, 1280×720, unit 2),
`_TextureU` (1186, 640×360, unit 1), and `_TextureV` (1187, 640×360, unit 0),
all `GL_R8`. This identifies the planar video pass that puts white over
the scene, not why it does so: the probe logged bindings and dimensions,
not texel values or shader inputs beyond the samplers. A real GLES 3
Mesa fixture verified the sampling, texture identification and restoration
of the active texture unit. The signed phone update preserved the profile,
three APKs, and 23.74 GB of resources; raw capture frames were removed.

`1278-27` (`PENGUDROID_TRACE_GL_VIDEO_PLANES=1` with both GLES traces) read
nine spatial samples of each `GL_R8` video input immediately before the
identified draw. Across 22 white-writing probes over 53.271 s on `.119`,
every sampled Y texel was 235, every U and V texel was 128, and all three
grids were unchanged. The swizzle was `(0,0,0,R)` for each sampler. These
are neutral white in limited-range 8-bit YUV, so the white was already
encoded in the sampled video inputs; no bad YUV-to-RGB conversion is
needed to explain the observed output. This does not distinguish an
intentional white source frame, a decoder fallback/stall, or stale data
left at texture upload. `libcri_ware_unity.so` and `libcri_mana_vpx.so`
were loaded; the next check is the producer and uploads of these texture
objects. A GLES 3 Mesa fixture verified `GL_R8` sampling and preservation
of the read/draw FBOs and active texture unit. The profile, original APKs,
and 1,181 resource files (23.74 GB) were preserved; no raw frames remain.

`1278-28` added an opt-in, app-specific preload with two observations:
CRI's calls to `vpx_codec_decode` / `vpx_codec_get_frame` and matching
`glTexImage2D` / `glTexSubImage2D` calls (full plane sizes, `GL_RED` and
`GL_UNSIGNED_BYTE`). In the `.119` run the first five observed VP9 images
had white samples, but images 6–8 already had changing luma and chroma;
all eight observed decode calls returned success. The only recorded
matching uploads, for Y/U/V textures 147/1126/1127, came from
`libyuanshen.so` through `glTexSubImage2D`, about 92 ms **before** the
first VP9 decode call. The same three GPU textures stayed white in 28
sampled draws extending to 70.6 s after that upload triplet. CPU-side upload
samples were unavailable on the device; the GPU readback verifies the
stored samples. Rate-limited logs do not establish the exact number of
calls in the initial burst or cover other sizes and update APIs. The
observed decoder produces valid nonwhite output, but it doesn't reach the
sampled presentation textures. The next probe is CRI's decoded-frame
handoff and its playback clock/queue, not the YUV conversion or Qt. The
preload passed an Aurora aarch64 QEMU binding fixture and a real Mesa
GLES fixture. The device profile and original APK hashes were preserved;
all 1,181 resource blocks remain and raw captures were removed.

`1278-29` traced the actual VPX output pool, identifying call sites in the
original signed plugin without changing its code or queue behaviour. The
pool was seeded with nine free descriptors (216 bytes apiece). The
producer took all nine and published nine frames. The consumer took one
and moved it to the held queue; it repeatedly peeked a ready descriptor
and returned the peek, but did not take another or release a held buffer.
The producer's free-count query reached zero and stayed there through
more than 10,000 calls across 18 seconds. The rendered video remained
white. The CRI system-clock reads (`CLOCK_MONOTONIC_RAW`, `gettimeofday`)
advanced; no traced OpenSL play-position calls occurred in this window.
This distinguishes an undrained ready queue from a VP9 decode fault and
from a frozen OS clock. It does not by itself establish the value returned
by Mana's separate audio-synchronized presentation timer.

`1278-30` additionally observes the real return of Mana's call to
`criAtomExPlayback_GetTimeSyncedWithAudio` at the verified original call
site (the caller uses millisecond units). The queue, system-clock and Atom
forwarding were exercised in an Aurora aarch64 QEMU fixture. The signed
phone update and preserved APK/profile/resource checks passed, but the
observed launch remained on the colored title scene, so this run did not
supply a white-state Atom timer measurement. The process was left running;
the timer and queue observers do not depend on the capped GLES sampling.

The brightly colored title scene is a separate rendering issue from the
white VP9 overlay. In two untouched title frames on `.119`, `1278-31`
logged 22 GLES framebuffer passes. The 720×432 geometry pass recorded 189
observed draws, with material samplers including `_MainTex`, `_BumpMap`,
`_DetailMask` and a reflection cube. Its sampled attachment was not white.
The 720×432 composition pass using `_MHYBloomTex`, `_SceneScaledBuffer`
and an HDR scene input had 7/25 near-white samples in its RGBA8 output.
The 900×540 input texture to the display draw already had the same 7/25;
Qt and the final EGL output therefore do not create the loss of detail.
The first build did not read the packed HDR inputs, so it did not yet
separate source brightness from bloom and later color conversion.

`1278-32` read the Mali packed `R11F_G11F_B10F` targets and ran an A/B/A
control: regular composition, black substituted only for `_MHYBloomTex`
for the selected composition draw, then the original binding restored.
The output had respectively 10/25, 0/25 and 12/25 near-white samples.
Maximum measured luminance in the composition output was 1.000, 0.906
and 1.000. The HDR scene input remained bright in the middle frame
(11/25 near-white samples), while the output was no longer clipped in the
sampled grid. This directly implicates bloom in the loss of title-scene
contrast in this run; it does not explain why bloom is unusually strong
on this configuration. No persistent graphics change was applied. Both
Aurora ARM builds and the GLES 3 Mesa fixture passed; APKs, profile and
1,181 resource files were preserved and no raw frame dumps remain.

`1278-33` offers `PENGUDROID_GI_DISABLE_BLOOM=1` in the Genshin per-app
profile. It masks `_MHYBloomTex` on draws by the recognized compositor
(the same program also exposes `_MainTex` and `_SceneScaledBuffer`). The
original binding and active texture unit are restored after each draw;
it does not alter the previous VP9/video path. The override is disabled by
default; remove this setting (or set it to `0`) and relaunch to restore bloom. The
Mesa test checks the actual draw output, restoration of the texture unit
and binding, and that no mask is applied if another sampler shares the
same unit.

The signed `1278-33` was installed on `.119` and verified in a normal
launch with no temporary trace flags. `_MHYBloomTex` was masked on the
untouched title scene. Three upper-scene crops had median near-white area
31.0% before and 1.1% after; the camera was moving, so these are not
pixel-aligned comparisons. Column edges are sharper without the halo, but
some column surfaces are still close to solid light color. The retained
profile differs from its backup only by the requested bloom option. All
APK hashes and 1,181 resource blocks (23.74 GB) were preserved.

`1278-34` checked the remaining flat surfaces with bloom already off.
In GLES itself (not in an APK decoder), a diagnostic compute shader
sampled the existing ASTC textures using the bound Unity sampler units.
The stone `_MainTex` yielded 677 distinct RGBA values in a 32×32 grid at
LOD 0 and 643 at LOD 2, and the normal map and detail mask also varied.
The actual material draw pass wrote visible column/road details into its
three G-buffer attachments. In the next full-resolution HDR scene output
those same surfaces were a flat `(1,1,1)` in most of the sampled region;
scene history and later composition inherited that loss. This rules out
missing ASTC inputs for the observed objects and places the loss after
G-buffer rendering, before bloom or Qt. The measurements came from the
untouched title scene; the temporary process flags did not change the
persistent profile.

`1278-35` localized the flat color to the HDR target's clear, not a
material emitting white. Unity cleared both active color targets of the
HDR framebuffer to `(1,1,1,1)`. Before the first sky draw all 25 HDR
probes read exactly `(1,1,1)`. The sky draw replaced 14; later sky and
cloud draws left 9 still equal to the clear color. The unchanged areas
coincided with the column and walkway silhouettes, which had stone
patterns in the preceding G-buffer capture. Thus the geometry is not
resolved into the cleared HDR target in this run. The trace does not
establish why the deferred resolve did not take effect (render path,
shader, or GPU state); no rendering fix was applied. Both ARM SDK builds
and the host GLES fixture passed, and the installed APK hashes, profile
and 1,181 resource blocks were preserved.

`1278-36` added an opt-in GLES program/command census for both successful
`eglGetProcAddress` lookups and AArch64 exports. The observed Unity context
had 67 successful program links and 35 accepted program binaries. The HDR
pass had two clears and then went directly to the sky; its eight observed
draws used sky, stars, moon, clouds and scaled particles. There was no
observed compute dispatch or material resolve. `1278-37` traced the failed
compiles to **libhwui.so** on another EGL context, not to the title renderer.
The original asset pack's `Hidden/Internal-DeferredShading` includes GLSL ES
variants. The separate `Hidden/DeferredReflections` transfer warning is not
proof that the main lighting shader failed compilation.

A three-frame control (`PENGUDROID_TRACE_GL_RESOLVE` and the separate
`PENGUDROID_TRACE_GL_CLEAR_MARKER`, with the title trigger) changed just
one white HDR clear to `(0.125, 0.5, 0.25)` and restored GL clear state.
At the end of the sky pass, exact white / marker counts in 25 HDR probes
were 10/0, 0/11 and 12/0. This distinguishes unfilled pixels from a shader
writing white. The call came from the Unity camera clear path (`libyuanshen`
return offsets `0x53ca9d0`, `0x5506900`, `0x5524354` on this build). The
Mesa fixture also verifies the marker only on the middle frame and restoration
of the clear color. Neither probe changes normal launch settings.

`1278-38` localized the missing lighting draw to the engine's built-in
`m_Deferred` material selection. An app-specific, temporary read-only probe
checked the matching code and frame layout of `libyuanshen` (build ID
`fb64838841d8e283d2746dda269ef9269838a17f`) at the two HDR clears in
three frames. Both G-buffer inputs were present. The shader and original
material existed; the selected subshader had 12 passes (minimum 5). But
both render-time material references were null in all six observations.
The selector at `0x53be9e8` returns null in this case, and the branch at
`0x55069cc` skips the deferred draw rather than using the original object.
This happens before any GLES driver call for that lighting pass. The same
state persisted in a separate launch with a temporary `-force-gfx-mt` intent
extra; the custom game launcher need not forward that extra. No Android
asset, guest code or material was modified. The version-specific inspection
code is not part of the general runtime.

**Cause on KVADRA_T and fix (1278-39 → 1278-40).** The NDK CPU detector
intersects the Linux `present` and `possible` CPU lists and falls back to one
core if it gets no IDs. In the packaged app the sysfs lists were unavailable
while `/proc/cpuinfo` exposed eight processors. A read-only check on `1278-39`
confirmed one cached CPU, multithreading requested, graphics jobs off and
direct rendering selected (mode 0). The engine's device-client frame setup
prepares the shared render materials. In direct mode the update counter
remained at its uninitialized value across frames 116–118: 43 built-in
materials existed and none of their shared render references was populated.

`1278-40` supplies CPU lists derived from the accessible processor IDs
when the real files cannot be read. The guest hit `EACCES` and received
`0-7`. With the GLES shim and signed APKs unchanged, `UnityGfxDeviceW`
appeared, the frame grew from 22 to 26 observed passes, and before the
sky draw we saw three draws including a deferred pass that sampled the
G-buffer albedo, normals, specular and depth textures. Column details and
shadows returned. This tests the title, not the later video transition or
in-world gameplay. Bloom remained disabled in both comparisons.

Control on the **same signed `1278-40` RPM**: setting only
`PENGUDROID_CPU_TOPOLOGY=0` for one traced launch reproduced the one-CPU
cache, direct mode, 43 materials with zero shared references, 22 passes
and white silhouettes. A normal shortcut-equivalent launch without the
override or trace flags restored the graphics worker and textured columns
again. The profile was verified byte-for-byte, all three APK hashes matched,
and 1,181 resource blocks remained (23,739,262,990 bytes; zero temporary
blocks). The fallback tests passed on host and both Aurora ARM SDKs under
QEMU. An unrelated ART allocation failure on a previous diagnostic run
was not part of this test or fixed by this change.

**World-entry video, separate from the title renderer.** In a user-driven
transition on `1278-41` the CRI player and playback both reached status 2.
The audio-synchronized movie clock at `0x72538` stayed at 0 ms in all 80
samples over 74 seconds. Nine frames were published but the player took
only the first, white frame. Other AAudio writes continued. Immediately
before this, OpenSL ES had returned `SL_RESULT_FEATURE_UNSUPPORTED` for
`SL_IID_VOLUME`. In this version of CRI Ware the failure branch at `0xeccb0`
leaves player setup before obtaining `SL_IID_BUFFERQUEUE` and registering its
refill callback. Neither volume nor the standard queue was implemented in
the old shim. This is not a failure to decode the first VP9 frames.

`1278-42` adds the volume interface and standard PCM buffer queue alongside
Android's simple queue. Completion is paced on a dedicated thread, not
invoked inline by `Enqueue`; the position advances with completed frames.
The movie clock and the game's own frame selection are not overridden.
The Khronos-header fixture exercises both queues and recurring refills.
This tests buffer progression, not speaker output. The user's next transition
on `.119` got through volume, queue, callback registration and PLAYING but
had no observed completions. All 80 sampled audio clock values were still
zero over 73.9 seconds. So the missing interfaces were real blockers but
implementing them alone did not get this device past the first frame.

`1278-43` separates the paced queue from host sink open/write and logs
queue state, first enqueue, thread creation and output progress when
`PENGUDROID_TRACE_CRI_CLOCK=1`. The trace records no PCM. Host and both
ARM SDK unit suites passed. Under QEMU, both standard and Android simple
queues reached four callbacks and 85 ms; the ARMv7 helper process could
disconnect, so its worker alone now blocks SIGPIPE while writing.

On `.119`, `1278-43` showed an empty OpenSL queue followed by an invalid
first enqueue (non-null pointer, **zero bytes**). The output thread was not
started. The CRI startup code requests both `PROPERTY_OUTPUT_SAMPLE_RATE`
and `PROPERTY_OUTPUT_FRAMES_PER_BUFFER` from `AudioManager`. The matching
framework.jar (`classes2.dex`) calls the `AudioSystem` primary output rate
and frame count natives. Those still depended on the missing AudioFlinger
service; only the separate `AudioTrack` sample rate query was hosted.
`1278-44` registers both `()I` methods using the existing output defaults
(48 kHz, 480 frames per burst), without accepting empty buffers or modifying
CRI's playback time.

On the next user-driven transition on `.119`, both primary properties
were queried before OpenSL initialization. CRI primed a **1,920-byte**
buffer (480 stereo S16 frames), callbacks refilled it, and writes reached
the PulseAudio sink. The observed synchronized clock went from 0 to
37,320 ms in 41.3 s of host time; over 1,100 VP9 decode calls had no
reported decode errors. The three sampled final viewports were changing
and had 0/25 near-white probes each (previously 25/25). This verifies
progress past the white video stall, not real-time pacing, audible sound
or interactive world entry. The three signed APKs, persistent profile and
1,181 resource blocks were preserved. The tester subsequently confirmed
in-world controls on `1278-44` and reported stuttering audio.

**Callback timing (`1278-45`).** In the live `1278-44` run, OpenSL took
149.04 seconds to complete 134.4 seconds of movie audio. Once in the world,
only the 48 kHz AAudio stream remained. The 480-frame callback thread ran
in bursts (70 scheduler activations over 5.16 s); none of 165 separate
PulseAudio buffer latency samples was empty. These measurements do not
exclude short underruns. `1278-45` moves blocking output off the AAudio
callback thread and schedules both APIs against cumulative frame deadlines,
so refill work and wakeup overshoot do not accumulate. The bounded writer
queue is not a mandatory prefill.

`fixtures/opensl-app/run-cadence.sh` simulates an 80 ms host write every
eighth packet. Under AArch64 QEMU the old AAudio shim had 20 gaps over
30 ms in 160 intervals, the new one had none. With 2 ms of simulated mixing
per refill, OpenSL now delivers about a second of audio in a second instead
of 1.23 s. These are synthetic timing tests, not a listening test on Aurora.

**Multi-touch (`1278-46`).** In a `1278-44` session the host saw eight
second-finger presses with the first still down, but Android received only
actions 0, 1, 2 and 7. Both contacts had been flattened to mouse button
0x110 in the daemon. The new IPC v30 contact event preserves each slot
through to Android. The two-finger test covers independent motion and both
lift orders; the remaining finger must keep its original ID. Device check:
hold the movement stick, drag the camera with the other finger, then lift
either finger while continuing to move the other.

**SurfaceView scaling (`1278-47`).** On `.119`, Unity reported a 2000×1200
display and 1800×1080 backbuffer. The GL traces also showed a final
1800×1080 viewport on a 2000×1200 target. Keep the requested producer
size separately from the SurfaceView destination: after successful
`ANativeWindow_setBuffersGeometry`, a matched producer supplies the size
to EGL before its first FBO allocation. The destination and input remain
in the original 2000×1200 display space. No viewport-based crop or forced
resolution is applied. A synthetic producer on both ARM SDKs exercised
2000×1200 → 1800×1080 → 900×540 → default before allocation. On `.119`,
the signed `1278-47` launched, and the game SurfaceViews logged
`buffer=1800x1080 destination=[0, 0, 2000, 1200]`. After the update, the
user confirmed fullscreen output, two-finger controls and audio in-game.
`1278-47` includes the callback timing and multi-touch fixes; `1278-45`
and `1278-46` were not installed separately.

**Aurora status bar (`1278-48`).** The original manifest's launcher activity
inherits `Theme.Material.Light.NoActionBar.Fullscreen` (`windowFullscreen=true`).
The Unity player also sets `Window.setFlags(0x400, 0x400)` at construction.
The host now handles that request without writing to Aurora's Display
settings or changing the game buffer size. Host and SDK tests cover the
request and reset. The signed `1278-48` launched on `.119`: Android reported
`hidden=true` and a 0 px top inset while 1800×1080 buffers still targeted the
full 2000×1200 viewport. Aurora Display settings and all 1,181 downloaded
blocks were preserved. Physical visibility still needs visual confirmation.
After that launch, the original per-app profile was restored at the user's
request so bloom is enabled again on the next launch. The secondary-window
software rendering option remains set.

**Readable Aurora ID (`1278-49`).** Packager now puts the Android ID in
`ApplicationName`, making the default for this title
`io.github.denizomer10.com_miHoYo_GenshinImpact`. The reissued package passed
Aurora signature and RPM validation and was installed on `.119`. All three
original APK digests matched `1278-48`. With both apps closed, the data and
configuration directories were moved on-device to the new sandbox, without
duplicating files. The resource directory kept its inode and all 1,181 blocks
(23,739,262,990 bytes). The new package launched and again presented the
1800×1080 buffer over the 2000×1200 viewport. World entry was not tested after
the move. The old RPM remains installed but no longer owns the migrated data.

Separately, on the stalled `1278-15` session, two screenshots six seconds apart
showed zero changed pixels in the animated-background region. The game was
still foregrounded, its Unity main threads were in futex waits, and the two
resource files had not changed. This ties the symptom to a broader guest stall
rather than download progress alone; the screenshot comparison did not
measure audio or which subsystem stopped first.

Check any build of the game (or any other title) yourself:

```sh
pengudroid doctor GenshinImpact.apkm
```

`doctor` reads the package — engine, ABI, the system libraries the native code
references, WebView and Play-services use, the launcher activity's orientation —
and prints each requirement as `ok`, `partial` or `MISSING`. It does not
predict whether a gap is fatal; only a run can show that.

## What the game is, technically

| Fact | Consequence here |
|---|---|
| `arm64-v8a` only | every native instruction goes through the Berberis native bridge |
| Unity, IL2CPP (`libunity.so`, `libil2cpp.so`) | `UnityPlayerActivity` renders into a `SurfaceView`; game logic is one very large translated library |
| Landscape-only activity | needs a landscape display |
| Touch-only controls: floating movement pad, camera drag, skill buttons | needs simultaneous touches from keyboard and mouse |
| Native audio engine writing to OpenSL ES | needs a bridged `libOpenSLES.so` |
| Account login, captcha and notices in a `WebView` | needs a hosted WebView provider |
| Downloads tens of GB of game data on first start | needs disk in the per-app prefix and a stable network path |
| Tamper/emulator checks | unknown until it is run |

## Status by requirement

| # | Requirement | State | Notes |
|---|---|---|---|
| 1 | ART + activity lifecycle | works | NewPipe, Beach Buggy Racing 2 |
| 2 | ARM64 translation | works for one game | BBR2 (SDL + FMOD). Not yet a Unity/IL2CPP title |
| 3 | GLES through the bridge | works for one game | `libEGL`/`libGLESv2`/`libGLESv3` guest stubs exist |
| 4 | Landscape display | **implemented, not yet run** | this document's first change, below |
| 5 | Multi-touch keyboard/mouse controls | **implemented, not yet run** | second change, below |
| 6 | Built-in Genshin keymap | **implemented, positions approximate** | third change, below |
| 7 | `libOpenSLES.so` for ARM64 guests | missing | no stub in `tools/build-guest-stubs.py` |
| 8 | Vulkan for ARM64 guests | missing | no stub, no `vkCreateAndroidSurfaceKHR`; the game must use GLES |
| 9 | WebView provider | missing | measured blocker for Roblox, see `STATUS.md` |
| 10 | Mouse-look (pointer lock) | **implemented, not yet run** | fourth change, below |
| 11 | Performance of `libil2cpp.so` under translation | unknown | |
| 12 | Tamper/emulator detection | unknown | never patch the game to get past it |

"Implemented, not yet run" means: the code is in the tree with unit tests, and
it has not been exercised against a live Android runtime, because the
environment it was written in had no Android 17 system tree, no native bridge
build and no GPU. Treat rows 4–6 as unverified until the checks at the end of
this document pass on a real desktop. Row 10 is in the same state.

## What changed for this target

### 1. The display follows the activity's orientation

The guest display was a fixed 720x1280 portrait panel, so a landscape game was
laid out, rendered and presented in a portrait window (the BBR2 screenshots in
`docs/screenshots/` are 720x1280 for exactly this reason).

`pengudroid launch` now reads `android:screenOrientation` of the launcher
activity and creates the display accordingly:

| Manifest | Display |
|---|---|
| `landscape`, `sensorLandscape`, `reverseLandscape`, `userLandscape` | 1280x720 |
| anything else, or absent | 720x1280 (unchanged) |

`PENGUDROID_DISPLAY=1920x1080` picks an exact size instead. The launcher exports
the result as `PENGUDROID_SURFACE_W`/`_H`, the pair the shim's `ANativeWindow`,
the gleshim surface and the app host already read; the app host's
`DisplayInfo`, `Configuration` (now including `orientation`), window frame and
the shim's SurfaceFlinger display mode all take their size from it instead of
from constants. Code: `crates/pengudroid-cli/src/display.rs`.

To get the old behaviour for a landscape app: `PENGUDROID_DISPLAY=720x1280`.

### 2. Mapped keys are separate fingers

Every mapped key and the mouse used to share one pointer, so holding a
direction and dragging the camera were two gestures fighting over one finger.
The keymapper now gives each gesture its own pointer id and the input pump
sends real multi-pointer `MotionEvent`s (`ACTION_POINTER_DOWN`/`_UP` with
`PointerProperties[]`/`PointerCoords[]`, source `TOUCHSCREEN`).

A new `stick` action is a virtual joystick: all keys bound to the same centre
and radius drive one finger, which lands on the centre and is dragged toward
the sum of the held directions.

```text
W = stick 198 536 101 up
A = stick 198 536 101 left
S = stick 198 536 101 down
D = stick 198 536 101 right
MOUSE_RIGHT = hold 1197 630
```

Mouse buttons other than the left one (`MOUSE_RIGHT`, `MOUSE_MIDDLE`,
`MOUSE_SIDE`, `MOUSE_EXTRA`) can be bound like keys. The left button stays the
touch itself: dragging with it turns the camera while WASD walks. A
`MOUSE_LEFT` binding applies only while mouse-look (below) is on.

The multi-pointer path is used only when a keymap is active. Without one, the
single-pointer path NewPipe was verified on is untouched;
`PENGUDROID_LEGACY_TOUCH=1` forces it even with a keymap.

Code: `crates/pengudroid-cli/src/keymap_gesture.rs` (pure, unit-tested, with a
randomised test that the stream handed to Android is always legal),
`MultiTouchJni` in `apphost.rs`.

### 3. A built-in Genshin keymap

When the user has no profile for `com.miHoYo.GenshinImpact` (or the `Yuanshen`
/ `ys.bilibili` packages), the runtime uses a built-in one scaled to the
display: WASD movement pad, `Left Alt` mouse-look toggle, left mouse button
attack (in mouse-look), right mouse button or `Shift` sprint, `E` skill, `Q`
burst, `Space` jump, `F` interact, `1`–`4` party, `M` map.

```sh
pengudroid keymap-preset com.miHoYo.GenshinImpact 1920x1080 \
  > ~/.config/pengudroid/keymaps/com.miHoYo.GenshinImpact.keymap
```

The positions come from the stock control layout as fractions of the screen;
they were **not** measured in a running game here, and the game lets players
move its buttons. Expect to adjust them.

### 4. Mouse-look

A `look` binding is a toggle. Switching it on asks the compositor to lock the
pointer (`zwp_pointer_constraints_v1`, persistent lifetime) and subscribes to
`zwp_relative_pointer_v1`; mouse motion then drags a "camera finger" around
the given centre. When the finger would leave its circle it is lifted and put
back on the centre, so the camera can keep turning; it is also lifted after
150 ms without motion.

```text
LEFTALT    = look 794 259 158 1     # centre x y, radius, sensitivity
MOUSE_LEFT = hold 1107 587          # only while mouse-look is on
```

Switch it off (same key) to get the cursor back for menus. If the compositor
has neither protocol, the log says `mouse-look is unavailable` and the mode
stays off. Wire protocol: `SetPointerLock` and `InputKind::PointerRelative` in
`pengudroid-proto`; `set_pointer_lock` in the daemon's Wayland broker;
`pengudroid_pointer_lock` in the gleshim; `look_motion` in
`keymap_gesture.rs`.

## What to do next, in order

1. **Verify rows 4–6 on a real desktop** (checks below). BBR2 is a landscape
   game that already runs, so it is the fastest test of the display change.
2. **Run a small ARM64 Unity/IL2CPP game** before Genshin. It isolates "Unity
   under translation" from everything else on this list, with a package that
   starts in seconds instead of after a 30 GB download.
3. **Bridge `libOpenSLES.so`** (and `libaaudio.so`): add the libraries to
   `STUB_LIBRARIES` in `tools/build-guest-stubs.py`, build the matching
   `libberberis_proxy_*` host libraries in `tools/build-nativebridge.py`, and
   point them at the shim's existing OpenSL ES player.
4. **Host a WebView provider**, following the order already recorded in
   `STATUS.md` ("Current Roblox blocker"). This is the largest single item and
   it gates login.
5. Only then launch Genshin, starting from `pengudroid doctor` on the real
   package, and record the first failure in `STATUS.md` the way the BBR2
   bring-up was recorded.

## Checks for the unverified changes

```sh
# Display: a landscape game must report and present 1280x720.
PENGUDROID_NATIVE_BRIDGE_LIB=<bridge dir> pengudroid launch <bbr2.apkm>
#   expect "  display : 1280x720 (the activity is landscape-only)"
#   and a landscape window; PENGUDROID_DUMP_FRAME frames must be 1280x720.

# Portrait apps must be unchanged.
pengudroid launch NewPipe.apk
#   expect "  display : 720x1280 (portrait default)"

# Multi-touch: with a keymap for the package, hold a stick key and drag.
PENGUDROID_TRACE_INPUT=1 pengudroid launch <game>
#   expect "input: mapped touches are multi-pointer" and, while a stick key is
#   held and the left button dragged, "input: touch action=0x5 ..." (or `0x105`) frames
#   listing two pointers.
```

```sh
# Mouse-look: press the look key (Left Alt in the Genshin preset).
#   expect "pointer locked to surface N" in the daemon log (run it with -v),
#   "input: mouse-look on" in the app log, a hidden cursor, and the camera
#   following the mouse. Press it again: the cursor returns.
```

If the 14-argument `MotionEvent.obtain` is rejected by the framework, the log
says `single-pointer (legacy)` instead and mapped keys fall back to one finger
at a time.
