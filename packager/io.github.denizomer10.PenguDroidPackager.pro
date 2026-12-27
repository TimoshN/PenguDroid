# PenguDroid Packager — a Silica application that turns an APK into a signed
# Aurora OS RPM carrying the PenguDroid runtime. Pure Qt/C++ + QML.
#
# Build inside the Platform SDK:
#   sb2 -t AuroraOS-5.2.0.180-base-aarch64 -m sdk-build qmake && make
# (tools/build-aurora-packager.sh wraps this.)

TARGET = io.github.denizomer10.PenguDroidPackager
TEMPLATE = app
VERSION = 0.3.17
# make tracks the included header, but not a changed -D flag.
VERSION_DEFINE = "$${LITERAL_HASH}define PENGUDROID_PACKAGER_VERSION \"$$VERSION\""
!write_file($$OUT_PWD/packager-version.h, VERSION_DEFINE): error(Cannot write Packager version header)
INCLUDEPATH += $$OUT_PWD

CONFIG += auroraapp auroraapp_no_deploy_qml c++14
CONFIG -= app_bundle

QT += core gui

# OpenURI is delivered through RuntimeManager even for an existing instance.
!isEmpty(RUNTIME_MANAGER_HEADERS) {
    INCLUDEPATH += $$RUNTIME_MANAGER_HEADERS
    LIBS += -l:libruntime-manager-qt5.so.1
} else {
    CONFIG += link_pkgconfig
    PKGCONFIG += runtime-manager-qt5
}

# Link libauroraapp directly instead of through pkg-config: the pkg-config
# chain (auroraapp -> appdir-cpp -> appdir -> appmanifest-glib, glib) would add
# libappmanifest-glib.so.1 to the binary's direct dependencies, which the
# regular security profile does not allow.
QMAKE_LFLAGS += -Wl,--as-needed
INCLUDEPATH += /usr/include/auroraapp /usr/include/appdir-cpp /usr/include/appdir \
              /usr/include/glib-2.0 /usr/lib64/glib-2.0/include

PKGCONFIG += zlib

SOURCES += \
    src/main.cpp \
    src/aot.cpp \
    src/packageopen.cpp \
    src/apkinfo.cpp \
    src/axml.cpp \
    src/drawable.cpp \
    src/iconrenderer.cpp \
    src/packager.cpp \
    src/packagerbackend.cpp \
    src/releasehistory.cpp \
    src/resources.cpp \
    src/rpmwriter.cpp \
    src/templatearchive.cpp \
    src/tool.cpp \
    src/zipreader.cpp

HEADERS += \
    src/aot.h \
    src/packageopen.h \
    src/apkinfo.h \
    src/axml.h \
    src/drawable.h \
    src/iconrenderer.h \
    src/packager.h \
    src/packagerbackend.h \
    src/releasehistory.h \
    src/resources.h \
    src/rpmwriter.h \
    src/templatearchive.h \
    src/tool.h \
    src/zipreader.h

RESOURCES += qml/qml.qrc

OTHER_FILES += rpm/*.spec rpm/*.desktop

DESTDIR = $$OUT_PWD/bin
