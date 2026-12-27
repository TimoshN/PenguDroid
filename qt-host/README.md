# PenguDroid Qt host (`pengudroid-qthost`)

A Silica (Qt 5.6 / C++17 / QML) application that owns the visible window
for an Android guest on Aurora OS and presents its frames as EGL-image
textures. Used with the daemon's Qt-host mode (`PENGUDROID_QT_HOST=1`);
see `docs/AURORA_QT_HOST.md` for the architecture and the wire protocol.

```
qt-host/
  pengudroid-qthost.pro     qmake project (CONFIG += auroraapp)
  qml/                      Silica UI: full-screen AndroidSurface item,
                            startup/error screen, guest info page, cover
  src/
    main.cpp                startup: daemon, link, guest launch, selftest
    hostlink.{h,cpp}        the daemon link (framing + SCM_RIGHTS)
    hostdiagnostics.{h,cpp}  package metadata, startup progress and log export
    hoststorage.{h,cpp}      guest identity, cache and data controls
    gralloc.{h,cpp}         hybris gralloc + EGL-image import (twin of
                            crates/pengudroid-daemon/src/egl.rs)
    androidsurface.{h,cpp}  QQuickItem: texture import, touch/key input,
                            geometry reporting
    compositoroutput.{h,cpp} bridges native/compositor to one Qt texture
    qthostprotocol.h        wire constants shared with qthost.rs
```

## Command line

```
pengudroid-qthost [--selftest] [--no-daemon] [--no-launch]
                  [--socket PATH] [--daemon-socket PATH]
                  [--pengudroid BINARY] [guest launch arguments...]
```

Arguments after the options are forwarded verbatim to
`pengudroid --cli launch …`. `--selftest` runs the internal gralloc
pattern producer with no daemon and no guest.

## Internal GLES compositor (opt-in)

Set `PENGUDROID_COMPOSITOR=internal` **on the host** before launch, or
create the empty file `internal-compositor` next to the host's `ui.log`
and restart. Remove the file or set `PENGUDROID_COMPOSITOR=qt` to restore
the default. A single activity passes through directly. To exercise blending,
open a popup or a layered SurfaceView and look for `internal GLES` in the
log. [Architecture and tests](../docs/AURORA_QT_HOST.md#internal-gles-compositor).

## Back gesture

Swipe inward with one finger from either side of the guest page. Release
when the chevron has a white outline to send Android Back, or slide back
toward the edge to cancel. A visible software keyboard closes first.
The recognizer uses item-local coordinates, including in landscape. Only
swipes starting within 24 scaled pixels of an edge are candidates. Taps,
vertical scrolling, long presses and gestures that start with multiple
fingers are left to the guest. The host sends `TouchCancel` once when it
takes over; it does not send an extra tap or close the guest process.
Aurora's own system gestures take precedence if the compositor consumes them.

The recognizer can be tested without Qt or the SDK:

```sh
c++ -std=c++17 -Wall -Wextra -Werror qt-host/tests/backswipe_test.cpp -o /tmp/backswipe-test
/tmp/backswipe-test
```

## Information and diagnostics

The gear on the task-switcher cover opens the guest information page. It
shows PenguDroid's runtime version, the Android package and APK version/code,
and the installed Aurora RPM version. Packager-generated RPMs include this
APK metadata before launch. Older packages can fill it from the launch log.
The info page also retains the startup outcome, last ART stage, elapsed
startup time and recent substeps. **Посмотреть журналы** opens a refreshable
preview of recent messages from the current session.

**Параметры запуска** shows the current ART ABI, `-Xint`, JIT and any explicit
warm-up/compilation thresholds, the heap limit, and the number of AOT
ODEX/VDEX pairs prepared for this launch. It also shows the requested Codec2,
graphics and WebView profiles. These are startup settings, not proof that
ART accepted every AOT file or that a video used hardware acceleration.
The guest reports only these fields, not arbitrary VM options or environment
variables.

### Launch settings

Open **Настройки запуска** on the info page. **Сохранить** atomically writes
`launch.json` in the APK's private prefix alongside `pengudroid.env`. On Aurora
this is normally `~/.local/share/<organization>/<app>/pengudroid/prefixes/<android-package>/`.
The running session does not change. **По умолчанию** resets the form; save
and restart to return to automatic selection. Neither Android storage action
removes this file. A missing or invalid file falls back to defaults; invalid
settings can be replaced from the same page.

Example (all keys are optional):

```json
{
  "execution": "jit",
  "disableAot": false,
  "heapMb": 768,
  "jitWarmup": 512,
  "jitThreshold": 4096,
  "codec2": "software",
  "graphics": "auto",
  "webview": "auto"
}
```

- `execution`: `auto`, `jit`, or interpreter-only `xint`. The latter also
  skips app AOT. `disableAot` skips packaged pairs without deleting the originals.
- `heapMb`: 64–2048 MiB of ART heap, not total process RSS. Set both JIT
  thresholds together (1 ≤ warm-up < compilation ≤ 65535). Empty numeric
  fields use the launcher defaults.
- `codec2`: `auto`, `software`, `streamcamera`, `off`; `graphics`: `auto`,
  `gralloc`, `ring`, `dmabuf`, `shm`; `webview`: `auto`, `software`, `hardware`
  (allow acceleration), `off`. These choices still require device and package
  support. Auto preserves manual options in `pengudroid.env`.

### Storage and memory

**Device ID** shows the guest’s `Settings.Secure.ANDROID_ID`, read separately
from the logs. **Очистить кэш** removes cached files without stopping the app.
**Очистить данные** requires confirmation and stops Android before removing
local files, preferences, login sessions and caches. Both actions preserve the
same Device ID. Reopen the app after a reset.

**Память** shows allocated disk space for the installed package (including
its bundled runtime), private data and cache. The scan runs separately on
page open and after clearing the cache. For loose APKs only the base and
its numbered splits count as the installed package. The Android RSS reading
is refreshed every two seconds while this page is active. It covers the
supervised Android process, not the Qt window or daemon. Unavailable process
accounting is shown as **Нет данных** rather than zero.

Startup shows the numbered ART stages, timings and recent substeps. Early
launcher failures, ART crashes and lost daemon connections leave a detailed
error screen instead of closing the window. A native `FATAL abort` in the
current launch log also opens that screen even if the guest's crash handler
never exits. Both that screen and the info page can close the app or save the
current session's Qt, daemon and ART logs
as `<package>-<timestamp>.log` in `Documents/PenguDroid/`. The package needs
Sailjail's `Documents` permission for the export; no logs are sent over the
network.

## Host camera preview

The photo picker uses StreamCamera's C API loaded at runtime. By default it
maps YCbCr on the CPU, including on Aurora 5.1.5. To try GPU import, set
`PENGUDROID_CAMERA_EGL=1` in the Qt host's environment. The capture log reports
the handle type. The GPU path supports 5.1.5's `EGL` (`EGLClientBuffer`) and,
only when returned by a newer StreamCamera library, `GBMImportData` (dma-buf
planes and modifier). Missing metadata, a plain image, or a rejected EGL
import falls back to CPU mapping. There is no libgbm dependency.

The preview draws one GPU copy into a host-owned RGB texture and returns the
camera slot after GPU completion. It does not read pixels back until the user
captures a still. This is separate from the Camera2 bridge and does not change
its I420 transport.

On a development machine, the GBM descriptor tests run with:

```sh
c++ -std=c++17 -Wall -Wextra -Werror qt-host/tests/cameraimport_test.cpp -o /tmp/cameraimport-test
/tmp/cameraimport-test
```

## Build

Inside the Platform SDK target (as `tools/build-aurora-qt-host.sh` does):

```sh
sb2 -t AuroraOS-5.2.0.180-base-aarch64 -m sdk-build \
    qmake /path/to/pengudroid-qthost.pro && make
```
