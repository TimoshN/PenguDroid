# PenguDroid Qt host (`pengudroid-qthost`)

A Silica (Qt 5.6 / C++14 / QML) application that owns the visible window
for an Android guest on Aurora OS and presents its frames as EGL-image
textures. Used with the daemon's Qt-host mode (`PENGUDROID_QT_HOST=1`);
see `docs/AURORA_QT_HOST.md` for the architecture and the wire protocol.

```
qt-host/
  pengudroid-qthost.pro     qmake project (CONFIG += auroraapp)
  qml/                      Silica UI: full-screen AndroidSurface item,
                            status overlay, on-screen Back button, cover
  src/
    main.cpp                startup: daemon, link, guest launch, selftest
    hostlink.{h,cpp}        the daemon link (framing + SCM_RIGHTS)
    gralloc.{h,cpp}         hybris gralloc + EGL-image import (twin of
                            crates/pengudroid-daemon/src/egl.rs)
    androidsurface.{h,cpp}  QQuickItem: texture import, touch/key input,
                            geometry reporting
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

## Build

Inside the Platform SDK target (as `tools/build-aurora-qt-host.sh` does):

```sh
sb2 -t AuroraOS-5.2.0.180-base-aarch64 -m sdk-build \
    qmake /path/to/pengudroid-qthost.pro && make
```
