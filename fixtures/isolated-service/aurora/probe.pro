QT = core dbus
TEMPLATE = app
TARGET = io.github.denizomer10.PenguDroidIsolationProbe
CONFIG += console c++14
CONFIG -= app_bundle
QMAKE_LFLAGS += -Wl,--as-needed
LIBS += -l:libruntime-manager-qt5.so.1
SOURCES += probe.cpp
