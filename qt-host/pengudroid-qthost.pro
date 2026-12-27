# PenguDroid Qt host — a Silica (Qt 5.6 / C++17 / QML) application that owns
# the visible window for an Android guest and presents its frames as
# EGL-image textures through the daemon's Qt-host link.
#
# Build inside the Platform SDK:
#   sb2 -t AuroraOS-5.2.0.180-base-aarch64 -m sdk-build qmake && make
# (tools/build-aurora-qt-host.sh wraps this). Installed as /usr/bin/<package>
# with the multi-call binary under /usr/share/<package>/runtime-bin/pengudroid.

TARGET = pengudroid-qthost
TEMPLATE = app
PENGUDROID_VERSION = $$system(awk -f $$shell_quote($$PWD/workspace-version.awk) $$shell_quote($$PWD/../Cargo.toml), lines)
isEmpty(PENGUDROID_VERSION): error(Cannot read the PenguDroid workspace version)
VERSION = $$PENGUDROID_VERSION
# make tracks the included header, but not a changed -D flag.
VERSION_DEFINE = "$${LITERAL_HASH}define PENGUDROID_VERSION \"$$PENGUDROID_VERSION\""
!write_file($$OUT_PWD/runtime-version.h, VERSION_DEFINE): error(Cannot write PenguDroid version header)
INCLUDEPATH += $$OUT_PWD

CONFIG += auroraapp auroraapp_no_deploy_qml c++17
CONFIG -= app_bundle

QT += core gui dbus

# OpenURI is optional on SDK targets without the RuntimeManager headers.
!isEmpty(RUNTIME_MANAGER_HEADERS) {
    INCLUDEPATH += $$RUNTIME_MANAGER_HEADERS
    LIBS += -l:libruntime-manager-qt5.so.1
    DEFINES += PENGUDROID_RUNTIME_MANAGER
} else:packagesExist(runtime-manager-qt5) {
    CONFIG += link_pkgconfig
    PKGCONFIG += runtime-manager-qt5
    DEFINES += PENGUDROID_RUNTIME_MANAGER
}

QMAKE_LFLAGS += -Wl,--as-needed

# The host uses EGL on Wayland; older SDK headers otherwise pull in Xlib.
DEFINES += EGL_NO_X11
# The frame path dlopen()s libgralloc.so.1 and resolves EGL extensions at
# runtime; no direct hybris linkage is needed.
LIBS += -lEGL -lGLESv2 -ldl

SOURCES += \
    src/main.cpp \
    src/androidsurface.cpp \
    src/compositoroutput.cpp \
    ../native/compositor/compositor.cpp \
    src/guestnotifications.cpp \
    src/auroracalls.cpp \
    src/gralloc.cpp \
    src/dmabuf.cpp \
    src/guestcamera.cpp \
    src/hostlink.cpp \
    src/hostdiagnostics.cpp \
    src/hoststorage.cpp \
    src/hostopenuri.cpp \
    ../native/camera-provider/streamcamera/streamcamera_backend.cpp \
    ../native/camera-provider/streamcamera/bridge.cpp

HEADERS += \
    src/androidsurface.h \
    src/windowgate.h \
    src/compositoroutput.h \
    src/backswipe.h \
    src/popuphandoff.h \
    ../native/compositor/windowcomposition.h \
    ../native/compositor/compositor.h \
    src/gralloc.h \
    src/dmabuf.h \
    src/cameraimport.h \
    src/guestcamera.h \
    src/hostlink.h \
    src/hostdiagnostics.h \
    src/hoststorage.h \
    src/hostopenuri.h \
    src/guestnotifications.h \
    src/auroracalls.h \
    src/qthostprotocol.h

RESOURCES += qml/qml.qrc

# Only this alternate Qt host depends on CEF. Android and no-WebView
# packages keep the original binary and have no browser startup cost.
!isEmpty(WEBVIEW_HEADERS) {
    DEFINES += PENGUDROID_AURORA_WEBVIEW
    INCLUDEPATH += $$WEBVIEW_HEADERS
    QT += network
    LIBS += -laurorawebview -Wl,--no-as-needed /usr/lib/cef/libcef.so -Wl,--as-needed
    QMAKE_LFLAGS += -Wl,-rpath,/usr/lib/cef
    SOURCES += src/aurorawebview.cpp src/webenginehost.cpp
    HEADERS += src/aurorawebview.h src/webenginehost.h
    RESOURCES += qml/browser.qrc
}

DESTDIR = $$OUT_PWD/bin
