# Build with qmake && make; run ./hostlink-test (no display or GPU needed).
TEMPLATE = app
TARGET = hostlink-test
QT += core gui
CONFIG += console c++11
SOURCES += hostlink_test.cpp ../src/hostlink.cpp
HEADERS += ../src/hostlink.h ../src/qthostprotocol.h
