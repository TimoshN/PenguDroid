// SPDX-License-Identifier: Apache-2.0

#include "compat.h"

#include <atomic>
#include <chrono>
#include <cstring>
#include <exception>
#include <thread>
#include <utility>
#include <vector>

// Test-only substitute for libstreamcamera-compat.so.0. Uses its actual C ABI,
// padded NV12 buffers, and real asynchronous callbacks.
namespace pengudroid::camera::bridge::compat {

struct Manager {};
struct Info { int index; };
struct Capabilities { std::vector<CaptureMode> modes; };
struct Listener { Callbacks callbacks; void* context; };
struct Camera {
    Listener* listener = nullptr;
    std::atomic_bool running{false};
    std::thread worker;
};
struct Buffer {
    CaptureMode mode;
    uint16_t yStride, cStride;
    std::vector<uint8_t> y, uv;
};
struct Yuv { Buffer* buffer; };

namespace {

using namespace std::chrono_literals;
std::atomic_int opened{0}, capture{0}, owned{0}, maps{0};
constexpr const char* kIds[] = {"screen", "rear", "front"};

}  // namespace

extern "C" {

Manager* sc_camera_manager_get() {
    static Manager manager;
    return &manager;
}
int sc_camera_manager_get_number_of_cameras(Manager*) { return 3; }
Info* sc_camera_manager_get_camera_info(Manager*, int i) {
    return i >= 0 && i < 3 ? new Info{i} : nullptr;
}
bool sc_camera_info_get_data(Info* info, CameraInfo* data) {
    const int i = info->index;
    *data = {kIds[i], kIds[i], "fixture", i == 1 ? kRear : (i == 2 ? kFront : 0),
             i == 2 ? -90 : 90, nullptr};
    return true;
}
void sc_camera_info_unref(Info* info) { delete info; }
Capabilities* sc_camera_manager_query_capabilities(Manager*, const char* id) {
    if (!std::strcmp(id, "rear")) {
        return new Capabilities{{{960, 720, 30}, {640, 480, 60}, {640, 480, 30}, {641, 480, 60}}};
    }
    if (!std::strcmp(id, "front")) {
        return new Capabilities{{{320, 240, 24}, {1280, 1280, 30}}};
    }
    return new Capabilities{{{640, 480, 30}}};
}
size_t sc_camera_capability_list_size(Capabilities* list) { return list->modes.size(); }
bool sc_camera_capability_list_item(Capabilities* list, unsigned i, CaptureMode* mode) {
    if (i >= list->modes.size()) return false;
    *mode = list->modes[i];
    return true;
}
void sc_camera_capability_list_unref(Capabilities* list) { delete list; }
Camera* sc_camera_manager_open_camera(Manager*, const char* id) {
    if (!std::strcmp(id, "screen")) std::terminate();
    ++opened;
    return new Camera;
}
Listener* sc_camera_listener_alloc(const Callbacks* callbacks, void* context) {
    return new Listener{*callbacks, context};
}
void sc_camera_listener_free(Listener* listener) { delete listener; }
void sc_camera_set_listener(Camera* camera, Listener* listener) { camera->listener = listener; }

bool sc_camera_start_capture(Camera* camera, CaptureMode* mode) {
    if (!camera->listener || camera->running.exchange(true)) return false;
    ++capture;
    camera->worker = std::thread([camera, m = *mode] {
        while (camera->running) {
            const auto yStride = static_cast<uint16_t>(m.width + 16);
            const auto cStride = static_cast<uint16_t>(m.width + 32);
            auto* buffer = new Buffer{m, yStride, cStride,
                                      std::vector<uint8_t>(yStride * m.height, 0xee),
                                      std::vector<uint8_t>(cStride * m.height / 2, 0xdd)};
            for (size_t y = 0; y < m.height; ++y) {
                for (size_t x = 0; x < m.width; ++x) buffer->y[y * yStride + x] = 16 + y % 64 + x % 32;
            }
            for (size_t y = 0; y < m.height / 2; ++y) {
                for (size_t x = 0; x < m.width / 2; ++x) {
                    buffer->uv[y * cStride + x * 2] = 90 + y % 13;
                    buffer->uv[y * cStride + x * 2 + 1] = 240 - x % 15;
                }
            }
            ++owned;
            const auto* listener = camera->listener;
            listener->callbacks.frame(buffer, listener->context);
            std::this_thread::sleep_for(15ms);
        }
    });
    return true;
}
bool sc_camera_stop_capture(Camera* camera) {
    if (camera->running.exchange(false)) {
        camera->worker.join();
        --capture;
    }
    return true;
}
void sc_camera_unref(Camera* camera) {
    if (camera->running || camera->worker.joinable()) std::terminate();
    delete camera;
    --opened;
}
Yuv* sc_graphic_buffer_map_ycbcr(Buffer* buffer) {
    ++maps;
    return new Yuv{buffer};
}
void sc_graphic_buffer_unref(Buffer* buffer) {
    delete buffer;
    --owned;
}
void sc_ycbcr_frame_get_data(Yuv* yuv, YuvData* data) {
    auto& buffer = *yuv->buffer;
    *data = {buffer.y.data(), buffer.uv.data(), buffer.uv.data() + 1, buffer.yStride,
             buffer.cStride, 2, static_cast<uint16_t>(buffer.mode.width),
             static_cast<uint16_t>(buffer.mode.height), 0};
}
void sc_ycbcr_frame_unref(Yuv* yuv) {
    delete yuv;
    --maps;
}
int pengudroid_fixture_camera_resources() { return opened + capture + owned + maps; }

}  // extern "C"
}  // namespace pengudroid::camera::bridge::compat
