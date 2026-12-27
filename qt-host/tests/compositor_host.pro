# Build with qmake && make; requires an EGL-backed Qt Quick platform.
TEMPLATE = app
TARGET = compositor-host-test
QT += core gui quick
CONFIG += console c++17
DEFINES += EGL_NO_X11
SOURCES += compositor_host_test.cpp ../src/androidsurface.cpp ../src/compositoroutput.cpp \
           ../src/hostlink.cpp ../src/gralloc.cpp ../src/dmabuf.cpp \
           ../../native/compositor/compositor.cpp
HEADERS += ../src/androidsurface.h ../src/hostlink.h
LIBS += -lEGL -lGLESv2 -ldl
