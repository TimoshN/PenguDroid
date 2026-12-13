// SPDX-License-Identifier: Apache-2.0

#pragma once

#include "camera_device.h"

#include <aidl/android/hardware/camera/device/Stream.h>
#include <aidl/android/hardware/common/NativeHandle.h>

#include <cstddef>
#include <cstdlib>

namespace pengudroid::camera::detail {

namespace device = aidl::android::hardware::camera::device;
namespace graphics = aidl::android::hardware::graphics::common;

constexpr int32_t kMaxJpegBytes = 8 * 1024 * 1024;
constexpr int32_t kMaxRequests = 4;
constexpr int32_t kJpegFooterSize = 8;

struct Settings {
    uint8_t intent = 1;
    uint8_t jpegQuality = 90;
    int32_t jpegOrientation = 0;
};

device::CameraMetadata characteristics(const CameraMode& mode);
device::CameraMetadata defaultSettings(device::RequestTemplate type);
device::CameraMetadata captureMetadata(const Settings& settings, int64_t timestampNs);
std::optional<Settings> readSettings(const device::CameraMetadata& metadata);

struct JpegImage {
    std::unique_ptr<uint8_t, decltype(&std::free)> data{nullptr, std::free};
    std::size_t size = 0;
};

std::optional<JpegImage> encodeJpeg(const CameraFrame& frame, int width, int height,
                                    const Settings& settings);

// The importer validates gralloc dimensions/format before exposing writable
// pixels. The cached object owns its imported handle independently of Binder.
class OutputBuffer {
public:
    virtual ~OutputBuffer() = default;
    virtual bool write(const CameraFrame& frame, const Settings& settings,
                       ndk::ScopedFileDescriptor* releaseFence) = 0;
};

std::shared_ptr<OutputBuffer> importBuffer(
        const device::Stream& stream, const aidl::android::hardware::common::NativeHandle& handle);

}  // namespace pengudroid::camera::detail
