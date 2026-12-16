// SPDX-License-Identifier: Apache-2.0

#include "bridge.h"
#include "compat.h"

#include <algorithm>
#include <condition_variable>
#include <cstring>
#include <dlfcn.h>
#include <string>
#include <utility>

namespace pengudroid::camera::bridge {
namespace {

using namespace compat;

struct Api {
    // The device stack can retain process-global StreamCamera driver state.
    void* library = dlopen("libstreamcamera-compat.so.0", RTLD_NOW | RTLD_LOCAL | RTLD_NODELETE);
    ~Api() { if (library) dlclose(library); }

    Manager* (*sc_camera_manager_get)();
    int (*sc_camera_manager_get_number_of_cameras)(Manager*);
    Info* (*sc_camera_manager_get_camera_info)(Manager*, int);
    bool (*sc_camera_info_get_data)(Info*, CameraInfo*);
    void (*sc_camera_info_unref)(Info*);
    Capabilities* (*sc_camera_manager_query_capabilities)(Manager*, const char*);
    size_t (*sc_camera_capability_list_size)(Capabilities*);
    bool (*sc_camera_capability_list_item)(Capabilities*, unsigned, CaptureMode*);
    void (*sc_camera_capability_list_unref)(Capabilities*);
    Camera* (*sc_camera_manager_open_camera)(Manager*, const char*);
    Listener* (*sc_camera_listener_alloc)(const Callbacks*, void*);
    void (*sc_camera_listener_free)(Listener*);
    void (*sc_camera_set_listener)(Camera*, Listener*);
    bool (*sc_camera_start_capture)(Camera*, CaptureMode*);
    bool (*sc_camera_stop_capture)(Camera*);
    void (*sc_camera_unref)(Camera*);
    Yuv* (*sc_graphic_buffer_map_ycbcr)(Buffer*);
    void (*sc_graphic_buffer_unref)(Buffer*);
    void (*sc_ycbcr_frame_get_data)(Yuv*, YuvData*);
    void (*sc_ycbcr_frame_unref)(Yuv*);

    bool load() {
        if (!library) return false;
#define LOAD(member) \
        member = reinterpret_cast<decltype(member)>(dlsym(library, #member)); \
        if (!member) return false
        LOAD(sc_camera_manager_get);
        LOAD(sc_camera_manager_get_number_of_cameras);
        LOAD(sc_camera_manager_get_camera_info);
        LOAD(sc_camera_info_get_data);
        LOAD(sc_camera_info_unref);
        LOAD(sc_camera_manager_query_capabilities);
        LOAD(sc_camera_capability_list_size);
        LOAD(sc_camera_capability_list_item);
        LOAD(sc_camera_capability_list_unref);
        LOAD(sc_camera_manager_open_camera);
        LOAD(sc_camera_listener_alloc);
        LOAD(sc_camera_listener_free);
        LOAD(sc_camera_set_listener);
        LOAD(sc_camera_start_capture);
        LOAD(sc_camera_stop_capture);
        LOAD(sc_camera_unref);
        LOAD(sc_graphic_buffer_map_ycbcr);
        LOAD(sc_graphic_buffer_unref);
        LOAD(sc_ycbcr_frame_get_data);
        LOAD(sc_ycbcr_frame_unref);
#undef LOAD
        return true;
    }
};

struct Device {
    Mode mode;
    std::string id;
};

std::vector<Device> discover(const Api& api, Manager* manager) {
    std::vector<Device> devices;
    const int count = api.sc_camera_manager_get_number_of_cameras(manager);
    for (int i = 0; i < std::min(count, 64); ++i) {
        auto* info = api.sc_camera_manager_get_camera_info(manager, i);
        if (!info) continue;
        CameraInfo data{};
        std::string id;
        Facing facing = Facing::Rear;
        uint32_t orientation = 0;
        // In particular, never advertise the screen capture pseudo-camera.
        if (api.sc_camera_info_get_data(info, &data) && data.id &&
            (data.facing == kFront || data.facing == kRear)) {
            id = data.id;
            facing = data.facing == kFront ? Facing::Front : Facing::Rear;
            orientation = static_cast<uint32_t>((data.angle % 360 + 360) % 360);
        }
        api.sc_camera_info_unref(info);
        if (id.empty() || std::any_of(devices.begin(), devices.end(), [facing](const auto& device) {
                return device.mode.facing == facing;
            })) continue;
        auto* modes = api.sc_camera_manager_query_capabilities(manager, id.c_str());
        if (!modes) continue;
        Mode selected{};
        uint32_t best = 0;
        const auto size = std::min(api.sc_camera_capability_list_size(modes), size_t{1024});
        for (size_t j = 0; j < size; ++j) {
            CaptureMode candidate{};
            if (!api.sc_camera_capability_list_item(modes, j, &candidate)) continue;
            Mode mode{candidate.width, candidate.height, candidate.fps, facing, orientation};
            if (!validMode(mode)) continue;
            // Prefer VGA and then 30 fps for the CPU-mapped bridge.
            uint32_t score = mode.width * mode.height * 64 + std::min(mode.fps, 30u);
            if (mode.width == 640 && mode.height == 480) score += 1280 * 960 * 64;
            if (score > best || (score == best && mode.fps < selected.fps)) {
                selected = mode;
                best = score;
            }
        }
        api.sc_camera_capability_list_unref(modes);
        if (best) devices.push_back({selected, std::move(id)});
    }
    std::sort(devices.begin(), devices.end(), [](const auto& a, const auto& b) {
        return a.mode.facing < b.mode.facing;
    });
    return devices;
}

std::optional<Frame> packFrame(const Mode& mode, const YuvData& data, int64_t timestamp) {
    const size_t width = mode.width, height = mode.height;
    if (!data.y || !data.cb || !data.cr || data.width != width || data.height != height ||
        data.yStride < width || (data.step != 1 && data.step != 2) ||
        data.cStride <= (width / 2 - 1) * data.step) return std::nullopt;

    Frame result{timestamp, std::vector<uint8_t>(frameBytes(mode))};
    auto* y = result.i420.data();
    auto* cb = y + width * height;
    auto* cr = cb + width * height / 4;
    for (size_t row = 0; row < height; ++row) {
        std::memcpy(y + row * width, data.y + row * data.yStride, width);
    }
    for (size_t row = 0; row < height / 2; ++row) {
        const auto* u = data.cb + row * data.cStride;
        const auto* v = data.cr + row * data.cStride;
        if (data.step == 1) {
            std::memcpy(cb + row * width / 2, u, width / 2);
            std::memcpy(cr + row * width / 2, v, width / 2);
        } else {
            for (size_t col = 0; col < width / 2; ++col) {
                cb[row * width / 2 + col] = u[col * data.step];
                cr[row * width / 2 + col] = v[col * data.step];
            }
        }
    }
    return result;
}

int64_t monotonicNs() {
    return std::chrono::duration_cast<std::chrono::nanoseconds>(
            std::chrono::steady_clock::now().time_since_epoch()).count();
}

class StreamCamera final : public Backend {
public:
    StreamCamera(std::unique_ptr<Api> api, Manager* manager, CameraSink sink)
        : api_(std::move(api)), manager_(manager), devices_(discover(*api_, manager_)), sink_(sink) {}
    ~StreamCamera() override { stop(); }

    std::vector<Mode> modes() const override {
        std::vector<Mode> list;
        for (const auto& device : devices_) list.push_back(device.mode);
        return list;
    }

    bool start(const Mode& mode) override {
        if (camera_) return false;
        const auto device = std::find_if(devices_.begin(), devices_.end(), [&mode](const auto& d) {
            return mode == d.mode;
        });
        if (device == devices_.end()) return false;
        camera_ = api_->sc_camera_manager_open_camera(manager_, device->id.c_str());
        if (!camera_) return false;
        static const Callbacks callbacks{onFrame, onError, nullptr};
        listener_ = api_->sc_camera_listener_alloc(&callbacks, this);
        if (!listener_) {
            stop();
            return false;
        }
        {
            std::lock_guard lock(mutex_);
            active_ = mode;
            if (sink_) {
                window_ = {};
                window_.startNs = monotonicNs();
                lastCallbackNs_ = 0;
            }
            ++generation_;
        }
        api_->sc_camera_set_listener(camera_, listener_);
        CaptureMode backendMode{mode.width, mode.height, mode.fps};
        started_ = api_->sc_camera_start_capture(camera_, &backendMode);
        if (!started_) stop();
        return started_;
    }

    Read read(Frame& frame, std::chrono::milliseconds timeout) override {
        const auto start = sink_ ? monotonicNs() : 0;
        std::unique_lock lock(mutex_);
        ready_.wait_for(lock, timeout, [this] { return latest_ || error_ || !active_; });
        if (error_ || !active_) return Read::Error;
        if (!latest_) return Read::Timeout;
        frame = std::move(*latest_);
        latest_.reset();
        if (sink_) {
            const auto now = monotonicNs();
            ++window_.reads;
            window_.waitNs += now - start;
            if (now - window_.startNs >= 2'000'000'000) {
                window_.endNs = now;
                const auto snapshot = window_;
                const auto mode = *active_;
                window_ = {};
                window_.startNs = now;
                lock.unlock();
                sink_(mode, snapshot, false);
            }
        }
        return Read::Ready;
    }

    void stop() override {
        std::optional<Mode> report;
        CameraWindow snapshot;
        {
            std::lock_guard lock(mutex_);
            if (sink_ && active_) {
                report = active_;
                snapshot = window_;
                snapshot.endNs = monotonicNs();
            }
            active_.reset();
            latest_.reset();
            error_ = false;
            ready_.notify_all();
        }
        // Do not hold the mailbox mutex while StreamCamera drains callbacks.
        if (camera_) {
            if (started_) api_->sc_camera_stop_capture(camera_);
            api_->sc_camera_set_listener(camera_, nullptr);
            api_->sc_camera_unref(camera_);
            camera_ = nullptr;
        }
        if (listener_) {
            api_->sc_camera_listener_free(listener_);
            listener_ = nullptr;
        }
        started_ = false;
        if (report) sink_(*report, snapshot, true);
    }

private:
    static void onFrame(Buffer* buffer, void* context) {
        if (!buffer) return;
        auto& self = *static_cast<StreamCamera*>(context);
        // Stamp with host monotonic time on delivery. The vendor timestamp's
        // epoch/units aren't part of this transport's contract.
        const auto timestamp = monotonicNs();
        std::optional<Mode> mode;
        uint64_t generation;
        {
            std::lock_guard lock(self.mutex_);
            mode = self.active_;
            generation = self.generation_;
            if (mode && self.sink_) {
                ++self.window_.callbacks;
                if (self.lastCallbackNs_)
                    self.window_.maxGapNs = std::max(self.window_.maxGapNs, timestamp - self.lastCallbackNs_);
                self.lastCallbackNs_ = std::max(self.lastCallbackNs_, timestamp);
            }
        }
        std::optional<Frame> result;
        if (mode) {
            if (auto* yuv = self.api_->sc_graphic_buffer_map_ycbcr(buffer)) {
                YuvData data{};
                self.api_->sc_ycbcr_frame_get_data(yuv, &data);
                result = packFrame(*mode, data, timestamp);
                self.api_->sc_ycbcr_frame_unref(yuv);
            }
        }
        // Never hold driver buffers while the guest waits or suffers backpressure.
        self.api_->sc_graphic_buffer_unref(buffer);
        if (result || self.sink_) {
            std::lock_guard lock(self.mutex_);
            if (!self.active_ || self.generation_ != generation || self.error_) return;
            if (self.sink_) {
                if (!result) {
                    ++self.window_.failed;
                    return;
                }
                ++self.window_.packed;
                self.window_.packNs += monotonicNs() - timestamp;
                if (self.latest_ || self.newestTimestampNs_ >= timestamp) ++self.window_.replaced;
            }
            if (self.newestTimestampNs_ < timestamp) {
                self.newestTimestampNs_ = timestamp;
                self.latest_ = std::move(result);
                self.ready_.notify_one();
            }
        }
    }

    static void onError(const char*, void* context) {
        auto& self = *static_cast<StreamCamera*>(context);
        std::lock_guard lock(self.mutex_);
        if (self.active_) {
            self.error_ = true;
            self.latest_.reset();
            self.ready_.notify_one();
        }
    }

    const std::unique_ptr<Api> api_;
    Manager* const manager_;
    const std::vector<Device> devices_;
    const CameraSink sink_;
    CameraWindow window_;
    int64_t lastCallbackNs_ = 0;
    Camera* camera_ = nullptr;
    Listener* listener_ = nullptr;
    bool started_ = false;
    std::mutex mutex_;
    std::condition_variable ready_;
    std::optional<Mode> active_;
    std::optional<Frame> latest_;
    uint64_t generation_ = 0;
    int64_t newestTimestampNs_ = 0;
    bool error_ = false;
};

}  // namespace

std::unique_ptr<Backend> createStreamCameraBackend(CameraSink sink) {
    auto api = std::make_unique<Api>();
    if (!api->load()) return nullptr;
    auto* manager = api->sc_camera_manager_get();
    if (!manager) return nullptr;
    return std::make_unique<StreamCamera>(std::move(api), manager, sink);
}

}  // namespace pengudroid::camera::bridge
