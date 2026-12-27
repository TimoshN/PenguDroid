/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#include "../src/windowgate.h"

#include <cassert>
#include <cstdio>

namespace {
using namespace std::chrono_literals;
const bridge::Mode mode{640, 480, 30, bridge::Facing::Rear, 90};
const QByteArray modes("0,640,480,30,90");

// Track every start, not just live sensors: a brief open while waiting for
// the first foreground signal is a failure even if it is stopped immediately.
struct Sensor : bridge::Backend {
    std::atomic<int> starts{0};
    std::atomic<bool> running{false};
    std::vector<bridge::Mode> modes() const override { return {mode}; }
    bool start(const bridge::Mode &) override {
        ++starts;
        running = true;
        return true;
    }
    bridge::Read read(bridge::Frame &, std::chrono::milliseconds) override {
        return bridge::Read::Timeout;
    }
    void stop() override { running = false; }
};

int window(CameraGrant *grant, int expectedKind)
{
    WindowGate gate;
    const int peer = gate.begin();
    assert(peer >= 0 && gate.pending());
    assert(gate.publish(720, 1440, 68, modes, grant));
    assert(!gate.pending());
    QByteArray record(12 + modes.size(), '\0');
    assert(recv(peer, record.data(), record.size(), MSG_WAITALL) == record.size());
    assert(record.startsWith("PDW1") && record.mid(12) == modes);
    assert(record.at(10) == expectedKind && record.at(11) == modes.size());
    return peer;
}

void lateActivation(bool early)
{
    CameraGrant grant;
    auto *sensor = new Sensor;
    grant.configure(std::unique_ptr<bridge::Backend>(sensor), true, true);
    assert(grant.kind() == 3);
    if (early) grant.setForeground(false, true); // exposed, not yet active
    bridge::Client guest(early ? window(&grant, 3) : grant.open());
    assert(guest.list() && !guest.start(mode) && sensor->starts == 0);
    if (early) std::this_thread::sleep_for(1100ms); // past the old launch cutoff
    assert(!guest.start(mode) && sensor->starts == 0);
    grant.setForeground(true, true);
    assert(guest.list() && sensor->starts == 0); // focus alone never opens it
    assert(guest.start(mode) && sensor->starts == 1 && sensor->running);
    grant.setForeground(false, false);
    for (int i = 0; i < 200 && sensor->running; ++i) std::this_thread::sleep_for(5ms);
    assert(!sensor->running);
    guest.stop(mode);
    assert(!guest.start(mode) && sensor->starts == 1);
    grant.setForeground(true, true);
    assert(guest.start(mode) && sensor->starts == 2);
    grant.revoke();
    grant.setForeground(true, true);
    assert(grant.kind() == 0 && !guest.list());
}
} // namespace

int main()
{
    lateActivation(true);
    lateActivation(false);
    for (int kind : {1, 2}) {
        CameraGrant grant;
        grant.configure(std::make_unique<Sensor>(), kind == 2, false);
        grant.setForeground(true, true);
        bridge::Client guest(window(&grant, kind));
        assert(guest.start(mode));
    }
    CameraGrant revoked;
    revoked.configure(std::make_unique<Sensor>(), true, true);
    revoked.revoke();
    for (CameraGrant *none : {static_cast<CameraGrant *>(nullptr), &revoked}) {
        const int peer = window(none, 0);
        char byte;
        assert(recv(peer, &byte, 1, 0) == 0);
        close(peer);
    }
    std::puts("Window handoff: early/serial late activation, background, revoke, profiles passed");
}
