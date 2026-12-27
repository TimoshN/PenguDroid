/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#pragma once

#include "../../native/camera-provider/streamcamera/bridge.h"

#include <QByteArray>
#include <QObject>
#include <QtEndian>
#include <fcntl.h>
#include <sys/socket.h>
#include <thread>
#include <unistd.h>
#include <utility>

namespace bridge = pengudroid::camera::bridge;

// The signed profile chooses the transport once. Only the UI can enable
// physical acquisition, independently of when the transport is handed off.
class CameraGrant final : public QObject {
public:
    ~CameraGrant() { revoke(); if (worker.joinable()) worker.join(); }

    void configure(std::unique_ptr<bridge::Backend> camera, bool photo, bool video) {
        if (revoked || worker.joinable() || !camera || camera->modes().empty()) return;
        backend = std::move(camera);
        profile = photo ? (video ? 3 : 2) : 1;
    }

    int kind() const { return revoked ? 0 : profile; }

    int open() {
        int pair[2];
        if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, pair) != 0)
            return -1;
        if (!attach(pair[0])) {
            close(pair[0]);
            close(pair[1]);
            return -1;
        }
        return pair[1];
    }

    // Takes ownership only on success. Never start the worker with an
    // implicitly active sensor gate, even for an already running guest.
    bool attach(int fd) {
        if (!kind() || !backend || !foreground.valid()) return false;
        control = fcntl(fd, F_DUPFD_CLOEXEC, 3);
        if (control < 0) return false;
        worker = std::thread([this, fd, camera = std::move(backend)] {
            bridge::serve(fd, *camera, &foreground);
        });
        qInfo("camera2-preview: broker attached kind=%d active=%d visible=%d", profile, eligible, exposed);
        return true;
    }

    // Accept the initial exposure snapshot before attach(), then follow
    // activation, focus loss and hide/show on the same socket.
    void setForeground(bool active, bool visible) {
        active = active && visible;
        if (revoked || (eligible == active && exposed == visible)) return;
        if (!foreground.set(active, visible)) {
            revoke();
            return;
        }
        eligible = active;
        exposed = visible;
        if (control >= 0)
            qInfo("camera2-preview: foreground %s", active ? "restored" : visible ? "paused" : "suspended");
    }

    void revoke() {
        revoked = true;
        if (control < 0) return;
        foreground.set(false);
        shutdown(control, SHUT_RDWR);
        close(control);
        control = -1;
        qInfo("camera2-preview: host grant revoked");
    }
private:
    int control = -1;
    int profile = 0;
    bool eligible = false;
    bool exposed = false;
    bool revoked = false;
    std::unique_ptr<bridge::Backend> backend;
    bridge::Foreground foreground;
    std::thread worker;
};

// The early ART process consumes one window record before speaking Camera2
// on this private channel. There is deliberately no focus bit in that record.
class WindowGate final {
public:
    WindowGate() = default;
    WindowGate(const WindowGate &) = delete;
    WindowGate &operator=(const WindowGate &) = delete;
    ~WindowGate() { if (fd >= 0) close(fd); }
    int begin() {
        int pair[2];
        if (fd >= 0 || socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, pair) != 0)
            return -1;
        fd = pair[0];
        return pair[1];
    }

    bool pending() const { return fd >= 0; }

    bool publish(int width, int height, int top, const QByteArray &modes, CameraGrant *grant) {
        if (!pending()) return false;
        if (width <= 0 || width > 65535 || height <= 0 || height > 65535 ||
                top < 0 || top > 4096 || modes.size() > 80) {
            close(fd);
            fd = -1;
            return false;
        }
        int kind = 0;
        if (grant && grant->kind() && !modes.isEmpty()) {
            const int camera = fcntl(fd, F_DUPFD_CLOEXEC, 3);
            if (camera >= 0 && grant->attach(camera)) {
                kind = grant->kind();
            } else {
                if (camera >= 0) close(camera);
                qWarning("camera2-preview: window channel unavailable; falling back to discovery");
            }
        }
        // Fixed little-endian prefix, followed by at most 80 ASCII bytes.
        QByteArray record("PDW1");
        record.resize(12);
        auto *bytes = reinterpret_cast<uchar *>(record.data());
        qToLittleEndian<quint16>(width, bytes + 4);
        qToLittleEndian<quint16>(height, bytes + 6);
        qToLittleEndian<quint16>(top, bytes + 8);
        bytes[10] = kind;
        bytes[11] = modes.size();
        record += modes;
        const bool sent = send(fd, record.constData(), record.size(), MSG_NOSIGNAL) == record.size();
        close(fd);
        fd = -1;
        if (!sent && kind) grant->revoke();
        if (sent && kind) qInfo("camera2-preview: passed foreground preview grant to runtime launcher");
        return sent;
    }

private:
    int fd = -1;
};
