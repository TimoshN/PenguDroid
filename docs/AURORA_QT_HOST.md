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
- The frame path is zero-copy on the GPU: the gralloc buffer the guest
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
| Build + RPM | `tools/build-aurora-qt-host.sh`, `rpm/aurora/qthost.spec`, `rpm/aurora/qthost.desktop` |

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
- `FRAME` (cpu=1): one memfd of packed little-endian XRGB8888 pixels
  produced by the daemon's existing `software::snapshot` (crop, YUV→RGB,
  resize), `stride` in **bytes**. Used by the video/BLAST software path.
- `STATUS`: loading/error text for the overlay.
- Touch/key/text/geometry/vsync/close/visibility travel back the same way.

## Orientation

The device's gralloc/EGL-image path presents HWUI output in the GL
convention (buffer row 0 at the bottom). The daemon's device-verified
quad maps texture `(0,0)` to the screen's bottom-left; the Qt node
reproduces exactly that layout, so no flip is needed for guest frames. CPU
frames are top-down (the `wl_shm` convention) and render unflipped. The
`AndroidSurface.flipY` QML property toggles the gralloc orientation for
other devices.

## Texture lifetime (Mali safety)

The same policy as the daemon's EGL presenter: at most three imported
textures per surface; when the cache is full the least recently used GL
texture **name is rebound** to the new `EGLImage` (`glDeleteTextures` is
never called — Mali on Dialog-S crashes during root replacement), and only
the old gralloc reference is released. The `ANativeWindowBuffer`
descriptors are heap-allocated for the process lifetime for the same
reason the daemon leaks them (`Box::leak`).

## Build and run

```sh
# Everything (Rust cross-build + Silica app + RPM + signing):
tools/build-aurora-qt-host.sh

# The Qt app alone, for iteration:
mkdir -p target/aurora-qt-host/qt
~/AuroraPlatformSDK-5.2.0.180/sdks/aurora_psdk/sdk-chroot bash -c \
  "cd \$HOME/<relative build dir> && sb2 -t AuroraOS-5.2.0.180-base-aarch64 \
   -m sdk-build bash -c 'qmake \$HOME/<relative>/qt-host/pengudroid-qthost.pro && make'"
```

The RPM installs the multi-call binary as `/usr/bin/<package>` and the Qt
host as `/usr/bin/<package>.qthost`; the desktop entry runs the Qt host,
which:

1. sets `PENGUDROID_QT_HOST=1`, a dedicated control socket
   (`PENGUDROID_SOCKET=$XDG_RUNTIME_DIR/pengudroid/qt-host-daemon.sock`)
   and the link socket, then starts the daemon through
   `pengudroid --cli daemon`;
2. connects to the link;
3. launches the guest with `pengudroid --cli launch <apk> --backend art …`
   (the arguments after `--pengudroid` are forwarded verbatim).

A separate control socket keeps the qt-host daemon independent of any
regular PenguDroid daemon already serving the same user.

### Self-test

```sh
/usr/bin/io.github.denizomer10.MaxNext.qthost --selftest
```

allocates a real linear BGRA gralloc buffer through `libgralloc.so.1`,
CPU-paints an animated pattern **in bottom-up row order** (matching how
HWUI presents), and drives it through the full import path —
`hybris_gralloc_import_buffer`, `eglCreateImageKHR`,
`glEGLImageTargetTexture2DOES` — without the daemon or a guest. This
validates the whole rendering stack on a device in isolation: if the
pattern appears upside down, the device's gralloc orientation differs and
`flipY` should be toggled.

## Status and limitations

- **Built and verified in this branch**: the whole Rust workspace
  cross-compiles for aarch64 (all daemon tests pass), the Silica app
  builds inside the PSDK 5.2.0.180 sb2 target, and the RPM assembles and
  signs. **On-device behaviour is not yet measured** — the frame forward,
  the EGL import from Qt's scene-graph context, the input mapping and the
  vsync pacing all need a device run (Dialog-S class hardware, Aurora
  5.2.x).
- `SurfaceView` video child layers (`wl_subsurface`) are not forwarded to
  the host; the CPU snapshot path covers software video.
- The dma-buf paths (`PresentDmabuf`, hardware video decode output) are
  rejected with a clear error in qt-host mode instead of being silently
  attached to the unmapped surface.
- Maliit/IME keeps running through the daemon's own input-context client;
  a follow-up could move it to Qt's input-method framework.
- ARM32 is not wired up (`build-aurora-qt-host.sh` refuses non-aarch64);
  the gralloc import path and the orientation assumptions would need the
  same device verification first.
