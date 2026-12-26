// Diagnostic only. One fixed-size buffer and one outstanding frame.
#pragma once

#include "gralloc.h"
#include <QObject>
#include <sys/types.h>
#include <atomic>

class QQuickItem;
class QQuickWindow;

class Frames : public QObject {
    Q_OBJECT
public:
    static int receive(int argc, char **argv);
    void startReceiver();
    void watch(QQuickWindow *window, QQuickItem *source);
    Q_SLOT void request();
    ~Frames() override;
signals:
    void report(QString message);
    void copied(QString status);
private:
    int channel = -1;
    pid_t pid = -1;
    void finish();
    GrallocImporter allocator;
    GuestFrame frame;
    std::atomic<bool> requested{false};
    bool idle = false;
    unsigned target = 0;
    void *imported = nullptr;
};
