// SPDX-License-Identifier: Apache-2.0

#include "camera_provider.h"

#include <aidl/android/hardware/camera/common/Status.h>
#include <aidl/android/hardware/camera/device/BnCameraDevice.h>
#include <aidl/android/hardware/camera/provider/BnCameraProviderCallback.h>
#include <aidl/android/hardware/camera/provider/BpCameraProvider.h>
#include <gtest/gtest.h>

namespace pengudroid::camera {
namespace {

using namespace aidl::android::hardware::camera::common;
using namespace aidl::android::hardware::camera::device;
using namespace aidl::android::hardware::camera::provider;
using ndk::ScopedAStatus;

class TestDevice final : public ICameraDeviceDefault {
public:
    ScopedAStatus getInterfaceVersion(int32_t* version) override {
        *version = ICameraDevice::version;
        return ScopedAStatus::ok();
    }
};

std::shared_ptr<ICameraDevice> testDevice() {
    // A real local Binder for the round-trip test; it provides no capture session.
    return ndk::SharedRefBase::make<ICameraDeviceDelegator>(
            ndk::SharedRefBase::make<TestDevice>());
}

class TestCallback final : public BnCameraProviderCallback {
    ScopedAStatus cameraDeviceStatusChange(const std::string&, CameraDeviceStatus) override {
        ADD_FAILURE() << "Fixed built-in cameras are enumerated, not hotplugged";
        return ScopedAStatus::ok();
    }

    ScopedAStatus torchModeStatusChange(const std::string&, TorchModeStatus) override {
        ADD_FAILURE() << "The provider does not advertise flash";
        return ScopedAStatus::ok();
    }

    ScopedAStatus physicalCameraDeviceStatusChange(const std::string&, const std::string&,
                                                   CameraDeviceStatus) override {
        ADD_FAILURE() << "The provider has no logical multi-camera device";
        return ScopedAStatus::ok();
    }
};

void expectIllegalArgument(const ScopedAStatus& status) {
    EXPECT_EQ(status.getExceptionCode(), EX_SERVICE_SPECIFIC);
    EXPECT_EQ(status.getServiceSpecificError(), static_cast<int32_t>(Status::ILLEGAL_ARGUMENT));
}

TEST(CameraProvider, EnumeratesAndReturnsDeviceThroughAidlProxy) {
    auto front = testDevice();
    auto rear = testDevice();
    auto provider = createCameraProvider({{1, front}, {0, rear}});
    ASSERT_TRUE(provider);
    auto proxy = ndk::SharedRefBase::make<BpCameraProvider>(provider->asBinder());

    ASSERT_TRUE(proxy->setCallback(ndk::SharedRefBase::make<TestCallback>()).isOk());
    ASSERT_TRUE(proxy->notifyDeviceStateChange(ICameraProvider::DEVICE_STATE_NORMAL).isOk());

    int32_t version = 0;
    ASSERT_TRUE(proxy->getInterfaceVersion(&version).isOk());
    EXPECT_EQ(version, 3);

    std::string prefix = "device@1." + std::to_string(ICameraDevice::version) + "/internal/";
    std::vector<std::string> ids;
    ASSERT_TRUE(proxy->getCameraIdList(&ids).isOk());
    EXPECT_EQ(ids, (std::vector<std::string>{prefix + "0", prefix + "1"}));

    std::shared_ptr<ICameraDevice> device;
    ASSERT_TRUE(proxy->getCameraDeviceInterface(prefix + "0", &device).isOk());
    ASSERT_TRUE(device);
    EXPECT_EQ(device->asBinder().get(), rear->asBinder().get());

    device.reset();
    expectIllegalArgument(proxy->getCameraDeviceInterface("0", &device));
    EXPECT_FALSE(device);
}

TEST(CameraProvider, ReportsOnlyImplementedCapabilities) {
    auto provider = createCameraProvider({});
    ASSERT_TRUE(provider);

    std::vector<std::string> ids{"stale"};
    EXPECT_TRUE(provider->getCameraIdList(&ids).isOk());
    EXPECT_TRUE(ids.empty());

    std::vector<VendorTagSection> tags(1);
    EXPECT_TRUE(provider->getVendorTags(&tags).isOk());
    EXPECT_TRUE(tags.empty());

    std::vector<ConcurrentCameraIdCombination> combinations(1);
    EXPECT_TRUE(provider->getConcurrentCameraIds(&combinations).isOk());
    EXPECT_TRUE(combinations.empty());

    bool supported = true;
    EXPECT_TRUE(provider->isConcurrentStreamCombinationSupported({}, &supported).isOk());
    EXPECT_FALSE(supported);
}

TEST(CameraProvider, RejectsInvalidInventory) {
    EXPECT_FALSE(createCameraProvider({{0, nullptr}}));
    EXPECT_FALSE(createCameraProvider({{0, ndk::SharedRefBase::make<TestDevice>()}}));
    EXPECT_FALSE(createCameraProvider({{0, testDevice()}, {0, testDevice()}}));
}

TEST(CameraProvider, ReplacesCallbackOnCameraServiceRestart) {
    auto provider = createCameraProvider({});
    ASSERT_TRUE(provider);
    expectIllegalArgument(provider->setCallback(nullptr));
    auto callback = ndk::SharedRefBase::make<TestCallback>();
    std::weak_ptr<TestCallback> previous = callback;
    ASSERT_TRUE(provider->setCallback(callback).isOk());
    callback.reset();
    EXPECT_FALSE(previous.expired());
    ASSERT_TRUE(provider->setCallback(ndk::SharedRefBase::make<TestCallback>()).isOk());
    EXPECT_TRUE(previous.expired());
}

}  // namespace
}  // namespace pengudroid::camera
