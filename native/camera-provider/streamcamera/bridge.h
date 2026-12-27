// SPDX-License-Identifier: Apache-2.0

#pragma once

#include <atomic>
#include <chrono>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <mutex>
#include <optional>
#include <vector>

namespace pengudroid::camera::bridge {

enum class Facing : uint32_t { Rear, Front };

struct Mode {
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    Facing facing;
    uint32_t orientation;

    bool operator==(const Mode& other) const;
};

bool validMode(const Mode& mode);
std::size_t frameBytes(const Mode& mode);

struct Frame {
    int64_t timestampNs = 0;
    std::vector<uint8_t> i420;
};

// Both ends take ownership of an inherited, connected Unix socketpair fd.
// The fd is the grant: never hand it to an APK or publish a camera listener.
class Client {
public:
    explicit Client(int fd);
    ~Client();
    std::optional<std::vector<Mode>> list();
    bool start(const Mode& mode);
    std::optional<Frame> nextFrame(const Mode& mode, std::chrono::milliseconds timeout);
    void stop(const Mode& mode);

private:
    void disconnect();

    int fd_;
    std::timed_mutex mutex_;
    std::optional<Mode> active_;
};

enum class Read { Ready, Timeout, Error };

class Backend {
public:
    virtual ~Backend() = default;
    virtual std::vector<Mode> modes() const = 0;
    virtual bool start(const Mode& mode) = 0;
    virtual Read read(Frame& frame, std::chrono::milliseconds timeout) = 0;
    virtual void stop() = 0;
};

// Only the host UI can change eligibility. Every focus loss stops the
// physical stream; hiding the page also invalidates logical preview retries.
class Foreground {
public:
    Foreground();
    ~Foreground();
    bool valid() const { return wake_ >= 0; }
    bool set(bool enabled) { return set(enabled, enabled); }
    bool set(bool active, bool visible);

private:
    friend bool serve(int, Backend&, Foreground*);
    const int wake_;
    // High word: visibility epoch. Low word: transition counter and
    // state (0 hidden, 1 active, 2 visible without focus).
    // A socket may exist before the host window has ever been visible.
    // No physical START is eligible until the UI explicitly activates it.
    std::atomic<uint64_t> generation_{0};
};

// One authorized transport, at most one running camera. EOF, bad framing,
// failed writes and inactivity always stop physical acquisition.
bool serve(int fd, Backend& camera, Foreground* foreground = nullptr);

// Optional aggregate counters. No pixels or vendor camera IDs cross this
// boundary. The sink runs on the broker thread, never the driver callback.
struct CameraWindow {
    int64_t startNs = 0, endNs = 0, maxGapNs = 0, packNs = 0, waitNs = 0;
    unsigned callbacks = 0, packed = 0, failed = 0, replaced = 0, reads = 0;
};
using CameraSink = void (*)(const Mode&, const CameraWindow&, bool finalWindow);

// Host (Aurora/Linux) only. No camera is opened by discovery.
std::unique_ptr<Backend> createStreamCameraBackend(CameraSink sink = nullptr);

}  // namespace pengudroid::camera::bridge
