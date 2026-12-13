// SPDX-License-Identifier: Apache-2.0

#pragma once

#include <cstdint>

namespace pengudroid::camera::bridge::compat {

// The C ABI subset used by the Aurora photo picker (StreamCamera 1.6+).
struct Manager;
struct Info;
struct Capabilities;
struct Camera;
struct Listener;
struct Buffer;
struct Yuv;
struct CameraInfo { const char *id, *name, *provider; int facing, angle; const char *metadata; };
struct CaptureMode { unsigned width, height, fps; };
struct YuvData {
    const uint8_t *y, *cb, *cr;
    uint16_t yStride, cStride, step, width, height;
    uint64_t timestamp;
};
struct Callbacks {
    void (*frame)(Buffer*, void*);
    void (*error)(const char*, void*);
    void (*parameterChanged)(int, const char*, void*);
};

constexpr int kFront = 1;
constexpr int kRear = 2;

}  // namespace pengudroid::camera::bridge::compat
