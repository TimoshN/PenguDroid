// SPDX-License-Identifier: Apache-2.0

#pragma once

#include <aidl/android/hardware/camera/device/ICameraDevice.h>

#include <chrono>
#include <cstdint>
#include <memory>
#include <optional>
#include <vector>

namespace pengudroid::camera {

enum class Facing { Rear, Front };

struct CameraMode {
    int32_t width;
    int32_t height;
    int32_t fps;
    Facing facing;
    int32_t sensorOrientation;
};

struct CameraFrame {
    // Capture clock in nanoseconds, strictly increasing within a session.
    int64_t timestampNs;
    // Tightly packed, unrotated BT.601 limited-range Y, U, V; 4:2:0.
    std::vector<uint8_t> i420;
};

// Owned by the device; these methods run only on its capture worker. The
// source must enforce host permission, observe the read timeout, and not retain
// access after stop(). A failed start must leave the source stopped.
class FrameSource {
public:
    virtual ~FrameSource() = default;
    virtual bool start(const CameraMode& mode) = 0;
    virtual std::optional<CameraFrame> nextFrame(std::chrono::milliseconds timeout) = 0;
    virtual void stop() = 0;
};

// One fixed mode with at most one YUV and one JPEG output. This experimental
// device does not advertise BACKWARD_COMPATIBLE (no private/opaque stream).
std::shared_ptr<aidl::android::hardware::camera::device::ICameraDevice>
createCameraDevice(CameraMode mode, std::unique_ptr<FrameSource> source);

}  // namespace pengudroid::camera
