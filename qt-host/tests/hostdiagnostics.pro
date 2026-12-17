# Build with qmake && make; no display or GPU needed.
TEMPLATE = app
TARGET = hostdiagnostics-test
QT = core
CONFIG += console c++11
SOURCES += hostdiagnostics_test.cpp ../src/hostdiagnostics.cpp
HEADERS += ../src/hostdiagnostics.h
