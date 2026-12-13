// SPDX-License-Identifier: Apache-2.0

#include "camera_streamcamera.h"

#include "camera_device.h"
#include "camera_provider.h"
#include "streamcamera/bridge.h"

#include <utility>

namespace pengudroid::camera {
namespace {

CameraMode toMode(const bridge::Mode& mode) {
    return {static_cast<int32_t>(mode.width), static_cast<int32_t>(mode.height),
            static_cast<int32_t>(mode.fps),
            mode.facing == bridge::Facing::Front ? Facing::Front : Facing::Rear,
            static_cast<int32_t>(mode.orientation)};
}

class StreamCameraSource final : public FrameSource {
public:
    StreamCameraSource(std::shared_ptr<bridge::Client> client, bridge::Mode mode)
        : client_(std::move(client)), mode_(mode) {}

    bool start(const CameraMode& mode) override {
        const auto expected = toMode(mode_);
        if (mode.width != expected.width || mode.height != expected.height || mode.fps != expected.fps ||
            mode.facing != expected.facing || mode.sensorOrientation != expected.sensorOrientation) {
            return false;
        }
        return client_->start(mode_);
    }

    std::optional<CameraFrame> nextFrame(std::chrono::milliseconds timeout) override {
        auto frame = client_->nextFrame(mode_, timeout);
        if (!frame) return std::nullopt;
        return CameraFrame{frame->timestampNs, std::move(frame->i420)};
    }

    void stop() override { client_->stop(mode_); }

private:
    const std::shared_ptr<bridge::Client> client_;
    const bridge::Mode mode_;
};

}  // namespace

std::shared_ptr<aidl::android::hardware::camera::provider::ICameraProvider>
createStreamCameraProvider(int connectedFd) {
    auto link = std::make_shared<bridge::Client>(connectedFd);
    const auto inventory = link->list();
    if (!inventory || inventory->empty()) return nullptr;
    std::vector<BuiltInCamera> cameras;
    for (const auto& mode : *inventory) {
        auto device = createCameraDevice(toMode(mode), std::make_unique<StreamCameraSource>(link, mode));
        if (!device) return nullptr;
        const uint32_t id = mode.facing == bridge::Facing::Front ? 1 : 0;
        cameras.push_back({id, std::move(device)});
    }
    return createCameraProvider(std::move(cameras));
}

}  // namespace pengudroid::camera
