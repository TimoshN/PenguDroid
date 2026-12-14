# Build with qmake && make; run under dbus-run-session -- ./guestnotifications-test.
TEMPLATE = app
TARGET = guestnotifications-test
QT = core dbus
CONFIG += console c++14 testcase
SOURCES += guestnotifications_test.cpp ../src/guestnotifications.cpp
HEADERS += ../src/guestnotifications.h
