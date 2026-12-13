// SPDX-License-Identifier: Apache-2.0

#pragma once

#include <aidl/android/hardware/camera/device/ICameraDevice.h>
#include <aidl/android/hardware/camera/provider/ICameraProvider.h>

#include <cstdint>
#include <memory>
#include <vector>

namespace pengudroid::camera {

struct BuiltInCamera {
    // Stable Camera2 ID; reserve 0 for the main rear camera, 1 for the main front camera.
    uint32_t id;
    std::shared_ptr<aidl::android::hardware::camera::device::ICameraDevice> device;
};

// Wrap already-implemented devices without opening or powering on the camera.
// Pass fixed front/rear devices only. Their characteristics must not contain
// vendor tags or advertise flash; no concurrent streams are advertised.
// An empty inventory is valid. Returns nullptr for duplicate IDs,
// missing binders, or an invalid/unavailable device interface version.
std::shared_ptr<aidl::android::hardware::camera::provider::ICameraProvider>
createCameraProvider(std::vector<BuiltInCamera> cameras);

}  // namespace pengudroid::camera
