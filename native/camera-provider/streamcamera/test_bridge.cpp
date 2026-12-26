// SPDX-License-Identifier: Apache-2.0

#include "bridge.h"

#include <cassert>
#include <chrono>
#include <cstdio>
#include <dlfcn.h>
#include <sys/socket.h>
#include <thread>
#include <unistd.h>

namespace {

using namespace pengudroid::camera::bridge;
using namespace std::chrono_literals;

// Only read after the broker thread has joined.
std::vector<CameraWindow> windows;

void collect(const Mode&, const CameraWindow& w, bool) {
    assert(w.endNs >= w.startNs);
    windows.push_back(w);
}

void verifyFrame(const Mode& mode, const Frame& frame) {
    assert(frame.i420.size() == frameBytes(mode));
    const auto area = mode.width * mode.height;
    for (size_t row = 0; row < mode.height; ++row) {
        for (size_t col = 0; col < mode.width; ++col) {
            assert(frame.i420[row * mode.width + col] == 16 + row % 64 + col % 32);
        }
    }
    for (size_t row = 0; row < mode.height / 2; ++row) {
        for (size_t col = 0; col < mode.width / 2; ++col) {
            const size_t index = row * (mode.width / 2) + col;
            assert(frame.i420[area + index] == 90 + row % 13);
            assert(frame.i420[area + area / 4 + index] == 240 - col % 15);
        }
    }
}

}  // namespace

int main() {
    auto backend = createStreamCameraBackend(collect);
    assert(backend);
    void* driver = dlopen("libstreamcamera-compat.so.0", RTLD_NOW | RTLD_NOLOAD);
    assert(driver);
    const auto resources = reinterpret_cast<int (*)()>(dlsym(driver, "pengudroid_fixture_camera_resources"));
    assert(resources && resources() == 0);

    int sockets[2];
    assert(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sockets) == 0);
    // Force frames to traverse many reads/writes; no packet may assume that a
    // syscall consumed the full frame.
    const int buffer = 4096;
    assert(setsockopt(sockets[0], SOL_SOCKET, SO_SNDBUF, &buffer, sizeof(buffer)) == 0);
    bool clean = false;
    std::thread worker([&] { clean = serve(sockets[0], *backend); });
    {
        Client client(sockets[1]);
        const auto modes = client.list();
        assert(modes && modes->size() == 2 && resources() == 0);
        const Mode rear{640, 480, 30, Facing::Rear, 90};
        const Mode front{320, 240, 24, Facing::Front, 270};
        assert(modes->at(0) == rear && modes->at(1) == front);
        assert(!client.start({640, 480, 60, Facing::Rear, 90}));
        assert(resources() == 0);
        assert(client.start(rear));
        assert(!client.start(front));
        int64_t previous = 0;
        for (int i = 0; i < 3; ++i) {
            const auto frame = client.nextFrame(rear, 300ms);
            assert(frame && frame->timestampNs > previous);
            verifyFrame(rear, *frame);
            previous = frame->timestampNs;
        }
        client.stop(rear);
        assert(resources() == 0 && !client.nextFrame(rear, 300ms));
        assert(client.start(front));
        const auto frame = client.nextFrame(front, 300ms);
        assert(frame);
        verifyFrame(front, *frame);
        // Discovery traffic must not extend an existing capture grant's idle window.
        const auto deadline = std::chrono::steady_clock::now() + 3s;
        while (resources() && std::chrono::steady_clock::now() < deadline) {
            assert(client.list());
            std::this_thread::sleep_for(100ms);
        }
        assert(resources() == 0 && !client.nextFrame(front, 300ms));
        assert(client.start(front));
        // Closing the guest endpoint without sending Stop must stop acquisition.
    }
    worker.join();
    assert(clean && resources() == 0);

    // The second session read once, then let the synthetic camera run
    // into the single-slot mailbox until the inactivity timeout.
    assert(windows.size() >= 3);
    unsigned reads = 0, replaced = 0;
    for (const auto& w : windows) {
        reads += w.reads;
        replaced += w.replaced;
        assert(w.failed == 0);
    }
    assert(reads == 4 && replaced > 0);
    assert(createStreamCameraBackend()); // unprofiled path still supported

    // Foreground grant revocation must stop the sensor even if the guest
    // keeps its camera device and a duplicate socket open indefinitely.
    assert(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sockets) == 0);
    const int revoker = dup(sockets[0]);
    const int guestDup = dup(sockets[1]);
    assert(revoker >= 0 && guestDup >= 0);
    std::thread revoked([&] { clean = serve(sockets[0], *backend); });
    {
        Client client(sockets[1]);
        const auto modes = client.list();
        assert(modes && client.start(modes->at(0)) && resources() > 0);
        assert(shutdown(revoker, SHUT_RDWR) == 0);
        close(revoker);
        revoked.join();
        assert(resources() == 0 && !client.nextFrame(modes->at(0), 300ms));
    }
    close(guestDup);

    assert(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sockets) == 0);
    // Match the Java guest: foreground loss before the very first START,
    // a denied background request, and another loss with a live sensor.
    Foreground foreground;
    assert(foreground.valid());
    std::thread resumable([&] { clean = serve(sockets[0], *backend, &foreground); });
    {
        Client client(sockets[1]);
        const auto modes = client.list();
        assert(modes && modes->size() == 2);
        const auto check = [&] {
            // PhotoOutput checks the active grant again after JPEG encoding.
            const uint32_t request[] = {0x31434450, 12, 0};
            uint32_t response[3];
            assert(write(sockets[1], request, sizeof(request)) == sizeof(request));
            assert(recv(sockets[1], response, sizeof(response), MSG_WAITALL) == sizeof(response));
            assert(response[0] == request[0] && response[2] == 0);
            return response[1];
        };
        const Mode front = modes->at(1), rear = modes->at(0);
        assert(foreground.set(false) && foreground.set(true));
        assert(client.start(front) && client.nextFrame(front, 500ms));
        assert(check() == 6);
        assert(foreground.set(false));
        // No guest command should be needed to release the sensor.
        const auto deadline = std::chrono::steady_clock::now() + 1s;
        while (resources() && std::chrono::steady_clock::now() < deadline)
            std::this_thread::sleep_for(5ms);
        assert(resources() == 0 && check() == 11);
        assert(!client.nextFrame(front, 500ms));
        assert(!client.start(rear) && resources() == 0);
        assert(foreground.set(true) && resources() == 0);
        assert(client.start(rear) && client.nextFrame(rear, 500ms));
        // Rapid background/foreground must not revive the previous capture.
        assert(foreground.set(false) && foreground.set(true));
        assert(!client.nextFrame(rear, 500ms) && resources() == 0);
        assert(client.start(front) && client.nextFrame(front, 500ms));
        client.stop(front);
    }
    resumable.join();
    assert(clean && resources() == 0);

    assert(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sockets) == 0);
    // A transient overlay must release the sensor without disconnecting a
    // repeating Camera2 request. Exercise the Java wire protocol directly.
    std::thread focus([&] { clean = serve(sockets[0], *backend, &foreground); });
    const auto command = [&](uint32_t op) {
        const uint32_t request[] = {0x31434450, op, op == 2 ? 20u : 0u, 320, 240, 24, 1, 270};
        const auto length = 12 + request[2];
        assert(write(sockets[1], request, length) == ssize_t(length));
        uint32_t response[3];
        assert(recv(sockets[1], response, sizeof(response), MSG_WAITALL) == sizeof(response));
        assert(response[0] == request[0] && response[2] == 0);
        return response[1];
    };
    assert(command(2) == 6 && resources() > 0);
    assert(foreground.set(false, true));
    const auto until = std::chrono::steady_clock::now() + 1s;
    while (resources() && std::chrono::steady_clock::now() < until)
        std::this_thread::sleep_for(5ms);
    assert(resources() == 0 && command(3) == 13); // NEXT -> FOCUS_PAUSED
    assert(command(14) == 13 && resources() == 0);
    assert(foreground.set(true) && resources() == 0);
    assert(command(14) == 6 && resources() > 0); // RESUME after restoring focus
    assert(command(4) == 6 && resources() == 0);
    assert(foreground.set(false, true) && command(2) == 13); // raced START
    assert(foreground.set(true) && command(14) == 6);
    assert(foreground.set(false, true) && command(3) == 13);
    assert(foreground.set(false) && foreground.set(true)); // hidden, then visible
    assert(command(14) == 11 && resources() == 0);
    assert(command(2) == 6 && foreground.set(false, true));
    assert(command(3) == 13 && command(4) == 6); // cancelled while paused
    assert(foreground.set(true) && command(14) == 11 && resources() == 0);
    close(sockets[1]);
    focus.join();
    assert(clean && resources() == 0);

    assert(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sockets) == 0);
    std::thread malformed([&] { clean = serve(sockets[0], *backend); });
    // Wrong magic; a public or malformed peer cannot start a camera.
    const char garbage[12] = {};
    assert(write(sockets[1], garbage, sizeof(garbage)) == sizeof(garbage));
    close(sockets[1]);
    malformed.join();
    assert(!clean && resources() == 0);
    dlclose(driver);
    std::puts("StreamCamera bridge: discovery, I420 bytes, suspend/resume, teardown (stop/idle/EOF/revoke), malformed packet passed");
}
