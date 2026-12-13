// SPDX-License-Identifier: Apache-2.0

#include "camera_device_internal.h"

#include <system/camera_metadata.h>

#include <initializer_list>
#include <memory>

namespace pengudroid::camera::detail {
namespace {

using device::CameraMetadata;
using device::RequestTemplate;

class MetadataBuilder {
public:
    template <class T>
    void add(uint32_t tag, std::initializer_list<T> data) {
        const T empty{};
        if (!metadata_ || add_camera_metadata_entry(metadata_.get(), tag,
                                                    data.size() ? data.begin() : &empty, data.size())) {
            ok_ = false;
        }
    }

    CameraMetadata finish() {
        CameraMetadata result;
        if (ok_ && metadata_ && !sort_camera_metadata(metadata_.get())) {
            result.metadata.resize(get_camera_metadata_compact_size(metadata_.get()), 0);
            if (!copy_camera_metadata(result.metadata.data(), result.metadata.size(),
                                      metadata_.get())) {
                result.metadata.clear();
            }
        }
        return result;
    }

private:
    std::unique_ptr<camera_metadata_t, decltype(&free_camera_metadata)> metadata_{
            allocate_camera_metadata(48, 2048), free_camera_metadata};
    bool ok_ = true;
};

void addSettings(MetadataBuilder& builder, const Settings& settings) {
    builder.add<uint8_t>(ANDROID_CONTROL_CAPTURE_INTENT, {settings.intent});
    builder.add<uint8_t>(ANDROID_JPEG_QUALITY, {settings.jpegQuality});
    builder.add<int32_t>(ANDROID_JPEG_ORIENTATION, {settings.jpegOrientation});
}

}  // namespace

CameraMetadata characteristics(const CameraMode& mode) {
    const auto yuv = static_cast<int32_t>(graphics::PixelFormat::YCBCR_420_888);
    const auto jpeg = static_cast<int32_t>(graphics::PixelFormat::BLOB);
    const int64_t frameNs = 1'000'000'000LL / mode.fps;
    MetadataBuilder b;
    b.add<uint8_t>(ANDROID_LENS_FACING, {static_cast<uint8_t>(
            mode.facing == Facing::Front ? ANDROID_LENS_FACING_FRONT : ANDROID_LENS_FACING_BACK)});
    b.add<int32_t>(ANDROID_SENSOR_ORIENTATION, {mode.sensorOrientation});
    b.add<int32_t>(ANDROID_SENSOR_INFO_PIXEL_ARRAY_SIZE, {mode.width, mode.height});
    b.add<int32_t>(ANDROID_SENSOR_INFO_ACTIVE_ARRAY_SIZE, {0, 0, mode.width, mode.height});
    b.add<uint8_t>(ANDROID_SENSOR_INFO_TIMESTAMP_SOURCE, {ANDROID_SENSOR_INFO_TIMESTAMP_SOURCE_UNKNOWN});
    b.add<uint8_t>(ANDROID_INFO_SUPPORTED_HARDWARE_LEVEL, {ANDROID_INFO_SUPPORTED_HARDWARE_LEVEL_LIMITED});
    b.add<uint8_t>(ANDROID_FLASH_INFO_AVAILABLE, {0});
    b.add<int32_t>(ANDROID_REQUEST_MAX_NUM_OUTPUT_STREAMS, {0, 1, 1});
    b.add<int32_t>(ANDROID_REQUEST_MAX_NUM_INPUT_STREAMS, {0});
    b.add<int32_t>(ANDROID_REQUEST_PARTIAL_RESULT_COUNT, {1});
    b.add<uint8_t>(ANDROID_REQUEST_PIPELINE_MAX_DEPTH, {kMaxRequests});
    // A CPU YUV/JPEG-only device must not claim BACKWARD_COMPATIBLE,
    // manual sensor control, or other capabilities implemented by neither side.
    b.add<uint8_t>(ANDROID_REQUEST_AVAILABLE_CAPABILITIES, {});
    b.add<int32_t>(ANDROID_SCALER_AVAILABLE_STREAM_CONFIGURATIONS,
                   {yuv, mode.width, mode.height, ANDROID_SCALER_AVAILABLE_STREAM_CONFIGURATIONS_OUTPUT,
                    jpeg, mode.width, mode.height, ANDROID_SCALER_AVAILABLE_STREAM_CONFIGURATIONS_OUTPUT});
    b.add<int64_t>(ANDROID_SCALER_AVAILABLE_MIN_FRAME_DURATIONS,
                   {yuv, mode.width, mode.height, frameNs, jpeg, mode.width, mode.height, frameNs});
    // A software JPEG can take longer than the source frame period.
    b.add<int64_t>(ANDROID_SCALER_AVAILABLE_STALL_DURATIONS,
                   {yuv, mode.width, mode.height, 0, jpeg, mode.width, mode.height, 250'000'000});
    b.add<int32_t>(ANDROID_JPEG_MAX_SIZE, {kMaxJpegBytes});
    b.add<int32_t>(ANDROID_JPEG_AVAILABLE_THUMBNAIL_SIZES, {0, 0});
    b.add<int32_t>(ANDROID_REQUEST_AVAILABLE_REQUEST_KEYS,
                   {ANDROID_CONTROL_CAPTURE_INTENT, ANDROID_JPEG_QUALITY, ANDROID_JPEG_ORIENTATION});
    b.add<int32_t>(ANDROID_REQUEST_AVAILABLE_RESULT_KEYS,
                   {ANDROID_CONTROL_CAPTURE_INTENT, ANDROID_JPEG_QUALITY, ANDROID_JPEG_ORIENTATION,
                    ANDROID_SENSOR_TIMESTAMP, ANDROID_REQUEST_PIPELINE_DEPTH});
    b.add<int32_t>(ANDROID_REQUEST_AVAILABLE_CHARACTERISTICS_KEYS,
                   {ANDROID_LENS_FACING, ANDROID_SENSOR_ORIENTATION, ANDROID_SENSOR_INFO_PIXEL_ARRAY_SIZE,
                    ANDROID_SENSOR_INFO_ACTIVE_ARRAY_SIZE, ANDROID_SENSOR_INFO_TIMESTAMP_SOURCE,
                    ANDROID_INFO_SUPPORTED_HARDWARE_LEVEL, ANDROID_FLASH_INFO_AVAILABLE,
                    ANDROID_REQUEST_MAX_NUM_OUTPUT_STREAMS, ANDROID_REQUEST_MAX_NUM_INPUT_STREAMS,
                    ANDROID_REQUEST_PARTIAL_RESULT_COUNT, ANDROID_REQUEST_PIPELINE_MAX_DEPTH,
                    ANDROID_REQUEST_AVAILABLE_CAPABILITIES, ANDROID_SCALER_AVAILABLE_STREAM_CONFIGURATIONS,
                    ANDROID_SCALER_AVAILABLE_MIN_FRAME_DURATIONS, ANDROID_SCALER_AVAILABLE_STALL_DURATIONS,
                    ANDROID_JPEG_AVAILABLE_THUMBNAIL_SIZES, ANDROID_JPEG_MAX_SIZE,
                    ANDROID_REQUEST_AVAILABLE_REQUEST_KEYS, ANDROID_REQUEST_AVAILABLE_RESULT_KEYS,
                    ANDROID_REQUEST_AVAILABLE_CHARACTERISTICS_KEYS});
    return b.finish();
}

CameraMetadata defaultSettings(RequestTemplate type) {
    Settings settings;
    switch (type) {
        case RequestTemplate::PREVIEW:
            settings.intent = ANDROID_CONTROL_CAPTURE_INTENT_PREVIEW;
            break;
        case RequestTemplate::STILL_CAPTURE:
            settings.intent = ANDROID_CONTROL_CAPTURE_INTENT_STILL_CAPTURE;
            break;
        case RequestTemplate::VIDEO_RECORD:
            settings.intent = ANDROID_CONTROL_CAPTURE_INTENT_VIDEO_RECORD;
            break;
        case RequestTemplate::VIDEO_SNAPSHOT:
            settings.intent = ANDROID_CONTROL_CAPTURE_INTENT_VIDEO_SNAPSHOT;
            break;
        default:
            return {};
    }
    MetadataBuilder b;
    addSettings(b, settings);
    return b.finish();
}

CameraMetadata captureMetadata(const Settings& settings, int64_t timestampNs) {
    MetadataBuilder b;
    addSettings(b, settings);
    b.add<int64_t>(ANDROID_SENSOR_TIMESTAMP, {timestampNs});
    b.add<uint8_t>(ANDROID_REQUEST_PIPELINE_DEPTH, {1});
    return b.finish();
}

std::optional<Settings> readSettings(const CameraMetadata& metadata) {
    if (metadata.metadata.empty() || metadata.metadata.size() > 64 * 1024) {
        return std::nullopt;
    }
    const size_t size = metadata.metadata.size();
    const auto* raw = reinterpret_cast<const camera_metadata_t*>(metadata.metadata.data());
    if (validate_camera_metadata_structure(raw, &size) != 0 || get_camera_metadata_size(raw) != size) {
        return std::nullopt;
    }

    Settings result;
    camera_metadata_ro_entry_t entry{};
    if (!find_camera_metadata_ro_entry(raw, ANDROID_CONTROL_CAPTURE_INTENT, &entry)) {
        if (entry.type != TYPE_BYTE || entry.count != 1) return std::nullopt;
        result.intent = entry.data.u8[0];
    }
    if (!find_camera_metadata_ro_entry(raw, ANDROID_JPEG_QUALITY, &entry)) {
        if (entry.type != TYPE_BYTE || entry.count != 1 || entry.data.u8[0] < 1 ||
            entry.data.u8[0] > 100) return std::nullopt;
        result.jpegQuality = entry.data.u8[0];
    }
    if (!find_camera_metadata_ro_entry(raw, ANDROID_JPEG_ORIENTATION, &entry)) {
        if (entry.type != TYPE_INT32 || entry.count != 1 || entry.data.i32[0] < 0 ||
            entry.data.i32[0] > 270 || entry.data.i32[0] % 90 != 0) return std::nullopt;
        result.jpegOrientation = entry.data.i32[0];
    }
    return result;
}

}  // namespace pengudroid::camera::detail
