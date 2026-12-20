# Build with qmake && make; no display or GPU needed.
TEMPLATE = app
TARGET = hoststorage-test
QT = core
CONFIG += console c++11
SOURCES += hoststorage_test.cpp ../src/hoststorage.cpp
HEADERS += ../src/hoststorage.h
