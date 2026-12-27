# qmake windowgate.pro && make && ./windowgate-test (no display or camera)
TEMPLATE = app
TARGET = windowgate-test
QT = core
CONFIG += console c++17
SOURCES += windowgate_test.cpp ../../native/camera-provider/streamcamera/bridge.cpp
HEADERS += ../src/windowgate.h ../../native/camera-provider/streamcamera/bridge.h
LIBS += -lpthread
