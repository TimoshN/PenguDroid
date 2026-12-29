# API documentation

This document describes PenguDroid's control protocol and CLI. See [LIMITATIONS.md](LIMITATIONS.md) for compatibility boundaries and [ARCHITECTURE.md](ARCHITECTURE.md) for the translation layers.

## Command line

| Command | Description | Status |
|---|---|---|
| `pengudroid daemon [--foreground]` | Start the daemon; exits quietly if it is already running. | Working |
| `pengudroid status` | Ping the daemon and report guest, service, and property counts. | Working |
| `pengudroid stop` | Stop the daemon and wait for its socket to disappear. | Working |
| `pengudroid demo` | Open the built-in demo window; no APK required. | Working; requires a Wayland session |
| `pengudroid native <apk>` / `--lib lib.so` | Run a NativeActivity app without ART; `--isolate` adds seccomp. | Working |
| `pengudroid launch <app.apk>` | Launch with an app-specific prefix under `~/.local/share/pengudroid/prefixes/<pkg>`. Reads overrides from `pengudroid.env` and selects the `native` or `art` backend from the APK. Supports `--backend`, `--prefix`, `--sysroot`, and [experimental `--original-libs` for ARM ART](AURORA_QT_HOST.md#original-apk-libraries). | Working |
| `pengudroid extract <file> [--dest DIR] [--abi A]` | Extract `.apk`, `.apkm`, `.xapk`, or `.apks` packages, including base APK, ABI-filtered splits, and OBB data under `Android/obb/<pkg>/`. | Working |
| `pengudroid doctor <apk>` | Report whether an APK can run and what it is missing. | Working |
| `pengudroid sysroot <dir>` | Inspect an extracted Android system tree. | Working |
| `pengudroid art-test --sysroot <dir>` | Try `JNI_CreateJavaVM`; also supports `--classpath <apk>`, `--find-class <C>`, `--main <C>`, `--jni-lib <so>`, and `--register-natives <so>`. | Working; returns a live `JavaVM` (`JNI_OK`) |
| `pengudroid run app.apk` | Run the guest under the CLI and stop it with Ctrl-C; reports an error for a missing APK. | Working; requires a Wayland session |
| `pengudroid start app.apk [--wait]` | Run the guest under the daemon; `--wait` waits for its exit code. | Working |
| `pengudroid start --demo [--wait]` | Run the built-in demo under the daemon. | Working |
| `pengudroid key <linux-keycode> [down|up]` | Send a physical key through the daemon. Without a state, sends press and release; separate states support Shift/Ctrl chords. | Working; virtual device, character map, and NewPipe text entry verified |
| `pengudroid window [<id>] [--maximize\|--unmaximize\|--fullscreen\|--windowed]` | List live windows (no id) or change one's compositor state, then print its guest buffer size versus its window size in px and dp, with `, tablet` when the smallest width reaches 600 dp. The daemon asks its `xdg_toplevel`, so this reaches the same path a title-bar button does. | Working; verified on GNOME/Mutter against BBR2 and the demo |
| `pengudroid ps` | List running guests from the daemon's process table. | Working |
| `pengudroid services` | List broker services with handle, name, and interface. | Working |
| `pengudroid getprop [NAME]` | Read one property, or list all properties if `NAME` is omitted. | Working |
| `pengudroid setprop NAME VALUE` | Set a property; it is saved when the daemon exits. | Working |
| `pengudroid info app.apk` | Print manifest fields. | Working |
| `pengudroid deps lib.so` | Report Bionic import coverage. | Working |
| `pengudroid nativelib …`, `libpath`, `de-bionic` | Load APK native libraries on glibc and prepare the compatibility library path. | Working |
| `pengudroid gpu-info`, `gpu-test` | Inspect host EGL/GLES and test dma-buf export. | Working |
| `pengudroid audio-test [--seconds N] [--tone] [--via-daemon]` | Play silence (or a quiet tone) through the selected host audio backend. | Working |
| `pengudroid-daemon --wayland-selftest` | Test the Wayland connection and dma-buf extensions. | Working |
| `pengudroid-daemon --dmabuf-selftest` | Render on the GPU and submit the dma-buf to the compositor. | Working |
| `pengudroid video-decode-test <one-frame.h264> [--device NODE] [--verify-gradient]` | Require VA-API H.264 decode and synchronized multi-plane GPU export; optional fixture readback. | Host-only test; guest Codec2 adapter pending |

## Host audio backend

Audio output defaults to PulseAudio through a dynamically loaded
`libpulse-simple.so.0`, then falls back to PipeWire's `pw-cat` and ALSA's
`aplay`. Set `PENGUDROID_AUDIO_BACKEND=pulseaudio`, `pipewire`, or `alsa` to
require one backend without fallback, or `auto` for the default order. For
example, `PENGUDROID_AUDIO_BACKEND=pulseaudio pengudroid audio-test` opens a
PulseAudio stream and plays half a second of silence. The setting is shared by
AudioTrack, AAudio, OpenSL ES, the daemon ring, and the direct CLI test.

## Guest memory and presentation defaults

These are runtime defaults, not additions to the prefix file. Existing
prefixes pick them up on the next launch with an updated runtime. Put an
override in `pengudroid.env` and restart the app to change one setting.

| Setting | Default | Scope and opt-out |
| --- | --- | --- |
| `PENGUDROID_MALLOC_TUNING` | `1` | ART and native guests on glibc. Set `0` to skip PenguDroid's allocator defaults. |
| `PENGUDROID_BOOT_DEX_ON_DEMAND` | `1` | ART guests with a visible activity. Set `0` to keep the original framework working set. |
| `PENGUDROID_QT_DMA_HEAP_ASYNC` | `1` | Qt DMA-heap SurfaceViews only. Set `0` to wait synchronously for each GPU copy. |
| `PENGUDROID_FORCE_TRAVERSAL` | Off | Wait for Choreographer's first timestamp. `1` restores the legacy synchronous traversal, which can abort HWUI before the first frame. |
| `PENGUDROID_VSYNC_INTERVAL_US` | Qt output period at launch (24–240 Hz); otherwise 60 Hz | A valid explicit interval retains the manual profile's request pacing. Automatic pacing serves at most one timed request per connection per display period, without generating idle ticks. |
| `PENGUDROID_GRALLOC_RING` | Requested on Qt/Hybris with default gralloc transport | Requires asynchronous EGL presentation, three buffers and at most two frames in flight. Set `0` to retain the copy. |
| `PENGUDROID_STREAMCAMERA` | Automatic for ARMv7 Qt players with the host runtime and C ABI; ARM64 opt-in | H.264 playback only. The daemon checks decoder support on open. Set `0` for software decoding. |
| `PENGUDROID_VIDEO_ZERO_COPY` | Qt/Hybris gralloc: `1` with the ARM32 Codec2 store; `window` otherwise. Off on other transports. | `window`: direct YV12 EGLImage import for Qt CPU window producers. `1`: also import gralloc-backed Codec2 output. `0`: use memfd. This controls presentation, not hardware decode. |
| `PENGUDROID_APK_CLASSPATH` | Off | `1` passes the original base and split APK locations to ART instead of unpacked DEX and resources. For a bound app without an explicit overlay, Android's `LoadedApk` builds the class loader and registers its library paths. Bypasses packaged per-DEX OAT pairs without deleting the cache. Independent of native library loading. |
| `PENGUDROID_ORIGINAL_LIBS` | Off | `1` selects `launch --original-libs` for this ART launch. Loads native libraries from the original base and split APKs instead of prepared copies. Requires an ARMv7 or AArch64 shim built with `memdl`. |
| `PENGUDROID_DEBUG_MEMDL_STOP` | Off | Diagnostic only. `1` or a root library basename stops before its constructors and logs PID/ELF addresses. Resume with `SIGCONT` after attaching a debugger. Does not patch guest code or return values. |
| `PENGUDROID_MEMDL` | Off | Experimental fallback after the normal `dlopen()` fails, for native ARMv7 ELF32 and AArch64 ELF64 only. No cross-ABI translation. `1` enables anonymous loading only outside `/usr/share/<package>/lib/`, in the app's private `code_cache`, per-package XDG cache and explicitly allowed directories. |
| `PENGUDROID_MEMDL_DIRS` | Empty | Colon-separated additional directories allowed by the anonymous loader. Paths and dependencies are canonicalized; use only trusted, app-owned libraries. |

The anonymous loader handles private `DT_NEEDED` dependencies, system dependencies,
GNU/SysV symbol lookup, AArch64 RELATIVE/ABS64/GLOB_DAT/JUMP_SLOT/COPY relocations,
IFUNC/IRELATIVE, lazy PLT resolution on first call, init/fini arrays and `dladdr`.
Dynamic TLS is supported through both `__tls_get_addr` and TLSDESC, with independent
initialized storage for every thread. Initial-exec/local-exec TLS still requires a
static thread-pointer layout and is rejected. Symbol version selection, exception-frame
registration and `dl_iterate_phdr` integration are not implemented. This remains an
experimental native-library loader, not a general replacement for the system linker.
Ordinary launches do not enable it.

The allocator defaults are `MALLOC_ARENA_MAX=2`, `MALLOC_MMAP_THRESHOLD_=131072`
and `MALLOC_TRIM_THRESHOLD_=131072`. Explicit values, including the corresponding
`glibc.malloc.*` settings in `GLIBC_TUNABLES`, take precedence individually.
The launcher adds defaults only to the final guest command, not the broker or
Qt host. The APK asset reader always uses file-backed access. MOVE batching
and the additional overlay FPS cap remain opt-in.

## Runtime keymapper preference

ART launches load the package's saved keymap automatically. Set
`PENGUDROID_KEYMAPPER=0` to disable profile loading and retain ordinary key
input. The desktop launcher sends `0` or `1` from the selected app's checkbox;
changes apply on the next launch. `PENGUDROID_KEYMAP_PATH` is the resolved
profile path passed to the guest before its prefix changes HOME.

## Runtime properties

The guest gets Android system properties from a seed table in the shim. Any of
them can be overridden for one run with `PENGUDROID_PROP_<exact.property.name>`;
because the names contain dots, quote the assignment and use `env`:

```sh
env 'PENGUDROID_PROP_ro.dalvik.vm.enable_uffd_gc=true' \
  ./target/debug/pengudroid art-test --sysroot .toolchain/sysroot-android17 ...
```

`pengudroid launch` inherits the environment the same way.

The override is applied before `JNI_CreateJavaVM`, so it is visible to
`__system_property_get` and to ART's own startup property reads. It is a
debugging knob, not a supported configuration: an override that contradicts the
platform identity (API level, ABI, release) aborts the launch with a message
rather than being silently ignored. Known users are
`ro.dalvik.vm.native.bridge` ([NATIVE_BRIDGE.md](NATIVE_BRIDGE.md)) and
`ro.dalvik.vm.enable_uffd_gc`, which is what makes the boot image validate
([ANDROID17.md](ANDROID17.md)).

## Debug hooks for runtime faults

For an isolated application bind test, use `art-test --bind-app --main
android.app.ActivityThread --classpath <apk>` with
`PENGUDROID_PROBE_BIND_APPLICATION=1` and no `PENGUDROID_LAUNCH_ACTIVITY`.
The process exits after application initialization instead of entering
the persistent event loop. This executes the APK's application code.
The optional `android17_main_handler_bind_under_checkjni` test uses the
Android 17 image's BasicDreams APK with temporary application data.
For a framework-parsed APK this probe also compares installation paths,
identity, SDK levels, icons and flags after a real PackageManager Binder
round trip. It verifies that a metadata-only package query does not include
the provider array, and resolves hosted providers by authority.

With `PENGUDROID_TRACE_BIND=1`, the main thread also reports provider counts
before and after a successful bind. `request` describes the current
`AppBindData.providers` reference, `original_count` the size of the original
ArrayList at that point, and `local_by_name` the total entries registered
in the process's `ActivityThread.mLocalProvidersByName`. Compare the two
counts: hosted providers may already exist before the bind. No authority,
provider metadata or Parcel is logged by these snapshots. A zero-duration
provider phase in the separate sampling report does not imply zero installs.
The optional `android17_provider_registration_under_checkjni` test exercises
a real Android 17 BookmarkProvider registration with isolated temporary data.

`PENGUDROID_TRACE_BIND_MS` sets the delay between samples (2–100 ms, default
20). Shorter delays can significantly change startup timing. Each reported
phase or request change includes two reads of the provider reference around
`Thread.getStackTrace()`: `Unbound` means there is no bound application yet,
`Present` means a non-null reference (not necessarily non-empty), and `Null`
means a bound application with a null reference. These are unsynchronized
observations, not an atomic snapshot or identification of the writer.
The observer does not invoke methods on the provider list.

If a startup `Looper.loopOnce` dispatch throws, `PENGUDROID_TRACE_STARTUP_EXCEPTION=1`
adds the actual exception type, null or UTF-16 message length, cause presence
and suppressed count for up to eight distinct throwables. This supplements
the usual JNI stack trace, which can use an app-specific `toString()`.
It does not retry the message or continue startup. A normal queue quit is
reported separately. Diagnostics are off by default because Java getters
may execute application code. The optional value `text` also prints escaped
messages up to 160 UTF-16 units. Treat all such logs as private; use this
mode only on trusted input. The existing JNI stack trace is not redacted.

`PENGUDROID_BINDER_POOL=1` starts the optional Binder worker through
`ABinderProcess_startThreadPool` before main-thread preparation. It requires
the API-37 runtime's `libbinder_ndk.so`; startup fails if the requested
pool cannot be started. Leave unset or set to `0` for the default synchronous
broker. The worker shares the hosted Binder device. This does not add a
system server or implement remote service death notifications.

The standalone `art-test` probe with `PENGUDROID_PROBE_MAIN_THREAD=1` and
`PENGUDROID_PROBE_PACKAGE_QUERIES=1` checks the API-37 PackageManager
proxy against the sysroot's signed `framework-res.apk`. Run
`cargo test -p pengudroid-cli --test art_framework android17_package_queries_under_checkjni`
with a local API-37 sysroot and matching shim to exercise all flag combinations.

For an API-37 launch with `PENGUDROID_TRACE_BINDER=1`, pipe **one launch**
into `python3 tools/diagnostics/package-query-trace.py < launch.log`.
It reports complete `getPackageInfo` and `getApplicationInfo` transactions:
an anonymous package/user index, the 64-bit flags, selected flag names
and the returned metadata size. The index is local to each run. Equal
sizes alone do not prove equal contents. Truncated and interleaved records
may be omitted. The original trace includes raw parcels and can contain
private data; disable tracing after diagnosis and share only the summary.

`PENGUDROID_CRASH_BT=1` installs the shim's last-resort fault handler after
`JNI_CreateJavaVM`. It does **not** replace an existing handler: whatever was
installed first (ART's) is queried with `sigaction(sig, NULL, &old)` and invoked
first, and the shim only dumps a native backtrace if that returns without
resolving the fault. This matters because ART owns `SIGBUS` while a
userfaultfd compaction is running — replacing that handler would turn every
normal page-in into a crash. `PENGUDROID_DEBUG_FAULTS=1` prints the install
result per signal (`fault hook sig=N installed=…`) so a silently failed hook is
visible.

`PENGUDROID_UFFD_ALLOW_MOVE=1` stops the shim's `ioctl` interposer from clearing
`UFFD_FEATURE_MOVE`/`_UFFDIO_MOVE` out of ART's `UFFDIO_API` reply. Host kernels
6.8+ advertise `UFFDIO_MOVE`, which selects ART's newest compaction path; the
shim masks it by default so ART stays on the older `UFFDIO_COPY` path, which is
the one reproduced and documented in [STATUS.md](STATUS.md). Neither setting
makes the boot image usable — that needs signal resume inside translated guest
code (see [LIMITATIONS.md](LIMITATIONS.md) §2).

## Protocol (v5)

`PROTO_VERSION` in `crates/pengudroid-proto/src/lib.rs` is the authoritative
number; `Hello` must match it exactly or the daemon rejects the connection, so
bump it whenever a message layout changes.

Transport uses a non-empty `PENGUDROID_SOCKET` when set; otherwise it uses `$XDG_RUNTIME_DIR/pengudroid/daemon.sock` with mode `0600`. Set `PENGUDROID_SOCKET` to run a private daemon while keeping `XDG_RUNTIME_DIR` pointed at the real Wayland/PipeWire session. The CLI, daemon, and guest must use the same socket value.

Frames use a length prefix: `[u32 body_len][body]`, where `body = [kind u8][fields…]`. File descriptors travel out of band through `SCM_RIGHTS`. Every connection begins with `Hello`/`Welcome`; `Hello.role` is `Cli`, `Shim`, or `Guest`.

| Message | Direction | Description |
|---|---|---|
| `Ping` / `Pong` | Either | Liveness check. |
| `RunApk { path, component?, args }` → `RunStarted { pid, package, surface_id }` | CLI → daemon | Fork a guest process under the daemon. |
| `QueryRun { pid }` → `RunStatus { pid, running, exit_code, signal }` | CLI → daemon | Get the state of a forked guest. |
| `RegisterProc` / `UnregisterProc` / `ListProcs` → `ProcList` | Guest/CLI | Maintain and read the `ps` process table. |
| `AllocShmem { name, size }` → `ShmemAllocd { name, size, seam }` + fd | Guest → daemon | Allocate ashmem backed by a memfd. |
| `RegisterService { name, iface }` → `ServiceRegistered { handle }` | Guest → daemon | Publish a guest service; platform service names are reserved. |
| `ListServices` → `ServiceList { (name, iface, handle)… }` | CLI → daemon | Read the service table. |
| `BinderTransact { handle, code, flags, data }` → `BinderReply { status, data }` | CLI/guest → daemon | Route to a stub or the guest that owns the service. |
| `GuestCall { code, data, token }` / `GuestCallReply { status, data }` | Daemon ↔ guest | Deliver a guest service call and its reply. |
| `CreateSurface { width, height, title }` → `SurfaceCreated { … }` + fd | Guest → daemon | Create a Wayland toplevel and shared buffer. |
| `SetSurfaceOptions { surface_id, fps_meter }` → `Ack` | Guest → daemon | Set per-window FPS title display for a surface owned by this connection's process. |
| `SetWindowState { surface_id, state }` → `Ack` | CLI → daemon | Ask the compositor to maximize (`WINDOW_MAXIMIZED`), fullscreen (`WINDOW_FULLSCREEN`), or leave both. `state` may combine only those two bits; anything else is `Error { code: -22 }`, and an unknown surface is `-3`. The resulting `configure` keeps the guest buffer and only moves the window, which is what makes "resize without losing internal resolution" work. Used by `pengudroid window` (see [LIMITATIONS.md](LIMITATIONS.md) §4.2). |
| `SurfaceGeometry { surface_id, … }` → `SurfaceGeometry { width, height, display_width, display_height }` | CLI/guest → daemon | Ask what a surface is showing: the guest's own buffer size versus the window it is scaled into. Send it with `Message::query_surface_geometry`. `Error { code: -3 }` means the daemon has no such surface, which happens normally while an app replaces its window; `-19` means there is no compositor. Used by `PENGUDROID_FOLLOW_RESIZE` to follow a live window resize (see [LIMITATIONS.md](LIMITATIONS.md) §4.2). |
| `PresentFrame { surface_id }` → `Ack` | Guest → daemon | Commit the shared buffer. |
| `PresentYv12` + native fds + lease socket → `Ack` | Guest → daemon → Qt | v27. Gralloc allocation size, stride, usage, allocation ID, crop and handle words. Ack only confirms forwarding; Qt writes `I` on import and closes the socket on release. EOF without import requests SHM fallback. |
| `PresentShm { surface_id, width, height, stride, format }` + fd → `Ack` | Guest → daemon | Snapshot a CPU memfd buffer and present it through `wl_shm`. Android formats 1/2/4/5 are supported; stride is in bytes. `Ack` means the source buffer may be reused; it does not prove that the frame appeared on screen. |
| `GetProp` / `SetProp` / `ListProps` | CLI/guest | Access the property store. |
| `Shutdown` → `Goodbye` | CLI → daemon | Shut down cleanly. |

Errors are returned as `Error { code, message }`, where `code` is a negative errno: `-2` file not found, `-3` unknown PID or surface, `-5` spawn or fd error, `-17` name conflict, `-19` graphics unavailable, `-22` unknown handle, `-32` guest disconnected, and `-110` guest service timeout (5 seconds).

## Local verification

Build and run the workspace checks with:

```sh
cargo build --workspace
cargo test --workspace
```

Tests call the daemon dispatch table through a real `Daemon` instance without opening a process or socket, so they also work in restricted sandboxes.

## Host hardware video API

`pengudroid_hostgpu::video::Decoder` loads the optional host-native bridge and accepts complete compressed access units, flush/EOS and microsecond timestamps. `receive` returns a GPU-owned `HardwareFrame`, input/EOS status, or bounded-frame backpressure. `HardwareFrame::export` duplicates DMA-BUF descriptors and preserves all plane metadata. A frame can outlive the decoder.

`Graphics::present_video_dmabuf` imports a synchronized top-down multi-plane frame directly. Its returned release flag becomes true only at `wl_buffer.release`; the caller must retain the source hardware frame until then. `None` means the frame was dropped before import due to compositor backpressure. This direct host API is not a new socket message and is not yet used by NewPipe. See [HARDWARE_VIDEO.md](HARDWARE_VIDEO.md).

## Hosted settings provider

`Settings.Secure.ANDROID_ID` is a random 64-bit value stored as 16 lowercase
hex digits in `<app data directory>/.pengudroid-android-id`. It survives RPM
updates and both Qt-host storage actions. Removing the ID file itself or the
entire data directory resets it on the next launch. It is not derived
from hardware or the host machine ID. On the first launch after upgrading from
the shared placeholder, apps may require device registration again. An unreadable
or malformed ID file stops binding rather than silently changing the identity.

Known scalar GET replies contain the string under Bundle key `value`. Unknown
scalar values return an empty Bundle. Unsupported `LIST_config` returns a null
Bundle, which Android 13 treats as an empty result. Settings writes and complete
IContentProvider AIDL argument parsing are not implemented.

## Platform migration target

The forward platform target is Android 17 / API 37. A separate local API-37 tree
boots and passes core probes; the default app runtime remains API 33 until the
window/media migration gates pass. See [ANDROID17.md](ANDROID17.md). Hosted audio-focus transaction numbers
are resolved from the loaded framework's generated Stub at ART binding, not from
the APK targetSdk. A complete Android 17 Binder/media adapter is still pending.
