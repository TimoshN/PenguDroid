TEMPLATE = app
TARGET = packageopen-test
CONFIG += console c++14
CONFIG -= app_bundle
QT += core gui
!isEmpty(RUNTIME_MANAGER_HEADERS) {
    INCLUDEPATH += $$RUNTIME_MANAGER_HEADERS
    LIBS += -l:libruntime-manager-qt5.so.1
} else {
    CONFIG += link_pkgconfig
    PKGCONFIG += runtime-manager-qt5
}
SOURCES += packageopen_test.cpp ../src/packageopen.cpp
HEADERS += ../src/packageopen.h
