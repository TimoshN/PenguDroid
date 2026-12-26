TEMPLATE = app
TARGET = io.github.denizomer10.PenguWebProbe
QT += quick network
CONFIG += c++17 link_pkgconfig
PKGCONFIG += auroraapp
INCLUDEPATH += $$WEBVIEW_HEADERS
# Match aurorawebview.pc also on SDK targets without the devel metadata.
LIBS += -laurorawebview -Wl,--no-as-needed /usr/lib/cef/libcef.so -Wl,--as-needed
QMAKE_LFLAGS += -Wl,-rpath,/usr/lib/cef
INCLUDEPATH += ../../../qt-host/src
LIBS += -ldl
HEADERS += frames.h
SOURCES += main.cpp frames.cpp ../../../qt-host/src/gralloc.cpp
RESOURCES += probe.qrc
