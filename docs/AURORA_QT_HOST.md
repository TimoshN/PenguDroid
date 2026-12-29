# The Qt/Silica presentation host (`aurora-qt` branch)

This branch adds an alternative presentation path for Aurora: **a Qt 5.6 /
Silica application owns the visible window** and displays the Android
guest's frames, while the daemon keeps every other broker responsibility
(binder, audio, surface registry, input routing, properties). The daemon's
own Wayland window is not used for guest surfaces.

```
guest HWUI ──gralloc──▶ daemon (PENGUDROID_QT_HOST=1) ──native handle──▶ Silica app
                          │  wl_surface created but never mapped            │
                          │  status text, surface lifecycle                  │ EGLImage
                          ▼                                                  ▼
                       input queue  ◀── touch/key/geometry/vsync ──  Qt scene graph ── Lipstick
```

## Why

- The window becomes an ordinary Aurora application window: Silica
  lifecycle, cover page, task switcher, input method and window management
  come from Qt instead of the hand-written `wl_shell` +
  `qt_extended_surface` + Maliit clients in the daemon.
- The gralloc frame path is zero-copy on the GPU: the buffer the guest
  rendered into is imported as an `EGLImage` texture in the Qt scene
  graph — the same `hybris_gralloc_import_buffer` →
  `eglCreateImageKHR(EGL_NATIVE_BUFFER_ANDROID)` →
  `glEGLImageTargetTexture2DOES` chain the daemon's EGL presenter uses.
- Input is injected through the same `InputKind` queue the Wayland
  `wl_touch`/`wl_keyboard` handlers feed, so the guest cannot tell the
  difference.

## Pieces

| Piece | Location |
| --- | --- |
| Daemon-side link, wire protocol, event parsing | `crates/pengudroid-daemon/src/qthost.rs` |
| Frame forward + unmapped surface creation + input injection | `crates/pengudroid-daemon/src/graphics.rs` (search `qt_host`) |
| Link lifecycle, main-loop event drain | `crates/pengudroid-daemon/src/server.rs` |
| Daemon env forwarding (`PENGUDROID_QT_HOST`, `PENGUDROID_QT_HOST_SOCK`) | `crates/pengudroid-cli/src/runner.rs` |
| Silica application | `qt-host/` (qmake project, C++14, Qt 5.6) |
| EGL/gralloc importer (C++ twin of `egl.rs`) | `qt-host/src/gralloc.cpp` |
| The surface item + node + input translation | `qt-host/src/androidsurface.cpp` |
| Build + RPM | `tools/build-aurora-qt-host.sh`, `rpm/aurora/qthost.spec`, `rpm/aurora/qthost-maxnext.desktop`, `rpm/aurora/qthost.desktop` |

## Guest visibility and Activity lifecycle

The Qt guest page, main window exposure/minimization and application state
jointly determine whether the Android UI is visible. A transient focus loss
alone must not stop a still-visible Activity. Qt protocol `0x88` and guest
input tag `12` retain the old foreground byte; only an inactive but exposed
window appends `1`. The daemon cancels touches and hides the IME on foreground
loss. NFC and location still use the foreground bit, not mere visibility.
Rebuild the Qt host, daemon/CLI and the GLES shim (`libEGL.so`) together.

The input pump publishes the latest state. An asynchronous Handler wakeup
allows the main Looper to consume it even with no frames pending. On hiding,
`ActivityThread.handlePauseActivity` and `handleStopActivity` stop the top
Activity. Android 17 `Activity.performStop` stops the windows for that token,
including the renderer. On return, `performRestartActivity(record, false)`
precedes `handleStartActivity` and `handleResumeActivity`; the host repairs
the decor surface and requests traversal. Repeated visibility events don't
repeat callbacks. A finish in the background does not resume a covered parent.
The VM and message loop keep running; app-owned workers, network traffic or
custom render loops are not forcibly suspended.

The main-queue waker and the Looper use the same readiness check for work
that needs the focused Android root. Hiding the keyboard still records a
zero inset. While focus is absent this pending update must not wake the
Looper every 20 ms: no root could consume it. Focus restoration independently
wakes the Looper, which can then apply the most recent insets. Activity
requests, configuration changes and memory-pressure checks remain independent.

While hidden, the input pump waits on the GLES shim's input condition variable
for up to 500 ms. A queued event (including window visibility) wakes it without
waiting for that timeout. The short 2 ms poll remains for visible windows,
raw evdev readers, gamepad motion, pending MOVE batches, scripted input and
older shims without an event wait.

To verify, build [the independent fixture](../fixtures/activity-visibility/build.sh)
with `ANDROID_JAR`, `R8_JAR`, SDK build tools and a debug keystore. Package its
APK for the Qt host. Start it, leave it visible for a few seconds, switch to
another app for at least five seconds and return for a few seconds. Run
`python3 fixtures/activity-visibility/check.py LOG` on that launch's log.
Its Handler keeps calling `invalidate()` every 100 ms through `onStop`:
`ticks` must advance while `draws` stays flat, then drawing must resume on
the same Activity after `onRestart`. No camera, microphone or network needed.

ARMv7 check on `.50` (MaxLeanTest 26.41.0, fixture in front, same APK,
boot image and ODEX): only `runtime-bin/pengudroid` changed from r32 to r33.
In three consecutive 15 s windows the guest process used 38.47/30.08/31.24%
of one core on r32 and 22.90/7.65/4.21% on r33. A repeat on r33 gave
10.69/5.58/3.83%. Whole-process usage includes varying app work. In separate
20 s samples the input thread's voluntary switches fell from 8571 to 40 and
the waker's writes from 979 to zero. The waker itself still polls for work.
Three switches back to MAX on r33 preserved both PIDs and resumed drawing;
the independent fixture also passed three cycles.

## Early ART startup on phones

For the automatically discovered single-APK layout the Qt host can start the
supervised launcher **before** `qthost.qml` is loaded. A small Silica component
checks the screen category and status bar height on the actual Qt engine. The
launcher waits for the dedicated daemon, never creating a competing listener.
The daemon supplies the physical Wayland output for the guest surface just as
in the serial path. DPI, frame interval and theme hints are available before
`exec`; no process environment is mutated to publish a window after VM creation.
The surface ID is allocated before the Qt item exists. Initial progress may
therefore be available in the startup log before the Qt link receives STATUS.

The host forwards one private anonymous stream (`PENGUDROID_QT_WINDOW_FD`)
through the launcher and `art-test` to `__art`. After `JNI_CreateJavaVM`, but
before registering Android runtime natives, the guest waits for the host to
wire the actual surface. The host writes one `PDW1` record: three little-endian
u16 values (item width, height and theme bar height), a u8 grant kind (0 none,
1 preview, 2 photo, 3 video), a u8 length and at most 80 ASCII bytes of camera
modes. The handoff can precede the final Silica safe zone. Before binding the
application, an automatically sized guest queries the daemon for the current
Android item size. This is the guest viewport, not a change to the physical
Wayland output. See [guest geometry](#guest-geometry-and-rotation).
The reader checks the theme hint, bounds the read timeout and fails closed on
EOF or malformed framing. With an explicit preview, photo or video profile
and a valid StreamCamera inventory, the same socket carries Camera2 after
the startup record. The grant kind describes the transport, **not** permission
to start a sensor in the background. The broker starts disabled and follows
the host's live foreground and exposure signals. Other profiles close both
endpoints after the handoff. WebView has a separate FD.

Tablets need the final oriented page size. They, explicit guest commands,
external-daemon launches, the interactive camera probe and missing Silica
metrics use the original order. A `serial-window` file beside `ui.log` also
forces that order for comparison. Remove it before timing early launches.
Package the updated host and runtime together. See the [startup measurements](AURORA_MAXNEXT_STARTUP.md).

## The wire protocol

The link uses the same framing as the main control socket (u32
little-endian length prefix + body, fds as `SCM_RIGHTS` ancillary data), so
the C++ side needs no protocol library. `PENGUDROID_QT_HOST_SOCK` selects
the socket (default `$XDG_RUNTIME_DIR/pengudroid-qt-host.sock`); the
daemon listens, the app connects. Tags and layouts are documented at the
top of `qthost.rs`.

- `FRAME` (cpu=0): the complete Android native handle — all fds plus the
  int words — with `stride` in **pixels**. `alloc_id` keys the texture
  cache.
- `FRAME` (cpu=1): one memfd of packed pixels from `software::qt_snapshot`,
  `stride` in **bytes**. Format 0 is opaque XRGB8888; format 5 is premultiplied
  BGRA8888 so the activity and UI can blend over a map even without dma-buf
  export. The `QImage` owns the mapping until Qt finishes its deferred upload.
- `DMABUF_FRAME` (Qt link v2): one immutable, single-plane GLES RGB dma-buf
  with DRM fourcc, byte pitch, offset, modifier and row orientation. Qt
  imports it as `EGL_LINUX_DMA_BUF_EXT` in the scene graph's context, without
  Hybris/gralloc or a `zwp_linux_dmabuf_v1` buffer. `DMABUF_RESULT` reports
  import, failure or discard and bounds the number of frames in flight.
- `STATUS`: loading/error text for the overlay.
- `SURFACE_LAYOUT`: parent surface ID and child rectangle (signed x/y,
  unsigned width/height in parent-buffer pixels). `SURFACE_ORDER` supplies
  a SurfaceView's signed sub-layer and control ID, plus an optional shared
  ViewRoot ID for a popup and its children. `SURFACE_CLOSED` drops
  that layer without closing the activity.
- `WINDOW_SCENE`: activity surface ID, followed by up to 128 ordered pairs
  of ViewRoot ID and effective opacity. The whole list replaces the old one.
- `OPEN_WEB_URL`: UTF-8 URL for the system browser (no extras or FDs).
- `NOTIFICATION`: a verified guest's local notification operation (post, cancel, or cancel all).
- `TELECOM_UPDATE`, `TELECOM_READY`, `TELECOM_ACTION`: VoIP lifecycle and controls between the guest bridge and the Aurora Call API.
- Touch/key/text/geometry/vsync/close/visibility travel back the same way.
- `TOUCH` (0x82, unchanged Qt protocol v2) carries phase, slot and position.
  Main IPC v30 preserves them in one `InputKind::Touch` record (tag 17),
  rather than emulating a left mouse button for every finger. The v2 input
  poll record stores guest x/y at offsets 8/12 and slot/phase as little-endian
  u32 at 16/20. Adjacent moves can coalesce only within the same contact.
  The input pump assigns stable Android pointer IDs to arbitrary slots, keeps
  one gesture root and down time, and sends indexed POINTER_DOWN/POINTER_UP.
  Lifting the first finger must not renumber the remaining finger. Cancellation
  and loss of visibility cancel the gesture, not a series of taps. Rebuild
  the daemon, CLI, EGL and runtime shims together when upgrading from v29.
- `WHEEL` (0x90) carries the surface ID, local pointer x/y and fractional
  horizontal/vertical steps. The daemon maps only x/y to the current guest
  buffer, forwarding all four values as one `PointerScroll` (tag 16, IPC v29).
  The 24-byte `pengudroid_input_poll_v2` record keeps the wheel location
  independent of touch and drag state. The original poll ABI stays 16 bytes.
  Android dispatches one mouse `ACTION_SCROLL` to the foreground input window
  or a higher touchable accessory, with local coordinates and both axes.
  See `fixtures/mouse-wheel` for the scroll-list and dialog checks.

## Web links

An Android app can call `startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)))`
to open an absolute HTTP(S) URL. PenguDroid forwards an implicit browser
intent from the guest that owns the surface to the active Qt host, which
calls QML's `Qt.openUrlExternally()`. No Android browser or content provider
is needed. The guest gets a start result when PenguDroid dispatches the
request, not when the browser finishes opening or loading the page.

This does not intercept links an app handles in its own WebView, or
intents addressed to a specific Android component/package, custom URI
schemes, or Custom Tabs. The direct Wayland path is unchanged. This
requires matching guest/shim and daemon binaries.

## In-app links

An `ACTION_VIEW` with `Intent.setPackage()` targeting the hosted app can
open a local activity without naming the component. The Binder broker uses
one enabled, unambiguous `DEFAULT` handler declared for the URI scheme in
the APK manifest. It does not infer a match from filters with additional
host, path or MIME constraints. This path does not handle selectors or
categories and never forwards the URI to the Qt browser bridge.

For a package-scoped `queryIntentActivities` probe with `ACTION_VIEW` and
`CATEGORY_BROWSABLE`, the broker also recognizes exact literal targets from
DEFAULT + BROWSABLE filters. A scheme, host and optional path may be split
across `<data>` elements in one filter. Patterns, ambiguous handlers and
resource references are not inferred. This query alone neither verifies domain
ownership nor registers Aurora browser callbacks.

### Returning from the Aurora browser

Packager templates with RuntimeManager support (`template/qt-host.open-uri`)
can publish `OpenURI;Start` for explicitly exported, enabled activities without
permission requirements. Packager limits registration to literal package-named
schemes and exact HTTPS paths containing the Android package as a segment in
an `autoVerify` filter. It does not claim whole web domains or verify App Links.
Aurora and the browser decide whether to offer or open the link.

The host compares the encoded destination with `openUriTargets` in the packaged
metadata. It forwards the full URI, including the original query and fragment,
through the supervised guest's private stdin pipe, not argv, environment values
or a file. The main Looper dispatches a `VIEW`/`BROWSABLE` intent to a single
matching enabled, exported activity. The app must still validate the response,
including any OAuth state. There is no sign-in emulation.

The host sets the resolved component on the original intent, preserving
its data and extras. For a top `singleTop` or `singleTask` target or a launch
with `FLAG_ACTIVITY_SINGLE_TOP`, the framework delivers `onNewIntent` between
pause and resume. A forwarding activity that finishes in `onCreate` is never
shown: its caller stays paused until the queued finish, so it can receive the
forwarded intent before resuming. This also applies to the launcher. If no
caller exists, the host creates the target instead of attempting `onNewIntent`
on the finishing launcher. Stage 25 and the warm-up timer start with the first
activity that survives `onCreate`. This does not implement general task-stack
search or `CLEAR_TOP` across arbitrary live activities.

Hosted activities use distinct task-manager `BinderProxy` tokens. Android 17
skips local recreation for a plain in-process `Binder` (embedded activity).
The matching CLI and shim must be installed together. After initial resource
lookup the host supplies an empty configuration delta for `Activity.recreate()`.

## Back and activity results

The Qt edge gesture sends an ordinary Back key. The focused view (including
a WebView) and activity can consume it. If the framework falls back to
`IActivityClientController.onBackPressed`, the broker validates the activity
token. An unhandled Back at the original Qt launcher root leaves the app
open. This does not veto an explicit `finish()`: an activity may already
have dismantled its UI. For a non-root fallback the broker calls the
supplied local `IRequestFinishCallback` before the one-way transaction completes.
Android posts the finish on the activity's handler. The host does not
force a WebView history change or pop a window based on its position.

For a new hosted activity started for result, the host keeps the original
caller token, request code and optional fragment identifier. On finish,
Android delivers pending results to the caller before its next `onResume`.
This covers cancellation and ordinary result Intents, not returning file
descriptors or other Binder objects, or removing an entire task.

The host requests a final RESUMED state, as Android 17's
`ResumeActivityItem` does. This clears a stale `mStartedActivity` before
result delivery. If the caller opens a child from its first `onResume`,
the framework can defer attaching the caller's window until the child
finishes. Never call `makeVisible` with a null decor during that interval.
To exercise this path, launch the [visibility fixture](../fixtures/activity-visibility/build.sh)
with `--component org.pengudroid.visibility.ResultActivity` and run
`python3 fixtures/activity-visibility/check.py --result LOG` on that
launch alone. Receiving the result without drawing the caller is a failure.

When the last activity finishes, the Qt host must not keep displaying its
retired frame. The main Looper drains all queued transitions first (a finish
may launch a replacement). If the stack is still empty, the guest releases
GPS and leaves the Looper. The launcher then reports a normal exit to Qt.
A Back consumed by the application, a hidden window or a temporary loss of
surfaces does not trigger shutdown.

## Authenticator metadata and hosted startup

`PackageManager.checkPermission` returns `PERMISSION_DENIED` for packages
absent from the hosted user, even if the caller requests no location
permissions. The broker registers the framework's
`IPermissionManager.checkPermission` transaction independently of GPS.
An empty success reply would decode as a grant and could cause clients to
wait for a registration reply from a service that is not installed.

Float manifest values retain their Android `Bundle` type.

### Local Android accounts

Before application binding the CLI installs an in-process `IAccountManager`
for the hosted package (user 0). The framework's `AccountManager` remains
responsible for its public API, callbacks and futures. The bridge resolves
only enabled `android.accounts.AccountAuthenticator` services from the
hosted APK, using its Resources and the framework `AuthenticatorDescription`.
It does not import Aurora accounts or share credentials across applications.

The local store supports explicit add/remove, rename, listing by type,
passwords, string user data, token caching and invalidation, and account
visibility within the hosted scope. Password changes drop cached tokens.
Interactive requests bind to the declared local authenticator, not an
external account provider. The app still has to implement authentication.
Unsupported operations such as cross-profile copying, session transfer and
multi-account feature filtering do not synthesize successful responses.

A single guest process owns the store. A write replaces an encrypted file
in the app's no-backup directory before returning success. AES-GCM uses
AndroidKeyStore with a package/user-specific alias; this is PenguDroid's
**software** keystore, not hardware-backed protection from the guest itself.
A lost key or failed integrity check does not reset the store. Never include
account storage or the keystore directory in diagnostic bundles.

Rebuild `runtime/accounts/classes.dex` with `runtime/accounts/build.sh`
using `ANDROID_JAR`, `R8_JAR`, and optionally `JAVA` and `JAVAC`. For an
isolated ART test, pass `--fixture /absolute/path/test.dex` instead. Load
that DEX with the system class loader as parent and invoke
`org.pengudroid.runtime.AccountFixture.run(Context)` after binding. It uses
its own random package scope, temporary directory and key, not the current
app's accounts. The fixture is not in the production DEX.

### Original APK libraries

`pengudroid launch app.apk --backend art --original-libs` (or
`PENGUDROID_ORIGINAL_LIBS=1` in the prefix's `pengudroid.env`) is an opt-in
ARMv7/AArch64 mode for testing trusted APKs. The launcher extracts the
process ABI's flat `lib/<abi>/*.so` entries from the base and split APKs
into a new private directory below `code_cache`. Files are read-only,
duplicates fail the launch, and the supervisor removes the directory when
ART exits. The application class loader sees this directory, but it is
not added to glibc's startup library path.

Some native loaders read ELF dynamic entries directly. Bionic keeps pointer
values relative to the load bias, but glibc usually rewrites writable tables
with absolute addresses. Adding the load bias twice is invalid.

For an original-libraries Qt RPM, set `PENGUDROID_QT_GUEST_PROVIDERS=1`
**at build time** to use distinct `liblog.so`, `libdl.so` and `libm.so` names.
Their entry points forward to the preloaded shim or ABI-compatible host
functions. Before signing, the converter marks the RELRO-covered
`PT_DYNAMIC` tables of the staged shim and all top-level platform DSOs
(`lib/*.so`) read-only, including indirect framework dependencies. It
does not recurse into package subdirectories. Aurora's glibc 2.38 then
leaves their pointers relative.
This does not change `PT_LOAD` permissions, edit host loader structures,
modify APK files or make other glibc modules Bionic-compatible.

The API level and application target are separate values. The native
loader and ART share the manifest target; startup checks the target
returned by the NDK after `VMRuntime.setTargetSdkVersion`. The shim exports
`android_get_device_api_level@LIBC_Q`, the target getter at `LIBC_N`,
and the runtime setter at `LIBDL_ANDROID`. The distinct guest `libdl.so`
forwards the target getter and `android_dlopen_ext@LIBC` to that same
shim, with `dl_unwind_find_exidx@LIBC` only on ARMv7. This does not add
support for Android linker namespace isolation or RELRO sharing.

The guest `libc.so` also exports the ordinary calendar functions, including
`time` and `gmtime_r`, against `LIBC`. Their `time_t` is 32 bits on ARMv7
and 64 bits on AArch64. ARMv7's explicitly named `time64` APIs are separate.
For stdio, the shim maps `__sF` entries at the Bionic stride (84 or 152
bytes, respectively) to host standard streams. `setvbuf` translates these
pointers but passes through a `funopen` cookie stream.

Bionic passwd and group lookups use Android's built-in AID names and
per-user application, isolated and group ranges, not the host NSS database.
Vendor-specific account files are not implemented. The ARMv7 passwd layout
omits `pw_gecos`; passing it to glibc would write beyond the caller's struct.
These lookups do not change the process credentials or native UID queries.

On ARMv7 and AArch64, `pthread_self`, `gettid`, `pthread_gettid_np` and
`pthread_getcpuclockid` are available through the Bionic `LIBC` node.
For another live host pthread, the shim derives its Linux TID from the
NPTL per-thread scheduler clock ID, not from the caller or a private
pthread structure offset. The guest libc fixture queries both threads
while they are alive and compares the results with their own kernel TIDs.

Test this layout with `bash crates/pengudroid-shim/tests/guest_providers.sh
arm /path/to/libpengudroid_shim.so /path/to/aurora-sysroot` or the matching
`aarch64` arguments. Use a matching cross GCC and the Aurora target sysroot;
other glibc versions may treat read-only dynamic tables differently.

The shim handles these paths before glibc: Android packed relocations
may otherwise be silently ignored. ELF preparation and relocation happen
in process memory only. Private dependencies stay in the same directory;
system sonames use the runtime providers. This requires a matching shim
built with `memdl`, not the general cache fallback switch. The mode does
not supply a Bionic process or emulate a private linker's internal data.
NativeBridge, NativeActivity and cross-ABI loading are not supported here.

For loader diagnostics, `PENGUDROID_DEBUG_MEMDL_STOP=libname.so` (or `1`
for every root) stops the helper with `SIGSTOP` immediately before that
library's constructors. The log reports the helper PID, ELF bias, init arrays
and `JNI_OnLoad` when exported. Resume with `SIGCONT`. Debugger attachment
remains subject to the normal OS permissions, including Yama. This mode is
not for ordinary launches.

Within a load group, the shim searches private dependencies breadth-first
in `DT_NEEDED` order. Constructors run dependency-first and finalizers run
in reverse. Reopening an already mapped library (including a dependency)
acquires a reference to the same object. `RTLD_NOLOAD` never maps a new
object; `RTLD_NODELETE` pins the group after its last close. A dependency
handle searches that dependency and its children, not its parent's private
exports. Separately loaded roots do not yet share all common dependencies.

The memory loader keeps ELF symbol versions. Private relocations and guest
`dlvsym` select versions by name, not by the object-local numeric index;
`dlsym` picks the default export. Only runtime providers may fall back to
an unversioned host implementation for a versioned import. Guest lookup
translates the ARMv7 Bionic `RTLD_DEFAULT` and `RTLD_NEXT` handles; on
AArch64 they already match the host. This does not emulate Bionic's full
caller-dependent namespace search.

For a single-APK Qt test RPM, use
`tools/build-aurora-apk-qt-host.sh --original-libs BASE_RPM NEW_RELEASE QT_HOST_BIN RUST_ARTIFACTS`
with a matching Qt host and generic unified build. The converter keeps the
intact APK as the only source of app libraries and installs the runtime as
`/usr/libexec/<package>/pengudroid` (0755). Existing packages with a
non-executable `runtime-bin/pengudroid` still use the legacy interpreter.

### Optional native library loading

The opt-in `PENGUDROID_MEMDL` fallback is shared between ARMv7 and AArch64.
The default `memdl` Cargo feature includes the loader but does not enable
it at runtime. Build `pengudroid-shim` with `--no-default-features` to
exclude it entirely, even if a launch profile requests it.
It loads only the process's own ELF class: an armv7hl package still needs
`armeabi-v7a` native libraries, even on a 64-bit kernel. ARMv7 uses REL,
eager PLT binding, dynamic TLS via `__tls_get_addr`, and ARM EHABI unwind
tables. Static TLS, ARM GNU TLS descriptors and text relocations are not
supported. As for normal guest loading, softfp calls with floating-point
arguments require ABI wrappers. To exercise the preload shim under QEMU,
run `bash crates/pengudroid-shim/tests/memdl.sh arm /path/to/libpengudroid_shim.so`
or use `aarch64` with the matching shim.

The opt-in AArch64 `aurora-yandex-taxi-test` shim confirms the exact Go
5.98.6 APK, cache DSO and packaged library digests before enabling its CLI
adapter. To build without a copy of the cache DSO, use
`bash tools/diagnostics/build-aurora-yandex-taxi-test.sh BASE_RPM NEW_RELEASE OUTPUT_DIR`
with a regular release-1 RPM. In the app's `pengudroid.env`, set
`PENGUDROID_MEMDL=1` and set `PENGUDROID_MEMDL_DIRS` to the absolute path of
the guest's private `data/ru.yandex.taxi/cache` directory. The original APK
creates its library at runtime; ELF preparation is in memory only. Supplying
`ORIGINAL_SO` before `OUTPUT_DIR` builds the packaged-library variant
with the loader compiled out of the shim.

Go normally runs its `:passport` startup delegate in another process. The
test host calls that delegate once after application binding, after the
app's own provider starts and before Chromium creates the WebView profile.
This is a single-process compatibility experiment: it does not provide a
separate Android process or separate simultaneous WebView profiles.

The same opt-in adapter handles a Back quirk specific to this verified
build: Go removes its last route before calling `finish()`. Keeping that
activity alive afterwards leaves a blank window. On the main Looper, the
adapter checks the tracked key target, active and saved navigation stacks,
top Back handler and side-page state. Only at the last SuperApp route it
offers Back to the feed and cancels the key-up before it can pop that route.
The framework still receives the release to clear key tracking.

The same test shim also recognizes the worker pool of the packaged
`libmaps-mobile.so` by its path, SHA-256 and exact AArch64 thread entry.
On an already attached pool creator it warms the library's own cached
`Build.DEVICE` query before the workers start. Otherwise a background
worker can synchronously queue that query while holding locks needed by
`MapBinding.setMapStyle` on the main thread. The adapter does not replace
the device value or modify any of MapKit's locks.

## Scripted input diagnostics

`PENGUDROID_SYNTH_CLICK` and `PENGUDROID_CLICK_TEXT` schedule taps on the
input pump. Their delays, the 80 ms press, and the subsequent SurfaceView
checks are polled alongside real input, not sleeps before input processing.
A physical Qt touch or button event cancels outstanding scripted taps to
avoid replaying them on another screen. SurfaceView checks still run.

## Local Android notifications

The Qt-host runtime bridges standard `NotificationManager.notify()`,
`cancel()` and `cancelAll()` operations to Aurora's system notification
service. Posting with the same Android tag and id updates the existing
entry; the host does not need to be in the foreground. Applications can
create and query notification channels within the current Android process.
A channel with importance `NONE` suppresses posting; low-priority channels
do not request sound. Aurora's own notification permissions and settings
still apply. Private notifications carry a single-line sender and text preview
and are marked private for Aurora's lock-screen policy. Secret notifications
never forward the guest title or body. Player notifications marked
`CATEGORY_TRANSPORT` are not forwarded, regardless of the guest package.
Group summaries, service posts and pre-launch message history are filtered
before forwarding by default. See [per-app notification settings](../runtime/notifications/README.md#per-app-settings)
to configure direct messages, groups, broadcasts and other filters in
`pengudroid.env`. The stricter `PENGUDROID_NOTIFICATIONS_MESSAGES_ONLY=1`
requires Android's message category. These filters do not affect Aurora Call.

Only plain-text title/body are bridged. Custom Android layouts, images,
action buttons, `PendingIntent`, foreground-service notification hooks
and active-notification queries are not mirrored. This does not deliver push
notifications to an Android process that is not running. Use matching
guest/runtime and daemon binaries.

## Android VoIP and the Aurora Call API

In Qt-host mode a guest declaring `android.permission.MANAGE_OWN_CALLS`
can register its own VoIP `PhoneAccount`. `--calls` and the Aurora
`Call` permission enable the host side (both are set in the MaxNext
desktop entry). The bridge is available to the guest only once Qt has
successfully registered with `org.nemomobile.voicecall`. If Aurora
rejects that registration, legacy `isIncomingCallPermitted` and
`isOutgoingCallPermitted` return false so an app like MAX can use
its non-Telecom path.

The Android bridge binds a declared in-app `ConnectionService` for
`addNewIncomingCall` and `placeCall`, or accepts a transactional `addCall`.
Qt exports the live call through
[Call API](https://developer.auroraos.ru/doc/software_development/reference/communication/call_api).
Aurora presents its system call UI. Answer, reject/hang up and hold controls
return to the guest through the same call session; the Android app still
owns the actual VoIP connection. No call is dialled through the SIM or
the system's default phone account. No call-log/redial URI is exported.

The APK and Qt host must be running; this does not add background push/wake,
cellular calls, DTMF, or synchronization of audio devices with Aurora's
Phone UI. The bridge does not carry microphone or video frames. Update the
guest/runtime and daemon together. For a synthetic call without real numbers
or network signalling, see [the Telecom probe](../fixtures/telecom/README.md).

## Isolated Android services

PenguDroid hosts ordinary Android services inside the app's ART process. It
rejects start and bind requests for services declared `android:isolatedProcess`
instead of running them with the app's identity. This also applies to the
Aurora Telecom bridge. PackageManager still exposes their manifest metadata;
there is no separate Android isolated-process runtime. Features requiring one
(such as Telegram's widget engine) are unavailable.

On Dialog-S (`.110`), Telegram 13.4.6 from telegram.org previously exited
when its widget engine applied its process-wide seccomp filter inside the
main guest. With both isolated widget service binds rejected, the original
APK reached the phone-number screen through Qt-host (RPM release `2`).
Account sign-in and messaging were not tested. The [Aurora isolation
probe](../fixtures/isolated-service/README.md) verifies private Binder RPC
between two ART processes. It also starts the original `WidgetEngineService`
in a restricted companion. The stock filter rejects syscalls needed by Binder
RPC, but a separate Unix-stream fixture using `read`/`write` after `onBind`
passed a descriptor query and relayed metadata from the real engine's `record()`
callback for a fixed HTML widget session. It does not expose a remote Binder or
render a widget in the Telegram UI.

## Android power requests

Guests declaring `android.permission.WAKE_LOCK` can hold
`PowerManager.PARTIAL_WAKE_LOCK`. The bridge aggregates their Binder tokens
into a request to Aurora's [`Nemo.KeepAlive.KeepAlive`](https://developer.auroraos.ru/doc/5.2.1/software_development/reference/system_utils/keepalive/all-types/keepalive).
Android's WakeLock still handles refcounts and timed releases. This prevents
suspend under Aurora policy even while the host is in the background,
without forcing the display on. Tags and work attribution stay in the guest.

A visible Android window with `FLAG_KEEP_SCREEN_ON` (including flags from
`View.setKeepScreenOn`) separately requests
[`DisplayBlanking.preventBlanking`](https://developer.auroraos.ru/doc/5.2.1/software_development/reference/system_utils/keepalive/all-types/displayblanking).
Qt applies it only while the guest page is active and rendering in the
foreground, not while a file picker, cover, or another app is shown. Neither
operation wakes a stopped guest or bypasses Aurora power policy. Proximity,
legacy display WakeLocks and the direct Wayland path are unchanged.

The daemon drops both requests on guest disconnect (including process death),
and the Qt host drops them if the daemon link breaks. Use matching runtime,
shims, and daemon (main IPC v21). See the [power probe](../fixtures/power/README.md).

## Local media routing

The framework initializes `MediaRouter` even for local playback. The display
service returns the framework's default `WifiDisplayStatus` (Wi-Fi display
unavailable, no displays), not a null parcelable. This does not enable casting.
A null reply interrupted the first construction of Telegram 13.4.6's
`PhotoViewer` inside `MediaRouteButton`. A later tap reused the incomplete
viewer and threw repeatedly in `onMeasure`, leaving a full-screen window
receiving input without drawing. See [the media-route probe](../fixtures/media-route/)
for an account-free regression test.

## Android surface identity

The API-37 Binder bridge assigns distinct handles and layer IDs to
`SurfaceControl` creation requests, and keeps a window's root ID stable
across its relayouts. The BLAST bridge associates the native producer with
that ID through `SurfaceControl::getLayerId()`; replacing its buffer or
rebuilding a queue does not change the control's identity. EGL uses this
association to avoid guessing that a BLAST-backed child is a
`SurfaceTexture` merely because its dimensions differ from the root.

When Android copies a BLAST queue into a Surface, the Qt guest matches
`SurfaceView.mBlastBufferQueue.mNativeObject` on the calling thread. It
captures the view's `mSubLayer`, `mScreenRect` and owning popup's ViewRoot
identity. Both EGL and BLAST video use `CreateSurfaceView` (main IPC v30).
The host receives layout and order before any buffers. Each window is
composited as a group: negative sub-layers, window, then sub-layers at Z >= 0.
Equal sub-layers use control creation order, not the first completed swap.
A popup's video stays above the activity but below the popup controls even
when HWUI replaces the popup producer. Input remains with the activity.
TextureView producers stay offscreen.

### Internal GLES compositor

`PENGUDROID_COMPOSITOR=internal` selects PenguDroid's native GLES compositor.
Set it in the **host** environment, not the guest launcher. Under RuntimeManager
create an empty `internal-compositor` file in the host cache (beside `ui.log`)
and restart the app. An explicit environment value wins; `qt` or no selection
keeps the original per-layer Qt scene graph. The single-layer `--selftest`
alone does not exercise blending.

* [native/compositor](../native/compositor/) has no Qt dependency. It resolves
  window order and normalized destination/source rectangles for both paths.
  The internal path draws those quads bottom-to-top using premultiplied
  source-over blending, multiplying **both** RGB and alpha by inherited opacity.
  The output uses the top activity's pixel dimensions, not the scaled QML size.
* The compositor runs in the host process at scene-graph sync, **not** in a
  separate daemon context. [CompositorOutput](../qt-host/src/compositoroutput.cpp)
  reuses existing gralloc/EGLImage, dma-buf and CPU snapshot imports. Qt Quick
  presents one texture, provides the GL context and still owns the Aurora UI
  and input. There is no new wire format, GPU readback or cross-context copy.
  CPU snapshots still require their original upload. One full-opacity root
  bypasses the pass entirely.
* Three lazily allocated RGBA textures are reused on the same GL command
  stream (about 30.4 MiB at 1080×2460 with RGBA8). GL ordering protects output
  reuse; a shared EGL_KHR_fence_sync fence after the pass protects leased YV12
  input buffers until the last read completes. Without fences the host finishes
  GL work before returning a lease. This is not a producer-side transaction
  linking independently delivered Android window and decoder updates.
* `internal GLES ... layers=N, Qt textures=1` in `ui.log` confirms a composite
  was submitted, not physical scanout. A failed initialization, allocation,
  draw or texture wrap falls back to the full Qt stack for that session.
  The extra GPU pass can cost bandwidth; compare `guest-frame-profile` traces
  on the same device before drawing FPS conclusions.

Standalone checks (Mesa EGL, no Qt required):

```sh
c++ -std=c++17 -DEGL_NO_X11 native/compositor/compositor.cpp \
    qt-host/tests/compositor_test.cpp -lGLESv2 -lEGL -o /tmp/pd-compositor-test
EGL_PLATFORM=surfaceless /tmp/pd-compositor-test
```

For the end-to-end Qt Quick check build `qt-host/tests/compositor_host.pro`
with qmake and make. Run `compositor-host-test` on an EGL-backed Qt platform
(on desktop X11 use `QT_XCB_GL_INTEGRATION=xcb_egl`). It feeds CPU frames
through the real surface item, checks output pixels while moving a popup and
asserts that two Qt layers become one. Neither fixture requires an APK.

### Window stack and composition

The hosted process has no Android system_server. Instead, the main Looper
reads WindowManagerGlobal's registered roots, matches attached windows by
Binder token, and projects that tree into a bottom-to-top `WindowScene`.
The guest sends changes as one packet; alpha and visibility propagate through
attached windows. Separate application windows use their registration order.
The Qt host matches the snapshot to imported textures at scene-graph sync.
It chooses one producer per logical window, clips SurfaceViews to the owning
window and the display (adjusting UVs), and reuses the draw list for ordinary
frame or geometry updates. Before the first stack update, unknown windows
can draw in provisional order rather than blocking startup. After that,
uncommitted and removed roots cannot reappear through late buffers.

Android 17 source references:
[WindowManagerPolicy](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/android17-release/services/core/java/com/android/server/policy/WindowManagerPolicy.java)
and [WindowState](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/android17-release/services/core/java/com/android/server/wm/WindowState.java)
for subwindow Z and ties;
[SurfaceView](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/android17-release/core/java/android/view/SurfaceView.java)
and [LayerHierarchy](https://android.googlesource.com/platform/frameworks/native/+/refs/heads/android17-release/services/surfaceflinger/FrontEnd/LayerHierarchy.cpp)
for relative order; [LayerSnapshotBuilder](https://android.googlesource.com/platform/frameworks/native/+/refs/heads/android17-release/services/surfaceflinger/FrontEnd/LayerSnapshotBuilder.cpp)
for inherited properties. This projects app windows, not the system-wide
WindowManager or arbitrary SurfaceFlinger transactions. Window order/opacity
and decoder frames are not a single fence-synchronized buffer transaction.

`PENGUDROID_TRACE_SURFACE_GRAPH=1` shows guest snapshots. Qt frame profiling
logs the resolved `window scene` with surface IDs, bottom first. See
`qt-host/tests/windowcomposition_test.cpp` for the CPU-only ordering test.

On Dialog-S (.110), Telegram 13.4.6-24, the observed stack with the viewer
menu open was activity → video → viewer controls → menu. Dismissing the
menu removed just its plane. Across six additional control toggles and a
partial drag, the video stayed in the draw list until viewer dismissal.
The trace counts list rebuilds, not physical display frames.

Input follows the same flattened window order. LayoutParams types are not
Z values: a newly added application dialog (2) can cover a viewer (99).
The input pump uses the scene's ranks only for the corresponding mRoots
generation, preserving focus eligibility, popup touch regions and gesture
capture. Before publication, ordinary application windows use insertion
order rather than their numeric type.

### Direct import of CPU-written YV12 video

The Qt launcher selects `PENGUDROID_VIDEO_ZERO_COPY=window` on ARM32
and ARM64 Hybris gralloc unless overridden or using a forced SHM/dma-buf
backend. This covers YV12 allocations inside `ANativeWindow_lock`.
The source-built ARM32 player selects `1` to include Codec2 blocks,
independently of whether libavc or StreamCamera decodes the video.
Set `PENGUDROID_VIDEO_ZERO_COPY=0` to force the original memfd path.

For software decoders the output is a CPU-writable gralloc
texture. The guest passes the native handle and a release socket through
the daemon (IPC v27 `PresentYv12`, Qt tag 0x13). Qt registers the handle
in its own process and samples an EGLImage directly. No SHM snapshot, CPU
YUV conversion or RGB texture upload occurs on success. A 720×1280 frame
uses 736×1280 storage and a 720×1280 source crop. Qt respects the crop
and top-down orientation independently of ViewRoot clipping.

A daemon Ack is **not** a release fence. The BLAST consumer holds at most
two BufferItems, including the currently displayed image on pause. Qt
sends an import byte, waits for previous draws with glFinish on texture
retirement, then closes the corresponding lease. The 750 ms pending-frame
watchdog never releases a displayed texture. Failed import or a discarded
pending frame retries the still-acquired buffer via SHM and disables direct
presentation for that queue. Allocation failure uses memfd from the start.

On .50 the synthetic probe cycled four quadrant patterns through two
textures. A separately instrumented Qt test host checked four framebuffer
pixels after rendering: 24/24 patterns matched, including repeated writes
to the same allocation. Setting `PENGUDROID_QT_DISABLE_YV12=1` on the host
forced SHM fallback with the first pattern intact. The diagnostic readback
is not compiled into the application host. This test measures correctness,
not decoder performance, physical scanout or playback of a particular clip.

### Native software producers

In Qt-hosted ART, ANativeWindow_fromSurface returns the framework producer
even without opting into framework asset objects. Geometry, lock and post
go through libandroid into the real BufferQueue. The NativeActivity sentinel
is not an Android window and never enters that path.

The hosted GraphicBufferMapper now owns the same virtual Gralloc4Mapper
backend as the inlined constructor path. API-37 Surface::lock calls its
lock slot directly. For memfd YV12, aligning luma stride to 32 makes each
chroma stride a multiple of 16. A 720×1280 frame uses 736/368-byte rows;
the visible width remains 720. BLAST resolves the all-zero producer crop
to full visible buffer bounds, not to the padded stride or View size.
Explicit crops remain subject to normal bounds validation.

On ARMv7 (.50), the [software-window probe](../fixtures/software-window/)
reproduced a failed first lock and type-99 input behind the modal dialog on
the 13.4.6-25 runtime. With the changes, six posts completed, the daemon
accepted a 720×1280 frame, and the first synthetic click dismissed type 2.

A popup can lose its EGL producer before the first replacement frame is
ready, for example when Telegram toggles playback controls. During Qt sync,
import pending frames before retiring textures. Keep the last usable frame for each
visible logical window in its original stacking position. A successful
replacement import or a snapshot hiding/removing the window ends the hold.
Before the first snapshot, a live SurfaceView in the same root can also
bridge a replacement. Changes to `mRoots` bypass the normal layout throttle
so removal doesn't need another Looper wakeup.
With frame profiling enabled, `popup handoff` logs the number of syncs
bridged. See `qt-host/tests/popuphandoff_test.cpp` for the CPU-only test.

BLAST updates refresh the destination independently of the decoder's buffer
and source crop. Unmatched queues, explicit `PENGUDROID_VIDEO_X/Y` overrides
and non-Qt hosts retain the original independent subsurface path.

Regression check on Dialog-S (AArch64), 2GIS `7.32.0.641.22`: search for
Kazan, collapse the city card, pan and zoom, then toggle traffic under
**All layers**. Both the map and the controls must stay visible. The UI
submitted first (`mSubLayer = -1`) and the map second (`-2`), both at
1080×2460. `PENGUDROID_TRACE_SURFACE_GRAPH=1` logs the BLAST associations;
it is not required for composition.

For video, a layout snapshot alone misses parent canvas transforms during
a gesture. The [SurfacePosition bridge](../runtime/surface/) observes HWUI's
RenderNode bounds. The callback records only the latest rectangle for the
live control. The BLAST consumer sends changes via `SetSurfaceViewRect`
even while paused; Qt updates the destination of the same texture without
reallocating the surface or waiting for the next decoded frame. A lost
position hides the layer until bounds return. Rebuild the embedded DEX with
`runtime/surface/build.sh` using `ANDROID_JAR` and `R8_JAR`.

Regression check on Dialog-S (.110), Telegram 13.4.6-21: drag a paused video
down partway, release, then swipe to dismiss and reopen it. The trace showed
109 acknowledged destination changes before UP on a single surface, then
a return to [0,270,1080,2190]. These are geometry updates, not an FPS count.
Live SurfaceControl reparenting, arbitrary crop paths and non-axis-aligned
transforms are not reproduced.

On AArch64 the Packager replaces the Android `libGLESv2.so` dispatch
facade with [forwarders](../tools/build-aurora-gles-forwarder.py), so
explicit GL lookups use the same host EGL bridge as linked GL calls.

## Android LocationManager

For an APK declaring `ACCESS_FINE_LOCATION`, select `Location` when building
its RPM and allow it in Aurora. The desktop entry passes `--location` to the
Qt host. The guest uses its **own Sailjail-filtered system D-Bus connection**
to GeoClue, and starts the GPS source only for an active foreground request.
Like QtPositioning, the bridge calls `org.freedesktop.Geoclue.AddReference`
on the new master client before `SetRequirements` and `PositionStart`. When
hidden or when there are no active requests it calls `RemoveReference` on
that same connection before closing it. The permission probe also balances
its reference without starting GPS. Closing the bus alone can leave a client
in GeoClue on Aurora 5.2.
Aurora system geolocation must also be enabled; the bridge does not change it.

The local Android service supports listener updates/removal, last location,
and cancellable current-location requests. `gps` and the Android `fused`
provider name both use the same Aurora GPS source; `passive` only observes
fixes already requested by another listener in the guest. The bridge forwards
the timestamp and reported accuracy, and includes altitude and matching
speed/bearing when available. It does not invent a fix when GeoClue has none.
Background location, coarse-only access, the separate network provider,
PendingIntent updates, geofences, geocoding, and raw GNSS data are not supported.

For a single diagnostic launch, `PENGUDROID_TRACE_LOCATION=1` reports the
first sample state and the first successful non-null Android listener callback
without logging coordinates. A GPS request or an acquiring indicator alone
does not mean a fix was delivered.

The embedded DEX is built by [runtime/location/build.sh](../runtime/location/build.sh).

## Android light and dark mode

The Qt-host launcher reads `/desktop/jolla/theme/color_scheme` with libdconf:
Silica's `0` (light on dark, the default) maps to Android `UI_MODE_NIGHT_YES`,
and `1` (dark on light) to `UI_MODE_NIGHT_NO`. The first value is applied
before `Application.onCreate`. A dconf subscription then forwards changes
over the existing launcher-to-ART settings pipe, independently of status-bar
inset overrides. No new daemon protocol is required.

The Android main Looper preserves the other configuration fields, refreshes
resources (including `values-night`), and dispatches configuration changes
to running components and views. Hosted activities receive the change in
place, not through an activity relaunch; layouts that only read their colors
at creation may need a restart. Apps that override their theme keep that
choice. See the [theme probe](../fixtures/theme/README.md).

## Orientation

The device's gralloc/EGL-image path presents HWUI output in the GL
convention (buffer row 0 at the bottom). The daemon's device-verified
quad maps texture `(0,0)` to the screen's bottom-left; the Qt node
reproduces exactly that layout, so no flip is needed for guest frames. CPU
frames are top-down (the `wl_shm` convention) and render unflipped. The
`AndroidSurface.flipY` QML property toggles the gralloc orientation for
other devices.

## Native APK assets and framework DEX paging

The shim's `AAssetManager` keeps the ZIP index for the process lifetime,
not a `Vec` containing the entire APK. A root-owned, read-only installed APK
is mapped privately with read-only permissions. The kernel faults in the
directory and requested entries; the virtual mapping size is not resident
memory. For writable or user-owned files, or if mapping fails (including
on address-space-constrained ARMv7), the shim reads only the needed ranges
with positional I/O. Both paths retain the original inode across package
replacement. An open `AAsset` still owns its extracted bytes until close.

### Framework DEX paging

Enabled by default for ART activities, independently of the package,
window system and device model. Set `PENGUDROID_BOOT_DEX_ON_DEMAND=0`
in the guest's `pengudroid.env` and restart to opt out.
With an imageless boot, ART still reads and verifies the boot
DEX files in `framework.jar` normally. After the first visible activity
layer and an eight-second grace period, a worker drops resident pages from
clean, read-only private mappings of that file once. It also asks Linux to
evict those file pages from its cache. ART keeps its mapped addresses; later
accesses fault pages back in. The APK, verification and Java heap are not
changed.

This reduces the resident file-backed working set after startup, not the
initial verification cost. First use of a feature may incur extra storage
I/O. Removing the override and restarting restores the package default.

### 2GIS memory on KVADRA_T (.119)

Two runs per mode, 2GIS 7.32.0.641.22 in a separate package, same APK,
CLI, EGL shim and Qt host, warmed offline map, synchronous DMA-heap
presentation. Read the Android guest's `/proc/PID/smaps_rollup` and
`smaps` approximately 26 seconds after detecting the first SurfaceView.
Numbers are MiB of proportional resident memory (PSS), not peak RSS,
virtual size or device-wide memory. DEX paging was explicitly selected
per launch to isolate it from the APK change. These measurements predate
the allocator defaults.

| Mode | Guest PSS | Anonymous PSS | framework.jar PSS |
| --- | ---: | ---: | ---: |
| Previous asset reader | 1106.5 / 1095.0 | 762.3 / 746.0 | 46.4 / 46.4 |
| File-backed asset reader | 810.9 / 806.6 | 451.1 / 430.9 | 46.1 / 46.4 |
| File-backed + DEX paging | 774.2 / 765.2 | 437.3 / 424.1 | 19.7 / 19.0 |

The 310.5–310.8 MiB anonymous region disappeared. The new 310.4 MiB APK
mapping accounted for 0.08–0.10 MiB of PSS at the checkpoints, separate
from ART's own APK mappings. The native map engine, cached tiles and
first-run dialogs varied between launches, so attribute the DEX effect
to the change in `framework.jar` residency, not the entire PSS difference.
On the host all 126 APK assets (83 stored, 43 DEFLATE) matched Python's
ZIP reader byte for byte. After ten alternating map swipes in the second
DEX run, the guest used 792 MiB and the APK mapping still held 0.1 MiB.

A separate single trial with `MALLOC_ARENA_MAX=2`,
`MALLOC_MMAP_THRESHOLD_=131072` and `MALLOC_TRIM_THRESHOLD_=131072`
on top of both changes reached 704 MiB (354 MiB anonymous). This suggests
that some native memory is allocator retention. It does not identify a
particular library or prove a leak. These are now [guest defaults](API.md#guest-memory-and-presentation-defaults)
for glibc; use `PENGUDROID_MALLOC_TUNING=0` to compare with the system
allocator policy if a highly threaded app exhibits contention.

Follow-up with asynchronous DMA-heap presentation and DEX paging left
at their new defaults on .119, same 2GIS test package, ten alternating
100-step swipes per run, first two excluded from rates. Both runs had
20 DOWN/UP edges; a run with extra manual touches was excluded.

| Allocator | Guest PSS before / after swipes | Map swaps/s | Map gap p95 |
| --- | ---: | ---: | ---: |
| `PENGUDROID_MALLOC_TUNING=0` | 795.8 / 818.1 MiB | 20.2 | 99.3 ms |
| Default | 747.2 / 760.7 MiB | 24.4 | 84.8 ms |

No map cadence regression was observed in this pair. The exact region
varied, and seven vs eight gestures had complete swap batches, so this
is not evidence that the allocator generally increases FPS.

## CPU detection in packaged Android apps

Some sandboxed Aurora applications have a readable `/proc/cpuinfo` but
cannot open `/sys/devices/system/cpu/{present,possible}`. Older Android
NDK cpu-features then reports one CPU. For ordinary read-only opens of
these two paths, the Qt-host shim can supply a read-only list derived
from the processor IDs visible in `/proc/cpuinfo`. It keeps real nonempty
lists, preserves holes in the IDs, changes no CPU affinity and requires
no new permissions. This is a snapshot of visible processors, not a way
to enumerate offline or hidden hardware. Set `PENGUDROID_CPU_TOPOLOGY=0`
to disable the fallback for a comparison; `1` also enables it outside Qt.
See [Genshin](GENSHIN.md) for the observed effect on Unity lighting.

## Texture lifetime (Mali safety)

The host caches eight imports across the activity and its popups. When
full it rebinds the least recently used GL texture **name not drawn by
any active layer** to the new `EGLImage`, releasing only the old gralloc
reference. If all textures are on screen, it allocates another one instead.
This avoids `glDeleteTextures` during root replacement, which crashes Mali
on Dialog-S. The `ANativeWindowBuffer`
descriptors are heap-allocated for the process lifetime for the same
reason the daemon leaks them (`Box::leak`).

## Build and run

```sh
# MaxNext (Rust cross-build + Silica app + RPM + signing):
tools/build-aurora-qt-host.sh --release 20

# Optional development package, installable alongside MaxNext:
tools/build-aurora-qt-host.sh --package io.github.denizomer10.PenguDroidQtHost

# The Qt app alone, for iteration:
mkdir -p target/aurora-qt-host/qt
~/AuroraPlatformSDK-5.2.0.180/sdks/aurora_psdk/sdk-chroot bash -c \
  "cd \$HOME/<relative build dir> && sb2 -t AuroraOS-5.2.0.180-base-aarch64 \
   -m sdk-build bash -c 'qmake \$HOME/<relative>/qt-host/pengudroid-qthost.pro && make'"
```

The default package is `io.github.denizomer10.MaxNext` (`0.3.0`, `.aurora`
release suffix), replacing the old daemon-only launcher. Its desktop
entry keeps `ApplicationName=MaxNext`, so Sailjail continues to use
`~/.local/share/io.github.denizomer10/MaxNext/` without a data migration.
The optional `io.github.denizomer10.PenguDroidQtHost` (`.qt` suffix) has
separate guest data. Both packages install the Silica app at
`/usr/bin/<package>` and the non-executable multi-call runtime at
`/usr/share/<package>/runtime-bin/pengudroid`. The loading screen shows the
PenguDroid runtime version from the Cargo workspace, not the RPM version or
the version of the Android APK. The gear on the task-switcher cover opens
an information page with all three versions, the startup outcome and duration,
and a refreshable preview of recent session logs. The [storage controls](../qt-host/README.md#information-and-diagnostics)
use `--cli __app-storage` with the launched APK, not a package name taken
from the logs. On reset the launcher reaps ART before the storage helper
acquires the package launch lock. Startup shows the numbered
stage, elapsed time and recent substeps; a fatal error keeps the diagnostic
screen open. Both pages export full session logs to a timestamped file under
`Documents/PenguDroid/` when the `Documents` permission is granted. To include
MaxNext's video-message recording in an AArch64 release, pass `--camera2-video`.
Diagnostic and experimental
profiles are not implied by that flag.

The desktop entry runs the Qt host, which:

1. sets `PENGUDROID_QT_HOST=1` and package-specific control and Qt link
   sockets (MaxNext retains its original socket names for diagnostics);
2. starts the daemon directly as a foreground `QProcess` child through the
   dynamic loader (its log is in the package cache as
   `cache/pengudroid-daemon.log`);
3. connects to the link;
4. launches the guest with `pengudroid --cli launch <apk> --backend art …`.
   With no command-line guest arguments it finds the single APK in the
   package's `apps/` directory. Explicit guest arguments are forwarded as before.

`PENGUDROID_SELF_EXE` and `PENGUDROID_SPAWN_LOADER` make every later
`art-test`/`__art`/daemon spawn work even though `/proc/self/exe` names the
dynamic loader on this path. A separate control socket keeps the qt-host
daemon independent of any regular PenguDroid daemon already serving the
same user.

### Qt-host RPM for a different APK

[PenguDroid Packager](PACKAGER.md) now builds Qt-host RPMs directly on the
phone. Give the app its own Aurora package ID. To convert a legacy standalone
RPM instead, use the following on the build host:

```sh
tools/build-aurora-apk-qt-host.sh BASE_RPM NEW_RELEASE QT_HOST_BIN RUST_ARTIFACTS
```

Use a release number greater than the installed release. `QT_HOST_BIN` is the
matching PSDK qmake build of `qt-host/pengudroid-qthost.pro`, and
`RUST_ARTIFACTS` is the matching architecture's generic unified release
directory produced by `tools/build-aurora-packager.sh` (for example
`target/aurora-packager/cargo/armv7-unknown-linux-gnueabihf/release`).
Build them from the same source revision. The converter keeps the original
APK, launcher identity and icon, native APK libraries, and runtime data. It
installs the Qt host as the package's main executable and signs and validates
the resulting RPM. MaxNext does not need to be installed.

### Qt inside the APK

The Android Qt profile is selected by a Qt Android Application or launcher
class, the Android platform plugin, or a matching Qt 5/6 Core and Gui pair
in the APK's staged native libraries. The Aurora host itself does not count.
The profile preserves the Android language, selects C.UTF-8 for libc numeric
parsing and the Android QPA plugin, and supports compiled-only QML and real
framework assets. Video textures still require the ABI's GLES forwarder.

### Android locale

At each guest launch, PenguDroid uses the Aurora session's UI locale from
`LC_ALL`, `LC_MESSAGES`, or `LANG`, in that order. For example,
`LANG=ru_RU.utf8` becomes `ru-RU`. The launcher exposes the tag as
`ro.product.locale` and initializes ART with `-Duser.locale`; Android
resource configurations use the resulting Java locale list. Unset or
language-neutral (`C`/`POSIX`) locales fall back to `en-US`. An explicit
`PENGUDROID_PROP_ro.product.locale` in the launch environment takes precedence
for diagnostics. The phone's language is picked up on the next launch with
an updated Aurora session locale.

### MaxNext on ARMv7hl

Some Aurora phones, including `.50`, have a 64-bit kernel but a 32-bit
ARM hard-float userland. Use `rpm --showrc` (install arch) and
`getconf LONG_BIT`, not `uname -m`, to choose the package. For Aurora 5.1:

```sh
sdk="$HOME/AuroraPlatformSDK-5.1.3.85/targets/AuroraOS-5.1.3.85-base-armv7hl"
PENGUDROID_AURORA_SYSROOT="$sdk" PENGUDROID_QT_SYSROOT="$sdk" \
  tools/build-aurora-qt-host.sh --arch armv7hl --release 64 --android-webview
```

This reuses the ARMv7 MaxNext payload builder (requires `~/max_app_armv7.apk`
or `PENGUDROID_MAXNEXT_ARMV7_APK`, and a native `pengudroid` for `de-bionic`,
e.g. `cargo +1.93 build --offline -p pengudroid-cli`).
The signed WebView APK is not modified; its `armeabi-v7a` code and the 32-bit
GSI platform glue are prepared and shipped as package libraries. The host
and its children use `/lib/ld-linux-armhf.so.3`. The RPM is under
`target/aurora/armv7hl/rpm/RPMS/armv7hl/`. If audb rejects the `arm` alias,
see the [direct APM installation instructions](AURORA.md).

On `.50` (Aurora 5.1.5.105), the older Hybris `retain` call takes a pointer
to the handle; Qt must also retain its own copies of the frame FDs. The
portrait host normalizes the physical output to 720×1440. Only the legacy
`android_wlegl` path flips buffers in the guest; the Qt host flips texture
coordinates itself. Release 63 proved gralloc import and Qt swaps and
initialized the original WebView provider, but its legacy Y-flip left
Chats upside down. Release 64 selects the non-flipped gralloc path for Qt
without changing the legacy Wayland launcher. APM installed the signed RPM
on `.50`; the normal RuntimeManager launch used `PENGUDROID_WLEGL_BUFFER=0`,
initialized Chromium and resumed gralloc presentation at 720×1440. This
checks the selected path, not the physical screen orientation.

ARM32 Chromium imports the four Bionic calendar `time64` functions. The
shim forwards to glibc's underscored `time64` entry points; do not redirect
these to the 32-bit `time_t` functions. An ARM QEMU smoke test round-tripped
a UTC timestamp in 2100 and verified that monotonic and realtime Bionic
condition waits both honored a 25 ms deadline.

On the 4.9 kernel on `.50`, release 65 crashed in `android::bitmap::createBitmap`
with a null bitmap. The shared-bitmap allocation path maps a writer, then
makes later mappings read-only. The installed shim returned `EINVAL` when
asked to do that with `F_SEAL_FUTURE_WRITE`, which this kernel lacks. Release
66 probes for the seal and falls back to the real `/dev/ashmem` device on old
kernels. Release 66 passed a standalone test that loaded the shim after
libc, but still crashed at startup (PC zero in an `io-shared` worker, also
with `-Xint`). With the shim preloaded as in ART, its legacy ashmem check
bound `stat` and `fstat` to the guest wrappers. On ARM32 these wrappers
write a 104-byte Bionic struct into an 88-byte glibc buffer, corrupting the
stack. `tools/diagnostics/check-legacy-ashmem-preload.py` reproduces the
crash during `ashmem_set_prot_region` even without ART. Release 67 resolves
the host functions explicitly and keeps the existing writable mapping
while rejecting new writable mappings and attempts to widen protection. The
preload test passes on `.50` with release 67, and the Sailjail launch reaches
visible UI. A later stack-canary abort is a separate open issue.

Opening a chat containing video on ARMv7 exposed a separate SurfaceTexture
routing loop. Two SIGQUIT dumps on release 67 placed the busy main thread in
`TextureLayer.nSetSurfaceTexture`; GDB stopped it in `libnativedisplay`'s PLT
entry for `ASurfaceTexture_fromSurfaceTexture`. The public `libandroid` symbol
forwards to `ASurfaceTexture_routeFromSurfaceTexture`, whose stock implementation
calls the public symbol again through global interposition. Release 68 extends
the existing ARM64 routeFrom/release/getTarget shim wrappers to ARMv7: resolve
the implementation through the `libnativedisplay` handle, not the global scope.
The newer ARM64 dequeue-buffer ABI hook remains ARM64-only. On `.50`, the
user confirmed that release 68 opens the same chat without freezing, but video
is not displayed. The regular ARMv7 process still has
`PENGUDROID_NO_CODEC2_SERVICE=1`; the StreamCamera Codec2 bridge and hosted
video-texture path are gated to AArch64. Removing the routing loop does not
port those components or establish working ARMv7 video playback.

#### ARMv7 video port groundwork (not deployed)

The initial Codec2 ABI port keeps service discovery disabled in the normal
ARMv7 profile. Native HIDL Parcel fields use pointer-sized words, while Binder
v8 offsets and HIDL pointer slots stay 64-bit. The shim now uses native-word
Parcel offsets, `j` rather than `m` in ARM32 size_t symbol names, and a two-native-
pointer `shared_ptr` for the platform store. These changes do not port the
ARM64 decoder entrypoint patch or the hosted video-texture output path.

Device evidence in `target/aurora/qthost-50/video-port/`:

- `native-decode.log`: a fresh private StreamCamera decode on `.50` produced
  25/25 packed I420 frames, SHA-256
  `71451e1333f87f50774d976c3f5e5bd3259818054e3e513170223323a035136e`.
- `parcel-abi.log`: `check-armv7-codec2-abi.py`, using the installed signed
  libraries and a preloaded shim, constructed/wrote/rewound/destroyed a real
  HIDL Parcel. Its getters confirmed data/size/position/objects/count offsets
  `0x14/0x18/0x20/0x24/0x28`; outer storage canaries survived.
- `shim-tests.log`: 210 host tests passed; `shim-arm-build.log`: successful
  ARMv7 release cross-build. The full ARM Rust test harness still has the
  separate target-width fixture issues described above.

Public Android 17 Codec2 source was retrieved from `frameworks/av` revision
`475269ec44acec82792be6b01fb8e16357d4d2c8` (`android17-release`) into
`target/aurora/codec2-armv7-src/codec2`. This is an API-37 source baseline, not a
claim that it exactly reproduces the pinned GSI's binaries. Compile-only
`probe-codec2-layout.{sh,cpp}` with NDK r27c confirms these source layouts:

| Field | ARMv7 | AArch64 |
| --- | ---: | ---: |
| `sizeof(C2Work)` | 104 | 152 |
| input timestamp offset | 16 | 24 |
| input frame-index offset | 24 | 32 |
| `sizeof(shared_ptr)` | 8 | 16 |
| `sizeof(std::function<void(void*)>)` | 24 | 48 |

The existing decoder hook's 24/32 offsets and AArch64 instruction patch cannot
be reused on ARMv7. `hidl-build-dependencies.json` inventories the real 32-bit
GSI dependency libraries for a source build of `libcodec2_hidl@1.0`; its
platform-only plugin stub is absent (the APEX variant excludes that stub).
An experimental ARM32 APEX-variant `libcodec2_hidl@1.0.so` has now been built
from all six Android-17 source files with NDK r27c, RTTI/exceptions disabled,
and the platform libc++ namespace. All of its own undefined references resolve
against the original 32-bit GSI libraries. `tools/build-android17-codec2-hidl-armv7.py`
reproduces this with explicit NDK, Codec2 source, GSI system, output, and
`--include` header directories; it writes source/dependency hashes and commands
to `build-manifest.json`. The experimental source/build tree is under
`target/aurora/codec2-armv7-src/` (output `repro-build/`). Additional includes
currently come from the generated frozen HIDL interfaces, existing local AOSP
base/hwbinder/utils/fmq headers, and Android-17 `media/module` bufferpool,
bqhelper, and foundation sources. This mixed header environment needs binary
ABI verification, not just successful compilation.

After `de-bionic`, `check-codec2-hidl-load.c` under ARM QEMU (`-cpu max`, which
supports the guest's ARMv8 A32 instructions) successfully loads this candidate
with `RTLD_NOW` and resolves the expected platform constructor/listComponents
exports (`hidl-load-qemu.log`). The NDK's `__config_site` unconditionally sets
`__ndk1`; merely passing `-D_LIBCPP_ABI_NAMESPACE=__1` does not override it.
`codec2-platform-libcxx.h` explicitly includes that configuration first and
then selects the platform namespace. This only selects symbol names, not ABI
compatibility. Never bring a separate NDK C++ runtime into the ART process.

The candidate is not in the RPM and has not run on the phone. Store/callback
lifetimes, component discovery/creation, the missing ARM32 AVC component, and
video-texture output still need validation/implementation before enablement.
Source-layout checks, QEMU loading, and the native decoder test are not Android
playback evidence. `.50` remains on the regular release-68 profile.

##### ARM32 component-creation check (QEMU only)

`build-android17-codec2-hidl-armv7.py --creation-smoke-test` additionally builds
AOSP's real `libcodec2_soft_rawdec.so` and `check-codec2-create.cpp`. The public
stock platform store aborts when enumerating the absent ARM32 AAC plugin, so
this test uses the guest VNDK's explicit `GetTestComponentStore` API with the
single real RAW factory. Neither traits nor component replies are fabricated.
It does not replace the default store in the user's app.

Three independent `run-codec2-create-qemu.sh` processes passed:

- create the actual VNDK test store and the source-built HIDL `ComponentStore`;
- list exactly `c2.android.raw.decoder` (`audio/raw`);
- request a nonexistent name and receive a null component;
- create RAW successfully, then start, stop, release, and destroy its objects;
- receive no listener error, with probe exit status 0.

Evidence: `target/aurora/qthost-50/video-port/create-run{1,2,3}/run.log` and
`run-command.txt`. A request for AVC in that RAW-only store correctly fails
with probe status 13 (`create-no-avc/run.log`). This checks real C++ object
creation/lifecycles and compiled callbacks, not Rust's manual callback ABI,
Binder/HIDL transaction replay, decoding, Android playback, or on-phone use.

Two diagnostic findings must not be hidden:

- A non-null `IComponentListener` is required: `Component::initListener`
  unconditionally calls `linkToDeath`. The probe supplies a real local listener.
- The API-37 source adapter casts `C2_NOT_FOUND` (+2) directly to the frozen
  HIDL status type, whose declared `NOT_FOUND` is -2. The probe records both
  values and checks the implementation's null result; it does not claim that
  negative status mapping is conformant. Also, the guest's process-global
  `InputBufferManager` owns a joinable thread whose static destructor calls
  `terminate` at normal process exit. The harness explicitly stops/releases
  component objects and then uses `_Exit(probe_result)` to avoid that unrelated
  singleton teardown. This is not a test of clean global-library unloading.

##### Source-built ARM32 AVC: creation/lifecycle verified, not decoding

The same isolated check now also passes with the real
`c2.android.avc.decoder` (`video/avc`). The component comes from the pinned
frameworks/av source above; its decoder is public `external/libavc`
`android17-release` revision `4275faf783bc1ce1eb67fe56043f6f052c0de355`.
Additional media-plugin/OpenMAX headers come from frameworks/native revision
`ae266dcb706d083868578cfedce381ef44488a07`; stagefright headers use the same
frameworks/av revision as the component. No ARM64 binaries or substitute codec
implementations are used.

`build-android17-codec2-hidl-armv7.py --creation-smoke-test --libavc SOURCE`
reproduces the build. In addition to the earlier `--include` inputs, supply:

- frameworks/native `headers/media_plugin`;
- frameworks/native `headers/media_plugin/media/openmax`;
- frameworks/av `media/libstagefright/include`.

The builder invokes upstream libavc CMake for the ARMv7/NEON C/assembly
`libavcdec.a` target (Android API 29, PIC, no NDK C++ runtime). It compiles the
stock `C2SoftAvcDec.cpp` and full `Codec2Mapper.cpp`, then links them with that
archive, original ARM32 GSI dependencies and platform `libc++.so`, with all
own undefined symbols required to resolve. All external/libavc input files,
commands and output hashes are recorded in the manifest. The component is an
Android **soft-float-ABI ELF32 ARM** DSO, as required for the guest; it is not an
Aurora hard-float C++ library.

Build evidence: `target/aurora/codec2-armv7-src/avc-repro-build/build-manifest.json`
and `target/aurora/qthost-50/video-port/avc-repro-build.log`. To run:

```sh
bash tools/diagnostics/run-codec2-create-qemu.sh \
  "$SDK_SYSROOT" "$PACKAGED_ARM_LIBS" "$ARM_SHIM" \
  "$AVC_BUILD" "$GSI_SYSTEM" "$OUTPUT_DIR" c2.android.avc.decoder
```

The runner selects the actual AVC factory for this component name. Three
fresh QEMU processes returned status 0 for list/create/start/stop/release,
without listener errors:
`target/aurora/qthost-50/video-port/avc-create-run{1,2,3}/run.log`.
A RAW regression against the same freshly built adapter also passed
(`avc-build-raw-regression/run.log`). The prior positive-vs-negative HIDL error
status discrepancy and process-lifetime singleton teardown caveat still apply.

This milestone does **not** enqueue compressed input, allocate/check decoded
output frames, exercise Binder transport or Rust callbacks, prove pixel
presentation, or make the default platform store usable with its other absent
plugins. The candidate is not in an RPM and has not been installed on `.50`;
the regular release-68 profile is unchanged. Actual AVC input/output decoding
is the next separate validation before considering device enablement.

##### ARM32 compressed-input and signed on-device diagnostic (releases 69–70)

The creation probe now accepts `PENGUDROID_CODEC2_PROBE_INPUT` and
`PENGUDROID_CODEC2_PROBE_OUTPUT` for a **private native C2 data-path** test.
`codec2-decode-probe.h` creates a second real component, imports compressed
input via the platform allocator, queues five access units plus EOS, receives
`C2Component::Listener` callbacks, maps the actual graphic output and writes
packed I420. PTS, geometry, EOS, work errors, stop and release are checked.
This does not exercise Rust callback fabrication or HIDL/Binder transport.

The API-37 VNDK directly invokes `C2DmaBufAllocator::Map` when using dmabuf
allocation handles, so a custom malloc-backed `C2LinearAllocation` is **not**
a valid substitute there (it returned mapping error 22 and no frames). The
working input route imports CPU ashmem FDs and uses real allocation objects.
On `.50`, release 69's platform allocator selection chose legacy ION, whose
API-37 ioctls (`c0044901`/`c0084905`) fail with EINVAL on this old kernel. The
on-phone creation/start/stop/release check passed, but input allocation then
failed (probe status 37). Release 70 explicitly constructs the guest's real
`C2DmaBufAllocator` for **import**, without allocating hardware DMA memory or
opening a dma_heap. The matching libdmabufheap headers are from
`android17-release` revision `09fe72b6ce0feead1b97c2859979b125f815d9b0`
(add its `include` directory with `--include`). The probe links the original
ARM32 `libdmabufheap.so`; no alternate allocator implementation is supplied.
This is a CPU decode test, not a claim that ashmem is hardware DMA memory.

The first real output allocation exposed an ARM32 interposition gap:
`GraphicBufferAllocator::allocateHelper` uses `uint64_t` mangling `y`, whereas
the existing LP64 export used `m`. `ahardwarebuffer.rs` now supplies the exact
ARM32 allocation/helper/import symbols. The helper has no buffer-id argument
before the invisible `std::string` reference; its new wrapper follows the
measured ARM32 export signature. LP64 exports and decoder instruction patches
are unchanged; no ARM64 code patch is applied on ARM32.

Generate and independently verify a small deterministic fixture:

```sh
python3 tools/diagnostics/make-codec2-avc-fixture.py "$FIXTURE_DIR"
# Set these before run-codec2-create-qemu.sh, selecting c2.android.avc.decoder:
export PENGUDROID_CODEC2_PROBE_INPUT="$FIXTURE_DIR/fixture.packets"
export PENGUDROID_CODEC2_PROBE_OUTPUT="$OUTPUT_I420"
python3 tools/diagnostics/check-codec2-decoded-frames.py \
  "$FIXTURE_DIR" "$RUN_LOG" "$OUTPUT_I420"
```

Three independent QEMU processes produced 5/5 changing 160x96 frames with
PTS 0/200000/400000/600000/800000 us, EOS and no errors. The 115200 I420 bytes
match the separately decoded FFmpeg reference exactly:
`1e8ac1648604ba2ce92f67682323fba847d166736a810ee80cdc2d111f6a3d41`.
Evidence: `target/aurora/qthost-50/video-port/avc-decode-qemu-run{1,2,3}.{log,json}`.
The host shim tests remain 210/210 passing; the ARMv7 release shim cross-build
also passes.

Unsigned scratch ELF mappings are denied on `.50` (also under `/tmp`, which
is not a noexec mount). Do not bypass that policy. The explicit packager
option `--codec2-armv7-probe DIR` ships only the prepared private diagnostic
assets under `runtime-bin/codec2-armv7-probe/` in a signed regular-profile RPM.
That directory is outside the normal library search path. The probe is not
autostarted, does not alter codec discovery/defaults, and is omitted on builds
without the option. Its files are non-executable as required by the regular
profile and are mapped through the trusted native loader.

The packaged `run.sh` uses the installed signed shim, a fresh output directory
under the app's cache, temporary compatibility symlinks to signed code, and a
bounded watchdog for its own child. It does not modify the user's app profile
or database. Shell execution of that script is diagnostic only, never evidence
of a RuntimeManager/Sailjail app launch or visible video. Release 69 was signed,
validated as `regular`, installed over 68, and the normal app was separately
launched via RuntimeManager; both host and guest remained alive during the
initial diagnostic. The user's profile hash stayed
`b69c25741cba3578acafa2f02430ed7d131b8d76dfcc7047b8f9b8e92f57616a`.
The failed native decode evidence is `avc-decode-phone.log` (status 37), not
playback evidence. Release-69 RPM SHA-256:
`376e5d11c74eb62d8d1cb46ad31baf164d74733a23dd2fba5772f80b362b9248`.

**On-device result, release 70:** the signed/regular-validated RPM was installed
without an overlapping install, and the normal app was launched via
RuntimeManager. Active path is `0.3.0-70.aurora`; the real guest's `/proc/PID/maps`
confirms version-70 libraries. Both host and guest were alive with fresh root
frame activity after the tests. The profile hash above remains unchanged.
The post-install APM `GetPackage` call timed out; do not describe that metadata
query as successful. The install response, active path, mapped ELF paths and
signed RPM validation are retained separately.

Two **actual `.50` native processes** completed the full test, each producing
five changing 160x96 frames, the exact expected PTS sequence, EOS, no listener
errors, and successful component stop/release. Both 115200-byte I420 outputs
match the FFmpeg reference SHA-256 above. This is measured device execution,
not QEMU evidence, library loading, or a callback-only check.

- Evidence: `target/aurora/qthost-50/video-port/avc-decode-phone70-run{1,2}-run.log`
  and `avc-decode-phone70-run{1,2}-verified.json`.
- Native decoded sample sheet (not a screenshot):
  `target/aurora/qthost-50/video-port/avc-decode-phone70-frames.png`.
- Installation/default-profile evidence: `install70.log`, `validate70.log`,
  `video-port/r70-normal-status.log`, `r70-normal-launch-tail.log`, and
  `r70-installed-code.log` under `target/aurora/qthost-50/`.
- Release-70 RPM SHA-256:
  `58d2e93b626fd7abad9b0f473d0aa21fd8febfd308f77c59c0f326a77e896b47`.

A malformed input is separately rejected with status 34 before native decoding
starts; the frame verifier also rejects truncated output. Creation-only mode
remains available by leaving the two decode environment variables unset.

**Not claimed:** Android MediaCodec/MaxNext playback, Rust's fabricated
std::function callbacks, HIDL transaction replay, Qt texture presentation,
hardware decoding or physical display pixels. The default ARM32 Codec2
service and video-texture route remain off/architecture-gated. The private
single-factory test store is not installed as MaxNext's default store; other
software plugins are still absent. The native import workaround also does not
fix the app's default linear-allocation policy on the old kernel.

The recurring normal-profile stack-canary abort remains separate and open:
it also occurred later in release 69 (`r69-final-launch-tail.log`), after its
successful initial startup. Do not infer general app stability or a fix for
that abort from either decoder run or the fresh release-70 startup.

##### ARM32 player integration candidate 71 — installed, presentation awaiting user test

Release 70 does **not** enable video inside MaxNext. The following candidate
work connects the missing routes, still behind explicit experimental flags
`PENGUDROID_CODEC2_ARM32=1`, `PENGUDROID_CODEC2_AVC=1`,
`PENGUDROID_NO_CODEC2_SERVICE=0`, and `PENGUDROID_VIDEO_TEXTURES=1`:

- Source-compiled `codec2-armv7-runtime.cpp` constructs a real restricted AVC
  HIDL store; the stock platform store cannot enumerate its absent plugins.
- `codec2_arm32.rs` forwards the old-kernel ION allocation/import virtual
  entries to real CPU-backed C2 allocations only in that opt-in configuration.
  Normal-profile calls retain the original VNDK implementation.
- The in-process HIDL manager supplies its availability marker for the newer
  ARM32 libhwbinder gate; there is no external hwservicemanager executable.
- `StdFunction` uses the measured native alignment. The Rust callback/traits
  route and actual generated HIDL proxy discovery/create/start/stop/release
  are now tested under QEMU, not just direct C++ component calls.
- ARM32 video-texture support uses an 8-byte Surface-to-ANativeWindow offset
  and ARM's indirect String8 return convention, rather than LP64's 16 bytes/x8.
  The ARM32 dequeue export was checked against the exact GSI symbol before
  enabling its pointer-only forwarding/texture-refresh hook.
- The explicit `--codec2-armv7-runtime DIR` packager option supplies the source
  adapter/AVC/common libraries on the actual app search path; merely including
  them in the earlier private probe directory never enabled app playback.

QEMU HIDL-proxy creation plus CPU decode passes with and without prewarming
the service, including when /dev/ion is absent. Evidence:
`video-port/runtime-ipc-qemu/run.log` and `runtime-ipc-qemu-verified.json` under
`target/aurora/qthost-50/`. The shim tests pass 211/211; GLES tests pass 24/24
when excluding `tests::create_context_and_swap_geometry`. That one host test
segfaults inside Mesa DMA-BUF export at PC zero (`runtime-gles-host-gdb.log`),
so do not report the complete host GLES suite as passing. ARMv7 shim/GLES
release cross-builds pass. No physical video/presentation result is claimed.

Candidate RPM 71 was signed and regular-profile validated (same nonfatal
RPATH warning), SHA-256:
`c7625d1944a6a5681a15504d8d79fef81de6171fae50419bb7a5803cbaac72f5`.
The phone's APM daemon then stopped responding even to DBus Peer.Ping, with
no CPU progress observed. The install did not activate candidate 71; active
path remains release 70. Waiting install-client and verification-watcher
processes were stopped, but a client disconnect is not proof of server-side
transaction cancellation. Do not retry/overlap installs until the user has
rebooted `.50` and package-manager liveness is confirmed. No APM daemon restart
or device PIN entry was attempted. Normal profile hash remains the value above;
no player-test profile was applied and no user DB/media was modified.
Evidence: `install71.log`, `validate71.log`, and
`video-port/r71-apm-blocked-status.log`.

After a user-controlled reboot/unlock: confirm the actual active version and
APM liveness first (the stalled request may have had server-side state), finish
the signed upgrade if needed, run the signed native HIDL-proxy diagnostic,
then test the experimental profile via a genuine RuntimeManager/Sailjail
launch. Visible MaxNext video, seek, Back/reopen and cleanup are still required.
The regular profile must be backed up/restored around that test.

**Retry after the user restarted APM:** Peer.Ping and GetPackage were responsive
before retrying, and confirmed version 70 with both app processes stopped.
The existing remote RPM hash matched the signed local candidate exactly. One
non-overlapping install completed successfully and activated version 71.
Post-install GetPackage timed out again; this query is not counted as successful
verification. The normal app was then launched through RuntimeManager, and the
actual guest's mapped signed shim path confirms `0.3.0-71.aurora`.
Evidence: `install71-retry.log`, `video-port/r71-runtime-launch.log`.

The signed private on-phone test also passed with the real HIDL manager/proxy,
Rust reply/traits callback path, original ION virtual allocation entry redirected
to CPU buffers, create/start/stop/release, and five correctly timed decoded
frames. I420 is again byte-identical to the independent reference. Evidence:
`video-port/runtime-ipc-phone71-{run.log,verified.json}`. This remains a private
native test, not the presentation result.

For the actual MaxNext check, the normal profile was hash-guarded and backed
up before temporarily adding the four player flags above, disabling StreamCamera,
and enabling codec/video diagnostics. A **fresh RuntimeManager/Sailjail** launch
was made. Its live guest environment confirmed the flags and version-71 shim;
then the on-disk normal profile was restored byte-for-byte (hash unchanged).
The running guest retains its test environment; a full app restart returns to
the normal disabled ARM32-player profile. No authorization DB or media changed.

MaxNext itself now logs `Codec2Client: Available Codec2 services: "default"`,
real store/interface transactions, and `Codec2InfoBuilder: adding type 'video/avc'`.
This verifies that the route is finally connected to the app's discovery path,
not just the private loader. Both host and guest were alive with fresh root-frame
activity. Evidence: `video-port/r71-player-active-environment.log`,
`r71-player-runtime-launch.log`, `r71-player-test-launch.log`,
`r71-player-fresh.log`. The user must still open the same video in this **current
running test instance** to establish changing visible frames, seek, Back/reopen,
and cleanup. No visible MaxNext video is claimed yet.

AAC is another expected dependency for videos with sound. Public external/aac
revision `41f344ffc0bacea87cac5bb1756bd40761265d1e` was privately source-built
for ARM32 in `target/aurora/codec2-armv7-src/aac-build/`; its real AAC component
passes creation/start/stop/release under QEMU (`video-port/aac-create-qemu.log`).
It is not in RPM 71 or the restricted runtime store, and actual AAC decoding
has not been tested. The temporary build helper `/tmp/pd-build-aac.py` and its
manifest record this prototype; this is not yet a reproducible committed AAC
packaging feature.

##### Release-71 video-render crash: native/Bionic fstat collision (fixed in 72)

The user's actual video attempt crashed with **SIGSEGV**, not the earlier
normal-profile stack-canary abort. Fresh evidence is
`target/aurora/qthost-50/video-port/r71-player-crash.log`: thread
`OneVideoRenderT`, null fault at libEGL relative PC `0x48e34`, build ID
`6654e9b24797624a0dfbb5cca727e2908bf23ffd`, immediately after the nested
SurfaceTexture window was recognized.

`video_texture::Source::map` called global `libc::fstat` with an **88-byte glibc
stat**. In the actual guest preload namespace that symbol is the Bionic wrapper,
which writes **104 bytes**. Disassembly of the exact signed release-71 graphics
ELF shows the stat buffer at SP+48 in a 140-byte frame; the extra write overlaps
saved R4/R5/R6. The caller then dereferences the corrupted R6 (zero in the crash).
A symbol-bearing rebuild identifies that caller as the `present_window` closure;
its text layout shifts by eight bytes, so it is not misrepresented as identical
to the original stripped ELF. The original signed ELF and its disassembly are
retained in `r71-libEGL-stripped.so` and `r71-source-map-disassembly.log`.

The mismatch was independently reproduced **on `.50` under the installed shim
preload**, using oversized guarded storage, with no EGL rendering:
`r71-fstat-abi-repro.log` reports native writes through byte 88 and interposed
writes through byte 104. This is the same class of ABI collision as the older
ashmem fix, but a separate caller newly reached by the ARM32 video route; it
is not proof of the cause of the earlier video-disabled stack-canary aborts.

`native_stat.rs` now resolves fstat through the explicit **libc.so.6** handle,
never `RTLD_DEFAULT`, `libc.so`, or the guest symbol. Both graphics-side native
fstat callers use it (texture mapping and the opt-in source-FD diagnostic).
Resolution failure rejects the mapping rather than assuming valid metadata.
The signed diagnostic entry exercises that exact helper with canaries, correct
and incorrect sizes, and an invalid FD. Regression tools are
`tools/diagnostics/check-video-fstat-preload.{c,py}`.

The ARMv7 release cross-build passes. Host GLES tests pass **25**, with the same
one Mesa DMA-BUF-export test excluded as before. The ARM QEMU preload regression
also passes and confirms that the global guest fstat remains Bionic while the
new native graphics helper preserves its guards and validates file size.
Evidence: `r72-gles-tests.log`, `r72-fstat-qemu.log` under the video-port directory.

RPM 72 is built, signed and regular-profile validated (only the known
nonfatal RPATH warning). SHA-256:
`c88a337a98f5893ce7d0fcc89bbda402d07074f7656f6046448f031a84f50b2d`.
APM initially blocked deployment again. After the user confirmed another service
restart, Peer.Ping responded, active version 71 and stopped app processes were
confirmed, and exactly one install of 72 completed. The transferred RPM hash
matched. Post-install GetPackage was deliberately not called; a later Peer.Ping
still responded. This avoids repeating the known metadata-query hang without
claiming to have diagnosed its internal cause. No PIN operation was attempted.

The normal app was launched through RuntimeManager. The installed graphics ELF
SHA-256 matches the packaged one:
`c1d2e0fab9db5904ac1fd3183eb90fe9989423148668ea311ac5bc152cc0f4e1`.
On `.50`, `check-video-fstat-preload.py` then passed against **that signed installed
libEGL** under the actual guest preload: native 88-byte vs guest 104-byte writes
were observed, while the graphics helper preserved canaries, accepted the
correct file size, and rejected a wrong size and invalid FD. Evidence:
`video-port/r72-fstat-phone.log`, `r72-normal-status.log`, and `install72.log`
under `target/aurora/qthost-50/`.

A fresh experimental-player launch followed via RuntimeManager/Sailjail,
with the same profile-backup and immediate on-disk restore policy as 71. The
live guest flags and mapped libEGL/shim paths confirm version 72. MaxNext again
advertised the actual Codec2 default service and `video/avc`, with host/guest
alive and fresh root frames. The regular on-disk profile hash is unchanged.
Evidence: `video-port/r72-player-{active-environment.log,fresh.log,test-launch.log}`
and `r72-player-final-status-and-tail.log`. The current process retains the
experimental flags, but a full restart reverts to the regular disabled player
profile. User verification of the **same video** is still pending; visible
frames, seek and Back/reopen are not claimed. The older normal-profile
stack-canary abort is not declared fixed by this targeted crash repair.

##### Release-72 video-render crash: hosted constructors must return `this` (fixed in 73)

The next attempt at the same video crashed again, in a different place:
`video-port/r72-player-crash.log` shows `SIGSEGV` (SEGV_MAPERR, fault
`0x80000000`) in thread `CodecLooper` at `android::GraphicBufferAllocator::free+36`
of the packaged guest `libui.so` (build ID `81b7c65a6b4927920fd4a64cae04907a`),
right after `CCodecBufferChannel` created the output block pool. This is
neither the release-71 `fstat` defect nor the older normal-profile canary abort.

The cause was established statically from that exact ELF (the dumped `lr` was
not usable for unwinding, so no caller was assumed). `free(this, handle)`
reads `[this]` (`mMapper`) and passes it to `GraphicBufferMapper::freeBuffer`.
`Singleton<GraphicBufferAllocator>::getInstance` (`0x2705c`) does
`p = operator new(8); p = p->GraphicBufferAllocator(); sInstance = p`: it stores
the **constructor's return value**. The real constructors of this build return
`this` in r0 (`Gralloc5Mapper::Gralloc5Mapper()` and `~GraphicBufferAllocator`
end with `mov r0, r4; pop`); the shim's hosted `GraphicBufferAllocator()`
returned nothing, so `sInstance` became whatever r0 held. `~GraphicBuffer` then
loaded `sInstance` into r6 and called `free(r6, handle)` → `ldr r0, [r4]` with
`r4 = 0x80000000`. The mapper singleton is written the same way inside
`GraphicBuffer::GraphicBuffer()` (`0x21782`), and the same defect exists on
ARM64, where the shipped libui happens to keep the `operator new` result
instead of the return value, which is why `.110` never hit it.

Every buffer allocated through `GraphicBuffer::initWithSize` keeps wrap byte 2
in this build, so **each** normally allocated buffer is released through
`GraphicBufferAllocator::free(sInstance, …)` on destruction; the first such
destruction on the codec looper crashed.

Fix (commit after `a44f202`):

- all six hosted constructors (`GraphicBufferMapper`, `GraphicBufferAllocator`,
  `Gralloc4Mapper`, C1/C2 each) and both hosted vtable destructors return
  `this`;
- the two singleton objects are zeroed over two pointers, their exact width in
  both pinned libui builds (`operator new(8)` ARM32, `operator new(16)` ARM64,
  verified in each); they are still not real mapper/allocator backends;
- `GraphicBufferAllocator::free` is hosted as well and releases through the
  hosted `freeBuffer`, so the singleton's contents cannot matter for handles
  this shim allocated (the real function also does allocation bookkeeping the
  shim's `allocate` never enters).

Validation:

- shim unit tests 213/213 (two new: constructors return `this`, define both
  words and keep canaries; allocator `free` releases a hosted allocation with
  an unusable `this` and ignores a null handle). The `signal_abi` integration
  test fails to compile its fixture on this host before and after the change
  (`RTLD_DEFAULT` undeclared), unrelated; it is not counted as passing.
- ARMv7 release cross-build passes; `cargo check --target aarch64-unknown-linux-gnu`
  passes.
- `tools/diagnostics/check-graphic-buffer-singleton.c` drives the **real guest
  libui.so** under the shim preload in QEMU: `GraphicBuffer()`, `initWithSize`,
  `~GraphicBuffer`, `free_handle`, `initWithHandle(CLONE_HANDLE)`, singleton
  contents and descriptor closure. With the release-72 shim it prints
  `singletons: mapper=0x80000000 allocator=0x80000000` — the value from the
  phone crash — and dies with SIGSEGV in `~GraphicBuffer`; with the fixed shim
  three runs pass (`r73-singleton-qemu-before.log`, `r73-singleton-qemu-after-run{1,2,3}.log`).
- A by-value `std::string` argument was the first probe bug, not a shim defect:
  in this ABI `requestorName` is passed by invisible reference.

RPM 73 (`4b1d71663ad5da33ad54e478c46498cd1b2e74398b4b09a2a85c39b5550255a7`)
is signed and regular-profile validated (the known nonfatal RPATH warning only).
It carries the unchanged release-72 graphics ELF
(`c1d2e0fab9db5904ac1fd3183eb90fe9989423148668ea311ac5bc152cc0f4e1`), the fixed
shim (`5ef9b979ca5b56403d8988fab8f1c9c853411c1ba067bac95e967fb163b6f7f6`) and,
through the new opt-in `--graphic-buffer-probe FILE`, the native check as an
inert 0644 file under `runtime-bin/graphic-buffer-probe` outside the library
search path. Inclusion runs nothing.

Deployment: with APM answering Peer.Ping and release 72 active with both app
processes stopped, one serialized install completed; the transferred RPM hash
matched and the active path became 73 (`install73.log`). The normal app was
launched through RuntimeManager. The installed shim matches
`5ef9b979…6f7f6` and the graphics ELF matches the packaged release-72 one. The
signed native check then ran on `.50` from the package against the **installed**
guest `libui.so` (`a07251f2…4a3f8`): 33/33 checks passed, both singletons are the
hosted two-null-word objects (`video-port/r73-singleton-phone{,-run}.log`). It is
a private native process, not an app launch or video presentation.

A fresh experimental-player launch followed (guest 3505, host 3473; live ARM32
player flags, mapped shim and `libEGL` from `0.3.0-73.aurora`, Codec2 `default`
service and `video/avc` advertised, fresh root frames). The on-disk profile was
restored immediately and its hash is unchanged; APM still answered afterwards.
Evidence: `video-port/r73-player-{test-launch.log,active-environment.log,fresh.log,final-status.log}`.
The user's test of the same video in this instance is pending; visible frames,
seek, audio and Back/reopen are not claimed. The restricted store still has no
AAC codec, and the older normal-profile stack-canary abort is unaffected by
this repair.
##### Release 74: zero-copy video — decoder output in host gralloc buffers

Why conversion was needed at all: the hosted `GraphicBufferAllocator` backed
every decoder output buffer with a memfd, because the HIDL gralloc mappers of
the guest do not exist on the host. The host GPU driver cannot import a memfd,
so every frame was read back on the CPU, converted from YV12 to RGBA by scalar
code and uploaded again. With a 1920×810 video that cost about 45–70 ms per
frame on the renderer thread: decode ran at 29.3 frames/s while the UI showed
about 12 (`r73c-player-session.log`, `r73c-host-logs.log`, thread CPU sample).

What the device actually supports (`tools/diagnostics/probe-gralloc-yuv-egl.py`,
runs from the shell through ctypes, no package needed; logs
`video-port/r74-gralloc-yuv-{alloc-probe,egl-probe-run13}.log`):

- `hybris_gralloc_allocate` gives a **linear YV12** (1920×810: luma stride
  1920, chroma stride 960, exactly 1.5 bytes per pixel, no tiling) with two
  descriptors (`gralloc_extra`, `dmabuf`) and 39 opaque words; `hybris_gralloc_lock`
  maps it for the CPU.
- `eglCreateImageKHR(EGL_NATIVE_BUFFER_ANDROID)` over that buffer and
  `glEGLImageTargetTexture2DOES` (`GL_TEXTURE_EXTERNAL_OES`, also the 2D
  target) give a texture the **PowerVR Rogue GE8320** converts from YV12 while
  sampling: white/red/blue/green quadrants came out within 1/255 of BT.601
  limited range, in Android's external-texture orientation. The record needs
  non-null `inc_ref`/`dec_ref` (a null pair crashed the driver).
- Rewrites through `hybris_gralloc_lock`/`unlock` after the image exists are
  visible to the GPU; 30 alternating frames through a **copy** of the handle
  matched every time.
- A copy of the handle is *not* accepted for the import: the image is created
  but sampling it fails. Only the allocating process's original will do.
  `hybris_gralloc_retain` (registerBuffer) on a copy crashed the module.
- `kcmp(KCMP_FILE)` (syscall 378 on ARM32) tells a copy's duplicated descriptor
  from the original's; inode numbers cannot (`anon_inode:dmabuf` is shared).

Design (commit after `d9a3fe9`):

- `crates/pengudroid-gleshim/src/video_gralloc.rs`: `__pengudroid_gralloc_
  {ready,allocate,lock,unlock,release}` for the shim and `create_yuv_image` for
  EGL; one table of live host allocations keyed by the handle address (the
  `cookie`). `libgralloc.so.1` is used exactly as the window targets already do.
- `crates/pengudroid-shim/src/gralloc_buffer.rs`: with
  `PENGUDROID_VIDEO_ZERO_COPY=1`, `GraphicBufferAllocator::allocate` asks for a
  YV12 gralloc buffer for YV12 requests (the requested usage, then
  `SW_WRITE_OFTEN|SW_READ_OFTEN|HW_TEXTURE`; any failure leaves the memfd path in
  charge). Guest handles for such buffers are real `native_handle_t`s with the
  duplicated descriptors and opaque words. Every handle is resolved to its
  `cookie`: by address for the copies this module made, otherwise by `kcmp`
  against the live allocations. `importBuffer*`, `lock*`/`lockYCbCr`,
  `unlock*` and `freeBuffer` take the gralloc path for them; the host
  allocation is released with the last copy. `__pengudroid_native_buffer_gralloc`
  tells the graphics shim which allocation an `ANativeWindowBuffer` shows.
- `lib.rs`: `eglCreateImageKHR(EGL_NATIVE_BUFFER_ANDROID)` now imports a gralloc
  buffer as the vendor's own YUV image (no refresh, no conversion). Images are
  keyed by buffer address as before, but an entry is only reused for the **same
  storage** (memfd identity, gralloc cookie, or a plain buffer as before); when
  a new `GraphicBuffer` lands on a freed address the old image is retired to a
  second table and still destroyed by its own users. This closes the stale-image
  hazard behind the "frames shuffled" report of release 73, where every decoded
  frame produced a new buffer object. Client-buffer records of destroyed YUV
  images are kept for 32 more releases because the driver may call `dec_ref`
  late.
- `PENGUDROID_TRACE_GLESHIM` no longer calls `log_hybris_ipc_state` on ARM32: on
  the MT6762 device that attribution blocked RenderThread at the first host EGL
  load (`nCreateProxy` never returned, no frame drawn; `r73b-player-sigquit.log`).
- The frame capture of release 73 never started because the trigger file was
  written to a directory the guest had not been told about (profile script
  mistake); nothing is claimed from it.

Validation before deployment: shim unit tests 215/215 (two new for the
registry: copies resolve to their allocation, are matched by `kcmp`, and
release the allocation in order), graphics shim 25/25 with the same Mesa
export test excluded; ARMv7 release cross-build of both shims.

`tools/diagnostics/check-zero-copy-video.c` runs the whole chain through the
**packaged** shim and graphics shim in a private native process:
allocator → `lockAsyncYCbCr` → a Binder-style copy → `importBufferNoValidate`
→ `eglCreateImageKHR` → `samplerExternalOES` → `glReadPixels`, then a rewrite
through the imported copy and 20 alternating frames. It ships through the new
opt-in `--zero-copy-probe FILE` as an inert 0644 file under
`runtime-bin/zero-copy-video-probe`.

Releases 74 and 75 were installed first and each fixed a defect the private
probe exposed; both were superseded before any user test:

- 74 (`1d705b2e…f1af8`): the shim's `GrallocInfo` nested a `GrallocView`, which
  ARM32 pads to 32 bytes, so `num_fds` was read where the graphics shim writes
  `num_ints` (39) and the allocation panicked (`r74-zero-copy-phone.log`). The
  structure is flat on both sides now, with compile-time size/offset asserts
  (264 bytes, `num_fds` 28, `fds` 36, `ints` 68).
- 75 (`17986edf…dc8d`): the probe itself mixed the graphics shim's forwarders
  with `gl*` symbols found by `dlsym` elsewhere; through one `eglGetProcAddress`
  the whole chain passed on `.50` in a private native process
  (`video-port/r76-zero-copy-phone.log`): gralloc handle (2 fds, 39 ints),
  `lockAsyncYCbCr` as linear YV12, the copy imported by `kcmp`, the vendor
  YUV image created, GPU conversion to the four expected colours in the
  Android orientation, a rewrite through the imported copy visible to the GPU,
  20 alternating frames with 0 mismatches, image destroyed, both handles freed,
  allocation released.

  The host allocation is now released only after the guest freed every copy
  **and** no EGLImage or retired client-buffer record refers to it: the driver
  may still touch the record after `eglDestroyImageKHR`.

  The probe prints `invalid handle (0x5b25ace3) or client (...)` from hybris'
  `libgui.so` once, at process exit. The application log has never contained
  that message, and leaving the texture undeleted in the ctypes probe does not
  reproduce it; it is recorded as an exit-time artefact of the private probe,
  not explained.

RPM 76 was installed as one transaction after a Peer.Ping (active path
`0.3.0-76.aurora`, `install76.log`); the installed shim and graphics shim match
the cross-build (`9fbff613…1ef9` was 74/75's shim; 76 carries the flat layout),
the packaged probe is the tested one. A fresh experimental launch followed with
`PENGUDROID_VIDEO_ZERO_COPY=1` (guest 4626, host 4595), the on-disk profile
restored at once and unchanged. The user confirmed that the thumbnail plays but
fullscreen playback remains slow. The AAC audio gap and the older stack-canary
abort are untouched by this work.

##### Release 77: profiling the low frame rate

On `.50`, release 76 also ran with `PENGUDROID_VIDEO_GPU_POST=1`. This
removed the nested SurfaceTexture readback but did not solve the reported
slow playback. The 720×303 producer posted 2,520 frames in 351 seconds
(about 7.2/s), with 1920×810 gralloc-backed decoder buffers. A later
320×135 run posted at a similar rate. These are SurfaceTexture posts, not
physical display updates. The initial CPU sampler was invalid (it treated the
previous `(name, ticks)` tuple as a counter); its zeros are not measurements.

`PENGUDROID_PROFILE_VIDEO=1` reports one `[video-profile]` line per active
thread, stage and resolution about every two seconds: YUV gralloc lock and
unlock, nested post (CPU readback or GPU transfer, dequeue, acquire fence,
GPU finish and queue), and the GPU copy into HWUI's consumer texture.
`yuv-unlock` counts completed CPU write mappings, not compressed input frames.
`PENGUDROID_PROFILE_GRALLOC=1` separately measures the root swap, including
root GPU finish and time waiting for the host to accept a frame. Keep the
verbose per-buffer `PENGUDROID_TRACE_AHB` off during this comparison.

The signed diagnostic RPM 77
(`3b2f63289a9979e668dafc85c54b5aed3eb01ee96d430e3a5d33187ca23ceb36`)
was validated, installed and launched on `.50`. The normal profile was
restored after the opt-in launch. This release adds measurements, not a
playback speed fix.

The fullscreen user run (`video-port/r77p-player-performance.log`, stable
section at guest log lines 3070–3330) measured median rates of 17.45 YUV
unlocks/s (1920×810), 7.25 GPU posts/s (720×303), and 7.50 root swaps/s.
CPU mapping and unmapping averaged 0.19 and 0.71 ms per call in the median
window. A nested post averaged 8.75 ms, including 1.99 ms for `glFinish`, and
root swap averaged 4.86 ms. The consumer-copy rate (14.50/s) counts calls,
not distinct frames; it is approximately two calls per nested post. These
short stages do not explain the roughly 138 ms period between nested posts.
The frame rate is already low before the root swap, with most of the time
outside the measured nested post. During playback a thread dump caught the
player in `MediaCodec.releaseOutputBuffer` while `OneVideoRenderThread` was
polling for messages. Other samples caught input submission, idle polling,
and `SurfaceTexture.nativeUpdateTexImage`. These identify the area to
measure next (codec work completion, output release/queue and texture
acquisition); they do not prove which call holds the frame or whether the
player discarded a late frame. A YUV unlock is a decode-side mapping event,
not a count of successfully completed codec work items.

##### Release 78: trace codec output to texture acquisition

With `PENGUDROID_PROFILE_VIDEO_HANDOFF=1`, the ARMv7 shim records four events
on one monotonic clock. `output` is the published MediaCodec output slot and
its `timeUs`; `release` says whether the player asked to render or discard it;
`queue` records `QueueBufferInput`'s display timestamp, any enclosing release,
and the result of the Codec2 queue call; `acquire` records what timestamp
`updateTexImage` actually advanced to, including the time spent in the call.
No buffers are kept and no timestamp or scheduling decision is changed. The
hooks forward to the original Android libraries; the log is off by default.
The ARM32 symbol signatures and the timestamp at offset zero were checked
against the packaged API 37 libraries. A private QEMU mock checks forwarding
with tracing on and off, refcount-temporary addresses, and a four-stage join.
Signed RPM 78 (`c95a47d8d56e9b656a475d8acdd9cdebc30962aa33d2b4e6e2a01ddc6de278e1`)
was validated and installed on `.50`. The experimental RuntimeManager launch
was checked against the mapped shim; the normal profile was then restored.

Run `python3 tools/diagnostics/check-video-handoff.py LOG` (optionally with
`--start-ns` and `--end-ns` to isolate steady fullscreen playback). It joins
by codec and recycled slot, then by the queue's timestamp, **not** by assuming
that the media PTS equals the display timestamp. It reports discard requests,
missing/ambiguous matches, and per-stage durations. A release with `render=0`
is not automatically a late-frame drop (for example during seek or teardown).

The `.50` fullscreen user run is in `video-port/r78h-player-handoff.log`.
The 45 s steady segment `212970020634016..213015020634016` ns
(`r78h-fullscreen-summary.log`) had 739 output buffers from the live software
`c2.android.avc.decoder` (16.42/s), 322 render requests and 412 successful
non-render releases (56% of releases). All 324 successful Codec2 queues
were acquired by the same `SurfaceTexture` with exactly matching timestamps
(7.20/s, zero acquire or queue errors). A successful queue call took a median
0.87 ms and queue entry to texture acquisition took 4.33 ms. The decoded
output PTS spacing was 16.67 ms (60 fps cadence) at 1920×810; the on-device
software pipeline delivered much less than real time and the player itself
discarded more than half of the outputs before they reached EGL. The trace
establishes where frames disappear, not the player policy's reason for each
individual discard or which decoder/input subsystem accounts for all of the
throughput loss. Retain the zero-copy path; compare a lower-rate/resolution
track or hardware AVC rather than trying to recover these frames with a
faster SurfaceTexture upload.

##### Release 79: StreamCamera AVC into the existing ARMv7 Codec2 component

The ARMv7 build of `C2SoftAvcDec` is compiled with a source call-site bridge;
no ARM64 entrypoint patch or AArch64 structure offsets are used. The C++
component passes the exact `C2Work` ordinal and a callable original libavc
entry to Rust. The generated source checks its upstream anchors, and the
C++ header checks the ARM32 IVD layouts at compile time. The ordinary libavc
component remains in control of header decode, controls, formats, graphic
blocks, flush and output work. If opening the hardware backend fails before
submission succeeds, decoding stays in software. Opt in with
`PENGUDROID_CODEC2_ARM32=1 PENGUDROID_STREAMCAMERA=1
PENGUDROID_NO_CODEC2_SERVICE=0 PENGUDROID_VIDEO_TEXTURES=1`.
The normal profile remains unchanged. This first port uses the existing
packed I420 transport from the host daemon and copies into the writable
Codec2 block; `PENGUDROID_VIDEO_ZERO_COPY=1` can still avoid a CPU conversion
or pixel upload from that block to GLES. It is not zero-copy from the ASIC.

On `.50`, a separate hardware-only StreamCamera benchmark decoded two
synthetic 1920×810 streams, 180/180 frames each: 66.9 frames/s without B
frames and 52.2 frames/s with B frames, measured through the last callback.
The MTK API exposed 816 coded rows; both first visible frames matched FFmpeg
byte-for-byte after cropping the six trailing rows. The no-B test had one
repeated vendor timestamp; the B-frame test matched all 180 timestamps.
The EOS listener did not signal in either case. The bridge accepts only the
known AVC macroblock-height padding and closes an ARMv7 decoder at drain
once every submitted frame has returned. This benchmark excludes socket
transport, guest rendering and Qt presentation; it is not MaxNext FPS.

A QEMU check with the real ARMv7 Codec2 component and a replay server verified
5/5 byte-exact frames and work timestamps, including an output delayed until
drain. With the server refusing the decoder, and with acceleration disabled,
the software test also returned 5/5. Physical hardware and QEMU replay
results are separate. Signed RPM 79 SHA-256:
`12c2ff7399a5b40de92317af42d6980854dcab5d3ddd7cef84ea648747afcf21`.
The regular-profile validator passed; one serialized APM install on `.50`
matched the local and installed AVC/shim hashes. A private signed check
(`tools/diagnostics/run-streamcamera-armv7-phone.sh`, evidence
`video-port/r79-signed-streamcamera-check.log`) used the real device broker
and StreamCamera with the ARMv7 component: 5/5 byte-exact frames with correct
PTS and EOS, no software fallback. The real MaxNext instance was then
launched via RuntimeManager with the experimental flags; its on-disk normal
profile was restored. Fullscreen player FPS is still to be measured.

##### Release 80: crop MTK horizontal and vertical padding

The first ARMv7 MaxNext test stalled before displaying video: the first
hardware image for the 426×180 thumbnail had coded dimensions 432×192.
Release 79 accepted only a padded height and rejected that frame
(`video-port/r79sc-player-failure.log`), terminating the codec work. Release
80 accepts exact visible or macroblock-aligned dimensions independently on
each axis. The I420 crop uses coded source row pitches and plane offsets,
then copies only the visible luma/chroma rectangle into Codec2's own strides.
The ARM64 dimension policy is unchanged.

The 426×180 regression fixture extends the native probe to read the expected
size from the packaged fixture manifest. In QEMU the real ARMv7 Codec2
component received 432×192 I420 with deliberately non-image right/bottom
padding. The release-79 shim reproduced the exact error; release 80 returned
5/5 byte-exact visible frames and the expected PTS through drain
(`r80-qemu-before.log`, `r80-qemu-after.log`). Signed RPM 80
(`32b7e59793153c77d7bbe8af29a305ae5f08a409c881c247aab9a06ac142c310`)
was validated and installed on `.50`. The physical signed StreamCamera
probe decoded 5/5 visible 426×180 frames, with EOS, matching PTS and a
byte-exact FFmpeg hash (`r80-signed-streamcamera-check.log`). The
experimental MaxNext instance was launched and the normal profile restored.

##### Release 81: keep large packed StreamCamera replies intact

The release-80 MaxNext trace shows the 426×180 thumbnail working, then a
1920×810 decoder submitting over 120 access units. Before it could show a
fullscreen frame the guest saw `peer closed the control socket`; Codec2
reported `UNKNOWN_ERROR`. All 139 fullscreen outputs were released without
rendering; their PTS ended before the first displayed thumbnail PTS, so this
is consistent with interruption during preroll, not a GPU upload error.
The same failure is reproducible with the signed
release-80 broker independently of MaxNext: pause the reader for 50 ms just
after the length of a 2,350,099-byte packed reply. The broker fails a partial
send with `EAGAIN` and closes after 219,260 bytes
(`video-port/r80-packed-slow-reader.log`). This is not a crop failure.

The 5 ms inbox poll was also applied as `SO_SNDTIMEO`. The packed
StreamCamera connection now overrides **only its write timeout** to two
seconds after `StreamCameraOpen`; all other socket deadlines, including its
read poll, are unchanged. Sending an incomplete packed reply is logged
explicitly. A host socket test uses the real 1920×816 reply size and forces
50 ms of backpressure after the header. The private physical test client is
`tools/diagnostics/check-streamcamera-pixel-socket.py`; pass an Annex B AVC
fixture with access-unit delimiters, packet PTS in decode order, and
`--width 1920 --height 810 --pause-ms 50`.

Signed RPM 81 (`0f88d3d01270cbb694689819bc29eabffe216bd8d0b9a37b54ab911650222dd7`)
was validated and installed on `.50`. The same 50 ms paused-reader test
received all 180 complete frames at 1920×816 coded dimensions, versus a
truncated first reply on release 80 (`video-port/r81-packed-slow-reader.log`).
The run measured 36.7 decoded-and-transferred frames/s and one vendor PTS
mismatch; it is not a measurement of MaxNext presentation. The experimental
MaxNext launch was tested with the normal profile restored.

The first release-81 MaxNext session reached fullscreen playback with the
852×360 hardware decoder. Near the end of the run the TextureView acquired
about 30 new frames/s. The player then opened a 1920×810 StreamCamera
session, presented about another 0.6 s of already-decoded lower-resolution
frames and stopped producing video output. There was no socket or Codec2
fatal error in this capture; the UI and guest remained alive. Evidence:
`video-port/r81sc-player-handoff.log` and `r81sc-freeze-sigquit.log`.
A separate signed private fixture with B frames drained all 16 frames at
852×360 and reached a decoded 1920×810 output on this same device (the old
probe deliberately rejected the second crop because it expects one size).
Thus opening and decoding after a resolution change can work; this does
not yet explain why the application stopped.

The opt-in AVC trace reports an SPS change, drain outputs and the first 16
submissions of **each** hardware session, even within a long-lived Codec2
instance. This distinguishes no new Codec2 inputs from inputs without
returned pixels, and from pixels that did not become MediaCodec outputs.
An ARMv7 QEMU run with delayed mock outputs confirmed that the trace records
all six drained works and the first returned frame of the second session.
Diagnostic RPM 82 (`2170bb6dfc1d06b95f69e56d5ee61620dce0cd8bd7b6b142bf14b74925094326`)
was signed and validated with the regular profile; it was not installed
while the release-81 playback session was under investigation.

##### Release 83: recover a stale ARMv7 vendor timestamp after seek

Seeking in the same MaxNext session restored 1920×810 playback. The final
error was distinct from the initial stall: the vendor returned `10050000`
after `10350000`, although that earlier PTS had already been handed off and
was no longer in the 16-entry history. The pending display successor was
`10366667` (work 1521, not the head of the decode queue). The adapter treated
the unexpected value as fatal and `MediaCodec` stopped with `UNKNOWN_ERROR`
(`video-port/r81sc-postseek-errors.log`).

Retain 64 completed work timestamps on ARMv7. Outside the existing recent
match window, use only an exact already-emitted timestamp from this decoder
session, within 500 ms of the last output; advance only to the earliest
pending display timestamp within the existing 100 ms limit. No change to
ARM64 or legitimate pending matches. This is bounded recovery from bad
vendor metadata, not a reconstruction of any lost pixels. The raw ARMv7
StreamCamera test observed one stale PTS whose pixels matched the *next*
FFmpeg frame, not the earlier frame named by the stale PTS. A separate
packed broker test compared all 180 visible frames to FFmpeg on both of the
60 fps synthetic clips (`check-streamcamera-pixel-socket.py --framehash`).

The native ARMv7 Codec2 QEMU test injected the live stale PTS at output 22
(zero-based), with unchanged in-order pixels. The old shim stopped after
22 outputs; the new shim returned all 32 frames with exact FFmpeg pixels,
PTS and EOS (`video-port/r83-timestamp/{before,after}-summary.log`). The
host suite covers the non-FIFO work index, exact and rounded pending matches,
and rejection of unknown timestamps and discontinuities.

**Shared ARMv7 and AArch64 recovery:** MaxNext on MT6765 also reported repeats 600–1000 ms
old, and a 1920×810 clip returned 11133322 µs after 12933322 µs (108 frames
at 60 fps). Both StreamCamera paths keep 128 completed timestamps and accept older exact
repeats up to 2 s only over continuous display history (no backward step or
gap over 100 ms). The next pending display slot in this case is 12950000 µs,
work 587, not work 585. The 64-entry device log no longer contained the old
timestamp, so its earlier emission is reconstructed in the regression test,
not confirmed by that capture. The existing recent-match rule and decoder
selection are unchanged. On AArch64 this recovery applies when StreamCamera
is enabled; it does not affect software AVC.

Signed regular-profile RPM 83 (`a6e6369c8cebb309bccd28b929fc57aabdfec444a3137bf70d7fadd18f654c40`)
was installed on `.50`. The same injected case passed on the physical phone
using its packaged native Codec2 fixture: 32/32 exact visible frames and
PTS, plus EOS (`video-port/r83-timestamp/phone-after.log`). A separate real
StreamCamera run passed the packaged 426×180 fixture with 5/5 FFmpeg-exact
frames and EOS. MaxNext was launched experimentally and the on-disk profile
restored.

The user reported no freezes on the release-83 retest. Over the captured
124.25 s window, the 1920×810 decoder produced 3,964 MediaCodec outputs
(31.90/s, nominal source cadence 60/s), of which 3,048 were released without
rendering. TextureView acquired 915 distinct updates (7.36/s). The shim
recovered seven timestamps across the session, including a 266.68 ms-old
repeat. There was no fatal decoder or socket error in the capture
(`video-port/r83sc-user-retest-summary.log`, `r83sc-player-handoff.log`).
This run opened fullscreen directly at 1920×810, so it does not verify the
original 852×360→1920×810 adaptive startup transition. Repeated same-size
vendor drain/reopen cycles were visible; their trigger and impact on cadence
are separate from the timestamp recovery.

##### Chats/Settings abort and missing video audio on `.50`

The tab-switch abort reproduced with the regular release-83 profile, with
no experimental Codec2/StreamCamera flags. SIGABRT/status 134 followed
`stack smashing detected`. A separate signed-binary developer launch under
GDB stopped at `__stack_chk_fail` in thread `computation-sha…` before abort:
`libhwui.so` return PC `+0x23f41a`, symbolized using its own `.gnu_debugdata`
as `SkPngCodec::processData()`. At the time this established the failing
frame, not the cause. The second, read-watchpoint launch did not present a
usable window; it was stopped and the normal RuntimeManager launch restored.
Log: `r83-canary-gdb.log`. See the release-89 regression below for the cause.

The user confirmed the missing sound is the video's soundtrack (not a voice
note). No PulseAudio sink-input for MaxNext appeared in the playback
capture (`r83-live-crash-audio-watch.log`). The phone did route a separate
native PCM test stream to `sink.deep_buffer` despite its reported null
*default* sink. No output device or volume setting was changed. The capture
alone does not establish the soundtrack's format or whether the app tried
to select an audio decoder.

The candidate ARMv7 AAC path is source-built with `--aac /path/to/external/aac`
(pinned AOSP revision `41f344ffc0bacea87cac5bb1756bd40761265d1e`, alongside
`--creation-smoke-test`). The manifest records source and DSO hashes. Stage
de-Bionic copies of `libcodec2_soft_aacdec.so` and `libFraunhoferAAC.so` in
the `--codec2-armv7-runtime` directory as a pair. Opt in with
`PENGUDROID_CODEC2_ARM32=1`, `PENGUDROID_CODEC2_AAC=1`, and
`PENGUDROID_NO_CODEC2_SERVICE=0`; neither video flag is required for AAC.
The regular profile and ARM64 store policy remain unchanged.

`check-codec2-aac.py --make` generates raw AAC-LC work units (including
AudioSpecificConfig) and an FFmpeg reference. On ARMv7 QEMU, the actual
HIDL service listed and created only AAC with the AAC-only flags. The native
work probe returned 23 stereo 48 kHz PCM blocks, correct PTS and EOS, and
both channels correlated at >0.99999 with FFmpeg. Mixed AAC/AVC discovery
also returned both traits and the same PCM. The AVC-only control listed only
AVC and decoded five FFmpeg-exact 426×180 frames.

Signed regular-profile RPM 84 (`4a76feadaa67952e82a831dd96576b3d8f43264fc10992a5a0cf34ac8ec6e7b0`)
was installed serially on `.50`. The signed native AAC probe passed on the
phone: actual HIDL lookup and component lifecycle, 23 PCM blocks, correct PTS
and EOS, and both channels correlated at >0.99999 with FFmpeg
(`r84-aac/phone-run.log`). The RuntimeManager-launched MaxNext process mapped
the installed shim and discovered both `audio/mp4a-latm` and `video/avc`
with the AAC and StreamCamera test flags. The saved normal profile was
restored byte-for-byte.

The first MaxNext playback test with AAC enabled displayed an error. Codec2
created the AAC component, reconfigured it to 48 kHz stereo, and delivered
MediaCodec outputs at ~21.33 ms PTS intervals. No MaxNext PulseAudio stream
appeared; the exact player failure remains unknown
(`r84-aac/user-playback.log`, `live-user-audio.log`). Kept RPM 84 installed
and relaunched via RuntimeManager with the same StreamCamera profile but
without AAC. The user confirmed video was back. The fresh 1920×810 capture
recorded 190 successful surface queues and 188 matched distinct texture
updates in 32.86 s, including ~9 s of initial non-render releases
(`r84-aac/without-aac-summary.log`). The saved profile was restored and AAC
stayed disabled until the end-to-end fix in release 88. The PNG crash was
tracked separately.

##### ARMv7 AudioTrack sink and JNI volume

A standalone API-37 `AudioTrack` (the signed release-84 ART binary, without
loading MaxNext) initialized successfully and then aborted in PulseAudio's
`pa_mutex_new` during `play()`. ARMv7 guest pthread interposition was also
reproduced at the native Pulse loader boundary in QEMU:
`check-pulse-guest-scope.c` failed with the default scope and returned an
ordinary connection error with `--native-first` and the same missing server
socket. The guest now loads PulseAudio with native dependency precedence
(`RTLD_DEEPBIND` on glibc), keeping the daemon and non-ARMv7 sink path unchanged.

Signed release 85 removed the Pulse abort in the physical test and delivered
bytes to a private null sink. It did not pass the audio test: the monitor
captured silence even though Java's playback head advanced. GDB confirmed
zero PCM supplied to `pa_simple_write`, before PulseAudio or the output
route. As a control, the same private PulseAudio setup captured nonzero input
from native `pacat` (`r85-audio/{tap-samples,sink-native-control}.log`).

ARMv7's ART passes JNI scalar floats in core registers, while host Rust
`extern "C"` uses the hardware floating-point register ABI. The
`JniFloat` wrapper preserves Java's descriptor validation while taking
Android's float bits at the native boundary (`setVolume`, auxiliary level,
and audio-description level). The independent stereo gate requests gains
0.75/0.5 and uses integer-generated PCM so an advancing playback head,
identical channels, or a zero-filled stream cannot count as success. The
standalone `Codec2AacPlaybackProbe` feeds the same audio fixture through Java
`MediaCodec` and direct `ByteBuffer` writes to `AudioTrack`. It uses the
private `PENGUDROID_PROBE_MAIN_THREAD` diagnostic context, not the user's APK.

Release 86's native trace confirmed the two JNI gains arrived correctly,
but the pre-PulseAudio payload was still zero. The ARMv7 ELF calls its own
Bionic `roundf` stub from the host PCM conversion (`f32::round()`), causing
a separate softfp/hard-float collision. AudioTrack and AAudio now round PCM
with local arithmetic and a saturating integer conversion. The rebuilt
ARMv7 shim no longer calls that `roundf` stub from the host conversion.

The Java AAC probe also reproduced the application failure independently:
MediaCodec emitted PCM but its output format was missing both `sample-rate`
and `channel-count`. The restricted store and the real AOSP factories used
different parameter reflectors; the platform store accessor also holds only
a weak reference. The generated ARMv7 HIDL adapter now pins the real
platform store and uses its reflector as a fallback without enumerating its
full codec list. The QEMU regression requires real struct descriptors for
both fields: the old adapter returned `-12` and zero descriptors; the fixed
adapter returned both, then decoded all 23 blocks with expected PTS and EOS.
Use `tools/diagnostics/run-aurora-audio-phone.sh` with an isolated PulseAudio
null sink to check that PCM reaches the sink, not just its playback head.

Release 87 exposed a separate `--pack-only` defect: the staged Silica
frontend replaced `runtime-bin/pengudroid`. The already submitted APM
transaction was allowed to finish, but the package was not launched. The
build helper now preserves the staged runtime on repack and refuses a
missing or identical frontend/runtime pair. The release-88 RPM was rebuilt
from the real CLI and signed/validated with the regular profile
(`449e6b480f7be49f29222e17214a154ffa9d359a8c457bf8a4a2fe6ef8fd74c0`). Its
installed 16,244,536-byte runtime and library hashes were verified.

On the physical `.50`, release 88 passed three independent checks:

- Isolated stereo tone: PulseAudio recorded 10,550 nonzero samples per channel
  with exact peaks 6,000/4,000 from the two JNI gains.
- Native HIDL/native AAC: both descriptors were present; all 23 blocks had
  the expected PTS and EOS and matched the independent FFmpeg signals.
- Java AAC→MediaCodec→AudioTrack→PulseAudio: `audio/raw`, 48 kHz stereo,
  23 blocks (94,208 PCM bytes), correct PTS/EOS, and 22,660/22,682 nonzero
  samples recorded from the sink.

Evidence is in `r88-audio/{isolated-sink-test,phone-run,isolated-aac-playback}.log`.
MaxNext was subsequently launched via RuntimeManager with AAC, StreamCamera
and a process-local 40 ms Pulse latency request; the saved environment was
restored and the live version-88 mapping verified. The user then confirmed
sound in the actual MaxNext video. The same run logged `c2.android.aac.decoder`,
48 kHz stereo `AudioTrack`, left/right gain 1.0, and a live, unmuted
PulseAudio `PenguDroid` stream at 48 kHz stereo on the phone's hardware sink
(`r88-audio/live-user-audio.log`). The experimental mode remains scoped to
that running process; no default profile or app data was changed.

##### MaxNext microphone and WebRTC call setup

The MaxNext desktop profile opts into Aurora's `Microphone` permission.
API 37 `AudioRecord` opens the physical PulseAudio `source.droid` on start
and closes it on stop/release; `source.null` and sink monitors are not used
as microphone inputs. The API 37 JNI gate compares native declarations only:
`AudioRecord.native_setup` also has a non-native Java overload.

For `.50` (ARMv7) → `.108` (AArch64), the original incoming banner proved that
call signalling worked. The caller's WebRTC initializer failed to load
`libaudioeffect_jni.so`, while the receiver's Android `AudioRecord` failed its
input buffer query. After packaging the ARMv7 library and hosting capture,
release 119 delivered microphone PCM on `.108`, but `.50` now aborted in
WebRTC's pacing controller (`pacing_rate > DataRate::Zero()`). WebRTC uses
`llround(double)` when scaling a `DataRate`. ARMv7 needs an explicit softfp →
hard-float thunk for its input; the 64-bit integer result already belongs in
`r0:r1`. The same fix covers `lrint` and `lrintf`. The QEMU probe
`tools/diagnostics/check-armv7-softfp-rounding.c` tests the real `LIBM`
exports, including a result that needs both core registers.

The same boundary applies to mixed floating-point and pointer arguments.
On ARMv7, unversioned `frexp(double, int *)` calls from Android code pass
the double in `r0:r1` and the output pointer in `r2`. Host libm expects
`d0` and `r0`; without translation, the low word of the double becomes
the store address. Telegram 13.4.6-24 on .50 crashed twice at this store
(`frexpl+62`, a glibc alias of `frexp`). The ARM shim now moves both
arguments and returns the fraction in core registers. The same layout
covers `modf`, and the word is a signed exponent for `ldexp` and `scalbn`.
The probe above uses unversioned lookup for `frexp`, as in the packaged
JNI library. It reproduced SIGSEGV on the old shim under QEMU and checks
both the output and return value on the replacement.

With `.50` on 120 and `.108` on 119, both in-call timers showed 00:42 in
`target/aurora/call-test/{50,108}-final-sustained.png`. Both `AudioRecord`s
read 16 kHz mono PCM from `source.droid`, and both PulseAudio playback streams
ran on hardware sinks (`{50,108}-final-audio.log`). Capture stopped on both
phones at hang-up. `.108` still exited during ART teardown after hang-up
(`108-final-hangup-detail.log`); this was after successful call setup and is
not evidence of a failed microphone or transport.

##### Full-size EGL video sinks and camera interruption

A remote video renderer can use a `TextureView` whose buffer is exactly the
size of the guest display. `Surface::getConsumerName()` can still be empty
before the first connection. A size mismatch alone therefore identifies the
small preview but misses the full-size sink. For unregistered, retained
Android windows without a BLAST layer, the EGL shim now also checks the
consumer usage for GPU sampling. The new path excludes composer, protected
and encoder usage. A successful `eglSwapBuffers` does not prove that the
`TextureView` received the frame.

[The synthetic fixture](../fixtures/texture-window/MainActivity.java) posts
alternating red and green buffers to small and display-size `TextureView`s.
It uses neither camera nor network. Build with `fixtures/texture-window/build.sh`
using the Android SDK and `R8_JAR`, package for Qt with hosted video textures,
and check one launch with `python3 fixtures/texture-window/check.py LOG`.
On `.108`, the old full-size sink received **zero** updates for 12 successful
swaps; the fixed one received 12 updates with both colors. On `.50` the
fixed full-size sink received 11 updates with both colors. A consumer can
coalesce adjacent frames. This tests local presentation, not WebRTC
signalling, transport or decoding.

On focus loss, a Camera2 `NEXT` can race physical camera shutdown. The broker
drains the sensor before returning `SUSPENDED`. The guest waits for the header
with the same bounded deadline as `STOP`, then uses a separate 500 ms deadline
for the timestamp and pixels. A hidden window requires a later, explicit
foreground start; a timeout or partial frame still invalidates the channel.
For transient overlays the r36 broker distinguishes FOCUS_PAUSED from
SUSPENDED, preserving the logical repeating request without running the
sensor while inactive.

##### MaxNext voice messages on AArch64

On Dialog-S (`.110`, release 127), two local Ogg/Opus voice recordings
decoded successfully outside the app but averaged about −63 dBFS (peaks
about −47 dBFS). A follow-up 8.4-second recording with speech on the same
build averaged −32 dBFS and peaked at −14.5 dBFS. Capture through
`source.droid` works in that trial; the earlier quiet recordings alone do
not establish a microphone fault.

Separately, the Qt HIDL player profile advertised AAC/AVC but no Opus.
The standalone `tools/diagnostics/Codec2OpusDecodeProbe.java` found no
`audio/opus` decoder with that profile on the installed build. Without the
filter it decoded a synthetic mono tone with `c2.android.opus.decoder`.
The profile now also advertises that decoder when it is present in the
backing store. This does not change microphone gain or add an Opus plugin
on builds that lack one. The signed release 129 was installed on `.110`
without changing the user profile. With the Qt HIDL filter enabled, its
standalone probe selected `c2.android.opus.decoder` and decoded 48,648
samples from the synthetic fixture. The actual play tap still stopped
before decoding: Media3 could not discover `OneMeMediaSessionService`
through `PackageManager.queryIntentServices`. The manifest declares a
non-exported service with the `androidx.media3.session.MediaSessionService`
action, so the broker now publishes matching `ResolveInfo`s for queries
scoped to the hosted package. The API-37 activity-manager bind path reads
its typed `Intent` and accepts that declared service even though the Java
class name starts with `one.me`, not `ru.oneme.app`.

Release 131 confirmed discovery, service creation, and the bind callback on
`.110`. The session then rejected the connection: `getPackagesForUid`
wrote two status words, which made Java read a zero-length package array.
The broker now emits one status word and the package array for the virtual
app UID or the process's own real UID (used by local Binder calls). On
release 132 the controller connected, the actual 8-second message in
Favorites played with an advancing waveform and pause control, and the
runtime created `c2.android.opus.decoder` plus a 48 kHz mono PulseAudio
stream on the hardware sink. See `target/aurora/voice110/r132-play-audio.log`.

The short-tap microphone tooltip on the same device requested `BOTTOM|END`
with offsets `(17, 106)`. Release 127 placed the full-size buffer at `(0, 0)`,
showing the tooltip over the upper-left status bar. Release 129 positioned
it at `(583, 2241)`, immediately above the microphone button. Composition
and input share the recovered popup origin.

##### MaxNext voice messages on ARMv7

On `.50` release 151, the session service started but Codec2 advertised
only AVC and AAC. Release 152 adds the real `libcodec2_soft_opusdec.so`
and an updated ARM32 HIDL store that loads it from `PENGUDROID_ART_LIBS`.
The AVC/AAC binaries, APK and launcher are unchanged. The Opus plugin uses
the Android 17 frameworks/av revision above and external/libopus revision
`31712864928e8c681b383eddbc0e9b9d58596b0c` ([license](licenses/libopus.txt)).
The NDK build statically
links the C library, with the same 16-byte SIMD allocation padding as
Android.bp, not a second C++ runtime.

Reproduce the two independent checks with a synthetic 997 Hz mono tone:

1. Generate both fixtures with
   `python3 tools/diagnostics/check-codec2-opus.py DIR --make` (FFmpeg
   with libopus). Set `PENGUDROID_CODEC2_PROBE_INPUT=DIR/fixture.packets`
   and `PENGUDROID_CODEC2_PROBE_OUTPUT=DIR/decoded.pcm` (absolute paths)
   for `run-codec2-create-qemu.sh SDK LIBDIR SHIM BUILD GSI_SYSTEM OUT c2.android.opus.decoder`.
   Use `check-codec2-opus.py DIR --check DIR/decoded.pcm` to compare with
   FFmpeg. The first 20 packets gave 18,888 samples after pre-skip, correct
   timestamps and EOS, and relative RMS error 0.000005.
2. D8-compile `Codec2OpusDecodeProbe.java` as a read-only
   `DIR/codec2-opus-decode-probe.jar` alongside `DIR/fixture.ogg`. Run
   `sh run-aurora-audio-phone.sh SIGNED_DATA_DIR opus DIR` on the phone.
   The private ART process on `.50` selected `c2.android.opus.decoder`,
   produced 48,648 samples at 48 kHz mono, and advanced AudioTrack by
   exactly that count. Both channels of the isolated PulseAudio sink
   peaked at 4292. This does not play a user's recording or test the
   physical speaker.

##### ARMv7 recording and extended playback

Release 153 on `.50` adds `--camera2-video` with the software AVC/AAC
encoder pair. It reported two physical modes, accepted the foreground
grant and registered both encoder types. A native ARMv7 QEMU check of
the plugins encoded 12 changing 352×352 graphics buffers and a synthetic
44.1 kHz mono tone. FFmpeg decoded 12 distinct H.264 frames and 14 AAC
access units. This does not establish that the camera UI and MP4 review
flow work on the device.

Release 154 adds MP3, Vorbis, FLAC, HEVC, VP8, VP9 and AV1 (dav1d). The
10 decoders and two encoders were enumerated on `.50`. The optional
[source build and test](PACKAGER.md#armv7-multimedia) used Android 17
external/libavc `4275faf783bc1ce1eb67fe56043f6f052c0de355`, external/aac
`41f344ffc0bacea87cac5bb1756bd40761265d1e`, external/tremolo
`100623061b6dd645e61a2431a35e9b5a2bd7e61e`, external/flac
`e638bb3ad98981fdc762c7c80666101ba7a21bfe`, external/libhevc
`1b7668b5cf638c85818176656842bf5ccd9a8369`, external/libvpx
`a928fb11c99d88c4daf3ee03b7c329bfde509535`, external/libdav1d
`6c7f95fe604762ee0ed15d53fbcbf34c7d670e26` and system/media
`440eb272fd3da0ca7bdae932e61e7fd9be1fd324`. Use ARM mode for HEVC:
the initial Thumb build crashed after the first frame in QEMU. The ARM
build matched all five FFmpeg reference frames byte for byte as did
VP8, VP9 and AV1. FLAC PCM was exact; MP3 and Vorbis passed correlation
checks. These are software codecs, not additional hardware acceleration.

On release 155 the signed ARMv7 runtime passed both isolated PulseAudio
tests (Opus: 48,648 mono samples, AAC: 23 stereo blocks). On a remote
launch without a foreground preview grant it logged `camera2-discovery:
installed read-only media.camera` and published only the ten decoders.
In that older host a launch before focus could permanently select discovery.
Current hosts check focus at capture time instead. Check for `camera2-video:
installed media.camera with host video grant` before testing recording. Do
not equate physical mode discovery with permission to capture.

##### ARMv7 video-message cadence

A release-155 recording on `.50` produced 64 H.264 frames at 352×352
over 8.198 seconds (7.8 fps; median/P95 sample durations 102.5/201.3 ms)
and 255 AAC units over 5.95 seconds. These are MP4 sample-table durations,
not a measurement of lip synchronization. The 640×480 camera preview queued
23 and 26 buffers in two successive three-second intervals. During each it
polled for buffer releases more than 370 times at a requested 5 ms delay.
Mean camera pulls took 7.6–9.5 ms; conversion plus queue took 21.8–24.2 ms.
This shows backpressure, not which downstream operation causes it.

Release 156 moves preview releases off the main thread, removes polling,
uses libyuv where available, avoids a staging copy for packed RGBA texture
uploads and selects libavc's FAST preset and persistent encoder workers.
Non-call Pulse capture retains 10 ms fragments but allows up to 500 ms of
queued input. Compare a repeat capture using the aggregate
`camera2-preview:` release waits, `[video-profile] encoder-post` (readback,
dequeue, fence, transfer and queue costs) and the elapsed/PCM/read-gap
durations logged at AudioRecord stop. The latter are durations, not sample
values. These counters do not require enabling pixel or message tracing.

##### ARMv7 non-local return and the PNG abort

On `.50`, standalone `PngBitmapProbe` against release 88 decoded a generated
128×128 RGB image with `BitmapFactory` but aborted with `stack smashing
detected` when cropping the same valid image with `BitmapRegionDecoder`.
The probe uses a private ART process, not the user APK, and checks every
pixel against the generated raster (`r89-png/phone-art-before.log`).

The packaged `SkPngCodec::processData()` goes through `setjmp` and accepts a
non-local return value of 2 before checking its SP-relative canary. The
ARMv7 shim saved SP *after* pushing `r7`, so `longjmp` resumed with SP four
bytes below the caller's frame. The canary lookup read the final four bytes
of the adjacent PNG buffer, not the saved canary. The shim now saves the
caller's original SP. This does not bypass the canary, change libpng's
buffer sizes, or alter the AArch64 implementation.

`check-armv7-jump-stack.c` uses the real versioned guest exports and checks
both the restored SP and an SP-relative guard when jumping back with status
2. In Aurora QEMU, all three pairs read `0badf00d` at SP − 4 with the r88
shim and the correct `c001cafe` at unchanged SP with r89
(`r89-png/qemu-{before,after}.log`). The ARMv7 signed RPM can include this
inert executable with `--armv7-jump-probe FILE`; run it explicitly via
`/lib/ld-linux-armhf.so.3 --preload DATA_DIR/lib/libpengudroid_shim.so DATA_DIR/runtime-bin/check-armv7-jump-stack`.
Compile the Java probe with an Android SDK jar and D8, set the DEX jar
read-only, and pass it to `tools/diagnostics/run-aurora-png-phone.sh`.

At the user's request the known-working AAC and StreamCamera settings were
saved in the local `.50` MaxNext profile, with a SHA-256-checked backup and
without diagnostic flags. No package default or `.110` setting was changed.

Signed regular-profile RPM 89
(`c042ee4096c31db3e8a548465c719b4fa2626716a9e95346aded540f4e427f48`)
was installed serially on `.50`. The installed runtime, shim, original
WebView and codecs matched their expected hashes. All three physical jump
pairs returned with unchanged SP and intact guards. The same PNG probe that
aborted on release 88 then passed full and cropped pixel checks. The signed
Java AAC→AudioTrack→PulseAudio regression also passed with 22,625/22,647
nonzero stereo samples. MaxNext was launched via RuntimeManager with the
saved playback settings and the release-89 mapping verified
(`install89.log`, `r89-png/phone-{abi,art-after,aac-after}.log`). The user
then confirmed repeated Chats↔Settings navigation worked in MaxNext itself,
closing the interactive PNG-crash regression gate.

##### ARMv7 Calls and chat popup layers

On `.50` (release 89), Android registered a visible type-1000 popup at
`0xede02fc0`, but HWUI passed `0xede02fc8` and the GLES shim resolved it as
an unknown window. Its fallback subtracted 16 bytes (the AArch64 offset)
instead of 8, so it could not route the popup to a separate overlay.

The daemon now resolves both addresses with the same ABI offset used for
subsurface placement and stale-frame rejection. The ARMv7 QEMU protocol
check sees type 1000, the frame, surface insets and visibility on both show
and hide, for both full-display and anchored popup geometry. Evidence:
`target/aurora/qthost-50/r90-popups/{r89-armv7-layer,qemu-armv7-layer}.log`.
Release 90 was installed on `.50` and resolved the real type-1000 root,
but opening Calls → menu failed with `subsurface creation failed` and
HWUI aborted (`target/aurora/qthost-50/r90-popups/phone-launch.log`). The
Aurora 5.1.5 Lipstick Wayland registry lacks `wl_subcompositor`.

Qt-host mode now uses role-less broker surfaces for popup layers, just as
for the activity. The daemon sends popup layout, frames and closure to Qt
instead of asking Lipstick to create a Wayland subsurface. A Weston-backed
regression with `wl_subcompositor` disabled in the broker verifies layout,
repositioning, frame delivery, closing, and opening another overlay without
reviving the retired layer (`target/aurora/qthost-50/r91-popups/qt-popup-test.log`).
Signed release 91 was installed on `.50` and launched with the unchanged
profile. Three scripted Calls → overflow → Back cycles created and hid
three distinct Qt overlays with the same ART process still running
(`target/aurora/qthost-50/r91-popups/{install,phone-calls-smoke}.log`). This
verifies the device lifecycle, not final on-screen pixels or the long-press
message menu, which still need a visual check.

The AArch64 build of 91 installed and started on Dialog-S `.110` with the
saved profile unchanged. The running guest mapped the new EGL shim and
resolved the 1080×2460 activity layer. On the unlocked device, screenshots
showed the Calls overflow above the still-visible Calls screen and the
long-press reaction menu anchored above a message in Favorites. An outside
tap dismissed the Calls menu; exiting message selection dismissed the
reaction menu without closing Favorites. The same guest remained alive.
Evidence: `target/aurora/qthost-110/r91-popups/{calls-visual,calls-visual-dismissed,favorites-menu,favorites-dismissed}.png`
and `target/aurora/qthost-110/r91-popups/visual-lifecycle.log`.

### Self-test

```sh
/usr/bin/io.github.denizomer10.PenguDroidQtHost --selftest
```

allocates a real linear BGRA gralloc buffer through `libgralloc.so.1`,
CPU-paints an animated pattern **in bottom-up row order** (matching how
HWUI presents), and drives it through the full import path —
`hybris_gralloc_import_buffer`, `eglCreateImageKHR`,
`glEGLImageTargetTexture2DOES` — without the daemon or a guest. This
validates the whole rendering stack on a device in isolation: if the
pattern appears upside down, the device's gralloc orientation differs and
`flipY` should be toggled.

## Device verification (Dialog-S, `.110`, Aurora 5.2.1.200)

MaxNext `0.3.0-15.aurora` was verified after stopping the old process and
launching again through RuntimeManager. Long-pressing a video in Favorites
places the reactions above that message without hiding the chat. The Qt
texture wrapper explicitly advertises alpha, so Qt Quick blends the popup
rather than drawing it as an opaque rectangle. For an anchored Android
subwindow given a fullscreen placeholder frame, apphost publishes its
requested origin and the daemon moves the matching subsurface. The
activity, not the input-transparent popup, receives display-space touch
and Back events. The on-screen Back key dismisses the menu without
closing the chat. Captures: `target/aurora/qthost-110/maxnext15-menu.png`
and `maxnext15-back.png`.

MaxNext `0.3.0-16.aurora` reports a swipe-dismissed Qt input panel back to
Android so it clears the IME inset without clearing editor focus. Explicit
show requests are forwarded even if the previous panel state is stale. The
bottom-left host Back overlay was removed; guest navigation remains intact.

Release `0.1.0-5.qt` was installed beside the existing MaxNext package and
launched through RuntimeManager (`audb app launch`). The complete chain
started under Sailjail: the Silica app, its daemon child, the ART helper
and MAX. The guest reached its interactive phone-number screen and kept
presenting through the Qt host. Verified captures are
`target/aurora/qthost-110/desktop-release5.png` and
`desktop-release5-country.png`. The earlier `--selftest` also exercised
gralloc allocation, CPU fill, EGL-image import and scene-graph display on
the same device.

The regular Sailjail permission prompt must be granted before the first
RuntimeManager launch; otherwise the client waits without starting an
application process. For a development install this can be done explicitly:

```sh
audb -d phone permission grant io.github.denizomer10.PenguDroidQtHost \
  Audio Documents Downloads Internet --disable-prompt
audb -d phone app launch io.github.denizomer10.PenguDroidQtHost
```

Release `0.1.0-31.qt` separates the keyboard from the presentation layer,
so the Qt host can be swapped for something else without touching the
Android side:

| Layer | Owns | Location |
| --- | --- | --- |
| `ImeBackend` trait | `set_visible`, `is_visible`, `take_events`, `took_hide_initiative` | `crates/pengudroid-daemon/src/ime.rs` |
| `ime::translate` | the pure `ImeEvent` → `InputKind` policy (commit, preedit, key pairs, clipboard), unit-tested | `crates/pengudroid-daemon/src/ime.rs` |
| `Maliit` | the D-Bus client; now just *one* `ImeBackend` | `crates/pengudroid-daemon/src/ime.rs` |
| `QtImeBackend` | the other `ImeBackend`: sends `IME_SHOW`/`IME_HIDE` over the host link, receives `TEXT`/`TEXT_KEY` back | `crates/pengudroid-daemon/src/qthost.rs` |
| Qt host | `QInputMethod.show()/hide()`, `QInputMethodEvent` on the surface item | `qt-host/src/androidsurface.cpp` |

The daemon picks the backend when the guest first asks for the keyboard:
`QtImeBackend` when a Qt host presents the surface, `Maliit` otherwise. The
Android side only ever sees the `ImeBackend` contract. The protocol gained
`IME_SHOW` (0x07), `IME_HIDE` (0x08) and `TEXT_KEY` (kind 3: text followed by
the Qt key code). The item is the input-method target (`ItemAcceptsInputMethod`,
`inputMethodQuery`/`inputMethodEvent`), so the keyboard's text flows
Maliit → Qt → link → `translate` → guest.

An IME show request only requests an input session; it does not reserve
screen space. Qt reports `IME_GEOMETRY` (0x8f: surface, bottom overlap,
item height) on show/hide, panel geometry changes and item resizes. It maps
the visible input-method rectangle through the Silica page transformation.
The daemon forwards this as `InputKind::ImeGeometry` (tag 15, introduced in main IPC v28).
Android scales it to display pixels for both WindowInsets and evdev hit
filtering. An empty, hidden or floating panel reserves zero space without
clearing editor focus. The direct Wayland fallback is unchanged.

On KVADRA_T (.119) with the K001 keyboard attached, the same focused
EditText in the isolated text-menu fixture received a 450 px IME inset on
13.4.6-18 and zero on 13.4.6-29. Qt reported requested=1, visible=0 and
overlap=0/1200; the status-bar inset remained 68 px. With the K001 no
longer enumerated, the same test reported visible=1 and overlap=520/1200;
Android received a 520 px IME inset, not the previous 450 px estimate.

Opening the keyboard used to shrink the item (`1080x2460` → `1080x1542`)
because Silica's `VirtualKeyboardObserver` resizes the content for its own
pages; the guest lays itself out from its own IME insets, so that only
scaled every touch and re-laid the app out twice. `_resizeContent: false`
keeps the surface full size and lets the keyboard overlay it, as on Android.

Verified on `.110`: with the keyboard open the item stays `1080x2460`,
coordinates are 1:1, the country selector opens from a flag tap, `be`
filters its search, selecting Uzbekistan returns focus to the number field
and `99` is appended (`ime31-a.png`, `ime31-popup.png`, `ime31-final.png`).

Release `0.1.0-29.qt` implements the `InputMethodManager` service so the
Android app drives the keyboard itself. Before, `ServiceManager.getService(
"input_method")` handed out a binder whose transactions were all
`UNKNOWN_TRANSACTION`; `InputMethodManagerGlobal` could not even `addClient`,
became inert and logged `IInputMethodManager is not available`, so no app
could ever show or hide the IME and our own focus poller was the only
driver. The binder shim now answers the Android 17
`com.android.internal.view.IInputMethodManager` transactions the framework
actually issues (codes read from the loaded `Stub$Proxy`):

| code | method | reply |
| --- | --- | --- |
| 1 | `addClient` | status OK |
| 8 | `startInputOrWindowGainedFocus` | status OK; the parsed `EditorInfo.inputType` and `softInputMode` are queued for the host |
| 34 | `getImeTrackerService` | a handle to a bookkeeping-only `IImeTracker` |
| 21 | `reportPerceptible` | status OK |
| 20 | `getInputMethodWindowVisibleHeight` | 0 |
| 3/4 | input-method lists | `InputMethodInfoSafeList.empty()` (a present parcelable with a null blob) |

Every focus change in the app arrives as `startInputOrWindowGainedFocus`
(the same signal `InputMethodManagerService` uses), and the host now shows
Maliit when `inputType > 0` (a real editor took focus) and hides it
otherwise. Once the framework has spoken, the host's own focus poller
stands down, so the two never fight. `deliver_input_connection_text` also
prefers the framework's live `InputConnection` (`mAttachInfo.mInputConnection`)
over re-creating one, which keeps the caret position correct after a popup
replaced the surface.

Verified on `.110`: the framework reports `TYPE_CLASS_PHONE` (2097155) for
MAX's number field and shows the keyboard; opening the country selector
reports `TYPE_CLASS_TEXT` (2097153) for its search field, and typing `be`
filters the list; selecting Belarus returns `TYPE_CLASS_PHONE` and the
typed digits land at the end of the number (`12 99`). Captures:
`imm29-popup2.png`, `imm29-search.png`, `imm29-after.png`.

Release `0.3.0-22.aurora` mirrors host IME visibility into Android's
`InsetsController`, not just the insets dispatched to the view. This lets
`hide(ime())` reach the host through `IWindowSession.updateRequestedVisibleTypes`
instead of being discarded as already hidden. Focus-driven requests also
honour the window's hidden soft-input modes, so returning from MAX's
attachment menu does not reopen the keyboard just because the editor is
focused again. Verified in Favorites on `.110`: tapping the paperclip hides
Maliit, dismissing the menu by either its close button or an outside tap
keeps it hidden, and tapping the message field reopens it. Swiping Maliit
away and tapping the editor still works.

On `.110` with release 91, switching from the paperclip's Gallery tab to
**File** could reopen Maliit and leave the attachment sheet laid out with a
keyboard gap. The Android composer at the same coordinates was underneath
the media bar: the runtime's editor fallback found it anyway, called
`requestFocus()`, and published a 923 px IME inset before the app hid it
again. Release 92 checks front-to-back touch order and stops at an
intervening touchable view. It prevented the spurious show, but the sheet
still began at y=916 after hiding the keyboard instead of y=1839 when it
had never been shown (a 923 px difference). Direct insets dispatch updates
the view tree, not the live `ViewRootImpl` cache or the visible display
frame. Release 93 passes the same `InsetsState` to the live controller as
to the window relayout reply and refreshes the cache before dispatching to
the view tree.

Verified twice on `.110` with release 93: focusing the composer shows the
keyboard, the paperclip hides it and removes the 923 px inset, and switching
to File does not reopen it. The Send files sheet started at y=1839 in both
runs, matching the no-keyboard baseline. The native picker opened and
cancelled back to the chat without showing the keyboard; the saved profile
was unchanged.

Evidence: `target/aurora/qthost-110/r91-attachment/repro-MaxNext.launch.log`,
`target/aurora/qthost-110/r92-attachment/{files-late,files-without-previous-ime}.png`,
and `target/aurora/qthost-110/r93-attachment/{repro-result.log,repro-repeat.log,files.png,native-files.png}`.

On `.50`, release 64 reapplied the window's `STATE_ALWAYS_HIDDEN` on each
`EditText.restartInput()` after typing. Release 65 preserves IME visibility
when only the input connection is restarted and does not apply window-entry
hide to a view-only focus check on a text editor. Window focus changes and
explicit `InsetsController` requests still drive visibility. On `.50` the
signed release accepted successive characters, logged `reason=4` without a
visibility update, and kept the keyboard inset. Visibility parcels use the
same 28-byte Binder v8 object layout on both ARMv7 and ARM64.

Release `0.1.0-20.qt` fixes the keyboard staying open over popups and the
host file picker. The IME poller selects a `ViewRootImpl` and asks its
`findFocus()` whether a text editor is focused; a popup such as MAX's
country list is a *separate* `ViewRootImpl` that takes the window focus
away from the editor's window, but the editor keeps `findFocus()` inside
its own hierarchy, so the poll kept answering "editor focused" and Maliit
stayed up. The poll now also requires the editor's window to
`hasWindowFocus()`, so the popup's focus steal hides the keyboard and
dismissing the popup brings it back. For the host-side picker the page
additionally sends `WindowVisibility(false)` on push and `true` after the
result, which makes the daemon hide the IME surface.

Verified on `.110`: opening the country selector now hides the keyboard
(`ime20-country2.png`: the list runs to the bottom of the screen).

Release `0.1.0-18.qt` made the Android surface fill the whole display
with `ApplicationDisplayMode.FillScreen`, which hides the Silica status
bar. Release `0.1.0-19.qt` keeps the clock and indicators while still
filling the display:

```qml
displayMode: ApplicationDisplayMode.FullPortrait
statusbarForceVisible: true
```

`FullPortrait` lets content run under the status bar instead of reserving
the top strip, and `statusbarForceVisible` keeps Lipstick from hiding the
bar when a page asks for it. The item is the full 1080x2460 and the guest
texture maps 1:1 (the earlier 1080x2328 item needed the scaling below).
Android still lays its own content out below the camera cutout, because
the launcher publishes the real `max(statusbar, cutout)` top inset to the
guest; the app background now extends under the cutout as on Android. The
1:1 mapping was verified by a flag tap at the new on-screen position
(`fullscreen18.png`, `fullportrait19.png`, `fullportrait19-country.png`).

The current Qt host still uses `FullPortrait`, but binds
`statusbarForceVisible` to the Display setting
`/desktop/sailfish/silica/statusbar/statusbarAsInset` (default on) and
the optional `statusbar/visible` flag. Silica only follows that setting
automatically in `SafeZone`. On R570E (.50), switching it off previously
sent a 0 px inset to Android while Qt kept the indicators over the app.
Both sides now follow changes without restarting. The launcher uses the
configured height or Qt's `Theme.statusbarHeight` on phones and tablets;
hiding the indicators leaves only the cutout inset.

The active Android application window can also request that the host hide
its status bar. The main Looper observes `FLAG_FULLSCREEN`, the legacy
`SYSTEM_UI_FLAG_FULLSCREEN` and the requested `WindowInsets.Type.statusBars()`
visibility. Layout-only flags and navigation bar requests do not hide the
status bar. Attached panels inherit their application's policy; an ordinary
focusable application dialog has its own policy. Main IPC v31 publishes the
request for the verified root surface without blocking the Looper. The Qt
link clears it on root close, guest disconnect or link loss. Qt applies it
only on the active guest page, not on host pickers or the crash panel. No
Aurora setting is written; removing the request restores the user's prior
preference. The guest loses only the status bar inset and retains hardware
cutout and IME insets. The viewport and touch coordinates do not change.

### Guest geometry and rotation

Phones can also have a persistent bottom control panel. Do not stretch the
physical output into the smaller Qt item, or subtract the panel again from
its reported height. For example, on `.108` the initial Wayland output and
`PDW1` record were 720×1600; the settled item was 720×1480. Android should
lay out and render at 720×1480 with the original 300 dpi. The status bar
remains an Android inset, and keyboard overlap is measured separately.

The preload shim publishes the Qt viewport as one atomic width/height pair
for the framework host, native windows, BLAST dialogs and EGL fallbacks.
This avoids rewriting the environment while ART threads are running. The
resize follower tracks the activity surface, not a popup, and does not poll
the daemon while the guest is stopped. Touch coordinates switch to the new
pixel space when the first matching root frame arrives.

On Silica tablets (`Screen.sizeCategory >= Screen.Large`) the host page
honors `X-Aurora-Application/Orientation` from the packaged desktop entry.
Setting only `ApplicationWindow.allowedOrientations` is insufficient: the
page defaults to portrait. `FullPortrait` controls the safe area, not this
page policy. The guest launcher takes the **oriented item size** from
`PENGUDROID_QT_TABLET_SIZE`, not the physical `wl_output` axes or the
720×1280 phone fallback. Explicit display and surface dimensions take
precedence. On KVADRA_T the Silica theme ratio is 1.0, so 2000×1200 at
240 dpi gives Android 1333×800 dp. `Theme.statusbarHeight` supplies the
indicator inset even when the corresponding dconf key is absent.

On MVK-T2101 (.51), dconf stores `theme_pixel_ratio=1` as an integer.
Reading it with the double-only GLib getter failed, leaving the 2000×1200
guest at 320 dpi (1000×600 dp). The launcher now reads the variant by type:
integer 1 gives 240 dpi (1333×800 dp), and double 1.25 on .50 gives 300 dpi.

The desktop taskbar can overlay a full-size Silica page even when
`SafeZoneRect.appInsets.bottom` is zero. HostPage excludes
`SafeZoneRect.insets.bottom` from the Android item and aligns its overlays
to that item. This is system UI, not an IME inset. On KVADRA_T the bottom
margin was zero on the 2000×1200 tablet and 96 px on a 2560×1440 external
display, leaving a 2560×1344 guest viewport.

For automatic phone sizing and tablets with `Orientation=All`, two
consecutive 250 ms polls of the same new item size
schedule Android configuration, insets and ViewRoot relayout on the main
Looper. This filters short-lived intermediate sizes while allowing output
changes without an axis swap. The keyboard overlays the item without
resizing it. The density remains constant. A BLAST queue resize refreshes its view
rectangle; fullscreen SurfaceViews with layout-sized buffers can renew
their producers once the new root has been laid out. Explicitly sized
video buffers are left alone. This is not arbitrary freeform window
resizing or emulation of Android sensor events.

The host applies the process configuration on the main Looper before
dispatching the resize, supplies the task bounds in `ActivityWindowInfo`
and preserves each activity's manifest `android:configChanges` mask.
Android 17's `ActivityThread` then decides whether to deliver
`onConfigurationChanged`. Updating the resource metrics alone left the
first callback missing or subsequent callbacks one display behind.

A full root redraw is not a redraw of every child. In particular, a
fixed-size `LAYER_TYPE_SOFTWARE` view can keep its cached bitmap even
though the viewport and configuration have changed. On each accepted
viewport change, the main Looper calls Android 17's `ViewRootImpl.invalidateWorld`
once per root. Normal frames, scrolling and IME updates do not trigger this
walk. See `fixtures/resize-layers` for a color and position regression probe.

Input switches to the new coordinate space when the activity submits a
frame matching the viewport. Child buffers and old-size frames cannot
change it. Requiring an exact exchange of axes at this step kept scaling
a click at (491, 1300) to (384, 1161) even after a 2560×1344 frame had
replaced a 2000×1200 frame. The same mapping is used for wheel position.

Release `0.1.0-9.qt` verified the complete touch coordinate chain. The
Silica content item was 1080x2328 inside a 1080x2460 window: its scene
coordinates included the 132 px status-bar offset, while the guest texture
is 1080x2460 scaled into the item. The host therefore sends **item-local**
coordinates and always reports the item geometry (including when a loading
STATUS assigned the surface before the first frame). The daemon applies

```text
guest_x = item_x * buffer_width  / item_width
guest_y = item_y * buffer_height / item_height
```

For the visible flag tap this produced `local=(100,548)` →
`guest=(100,579.1)` instead of the former incorrect scene coordinate
`y=680`. The tap opened MAX's country selector; a second tap selected
Belarus and returned to the phone screen with `+375`. Evidence:
`target/aurora/qthost-110/trace9-country.png` and
`trace9-country-selected.png`.

## Fallback text selection menu

Qt forwards a press-and-hold to Android unchanged. After release it asks
apphost about the focused `TextView` at the press location. A rendered Android
floating toolbar takes precedence; if Android selected text but did not
render a toolbar, Qt shows the applicable Copy, Cut, Paste and Select all
actions. An editable field can also offer Paste without a selection. The
guest checks the focused view and selection again before making any change.
Widgets that don't expose a focused Android `TextView` (for example a
Compose or WebView editor) aren't covered by the fallback.

In Qt-host mode the existing Android clipboard broker forwards plain text
(up to 1 MiB) to Qt's `QClipboard` while the host is active. The direct Wayland
mode continues to use its own `wl_data_device`. The selection menu exchanges
only action flags and window identity, not text; clipboard text is never
logged by the Qt host.

[Text-menu probe](../fixtures/text-menu/README.md) provides a standard Android
editor and an editor with its native toolbar deliberately disabled.

## File selection for the Android guest (SAF-style picker)

Release `0.1.0-16.qt` lets the guest open the **system** file picker. An
implicit `Intent` (`ACTION_OPEN_DOCUMENT`, `ACTION_GET_CONTENT`,
`ACTION_PICK`, `ACTION_PICK_IMAGES`) carries no `ComponentName`, so the ordinary activity path
rejected it; the binder shim now recognises it, queues the action/MIME type,
and answers `START_SUCCESS`. The chain is:

```text
Activity.startActivityForResult(OPEN_DOCUMENT)
  -> shim: __pengudroid_binder_take_file_pick_request
  -> apphost: FilePickRequest (proto 116) -> daemon -> Qt FILE_PICK
  -> Qt: Sailfish.Pickers.FilePickerPage above the Android page
  -> Qt FILE_PICKED (path or cancelled) -> daemon -> apphost FilePickResult
  -> apphost imports the selected file into the package's attachment directory
  -> Activity.dispatchActivityResult(who, requestCode, RESULT_OK, Intent(data=content://…))
```

MaxNext `0.3.0-17.aurora` preserves the API-37 `startActivity` caller token,
`resultWho`, and request code so Android dispatches the result to the original
activity or fragment. A successful selection returns `RESULT_OK` (`-1`) with
a file URI; leaving without a selection returns `RESULT_CANCELED` (`0`).
Opening a folder does not cancel the request. Unfiltered requests offer the
native Aurora photo gallery or file manager; `image/*` uses the photo gallery
directly. PenguDroid reports Android's all-files access as denied rather
than using the generic success reply. This lets Telegram use `GET_CONTENT`
for **File → Internal storage** instead of browsing the app's emulated volume.
Photo permissions and the Pictures catalog are separate from that check.

In `0.3.0-19.aurora`, imports live under
`$XDG_DATA_HOME/pengudroid/attachments/<guest package>/`, outside the guest's
private Android data directory. The local attachment provider supplies
read-only `content://` URIs with display name, size and MIME type. It also
exports a read-only image catalog for the permitted Aurora `Pictures` tree
as Android MediaStore. The system photo picker uses Aurora's media index
with the `MediaIndexing` permission. On `.110`, MAX showed images in the
attachment gallery and added a test document to Favorites after picking it
from `Documents`. Release `0.3.0-20.aurora` adds a MIME fallback for common
image extensions; a PNG was then selectable directly in the MAX gallery.
On `.110` the embedded Gallery showed only the camera tile in releases 91
and 93. Release 93 registered the local provider but did not log a published
catalog, although 79 PNG/JPEG files were still present in the guest-visible
`Pictures` tree. The native Aurora image picker still listed the photos
via **File → Open file manager → Photos**. A diagnostic release 94 returned
79 rows from a direct `ContentResolver` query in the MAX process, but MAX's
own log showed it had already completed its one-time media prefetch at
startup and handed the attachment UI an empty album. The Qt host had been
registering its local MediaStore provider after `handleBindApplication`
and WebView setup, too late for that prefetch. Opening Gallery reused the
empty result instead of querying again.

Release 95 registers the provider using the prepared `LoadedApk`'s context
before `Application.onCreate`. On two cold starts on `.110`, MAX's own
prefetch found 79 pictures, and opening the paperclip directly showed the
camera tile plus the image thumbnails, without using the File tab. The
saved profile and media permissions were unchanged. Evidence:
`target/aurora/qthost-110/r94-gallery/{catalog-after-gallery,max-media-repository}.log`
and `target/aurora/qthost-110/r95-gallery/{provider-order.log,max-media-repository.log,gallery.png,gallery-repeat.png}`.

Telegram 13.4.6 build 74219 checks `MediaStore.getVersion` and
`getGeneration` before querying its attachment gallery. On API 37 a direct
image query could succeed while Telegram aborted at the missing version
reply. The provider reports a version for the current Pictures snapshot
and generation zero, rather than advertising a change journal that it does
not maintain. A changed snapshot therefore triggers a full image query.
This does not add a video catalog.

Release 95 also installed with saved profiles unchanged on `.50` (ARMv7)
and `.108` (AArch64). On `.50`, the provider published 178 pictures and
MAX's Gallery reported 179 UI entries (including the camera tile) when
opened directly. A screenshot was unavailable because `audb-agent` had
stopped. On `.108`, the provider published 15 pictures, but the launch
ended at the sign-in screen, so the in-chat Gallery was not tested.
Evidence: `target/aurora/qthost-50/r95-gallery/{phone-launch,gallery-items}.log`
and `target/aurora/qthost-108/r95-gallery/release-95-runtime.log`.

Release `0.3.0-21.aurora` supplies the main guest process name in both
`ApplicationInfo` and `AppBindData`. With `ApplicationInfo.processName`
missing, WorkManager treated MAX as a secondary process and skipped the
queued upload. On `.110`, a previously stuck PNG was sent after the upgrade
(`UploadFileAttachWorker` reported `SUCCESS` and MAX showed a sent checkmark).
A newly picked text file still stayed at zero without an upload job appearing
in WorkManager. The Android `JobScheduler` service is still a stub; this fix
allows WorkManager to run eligible tasks while the guest is running.

The original picker transport was also verified on `.110` with `PENGUDROID_PROBE_FILE_PICK=1` (calls the real
`startActivityForResult` on the resumed activity once) and
`PENGUDROID_QT_HOST_PICK=<path>` (test hook that answers without the picker).
The logs show the request, the result, a 42 MB copy under
`external_storage/picked/` and `file pick result delivered to the resumed
activity (code 0, result 0)`. Cancelling the picker delivers
`RESULT_CANCELED` and the guest keeps running. The interactive picker was
also opened by the guest and navigated on the device
(`fp15-1.png`, `fp15-home.png`, `fp15-docs2.png` under
`target/aurora/qthost-110/`).

The `TEXT`/`FILE_PICKED` offsets in `qthost.rs` are relative to the body
after the tag, as covered by unit tests.

The Silica `pageStack` navigation was first exercised by a host-side APK
picker (release `0.1.0-10.qt`): a button pushed
`Sailfish.Pickers.FilePickerPage` above the live Android page, the picker
stored the path on the persistent `HostPage` and popped back on selection;
the back gesture returned without a selection, and a later flag tap still
reached the guest. That button and its top bar were then removed again —
the page is now just the Android surface plus the loading placeholder, and
the only file picker is the one the guest asks for (see above). The
findings about `HostPage.visible` driving guest `WindowVisibility` across
page transitions still apply.

Release `0.1.0-7.qt` adds the QML loading placeholder: a dark Silica page
with the PenguDroid logo, a `BusyIndicator` and the daemon's live launch
stage. It is visible from QML construction and fades out over 250 ms when
`AndroidSurface.hasFrame` reports the first guest frame. The loading and
loaded states were captured on the device as
`target/aurora/qthost-110/loading-release7.png` and
`loaded-release7.png`.

#### Taking a photo from the MAX attachment gallery

MAX 26.41.0 (APK version code 6931) opens its own CameraX view from the
paperclip's camera tile; it does not send an `ACTION_IMAGE_CAPTURE` intent.
The guest doesn't have an Android camera service, so CameraX finds zero
cameras. The version-gated `max_camera.rs` adapter detects when MAX expands
that view and asks the Qt host for an explicit photo via the existing picker
round trip. `PENGUDROID_MAX_CAMERA=0` disables the adapter.

The host uses Aurora's StreamCamera C API for front and rear preview. It
excludes the screen capture source, releases camera buffers as they arrive,
and stops the camera when taking the preview still, closing the page, or
backgrounding the app. The Sailjail `Camera` permission is declared by the
MaxNext package. **Use photo** passes one JPEG through a temporary private
cache file. The guest imports it through the read-only attachment provider
and uses MAX's attachment-editor event, not MediaStore writes or automatic
sending. This is VGA where available; it is not Android Camera2 emulation,
full-resolution still capture, a video recorder, or a call-camera bridge.

The signed release 101 was verified on `.50` (ARMv7) in Favorites: open the
paperclip's camera tile, switch rear/front, take a photo, and confirm the
JPEG displays in MAX's editor and selected thumbnail. Reopening and
cancelling also worked; no test photo was sent. Evidence:
`target/aurora/qthost-50/camera/report.md`.

The [AIDL camera HAL and StreamCamera bridge](../native/camera-provider/README.md)
are separate from the MAX photo flow. The standalone HAL broker can relay I420
frames from Aurora over an inherited Unix socket. The HAL provider itself is not
registered with the guest camera service.

The separate [`--camera2-discovery` probe](../runtime/camera/README.md) exposes
the host's real mode inventory through an in-process `media.camera` in the
guest. It does not open or stream a camera. The switch is for test launches
only; a regular MAX launch still uses the existing photo adapter where
supported. On phone `.108` (MaxNext r107), opening the attachment picker
made MAX's CameraX enumerate IDs `0` and `1`, read both sets of
characteristics, and request camera `0`. The probe returned `CAMERA_DISABLED`
as designed.

The explicit `--camera2-preview` and `--camera2-photo` test profiles establish
a one-launch camera channel without a Qt startup dialog. The video profile
uses the same channel. A slow foreground transition no longer converts the
entire launch to discovery-only after one second. Both early and serial
launches reuse the backend that enumerated the modes and receive a channel
even if the window is not yet active. Only an active, visible, exposed guest
may start a physical stream; activation by itself never opens a camera.
`camera2-preview: broker attached kind=3 active=0` followed by
`camera2-preview: foreground restored` is a valid video startup sequence.
The mock sensor in `qt-host/tests/windowgate.pro` exercises both launch paths,
late activation, suspension, permanent revocation and discovery-only mode.

Normal launches do not grant Camera2 preview or still capture. The preview profile uses the
same StreamCamera wire protocol, but connects Camera2
`connectDevice` directly to a preview-only session in the guest rather than
starting a HAL or `cameraserver`. On `.108` (MaxNext r111), opening the
attachment picker queued physical rear-camera frames to MAX's PRIVATE preview
surface. Closing and reopening the picker stopped and restarted the stream;
backgrounding revoked the grant. MAX also configured a JPEG ImageReader, but
it received no frames: still capture is not available in preview-only mode.

`--camera2-photo` is a separate opt-in test build. It accepts a
single Camera2 still request, encodes the physical frame as JPEG, and delivers
it to the app's ImageReader (not the MAX-specific attachment adapter). It
never sends a chat message or writes an attachment on the app's behalf.

On `.108`, r113 reproduced a static dark finder even though the camera
service queued frames. The authorized launcher now enables hosted TextureView
import so EGL samples the guest buffer contents. r115 uses native conversion
directly into the preview ImageWriter, tags frames with Camera2's native
window rotation/mirror flags, and lets the sensor pace the producer. With the
rear camera open, steady Qt swaps rose from about 3.3/s (r114) to 14.3/s
(r115); the front camera queued about 11 frames/s. Qt swap rate is not
physical scanout. Both cameras produced preview frames; visual orientation
still depends on the phone and app's display transform.

#### Video messages from the chat composer

The round camera button next to the paperclip is MAX's separate video-message
recorder. On AArch64, build with `--camera2-video` to opt in. The signed
launcher grants Camera2 and the microphone in the foreground. With a live
grant, the guest publishes `android.hardware.camera.any` and MP4 encoder
profiles for the available physical camera modes. Photo-only and ordinary
profiles do not gain that feature.

MAX's CameraX pipeline crops its own private camera stream and renders to a
MediaCodec input surface. The Qt Codec2 profile exposes the installed AVC
and AAC encoders, uses CCodec's local BufferQueue for the input surface, and
queues CPU-visible EGL frames with the app's presentation timestamps. MAX
captures audio, muxes the MP4, and retains its own review/send flow. This is
not a general-purpose Camera2 encoder-target or MediaRecorder implementation.

On Dialog-S `.110`, signed release 137 recorded twice in Favorites without
sending. The first 12.5-second clip decoded to 104 distinct H.264 frames at
352×352, with a mono AAC track at 44.1 kHz. The preview was dark and the
sample averaged about 8 fps; smoothness and rear-camera switching have not
been verified. Older builds permanently revoked the camera socket on focus
loss: even switching apps before the first capture could cause EPIPE on START
and subsequent CAMERA_DISCONNECTED errors. The Qt broker now stops physical
capture on focus or visibility loss but keeps the private control socket.
A temporary focus loss while still visible can preserve a repeating
Camera2 request for up to ten seconds. The sensor is released immediately;
a worker retry requires the same continuously visible window to regain
focus. Hiding or minimizing the page invalidates the retry, even across a
rapid return. See
[Camera2 probes](../runtime/camera/README.md) for the lifecycle and tests.

Release 137 could crash the Android `RenderThread` when the recording sheet
closed and the chat's video resumed. Dialog-S register and mapping dumps
identified `AHardwareBuffer_getDataSpace` → `GraphicBufferMapper::getDataspace`
loading vtable offset `0xf0`, outside the hosted mapper's implemented slots.
Release 138 reports that dataspace metadata is unavailable for its memfd
buffers, preserving `libnativewindow`'s `DATASPACE_UNKNOWN` fallback instead
of jumping through that slot. On `.110`, discarding a live recording and
pausing then discarding both finalized MP4, stopped capture, and returned to
the chat with the same guest PID. Neither clip was sent.

Releases 139–140 fixed two independent issues seen on `.110`:

- MAX caches EGL output dimensions before its first `eglMakeCurrent`. A
  not-yet-classified preview window used to report the 1080×2460 Qt root size
  before resolving to the 480×480 preview. An early EGL size query now uses
  the real native window dimensions without classifying the layer. The new
  recorded test clip has a circular mask; a release-138 clip already has
  the distorted mask baked into its frames.
- The vendor StreamCamera AVC decoder accepted the release-138 352×352
  clip but never produced a picture before exhausting Codec2 input slots.
  Small square clips now use libavc from the first picture; widescreen
  playback still uses the configured StreamCamera path. In release 140 the
  existing 9-second clip played in Favorites with decoded frames visible
  on successive screenshots.

Release 141 fixes live preview separately. In release 140, MAX's default
CameraX `SurfaceView` consumed the 480×480 preview through BLAST, but the
host rejected its empty crop and showed a static placeholder while recording
continued. The authorized video profile now reports the basic Camera2
`LEGACY` hardware level, so CameraX selects its compatible `TextureView`:
HWUI draws the latest camera frame inside MAX's circular outline. Discovery,
photo-only mode, and the Camera2-only open policy are unchanged. On `.110`,
successive live screenshots showed hand movement inside the circle. Pausing
finalized a 352×352 H.264/AAC clip; discarding closed the camera and returned
to the chat without restarting the guest. The test clip was not sent.

## Aurora WebView in an Android Activity

The opt-in [Aurora backend](../runtime/aurora-webview/README.md) is distinct
from the Android Chromium provider below. On R570E (.50, Aurora 5.1.5,
ARMv7) we updated only MaxLeanTest 26.41.0, retaining the APK, Boot image,
three ODEX/VDEX pairs, media libraries and permissions.

* r7: Digital ID reproducibly aborted the Qt host (signal 6). A separate
  Qt HTTPS test reproduced the failure while CSP was creating its private
  state under an inaccessible public directory. Setting CPRO_VAR_PATH in
  the app's own data directory before CEF startup fixed this. No extra
  storage permission, certificate exception or TLS provider change.
* r8–r10: the load finished with HTTP 200. One-shot diagnostics showed a
  non-uniform browser frame, then a visual callback and a page commit, but
  no Android onDraw. The visible page area was still a uniform colour.
* r11: enable drawing explicitly in WebViewProvider.init and run scripts
  directly with the system browser API. On a fresh launch, observed HTTP
  200, a 614×1024 frame, JS calls in both directions, a visual callback
  and a commit, then hardware Canvas draws at 720×1199. The page area
  contained graphics and text-like edges instead of a uniform background.
  Switching to Chats and back displayed it again. No ID transfer, personal
  data inspection, login test or verification of all mini-apps. The AArch64
  comparison uses an independent test APK, not an update to MAX.

* r12 (Android Chromium) vs r13 (Aurora): 701 identical files, including
  the APK and the runtime with the same one-shot navigation probe. Only the
  Qt host and the five files of the bundled provider differed. In each run
  MAX issued one loadUrl; request, original and sampled URLs matched across
  both providers by HTTPS origin and path. Both had a fragment but no query.
  No fragment values were compared. Both Navigation Timing reports gave
  zero redirects; two Aurora load-start events are not evidence of a redirect.
  Both reported a 384×639 CSS viewport, DPR 1.875, dark mode, two scripts
  and one stylesheet. The Android UA had the wv token; the Aurora UA had
  Aurora instead. The visible layout differed substantially in the same
  screen regions. This does not isolate a cause: UA, browser profile and
  bridge capabilities were not varied independently. No page text or session
  data was collected. See target/max-lean-50/verify-web-r{12,13}/{id,pixels}.log.
* Paired r13 control vs r14 (both Aurora): switched the default UA to the
  Android WebView mobile format with the real CEF Chromium version
  126.0.6478.183. Both runs requested the same origin and path. In the page
  `wv` changed from absent to present and `Aurora` from present to absent.
  The other sampled metrics were unchanged. The distribution of edges on
  screen still resembled the old Aurora layout, not r12. Changing the UA
  format alone did not reproduce the Android rendering. This did not test
  a different Chromium version, client hints, session state or JS bridge.
  See target/max-lean-50/verify-web-r{13-control,14}/{id,pixels}.log.
* Paired r15 Android vs r16 Aurora, .50 only: temporary, one-launch
  diagnostic build, not a feature of the regular provider. Both exposed
  three annotated methods on two objects. Six postEvent calls completed
  without Java exceptions and MAX submitted five WebApp.sendEvent scripts
  without result callbacks in each run. This does not verify their payloads
  or receipt. Aurora additionally reported one trackFcp call; the number
  of app evaluations with callbacks returning null was one vs three.
  At both samples (~3 and ~11 seconds), both allowed first-party cookies,
  reported no cookies via hasCookies or document.cookie, and had nonempty
  localStorage and sessionStorage. No storage values were compared.
  The JS predicate navigator.userAgentData?.platform === 'Android' was
  true only in Android Chromium. This is not a measurement of HTTP headers.
  Resource Timing showed 17→18 vs 16→16 successful fetch/XHR entries,
  no visible HTTP errors. Neither observation establishes the cause of the
  layout difference. Local report: target/webview-aurora/bridgecheck/report.log.
* r17 Android vs r19 Aurora, .50 only: compared Fetch/XHR Resource Timing
  entries using per-experiment salted tags of origin and pathname, excluding
  query and fragment. All runs showed the same seven paths on three origins,
  all visible statuses 2xx. Android had 18 entries vs 16 in Aurora: 12 vs 10
  calls to a single cross-origin path. Request and response data were not
  compared. Counts describe browser entries, not necessarily wire traffic.
  On the same r19 RPM tested JS UAData platform=Android, then
  platform=Android with mobile=true, then a control with no overrides.
  The initial r18 instance-only override did not persist and is excluded.
  In r19 the main-frame start probe saw no body, scripts or Fetch/XHR yet.
  Subsequent property, toJSON and getHighEntropyValues checks confirmed the
  platform override. The request counts and layout stayed like Aurora. This
  does not test HTTP Sec-CH-UA headers. These were one-shot diagnostic builds;
  the overrides are not enabled in the regular provider. Local report:
  target/webview-aurora/hints/report.log.
* r20 Android vs r21 Aurora, .50 only: temporary one-shot instrumentation
  recorded method names, field types, per-run request correlation and
  synchronous completion (a trailing JS sentinel, not a second invocation).
  On opening Digital ID, the public bridge received WebAppNfcGetInfo,
  WebAppSetupBackButton, WebAppSetupScreenCaptureBehavior,
  WebAppBiometryGetInfo, WebAppGetLaunchContext and WebAppSecureStorageGetKey
  in that order. No private events observed. The back-button command had no
  requestId and no reply. All five other requests matched their replies;
  all six Java calls and five JS dispatches returned normally. The storage
  reply had an error.code string in both engines, not a successful lookup.
  The value was not recorded. Biometry and launch-context replies switched
  order on the first Aurora run; on repeat they matched Android's order but
  the layout still differed. Comparing shapes does not compare field values,
  error codes or asynchronous handling. See target/webview-aurora/callcheck/report.log.
* r24 Android vs r25 Aurora, .50 only: MAX reported the same flags in both
  runs. NFC unavailable and disabled, launch entryPoint=tabbar, capture
  disabled. Biometry reported available=true, type=unknown, with accessRequested,
  accessGranted and tokenSaved all false. The secure storage error code was
  outside the allowed enum list; its per-pair tag matched. This does not
  identify the error or prove that storage requires biometrics.
  The hosted PackageManager declared no NFC, fingerprint, face or iris feature,
  yet BiometricManager.canAuthenticate returned BIOMETRIC_SUCCESS (0) for
  both BIOMETRIC_WEAK and BIOMETRIC_STRONG twice per run. No authentication
  was attempted. This points to an Android service emulation issue common to
  both providers. Check the unhandled Binder reply path (a zero status padded
  to two words can look like a zero integer result). This alone does not
  explain the different page layouts. See target/webview-aurora/capcodes/report.log.
* r27 (.50 ARMv7): the host now starts a separate CEF helper on demand.
  The first network navigation in a fresh helper waits for a valid browser
  ID; issuing setUrl too early lost the first navigation in r26. In two
  consecutive Digital ID → Chats cycles, both loads returned HTTP 200 and
  produced nonuniform Android frames. MAX detached the View without calling
  destroy. On each return to Chats the adapter released the cached session,
  the JS bridge thread exited and the helper exited with status 0. The Qt
  host and ART retained the same PIDs. On the second cycle the isolated
  browser group went from seven processes (189.3 MiB summed PSS) to no
  processes; this is not a measurement of total system memory freed.
  Local evidence: target/max-lean-50/verify-web-r27/{open1,close1,open2,
  close2,mem-open2,mem-close2}.log and target/webview-aurora/watchmax27.log.
  See the [provider lifecycle](../runtime/aurora-webview/README.md#browser-lifetime)
  for state and reload limitations.

Local evidence: target/max-lean-50/verify-web-r11/{startup,id1,id2,pixels1,pixels2}.log.
The launch profile reads webview=aurora; this is the selected backend,
not a guarantee that a given remote site rendered successfully.

## Experimental Android System WebView

Build with `tools/build-aurora-qt-host.sh --release N --android-webview`.
The optional payload uses the original signed `com.android.webview` APK from
Android 17 and matching ARM64 libraries prepared for the PenguDroid loader.
Set `PENGUDROID_WEBVIEW_APK` and `PENGUDROID_WEBVIEW_LIBS` to override the build
inputs; by default the script looks in `target/aurora/android17-arm64-full`
and `target/aurora/webview-provider-arm64`. Never unpack and repack the APK:
Android verifies its signatures. The native libraries are installed in the
package, not extracted into Sailjail's noexec home. The provider has its own
class path even when the hosted app uses unpacked DEX. Chromium also queries
`getInputMethodList()` during WebView construction; a zero-length blob without
a storage tag is invalid, so the broker returns the framework's null blob.

Only this optional build enables the provider in the Qt host. The current
loader is pinned to WebView `145.0.7632.218` and uses an in-process renderer:
Android's isolated renderer service is not implemented. This is a development
build, not an isolated browser. In MAX the smoke-test route is **Chats →
Search → Каналы**. On `.110`, release `0.3.0-25.aurora` verifies the APK,
loads Chromium, and reaches native WebView startup. In the Channels crash,
`strchr`/`strstr` are called from the device's Android `libEGL.so`, not from
Chromium. At `egl_display_t::initialize` (file offset `0x15ed8` on `.110`),
EGL searches for `EGL_KHR_gl_colorspace` using the result of the driver's
`eglQueryString(display, EGL_EXTENSIONS)` without validating it. That result
was the same invalid pointer (`0xa945eb9b19010b9a`) across multiple runs.
The crashing EGL mapping was loaded in a second Hybris namespace during
WebView startup; the APK, Chromium and the resident guest EGL were already
mapped before the tap. The Qt RPM now ships gleshim only as `libEGL.so` and
preloads that file, so an explicit EGL load shares one `Host` instead of
creating another set of globals. Do not copy the DSO under a second name
or use a hard link (the device's package manager rejected that RPM).
Release `0.3.0-27.aurora` removed that EGL crash, but Chromium's tasks were
posted to the standalone native looper instead of ART's message queue. With
`PENGUDROID_FRAMEWORK_LOOPER=1` the Channels renderer produces frames, but
Hybris still reports `EGL_BAD_CONTEXT` for Chromium's EGLImages and missing
mailboxes for raster tiles. The optional package now selects the framework
looper and, on Hybris, sets `LAYER_TYPE_SOFTWARE` on attached WebViews only.
The ordinary Android windows are still hardware accelerated. Set
`PENGUDROID_WEBVIEW_SOFTWARE=0` to diagnose the hardware WebView path.

Since PenguDroid 0.3.3, Aurora Qt packages with a bundled WebView provider use
lazy preparation by default. The provider APK is verified and its loader
installed at the first provider request; that can still be during startup if
the app uses WebView or CookieManager from `Application.onCreate`. A feature
check alone does not read the archive. No provider metadata or executable
loader is published before signature verification. The log reports if lazy
bootstrap fails and the runtime falls back to eager preparation.
Set `PENGUDROID_WEBVIEW_LAZY=0` in the app's `pengudroid.env` to use the eager
path; `PENGUDROID_WEBVIEW_PREWARM` still takes precedence.
See the [headless regression probe](../fixtures/webview/lazy/).

`PENGUDROID_PROBE_WEBVIEW=1` is test-only: it replaces the Activity content
with local HTML once the main looper is running. The built-in SVG must
actually draw, and the image load handler must update the visible message
and the page title. Release 28 with both flags enabled passed the title
check and showed the expected yellow circle on a teal background on `.110`
(`target/aurora/qthost-110/maxnext28-image-software.png`). On `.110`, the
signed `0.3.0-29.aurora` RPM launched through RuntimeManager with no profile
flags, loaded the actual Channels catalog with avatars, and responded to
scrolling (`maxnext29-channels.png` and `maxnext29-channels-scrolled.png` in
the same directory). Chromium still logs tile-memory warnings on this path;
GPU-only content is not verified. The Android APK is unchanged.

The MAX Digital ID tab opens normally in the Qt host when provider setup
succeeds. The input stub remains the default without a prepared Qt provider;
`PENGUDROID_WEBVIEW_REAL=0` explicitly keeps the stub, while `=1` forces the
real route for diagnostics. On `.110`, `0.3.0-30.aurora` through RuntimeManager
showed the actual Digital ID transfer prompt with no profile override and
returned to Chats. Opening Digital ID does not authorize migration: stop if
MAX offers to remove an existing ID from another device.

On `.50` (ARMv7, r102) the same screen opens but the WebView body and button
label are blank; the native title, illustration and button shape are visible.
The offline `PENGUDROID_PROBE_WEBVIEW_HTML` test isolated this from the site:
`sans-serif`, `serif`, `monospace` and `local('Roboto')` produce zero measured
advance and zero painted pixels, while an embedded TTF displays both Latin
and Cyrillic in DOM text and the same software canvas (213.7 px advance,
1463 non-transparent pixels). Roboto is installed and the Android app still
draws ordinary native text; the trace shows the Chromium startup path
consulting `fonts.xml` and system font paths. Investigate how ARM32 Chromium
opens or registers those fonts; neither missing translations nor a wholly
broken software WebView accounts for the result. The failed lower-level font
operation is not yet isolated. Artifacts: `target/aurora/qthost-50/webview-text/`.

The offline probe on `.50` r120 also embedded the exact packaged
`NotoSerif-Regular.ttf` (matching SHA-256). Chromium drew it and measured
203.1 px / 1467 non-transparent pixels, but all system CSS families still
measured zero. Forcing Chromium 145's `UseAndroidNDKFontAPI` feature reached
the NDK font path (the trace shows native font configuration and `/system/fonts`
lookups) and did not restore text. `UseAndroidNDKFontAPI` is not a
workaround. Local trace: `target/aurora/qthost-50/webview-text/r120/ndk.log`.
The same test reproduced after reboot with the phone's `/tmp` empty. A live
relocation check confirmed that WebView binds `fopen`, `fstat`, and `mmap`
to the PenguDroid shim and `ASystemFontIterator_*` to Android `libandroid`.
A separate ARM QEMU program using the r120 shim opened and mapped the same
font files with correct sizes and bytes.

On `.50`, the signed `120.1.aurora` diagnostic package added an alternate shim
without replacing the original shim or APK. With `PENGUDROID_TRACE_FONT_IO=1`
and `PENGUDROID_SHIM` pointing at that library, the offline probe ran without
GDB. Chromium successfully mapped 24 packaged fonts in each run, with the
NDK font API forced off and on. Roboto Regular, Noto Serif Regular and Droid
Sans Mono had the expected ARM32 `fstat` sizes, a successful read-only `mmap`,
and a valid SFNT header sampled from the fd with `pread64`. The legacy path
also tried absent optional files listed in `fonts.xml`; the NDK run still
returned `0.0/0` for all three generic families despite opening the packaged
fonts. The embedded Noto Serif control remained `203.1/1467`. These traces
rule out open/stat/map failure for the three observed fonts, not a failure
later in typeface creation or selection. The profile was restored and MAX
relaunched on its original shim with tracing disabled. Local diagnostic
artifacts: `target/aurora/qthost-50/webview-text/font-io/`.

#### ARMv7 WebView text: release 154

The missing Android ARM softfp entry points in the math shim included
`lroundf`, `llroundf`, `llrint`, `ilogbf` and `nextafter[f]`. An unwrapped
call from the ARM Android provider to the Aurora hard-float implementation
uses the wrong registers. The expanded bridge passed
`tools/diagnostics/check-armv7-softfp-rounding.c`. An individual math
function has not been isolated as the sole cause.

The offline text probe on `.50` now returns real metrics. For the same
24 px "Hello Мир" on releases 153 and 154, the numbers below are DOM
width / rounded canvas advance / painted pixels. This is a local rendering
test, not a test of a particular remote site or ID-transfer flow.

| Font | 153 | 154 |
| --- | --- | --- |
| sans-serif | 0/0/0 | 109/109/905 |
| serif | 0/0/0 | 121/121/953 |
| monospace | 0/0/0 | 130/130/880 |
| embedded Noto Serif | 61/121/953 | 121/121/953 |

Use `PENGUDROID_PROBE_WEBVIEW=1` and set `PENGUDROID_PROBE_WEBVIEW_HTML`
to a readable copy of [the offline test](../tools/diagnostics/webview-fonts.html).
For the control, replace the quoted placeholder with the base64-encoded
packaged NotoSerif-Regular.ttf, without line breaks. The JS marker denotes
completion, not a nonzero result. The separate FontFace `local("Roboto")`
unique-name lookup still fails on 154; ordinary CSS Roboto renders via
family matching or fallback. Do not retain the probe settings on normal launch.

### WebView CPU after first use

Chromium sets `CLOCK_MONOTONIC` on its pthread condition variables and
passes absolute monotonic deadlines to `pthread_cond_timedwait`. The Bionic
shim ignored the condition attribute and created a `CLOCK_REALTIME` glibc
condition instead. Monotonic deadlines were then already in the past;
Chromium's renderer and worker loops repeatedly timed out instead of sleeping,
even after returning to Chats. Release `0.3.0-61.aurora` preserves the clock
when constructing the host condition. No WebView APK, renderer mode, or
profile flags changed.

Measured on `.110` with 1-second `/proc` CPU deltas (median, `100%` is one
logical CPU). The named Chromium group sums `Chrome_*` and `ThreadPool*`
threads before taking the median; `Compositor` is reported separately.

| State | Guest CPU: 60 → 61 | Named Chromium group: 60 → 61 |
| --- | ---: | ---: |
| Chats before first WebView | 125.0% → 133.0% | not running |
| Digital ID open, no interaction (10 s) | 212.6% → 7.9% | 198.5% → 0.0% |
| Chats after closing Digital ID (8 s) | 268.9% → 116.5% | 182.1% → 0.0% |
| Channels catalog, idle (8 s after a 6 s settle) | 219.8% → 143.9% | 65.7% → 3.7% |

The catalog still spends about 59% of one core in `Compositor` and 44% in
HWUI `RenderThread`, so eliminating the timed-wait spin does not eliminate
rendering cost. The signed release showed the real Digital ID prompt and
Channels pixels; scrolling, opening a channel and Back worked. No transfer
was attempted. Samples and screenshots are in
`target/aurora/qthost-110/webview-cpu/`.

## Experimental StreamCamera video backend

`pengudroid_hostgpu::video::streamcamera` loads Aurora's
`libstreamcamera-compat.so.0` (the C ABI for `libstreamcamera.so.0`) and requests
hardware decoding. It accepts access units with presentation timestamps and
copies output into packed I420 before releasing the vendor buffer. The
`streamcamera-avc` example accepts Annex B H.264 with access unit delimiters.
Use a stream without B frames or pass a file containing the real timestamps in
microseconds, one per access unit **in decode order**.

A native API probe decoded 25/25 H.264 frames on `.110` (NV12) and `.50`
(planar YUV); both outputs matched FFmpeg byte for byte. With B frames on
`.110`, supplying the real packet PTS was necessary for a byte-exact match.
The Rust example cross-builds for both devices. These are backend tests, not
Android playback tests.

#### ARMv7 Qt player selection and H.264 configuration

ARMv7 Qt packages launched with `--media-codec2` try StreamCamera AVC
when `libstreamcamera.so.0`, `libstreamcamera-compat.so.0` and the packaged
source-built AVC bridge, HIDL allocator/store and AAC libraries are present.
The daemon checks the actual decoder at open, not the SoC or gralloc filename.
Without those host libraries, or with `PENGUDROID_STREAMCAMERA=0`, the
same store uses software AVC/AAC. Direct presentation is negotiated separately. `PENGUDROID_CODEC2_ARM32=0` disables this
automatic ARM32 profile. The camera capture API and its permissions are not
used by this decoder. See [ARMv7 multimedia](PACKAGER.md#armv7-multimedia)
for packaging the decoder-only and recording variants.

The MediaCodec name remains `c2.android.avc.decoder`. The component keeps
libavc for configuration and uses StreamCamera for pictures. Check for
`[avc-streamcamera] decoder opened` and actual output, not just component
creation. Open failure before the first successful picture submission
falls back to libavc. The broker still returns packed I420 and the bridge
copies it to the Codec2 block. Qt imports that block directly; this is not
a zero-copy path from the ASIC.

Android players can provide SPS/PPS only as separate codec-specific data.
On .50 the decoder accepted this configuration but returned 0/24 frames
when given slices alone, including with AUDs. Supplying the same parameter
sets in-band before the opening IDR returned 24/24 frames with FFmpeg-exact
visible pixels and PTS. The ARMv7 bridge seeds each new session this way,
without duplicating a complete in-band configuration. See the
[MediaCodec → SurfaceView probe](../fixtures/avc-surface/).

#### ARM64 opt-in

For the packaged ARM64 Android 17 runtime, `PENGUDROID_STREAMCAMERA=1` opts
into a build-ID-checked AVC Codec2 adapter. The stock component keeps its
format negotiation and output scheduling. The daemon decodes via StreamCamera
and returns I420 to the component's ordinary graphic blocks rather than using
the VA-API dma-buf presenter. The opt-in profile also exposes the stock HIDL
AAC decoder because the in-process API-37 AAC route can lose output work
metadata. `PENGUDROID_CODEC2_AVC=1` selects the same store using stock software
AVC for comparison. Non-matching Android AVC builds are not patched.

For a player using nested TextureViews, also set `PENGUDROID_VIDEO_TEXTURES=1`.
The EGL shim snapshots hosted YUV buffers into RGBA textures and returns the
app's intermediate EGL swaps to the destination Android BufferQueue. The real
ViewRoot still presents through Qt. This is a CPU-copy path, not zero-copy
video. `PENGUDROID_TRACE_CODEC2=1` traces discovery; `PENGUDROID_TRACE_VIDEO=1`
traces decoded output and nested swaps. The flags remain off by default.
The ARMv7 source-built MediaCodec/StreamCamera port is described in release 79
above; the ARM64 binary patch is not shared with it.

Verified on `.110` with signed MaxNext `0.3.0-47.aurora`: the Favorites clip
played inline (426×180) and in MAX's full-screen viewer (1920×810), with
changing on-screen frames after a seek and after Back and reopening. The
guest kept the same process through those transitions. Earlier runs exposed
three independent failures: Media3 aborted when `AudioTrack.getUnderrunCount`
threw, the vendor could burst or repeat output timestamps, and a guest Binder
TLS destructor could run on a foreign Hybris value at thread exit. The
opt-in route keeps Binder's destructor on a separate key when creating it.

A second opt-in, `PENGUDROID_VIDEO_GPU_POST=1` (with
`PENGUDROID_VIDEO_TEXTURES=1`), avoids `glReadPixels` in the nested
SurfaceTexture swap. The hosted BufferQueue still uses memfd handles to
identify slots, but their RGBA pixels travel through EGLImages: a GPU blit
writes each slot and HWUI copies it into its cached texture on acquisition.
This does not remove the earlier CPU conversion of decoded YUV, and the
producer still waits with `glFinish` rather than exporting a native fence.

On `.110` with `0.3.0-52.aurora`, five consecutive viewer screenshots in a
repeat run contained different frames with the GPU route active. An earlier
run returned a black viewer until interacting with the player, and one black
sample was also observed with the CPU route in the same build. Keep GPU post
opt-in until startup and transitions are consistently verified; the existing
readback implementation remains the default fallback when GPU post is off.

### Native decoder buffer transfer check

On Dialog-S `.110` with signed `0.3.0-53.aurora`, a standalone StreamCamera
producer held a decoded 320×192 SMPTE-bars frame. It sent the vendor handle's
three FDs with `SCM_RIGHTS` and 76 integer words, not the native object pointer
or any pixel bytes. The one-shot `PENGUDROID_PROBE_STREAMCAMERA_FD` receiver
ran on the real guest's GLES render thread under Sailjail. The sender checked
`SO_PEERCRED` against the `ru.oneme.app` ART process. Both ends reported the
same device/inode pairs for the FDs. The guest imported through Hybris gralloc
and `EGL_NATIVE_BUFFER_ANDROID`, then sampled `GL_TEXTURE_EXTERNAL_OES` on
Mali: seven expected colors passed and the negative control did not.

The producer released its StreamCamera reference only after `GPU_DONE`, sent
following `glFinish` and EGLImage teardown. The diagnostic did not run CPU
YUV conversion, pixel uploads, or `glReadPixels`. This proves single-frame
cross-process import, not repeated recycling, explicit fences, Codec2 output
buffer negotiation, or video playback by this path. The sender was a test
process, not the production daemon. Probe script, fixture and logs are in
`target/aurora/streamcamera-check/phone/`.

### Daemon relay diagnostic

The opt-in native session sends only a descriptor and its FDs over the existing
video socket. The daemon retains the StreamCamera reference by session-local
frame ID until `StreamCameraRelease`. It rejects decode requests when two
exported frames are outstanding, refuses close with outstanding frames, and
stops the decoder before dropping held frames on disconnect. The callback
queue is bounded separately. The existing Codec2 I420 path is unchanged.

Initial relay runs exposed stale or repeated vendor timestamps after buffer
recycling. A trial against the lower-level droidmedia timestamp accessor
produced correct values in a standalone decoder, but did not solve the
problem in the daemon relay. Do not rely on these timestamps for Codec2
work matching yet.

For the Android-side probe, generate a small AVC fixture with AUDs, four
alternating runs of regular/mirrored SMPTE bars, and six black/white patches
that encode each source frame's ordinal independently of PTS:

```sh
sh tools/make-streamcamera-relay-fixture.sh sc-relay-bars.h264
```

Set `PENGUDROID_PROBE_STREAMCAMERA_RELAY` to the absolute path of this fixture
in a directory accessible under Sailjail. The one-shot probe runs on the
Android GLES render thread, validates GPU colors, frame ordinals and buffer
recycling, and counts vendor PTS mismatches separately. It drains and closes,
then opens a second session with a different PTS base. It uses `glFinish`
before releasing each imported frame and does not replace the application's
video. This is a transport/lifetime diagnostic, not a real-time throughput
test or evidence of seek handling in the player.

On Dialog-S `.110` (`0.3.0-56.aurora`), two Sailjail launches verified the
first 16 and 14 ordered GPU frames respectively, including the two-frame
hold limit and duplicate-release rejection. In both runs the next frame
carried the earlier PTS 1040000 µs (expected 1640000 and 1560000), and its GPU
frame code or colors also failed. Therefore the relay transports real video
frames without CPU pixel copies, but the failure is **not just a timestamp
mismatch**. Full-stream recycling, EOS and reopen have not passed this probe.
Do not enable native mode in Codec2 on the basis of the single-frame test.

To localize a bad frame, also set `PENGUDROID_PROBE_STREAMCAMERA_SOURCE=1`
in the guest profile. The daemon samples the original StreamCamera buffer
in its own 1×1 EGL pbuffer before duplicating or sending any FDs; the guest
logs the decoded marker after importing the handle. Match `id` between the
source and guest logs within a session. Both sides read only boolean GPU
queries, and neither maps, uploads or reads back pixels. Leave the source
flag unset for a control run: the extra GPU work changes decoder pacing.

On `.110` (`0.3.0-57.aurora`), IDs 1–15 matched on both sides. For ID 16 the
producer already saw an invalid marker (bit 1 matched neither black nor
white). After import the guest read marker 17 instead of 16. The vendor PTS
was 1040000 µs (expected 1600000), and the transferred FDs had the same
backing identities as ID 2, which had that PTS. See
`target/aurora/streamcamera-check/phone/maxnext57-source-comparison.tsv`.

A second instrumented launch completed the first session: all 48 source and
imported markers and PTS matched, 15 distinct FD sets were reused, and EOS
and release checks passed. After reopening at a different PTS base, ID 16
again failed: source marker 18, guest marker 17, expected 16. The vendor PTS
again matched ID 2. See `maxnext57-source2-comparison.tsv` in the same folder.
A separate startup crash and a control launch that never reached the probe
are not counted as relay runs.

The failure is visible before FD transfer; investigate source readiness and
slot ownership on reuse. This does not yet distinguish an unfinished write,
a mistaken output buffer, or other producer-side lifetime errors.

The `0.3.0-58.aurora` source probe additionally checks each marker in a
single shader invocation. On a mismatch or non-increasing PTS it resamples
the same held native buffer, EGLImage and texture five times. It submits no
new input, sends no FDs and releases no frame on that connection during the
samples; the backend may still process already queued input. It reports the
actual elapsed time for every retry and inspects the native handle's FDs.

Three runs on `.110` failed at ID 15. One completed a 48-frame session
with EOS before failing after reopen. The initial source marker was
inconsistent in two runs and already 16 in the third. All five retries in
each run showed marker 16, not 15, and MAX then saw 16 as well. The last
retries started 64.1, 104.5 and 64.2 ms after the first sample. On all three
failures the source PTS and backing FD identities matched the earlier ID 2.
The handle carried `gralloc_extra`, a gralloc DMA-BUF and `ashmem`, **not**
a `sync_file`. That does not rule out an acquire fence inside droidmedia,
but there was none to wait on in the exported handle. Delaying the read did
not recover the expected frame. Logs: `maxnext58-retained-daemon.log`,
`maxnext58-retained2-daemon.log` and `maxnext58-retained3-daemon.log` in the
same folder.

### BufferQueue ownership trace

The failure also reproduces without the Android importer: a private
`--no-wayland` daemon from the signed release 58 and a native diagnostic
client reproduced the same stale PTS and wrong GPU marker. No app data or
permissions were changed. In `bq58-binding.log`, two of four traced sessions
showed the same sequence:

1. BufferQueue acquired slot A for frame 1. The StreamCamera droid plugin
   wrote `user_data=1` into A, to index its buffer pool.
2. The plugin cleared its one-entry pool; A retained `user_data=1`. Slot B
   arrived with frame 2 and got the same index in the new pool.
3. BufferQueue correctly acquired A again for frame 16, with its current
   PTS. StreamCamera's pool lookup for A instead returned B, still naming
   frame 2 at that point. The daemon exported B under ID 16; the GPU later
   read marker 17, when BufferQueue acquired B for frame 17.
4. BufferQueue received two releases for B's frame 17. The first succeeded,
   the second returned `-EINVAL`; A's frame 16 was not released normally.

This explains the stale PTS and wrong content without a missing FD transfer
or a GPU-side timeout. Treat this as a StreamCamera droid plugin association
bug on the tested build, not a general BufferQueue failure. A fix needs to
invalidate the old per-buffer association along with the pool, or bypass
that pool using another decoder interface and keep explicit frame ownership.

To reproduce, copy the stamped fixture and both scripts in
[`tools/diagnostics`](../tools/diagnostics/) to a private scratch directory on
`.110`. In that directory, in one developer shell run:

```sh
r=/usr/share/io.github.denizomer10.MaxNext/runtime-bin/pengudroid
s="$PWD/relay.sock"
gdb -q -nx --batch -ex 'set print thread-events off' \
  -ex 'set auto-solib-add off' -ex 'set disable-randomization off' \
  -ex 'handle SIGUSR1 stop print nopass' -ex run \
  -ex 'source droidmedia-queue.gdb.py' -ex continue \
  --args /lib/ld-linux-aarch64.so.1 "$r" __daemon --socket "$s" --no-wayland >bq.log 2>&1
```

In another shell in the same directory:

```sh
python3 streamcamera-queue-client.py "$PWD/relay.sock" sc-relay-bars.h264 \
  --gdb-ready bq.log --delay-ms 0 --sessions 4
```

The client pauses between `NativeOpen` and the first packet, and exits the
private daemon at the end. The trace verifies the two library hashes before
using any instruction offsets, reads only metadata, and does not attach to
or change the permissions of MaxNext. GDB stops can change scheduling; also
run the private daemon/client without GDB for a control. The logs are in
`target/aurora/streamcamera-check/phone/`.

#### Rebinding experiment

Set `PENGUDROID_BQ_REBIND_TEST=1` in the **GDB developer shell only** to test
lazy invalidation after a pool clear. The trace records each pool epoch and
binding. At the next lookup, if the live callback buffer still has the old
epoch's index, the debugger zeros that field and lets StreamCamera's
existing bind-and-retry branch handle it. The script refuses to make this
write unless the daemon is its own child running `--no-wayland` on a
`/tmp/pd-bq.*` socket. Neither installed libraries nor app state change.
Set `PENGUDROID_BQ_TRACE_PATH` to an unused log filename to keep trace events
separate from daemon output.

On `.110` with release 58, a matched A/B/B/A run at 0 and 8 ms client delays
completed six 48-frame sessions per run. In the two controls, 10 of 576
outputs had the wrong GPU marker, PTS and FD set; the trace counted 10
wrong pool objects and 10 failed releases. With the experiment enabled the
same stale-index condition occurred five times and all five were rebound.
All 576 outputs then had the expected GPU marker, PTS and FD set; each
BufferQueue acquire had exactly one successful release. Each session
reached EOS. See `bq58-rebind-report.tsv` and `bq58-split-*-events.log` in the
same folder. This validates the association fix under the debugger; no
shippable plugin fix, Android import, seek or Codec2 playback was tested
with it enabled.

#### Pool identity guard without GDB

The optional `--streamcamera-pool-guard` packaging flag includes a diagnostic
AArch64 interposer. MaxNext does not load it. It is for a private developer-shell
relay daemon only and checks the StreamCamera plugin's ELF build ID and
call site. While the plugin's pool lock is held, it compares the chosen
item's `DroidMediaBuffer*` to the live callback argument **before** creating
an object that would own a release. On mismatch it returns an empty result,
so the plugin binds the right buffer and retries. This is equivalent to
rejecting the stale lookup at source, without writing to private buffer
fields or changing any installed vendor library. A shippable plugin should
perform this check in `DroidGraphicBufferPool::acquire` itself, not interpose
on a private C++ ABI.

Build and install an ordinary signed Qt-host RPM with `--android-webview
--streamcamera-pool-guard` and a new release. Aurora rejected a preload from
the developer's scratch directory. In a private `/tmp/pd-bq.*` directory on
`.110`, use the same fixture/client as above, but replace the GDB command by:

```sh
r=/usr/share/io.github.denizomer10.MaxNext/runtime-bin
/lib/ld-linux-aarch64.so.1 --preload "$r/libstreamcamera-pool-guard.so" \
  "$r/pengudroid" __daemon --socket "$PWD/relay.sock" --no-wayland >daemon.log 2>&1
```

Run the client without `--gdb-ready`. Drop `--preload` and its argument for
the control. `POOL_GUARD verified Dialog-S plugin` in `daemon.log` confirms
that the guard was actually active. To repeat with moving content, pass the
[MDN CC0 flower clip](https://interactive-examples.mdn.mozilla.net/media/cc0-videos/flower.mp4)
as the second argument to `tools/make-streamcamera-relay-fixture.sh`. This
re-encodes the video and adds the diagnostic strip; it is not a test of
unmodified MP4 timestamps or visible presentation.

On `.110` (`0.3.0-59.aurora`), six 12-session runs without GDB delivered
1,728 frames with the guard and 1,728 without. The controls had 17 wrong
ordinals/PTS on bars and 5 on the moving clip. The guard rejected 16 wrong
items on bars and 3 on the moving clip, with no wrong ordinals or PTS. All
runs drained to EOS. A separate read-only GDB run with the guard confirmed
correct FDs and one successful release per acquire for all 288 frames,
including two corrected lookups. See `bq59-pool-guard-report.tsv` in the same
folder. Stock MaxNext playback also showed changing Favorites frames on
release 59, using its unchanged I420 path. Native Codec2 playback with the
fix and seek remain unverified; guest GPU release is covered below.

#### Android import and release after GPU completion

`PENGUDROID_PROBE_STREAMCAMERA_RELAY_SOCKET` can direct only the probe's
video connection to a scratch daemon; ordinary guest graphics, audio and
Codec2 still use the normal endpoint. On a scratch endpoint the probe uses
the `Cli` role so its sandbox PID cannot accidentally register the app for
lifecycle teardown. `PENGUDROID_PROBE_STREAMCAMERA_TRACE_READY` names a
synchronization file for a private GDB run and also enables `GPU_COMPLETE`
records. Both options require the explicit relay probe and are off normally.

The guest record follows GPU marker/color queries, `glFinish`, EGLImage
destruction and destruction of the imported gralloc handle. Only then does
the probe send `StreamCameraRelease`; the daemon removes the native frame
before acknowledging it. The BufferQueue trace timestamps the actual
release call. To check these events together:

```sh
python3 tools/diagnostics/check-streamcamera-guest-ownership.py \
  maxnext60-guest-traced3-guest.log maxnext60-guest-traced3-events.log
```

On `.110` (`0.3.0-60.aurora`), two uninstrumented protected Sailjail runs
each imported two complete generations of 48 frames in the real ART guest.
All 192 GPU ordinals and PTS matched; each run reused 15 FD sets, reached
EOS and passed backpressure and duplicate-release checks. The guard
corrected one wrong pool lookup per run. One unguarded control also passed,
consistent with the intermittent timing seen in earlier runs.

Two additional protected runs with read-only BufferQueue tracing each
matched all 96 guest GPU completions to the corresponding callback FDs,
PTS and exactly one successful release. Every release followed the guest's
post-`glFinish` record, by 4.850–84.393 ms and 1.409–59.621 ms in the two
traced runs; one and two wrong pool lookups were corrected respectively.
See `maxnext60-guest-report.txt` and `maxnext60-guest-traced{3,4}-*.{log}`
under `target/aurora/streamcamera-check/phone/`. These timings include GDB
stops and are not playback latency measurements. The tests establish
transport and release ordering, not physical presentation, real-time
playback, seek behavior or Codec2 integration. The normal MaxNext profile
was restored and its daemon does not map the guard.

## Chats latency baseline on Dialog-S

On MaxNext `0.3.0-47.aurora`, alternate twelve 750 ms swipes per run, six in
each direction on the same Chats list. Compare `PENGUDROID_VSYNC_INTERVAL_US`
33333 → 16667 → 16667 → 33333 with `PENGUDROID_TRACE_INPUT_TIMING=1` and
`PENGUDROID_PROFILE_GRALLOC=1`. For each distinct MOVE sequence observed in a
successful guest present, keep only the first sample; repeated stamps on later
frames are not additional input events.

| Guest interval | Run | MOVE samples | Guest receipt → daemon ACK p50 / p95 | GPU fence wait p50 / p95 |
| --- | --- | ---: | ---: | ---: |
| 33.3 ms | A1 | 387 | 12 / 22 ms | 3.43 / 8.27 ms |
| 16.7 ms | B1 | 406 | 13 / 22 ms | 3.18 / 7.35 ms |
| 16.7 ms | B2 | 407 | 12 / 21 ms | 3.34 / 6.72 ms |
| 33.3 ms | A2 | 390 | 12 / 22 ms | 3.57 / 7.20 ms |

The socket send/ACK median was 0.58–0.60 ms across runs. Lowering the guest
interval did not materially reduce this measured latency, so leave the default
alone. The trace starts after input reaches the guest and ends at the daemon
reply: it does not prove a pixel change or capture Qt's frame queue, Qt swap,
or Lipstick presentation. To measure the Qt stages, create an empty
`guest-frame-profile` marker in the Qt host's cache (beside `ui.log`) and
restart MaxNext. The host logs groups of 60 root-frame samples in microseconds:
arrival → QSG sync, import, and end of import → `frameSwapped`. It also counts
pending root frames replaced by a newer one. Delete the marker and restart to
disable it. A Qt swap is not a physical display timestamp.

Release `0.3.0-52.aurora`, with the same swipe sequence and a 33.3 ms guest
interval: 1,020 root-frame samples in 17 complete batches collected around
the test, with 112 of 1,132 received frames replaced before QSG sync (9.9%).

| Qt stage | p50 | p95 |
| --- | ---: | ---: |
| Host receipt → scene-graph sync | 6.83 ms | 15.79 ms |
| Texture import / cache lookup | 0.05 ms | 0.09 ms |
| Import complete → Qt swap | 5.27 ms | 20.21 ms |
| Host receipt → Qt swap | 14.75 ms | 31.50 ms |

Prioritize phase alignment and buffer release feedback over optimizing the
current texture-cache lookup. These are separate runs and clocks from the
guest MOVE samples above; adding the reported percentiles would not produce
an end-to-end input latency estimate.

### Device memory and MAX chat backgrounds

MAX 26.41.0 uses the Android performance class to decide whether to load
a chat theme's SVG pattern at all. In the LOW branch the loader skips the
asset before native rasterization. On ARMv7 release 159 a standalone ART
test on `.50` loaded the eight patterns through AssetManager, rasterized
each with the packaged native library, and painted them with a repeating
BitmapShader on a software Canvas. All produced nonempty pixels. The
same runtime reported a 16 MiB memory class (framework fallback) despite
a 512 MiB VM limit, and zero total memory (missing Binder result). Both
independently trigger LOW. The plain theme deliberately lacks a pattern.

The runtime now publishes the live `Runtime.maxMemory()` in MiB as
`dalvik.vm.heapsize` after framework JNI registration. Explicit property
overrides still take priority. It does not raise the heap limit. API 37
`IActivityManager.getMemoryInfo` reports Linux memory figures in bytes,
using MemAvailable when available. The public low-water mark is a host
estimate (1/16 of RAM, at most 256 MiB), not an Android LMK configuration.

Compile `tools/diagnostics/ActivityMemoryProbe.java` with the Android SDK
and D8. Run its read-only jar in isolated ART, without binding a user app,
with `PENGUDROID_PROBE_MAIN_THREAD=1`, `--register-natives
libandroid_runtime.so,libhwui.so` and `--main ActivityMemoryProbe`.
Repeat with `--xmx 128m` to check that the memory class follows the VM.
On `.50` release 160 both 512 and 128 MiB limits matched the reported
memory class. The framework reported 4,054,958,080 bytes of total memory.
In a separate isolated check of MAX's own classifier with the installed
APK, the result changed from LOW (patterns disabled) to AVERAGE (patterns
enabled). The user confirmed that the background pattern appeared in
an actual chat on release 160.

### Deferred VSync requests on ARM

The API-37 display connection now coalesces delayed requests per connection
and reuses one sleeping timer thread across connections. The timer checks
the earliest pending deadline after each wakeup; sending and clearing a
request remain under one lock to avoid dropping an immediate re-request.
The interval and foreground/background policy are unchanged.

On `.50` release 155 the guest used one `pd-frame-timer` thread. Two
10-second samples (154 vs 155) showed 153% vs 157% guest CPU, where 100%
means one logical core. RenderThread alone used about 93% vs 96%. These
are different app sessions and camera grants, not an FPS benchmark or
evidence of reduced CPU. The soft codec DSOs and Fraunhofer AAC together
accounted for about 2.7 MiB PSS in each sample.

### ARMv7 (.50): touch and frame cadence

With `guest-frame-profile` enabled, new Qt builds append the monotonic swap
instant to each sample (`queue/import/swap/mono`, all in microseconds). The
same clock is logged on the Qt DOWN/UP boundaries, before sending to the daemon.
Enable `PENGUDROID_TRACE_INPUT_TIMING=1` in the guest profile to compare with
receipt/poll/async-present, and repeat the same alternating swipe on a warmed
Chats list. Save the two log deltas as `ui.log` and `guest.log` in one directory
per run, then compare them:

```sh
python3 tools/diagnostics/qthost-gesture-profile.py RUN_A RUN_B
```

The report counts frames between DOWN and UP, not across the whole run with
idle time included. Qt reports only whole 60-frame batches; gestures with
incomplete Qt coverage are excluded from the Qt rate. Older logs can still
report guest rates using the guest input-poll edges. An async ACK is not a Qt
swap, and a Qt swap is not physical scanout or proof of changed pixels. The
Qt path at the time used the single-pointer bridge; the swipe test does
not validate multi-touch or the touchscreen hardware latency.

The `.50` replay used `audb -d phone50 swipe --duration 750 --steps 45`
with `(365,1020) → (365,540)` alternating with the reverse. In release 95's
8-swipe warm test the guest polled 49.5 motion samples/s and submitted 44.1
frames/s. Qt import was only 0.06/0.10 ms p50/p95; host receipt → QSG sync
was 6.31/15.91 ms, and the guest's asynchronous GPU fence was 6.50/10.34 ms.
The existing opt-in `PENGUDROID_GRALLOC_RING=1` cut that fence to
4.39/6.83 ms, but advanced only from 44.1 to 44.5 guest frames/s. On release
96, replay with 90 rather than 45 input steps reached 62–64 polled motion
samples/s but didn't reach 60 Qt swaps/s with either the ring or explicit
`PENGUDROID_ART_JIT=1` profile. The latter is not a JIT-on/off comparison: the
packaged AOT files can already enable JIT on the normal launch. Experimental
profile overrides were not retained.

The Qt host now reuses scene-graph nodes, materials and quad geometry across
frames. It doesn't compute scene coordinates for MOVE events. The daemon's
Qt link wakes the main dispatch thread when input arrives instead of waiting
for the regular 8 ms service tick. An input subscription also wakes its socket
writer when an event is queued rather than waiting for its receive timeout.
The same thread still writes events and replies in order; the wire protocol is
unchanged.

Between releases 96 and 97 (adding the subscription wake), Qt DOWN/UP → guest
input poll improved from **11.4/25.3 ms to 5.0/12.3 ms p50/p95**. All 16
boundaries made it to the guest on each run. These figures stop at the input
pump, not Android main-thread handling or the resulting frame. In the same
45-step runs, Qt root swaps averaged 48.3 and 37.0 FPS during contact; they did
not run over identical list contents or start at the same scroll position, so
those two rates don't establish the rendering impact of the subscription wake.
The 90-step run on release 97 (16.7 ms guest interval) polled 67.0 motion
samples/s and recorded **50.2 Qt root swaps/s**, with a 28.1 ms p95 gap. Its
best individual swipe averaged 56.8 swaps/s. With the optional gralloc ring
another 90-step run averaged **51.2 swaps/s**, with a 27.3 ms p95 gap and a best
single swipe of 58.4 swaps/s. This is not stable 60 FPS.

A separate trial without guest tracing rendered into confirmed 576×1152 EGL
buffers (240 dpi), versus 720×1440 (300 dpi). It logged 49.5 Qt swaps/s over
seven fully sampled swipes versus 50.2 over eight in the full-size run. This
is not an equivalent-input comparison: the daemon still used its initial
720×1440 surface dimensions to translate touches, so reducing the guest
buffer size alone is not a usable profile. Native resolution and the saved
app profile were restored. The installed release 97 also passed the real
Calls popup open/dismiss and Chats/Settings navigation checks on `.50`.
Artifacts: `target/aurora/qthost-50/ui-perf/report.md`.

### 2GIS on KVADRA_T (.119): measure the map, not the controls

The `guest-frame-profile` marker also enables independent 60-swap batches
for each Android SurfaceView (`guest-layer-profile surface=N`). Match N to
the current launch's `SurfaceView control=… sub_layer=… -> surface N`
in the guest log; IDs can change. One Qt swap may include several layers.
Do **not** add the rates or use the root rate as a proxy for the map.

For import-only EGL drivers with `via Linux dma-heap` in the guest log,
`PENGUDROID_PROFILE_DMA_HEAP=1` logs successful submissions by surface.
The stages are heap allocation, EGL import/FBO setup through blit submission,
`glFinish` (all pending GPU work, not just the blit), IPC including the
daemon ACK, guest pacing and total swap time. The ACK does not guarantee
display. The Qt report reconstructs arrival gaps for the **same frames**
that were swapped, not for discarded frames. Only rates and gaps use the
contact windows; stage timings and replacement counts include whole batches.

Test: 2GIS 7.32.0.641.22 in a separate profiling package based on release
22, landscape 2000×1200, overview map, no route. Alternate the following
gesture and its reverse five times, with a pause between gestures. Use
`--hold 0` explicitly: a stationary hold after DOWN biases the tail.
Save the UI and guest log deltas as above.

```sh
audb -d phone119 swipe --duration 1400 --steps 100 --hold 0 1130 610 1440 610
python3 tools/diagnostics/qthost-gesture-profile.py --skip-gestures 2 RUN
```

In a separate capture, six successive 400×240 samples of the -1 overlay
were byte-identical: controls and a sidebar with the map area transparent.
The map runs on -2. Capture forces a readback and was excluded from timing.
The table reports Qt swaps containing a fresh buffer for the indicated
layer, not physical scanout or distinct pixel changes. Six to eight
gestures had complete batches per layer. Inertia changed the exact area
of the map between runs, so these are indicative, not a fixed-scene replay.

| Guest cap | Overlay swaps/s | Map swaps/s | Map gap p50 / p95 | Map arrival gap p95 |
| --- | ---: | ---: | ---: | ---: |
| Default 60, A1 | 38.0 | 12.0 | 66.9 / 149.6 ms | 149.5 ms |
| All 30 | 28.6 | 14.0 | 66.4 / 113.3 ms | 110.2 ms |
| All 45 | 34.0 | 12.5 | 66.7 / 133.7 ms | 123.5 ms |
| Default 60, A2 | 43.4 | 11.4 | 68.3 / 165.4 ms | 154.0 ms |
| Overlay only 15 | 14.9 | 12.0 | 66.8 / 115.9 ms | 115.1 ms |
| Overlay only 30 | 29.3 | 11.4 | 72.1 / 133.4 ms | 128.7 ms |
| Default 60, A3 | 39.6 | 10.4 | 67.2 / 166.7 ms | 140.6 ms |
| Default 60, A4 | 36.6 | 10.7 | 83.9 / 149.9 ms | 150.4 ms |

The baseline map spent 12.0 / 26.6 ms p50/p95 in `glFinish` (A1,
398 submissions), versus 0.10 / 0.21 ms allocating storage, 0.29 / 0.70 ms
in IPC and 1.76 / 3.12 ms importing in Qt. Only 4 of 364 map buffers were
replaced before sync. Long gaps were already present at Qt receipt. The
GPU wait matters, but these timings alone cannot explain a 150 ms gap.
A consumer must never sample the blit before it completes. The async
path below waits on an EGL fence before forwarding the buffer.

`PENGUDROID_QT_MEDIA_OVERLAY_MAX_FPS=N` adds a per-surface ceiling only
for Android's media overlay (sub-layer -1) on the Qt DMA-heap path. It
does not override a lower global cap. Unset or 0 adds no limit. This
sleeps the producer after submission, not the Qt render thread; animated
controls and any other work on that producer thread may become slower.
Leave it off by default: a lower p95 during contact did not translate
to a consistent improvement after release.

Input frequency also mattered. In the same process, with stock
limits, run 100 → 35 → 35 → 100 steps per gesture (A3, two trials, A4).
At 35 steps the map reached **13.5 and 14.0 swaps/s** with **101.4 and
102.0 ms p95 gaps**, versus 10.4 and 10.7 swaps/s with 166.7 and 149.9 ms
p95 at 100 steps. In the first 500 ms after UP, the 100-step runs already
reached 22.0 and 20.3 map swaps/s. The reported post-UP windows require
a following DOWN at least 500 ms later and full Qt batch coverage.

### 2GIS: asynchronous presentation and MOVE batching

The EGL shim defaults to asynchronous presentation for all packages on
the Qt DMA-heap path. Set `PENGUDROID_QT_DMA_HEAP_ASYNC=0` in the guest
profile to restore synchronous presentation. This only affects snapshots of owned
SurfaceViews; roots, popups, direct export and gralloc are unchanged.
The first swap resolves the daemon ID and probes Qt import synchronously.
On later swaps the producer inserts a host EGL fence after the GPU blit
and flushes. A worker owns the snapshot FD and waits for that fence
before sending the frame. The producer can render its next frame in
parallel. It drains the previous submission before the next swap or
surface destruction, outside the daemon socket lock. Missing fence
functions or a failed enqueue use synchronous completion. A failed
wait drops the incomplete frame and disables that worker. The original
import rejection → SHM fallback still applies.

`PENGUDROID_QT_MOVE_BATCH_MS=1..50` is a separate **opt-in** experiment
for direct single-pointer Qt input, not kernel or virtual evdev. The
first MOVE is immediate. Later samples are grouped with Android's
`MotionEvent.addBatch` (up to 16 pump samples, using Android uptime).
The pump flushes on its deadline, a surface change or any non-motion
event, including the final release. The log reports age of the **latest**
sample at dispatch, not touch-to-display latency. Unset or 0 disables it.

Repeated on the same .119 overview with the same ten 100-step swipes per
run, both `PENGUDROID_PROFILE_DMA_HEAP=1` and
`PENGUDROID_TRACE_INPUT_TIMING=1`, two warm-up gestures excluded from rates.
The separate test package selected modes explicitly before changing the
launcher default. The intervals are for the map layer during contact.

| Mode | Map swaps/s | Gap p50 / p95 | First 500 ms after UP (swaps/s) | Latest MOVE age p95 |
| --- | ---: | ---: | ---: | ---: |
| Sync A | 11.4 | 80.9 / 133.5 ms | 21.3 | — |
| Sync + 40 ms MOVE | 15.9 | 50.3 / 116.5 ms | 24.0 | 31 ms |
| Async A | 22.7 | 33.3 / 84.5 ms | 32.3 | — |
| Async + 40 ms MOVE | 23.2 | 32.9 / 82.3 ms | 36.9 | 30 ms |
| Async + 24 ms MOVE | 21.6 | 34.0 / 83.2 ms | 34.0 | 20 ms |
| Async B | 19.8 | 37.9 / 99.9 ms | 36.9 | — |
| Sync B | 10.2 | 92.2 / 153.0 ms | 20.0 | — |

All 20 DOWN/UP edges reached the guest input poll in each run. The two
async-only runs improved cadence, but Qt replaced 19–29% of map frames
before sync versus 0.8% with synchronous presentation. Host arrival →
swap p95 rose from 33–38 to 44–45 ms. The async worker wait is not time
blocked on the render thread. Do not infer input latency from these swap
rates. MOVE batching did not consistently improve async cadence enough
to justify its extra input delay. The next bottleneck to investigate is
pacing against Qt consumption rather than generating more snapshots.

## Status and limitations

- **Verified on device**: the whole Rust workspace cross-compiles for
  aarch64 (all daemon tests pass), the Silica app builds inside the PSDK
  5.2.0.180 sb2 target, the RPM passes regular-profile validation without
  errors, and the standard sandboxed launch renders MAX through Qt.
- The daemon's loading-placeholder EGL presenter must stay disabled in
  qt-host mode: swapping an EGLSurface on the deliberately unmapped
  `wl_surface` deadlocks while holding the graphics lock. The forward path
  has an explicit guard for this.
- A startup race remains in the guest EGL attach path: one diagnostic run
  failed `eglMakeCurrent` with "surface is unavailable or belongs to another
  process", after which HWUI aborted. A subsequent launch of the same RPM
  succeeded; this is separate from the verified Qt coordinate transform.
- By default EGL-backed `SurfaceView` layers use the Qt scene graph, not Wayland
  `wl_subsurface` objects (see [Android surface identity](#android-surface-identity)).
  Software video uses CPU snapshots but shares the same layer ordering.
- Without gralloc, the Qt presenter can export an EGL texture or, on an
  import-only GLES 3 driver, allocate a linear ABGR8888 dma-buf from
  `/dev/dma_heap/system` and import it as a framebuffer. In both paths the
  GLES shim makes one GPU-side snapshot: the original render target is reused
  immediately while Qt may still sample the previous frame. No CPU readback
  is needed on success. A rejected import falls back to SHM; use
  `PENGUDROID_FORCE_SHM=1` to select it explicitly. Check both the guest's
  `dma-buf export` and Qt's `AndroidSurface: imported dma-buf` messages.
  The Qt path passes the fd over IPC, not through the Wayland registry.
  On KVADRA_T (Aurora 5.2.1.200, Mali-G610) the registry advertises
  `mali_buffer_sharing` v5, not `wl_drm` or `zwp_linux_dmabuf_v1`.
  Rebuild the guest shims, daemon and Qt host together.
  Reusable Vulkan images and the Wayland hardware video dma-buf path are
  not forwarded to Qt.
- Maliit/IME keeps running through the daemon's own input-context client;
  a follow-up could move it to Qt's input-method framework.
- ARMv7hl packaging is available for MaxNext. The experimental Android
  Codec2/StreamCamera player integration and native relay guard are still
  AArch64-only.
