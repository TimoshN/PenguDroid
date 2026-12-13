// SPDX-License-Identifier: Apache-2.0

#pragma once

#include <aidl/android/hardware/camera/provider/ICameraProvider.h>

#include <memory>

namespace pengudroid::camera {

// Consumes the Android end of the authorized, inherited socketpair connected
// to the Aurora StreamCamera broker. Returns nullptr if discovery fails or
// reports no supported cameras. Does not publish the provider to servicemanager.
std::shared_ptr<aidl::android::hardware::camera::provider::ICameraProvider>
createStreamCameraProvider(int connectedFd);

}  // namespace pengudroid::camera
