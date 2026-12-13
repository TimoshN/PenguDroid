// SPDX-License-Identifier: Apache-2.0

#include "camera_provider.h"

#include <aidl/android/hardware/camera/common/Status.h>
#include <aidl/android/hardware/camera/provider/BnCameraProvider.h>

#include <algorithm>
#include <cstddef>
#include <limits>
#include <mutex>
#include <string>
#include <utility>

namespace pengudroid::camera {
namespace {

using aidl::android::hardware::camera::common::Status;
using aidl::android::hardware::camera::common::VendorTagSection;
using aidl::android::hardware::camera::device::ICameraDevice;
using aidl::android::hardware::camera::provider::BnCameraProvider;
using aidl::android::hardware::camera::provider::CameraIdAndStreamCombination;
using aidl::android::hardware::camera::provider::ConcurrentCameraIdCombination;
using aidl::android::hardware::camera::provider::ICameraProvider;
using aidl::android::hardware::camera::provider::ICameraProviderCallback;
using ndk::ScopedAStatus;

static_assert(ICameraProvider::version == 3);

ScopedAStatus illegalArgument() {
    return ScopedAStatus::fromServiceSpecificError(static_cast<int32_t>(Status::ILLEGAL_ARGUMENT));
}

struct DeviceEntry {
    std::string name;
    std::shared_ptr<ICameraDevice> device;
};

class CameraProvider final : public BnCameraProvider {
public:
    explicit CameraProvider(std::vector<DeviceEntry> devices) : devices_(std::move(devices)) {}

    ScopedAStatus setCallback(const std::shared_ptr<ICameraProviderCallback>& callback) override {
        if (!callback) {
            return illegalArgument();
        }
        // Replace on cameraserver restart. Built-in devices are already enumerated
        // by getCameraIdList(); there are no hotplug/torch events in this provider.
        auto previous = callback;
        {
            std::lock_guard lock(callbackMutex_);
            callback_.swap(previous);
        }
        return ScopedAStatus::ok();
    }

    ScopedAStatus getVendorTags(std::vector<VendorTagSection>* tags) override {
        tags->clear();
        return ScopedAStatus::ok();
    }

    ScopedAStatus getCameraIdList(std::vector<std::string>* ids) override {
        ids->clear();
        ids->reserve(devices_.size());
        for (const auto& entry : devices_) {
            ids->push_back(entry.name);
        }
        return ScopedAStatus::ok();
    }

    ScopedAStatus getCameraDeviceInterface(const std::string& name,
                                          std::shared_ptr<ICameraDevice>* device) override {
        for (const auto& entry : devices_) {
            if (entry.name == name) {
                *device = entry.device;
                return ScopedAStatus::ok();
            }
        }
        device->reset();
        return illegalArgument();
    }

    ScopedAStatus notifyDeviceStateChange(int64_t) override {
        // These are independent cameras; there is no fold-dependent camera routing.
        return ScopedAStatus::ok();
    }

    ScopedAStatus getConcurrentCameraIds(std::vector<ConcurrentCameraIdCombination>* ids) override {
        ids->clear();
        return ScopedAStatus::ok();
    }

    ScopedAStatus isConcurrentStreamCombinationSupported(
            const std::vector<CameraIdAndStreamCombination>&, bool* supported) override {
        *supported = false;
        return ScopedAStatus::ok();
    }

private:
    const std::vector<DeviceEntry> devices_;
    std::mutex callbackMutex_;
    std::shared_ptr<ICameraProviderCallback> callback_;
};

}  // namespace

std::shared_ptr<ICameraProvider> createCameraProvider(std::vector<BuiltInCamera> cameras) {
    std::sort(cameras.begin(), cameras.end(), [](const auto& a, const auto& b) {
        return a.id < b.id;
    });
    std::vector<DeviceEntry> devices;
    devices.reserve(cameras.size());
    for (std::size_t i = 0; i < cameras.size(); ++i) {
        auto& [id, device] = cameras[i];
        if ((i > 0 && cameras[i - 1].id == id) || !device || !device->asBinder().get()) {
            return nullptr;
        }
        int32_t version = 0;
        if (!device->getInterfaceVersion(&version).isOk() || version <= 0 ||
            version > std::numeric_limits<uint16_t>::max()) {
            return nullptr;
        }
        devices.push_back({"device@1." + std::to_string(version) + "/internal/" + std::to_string(id),
                           std::move(device)});
    }
    return ndk::SharedRefBase::make<CameraProvider>(std::move(devices));
}

}  // namespace pengudroid::camera
