// SPDX-License-Identifier: Apache-2.0

#include "camera_device_internal.h"
#include "camera_streamcamera.h"
#include "streamcamera/bridge.h"

#include <aidl/android/hardware/camera/common/Status.h>
#include <aidl/android/hardware/camera/device/BnCameraDeviceCallback.h>
#include <aidl/android/hardware/camera/device/BpCameraDevice.h>
#include <aidl/android/hardware/camera/device/BpCameraDeviceSession.h>
#include <aidl/android/hardware/camera/device/CameraBlob.h>
#include <aidl/android/hardware/camera/provider/BpCameraProvider.h>
#include <android/hardware_buffer.h>
#include <cutils/native_handle.h>
#include <gtest/gtest.h>
#include <vndk/hardware_buffer.h>

#include <algorithm>
#include <atomic>
#include <condition_variable>
#include <cstddef>
#include <cstring>
#include <mutex>
#include <thread>
#include <utility>
#include <fcntl.h>
#include <poll.h>
#include <sys/socket.h>

namespace pengudroid::camera {
namespace {

using namespace detail::device;
using detail::graphics::Dataspace;
using detail::graphics::PixelFormat;
using aidl::android::hardware::camera::common::Status;
using aidl::android::hardware::common::NativeHandle;
using ndk::ScopedAStatus;
using namespace std::chrono_literals;

constexpr CameraMode kMode{64, 48, 30, Facing::Rear, 90};
constexpr int32_t kBlobSize = 32768;

class TestBackend final : public bridge::Backend {
public:
    std::vector<bridge::Mode> modes() const override {
        return {{kMode.width, kMode.height, kMode.fps, bridge::Facing::Rear, kMode.sensorOrientation}};
    }
    bool start(const bridge::Mode&) override {
        running = true;
        ++starts;
        return true;
    }
    bridge::Read read(bridge::Frame& result, std::chrono::milliseconds) override {
        if (drop) return bridge::Read::Timeout;
        const auto size = kMode.width * kMode.height;
        result = {++timestamp, std::vector<uint8_t>(size * 3 / 2, 128)};
        std::fill_n(result.i420.begin(), size, uint8_t{82});
        return bridge::Read::Ready;
    }
    void stop() override {
        if (running) ++stops;
        running = false;
    }

    std::atomic_int starts{0}, stops{0};
    std::atomic_bool drop{false};

private:
    bool running = false;
    int64_t timestamp = 123'000'000;
};

struct ResultSummary {
    int32_t frameNumber;
    int32_t partialResult;
    bool hasMetadata;
    std::vector<BufferStatus> buffers;
    std::vector<ndk::ScopedFileDescriptor> releaseFences;
};

class Callback final : public BnCameraDeviceCallback {
public:
    ScopedAStatus notify(const std::vector<NotifyMsg>& messages) override {
        std::lock_guard lock(mutex);
        notifications.insert(notifications.end(), messages.begin(), messages.end());
        return ScopedAStatus::ok();
    }
    ScopedAStatus processCaptureResult(const std::vector<CaptureResult>& results) override {
        std::lock_guard lock(mutex);
        for (const auto& result : results) {
            ResultSummary summary{result.frameNumber, result.partialResult, !result.result.metadata.empty(), {}, {}};
            for (const auto& buffer : result.outputBuffers) {
                summary.buffers.push_back(buffer.status);
                for (const auto& fd : buffer.releaseFence.fds) {
                    const int copy = fcntl(fd.get(), F_DUPFD_CLOEXEC, 0);
                    EXPECT_GE(copy, 0);
                    if (copy >= 0) summary.releaseFences.emplace_back(copy);
                }
            }
            completed.push_back(std::move(summary));
        }
        cv.notify_all();
        return ScopedAStatus::ok();
    }
    ScopedAStatus requestStreamBuffers(const std::vector<BufferRequest>&, std::vector<StreamBufferRet>*,
                                      BufferRequestStatus*) override {
        ADD_FAILURE() << "HAL buffer management is disabled";
        return ScopedAStatus::fromStatus(STATUS_INVALID_OPERATION);
    }
    ScopedAStatus returnStreamBuffers(const std::vector<StreamBuffer>&) override {
        ADD_FAILURE() << "HAL buffer management is disabled";
        return ScopedAStatus::fromStatus(STATUS_INVALID_OPERATION);
    }
    bool waitFor(size_t count) {
        std::unique_lock lock(mutex);
        return cv.wait_for(lock, 2s, [this, count] { return completed.size() >= count; });
    }

    std::mutex mutex;
    std::condition_variable cv;
    std::vector<NotifyMsg> notifications;
    std::vector<ResultSummary> completed;
};

Stream stream(int32_t id, PixelFormat format) {
    Stream s;
    s.id = id;
    s.width = kMode.width;
    s.height = kMode.height;
    s.streamType = StreamType::OUTPUT;
    s.format = format;
    s.dynamicRangeProfile = decltype(s.dynamicRangeProfile)::ANDROID_REQUEST_AVAILABLE_DYNAMIC_RANGE_PROFILES_MAP_STANDARD;
    s.colorSpace = -1;
    if (format == PixelFormat::BLOB) {
        s.dataSpace = Dataspace::JFIF;
        s.bufferSize = kBlobSize;
    }
    return s;
}

std::shared_ptr<AHardwareBuffer> allocateBuffer(uint32_t format, uint32_t width, uint32_t height) {
    AHardwareBuffer_Desc desc{};
    desc.width = width;
    desc.height = height;
    desc.layers = 1;
    desc.format = format;
    desc.usage = AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN | AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN;
    AHardwareBuffer* buffer = nullptr;
    if (AHardwareBuffer_allocate(&desc, &buffer) != 0) return nullptr;
    return {buffer, AHardwareBuffer_release};
}

NativeHandle nativeHandle(AHardwareBuffer* buffer) {
    const auto* handle = AHardwareBuffer_getNativeHandle(buffer);
    NativeHandle copy;
    for (int i = 0; i < handle->numFds; ++i) {
        copy.fds.emplace_back(fcntl(handle->data[i], F_DUPFD_CLOEXEC, 0));
    }
    copy.ints.assign(handle->data + handle->numFds, handle->data + handle->numFds + handle->numInts);
    return copy;
}

StreamBuffer buffer(int32_t streamId, int64_t bufferId, AHardwareBuffer* storage = nullptr) {
    StreamBuffer ret;
    ret.streamId = streamId;
    ret.bufferId = bufferId;
    if (storage) ret.buffer = nativeHandle(storage);
    return ret;
}

TEST(CameraDevice, RejectsTruncatedRequestSettings) {
    const auto full = detail::defaultSettings(RequestTemplate::STILL_CAPTURE);
    ASSERT_FALSE(full.metadata.empty());
    ASSERT_TRUE(detail::readSettings(full));
    for (size_t size = 0; size < full.metadata.size(); ++size) {
        auto truncated = full;
        truncated.metadata.resize(size);
        EXPECT_FALSE(detail::readSettings(truncated)) << size;
    }
}

TEST(CameraDevice, CapturesFromBridgeThroughAidl) {
    TestBackend backend;
    int sockets[2];
    ASSERT_EQ(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sockets), 0);
    // Construct the join guard before the provider so its Client closes the fd
    // first, including on an assertion failure.
    struct Broker {
        std::thread worker;
        ~Broker() { worker.join(); }
    } broker{std::thread([&] { EXPECT_TRUE(bridge::serve(sockets[0], backend)); })};
    auto provider = createStreamCameraProvider(sockets[1]);
    ASSERT_TRUE(provider);
    using aidl::android::hardware::camera::provider::BpCameraProvider;
    auto providerProxy = ndk::SharedRefBase::make<BpCameraProvider>(provider->asBinder());
    std::vector<std::string> ids;
    ASSERT_TRUE(providerProxy->getCameraIdList(&ids).isOk());
    ASSERT_EQ(ids.size(), 1u);
    std::shared_ptr<ICameraDevice> device;
    ASSERT_TRUE(providerProxy->getCameraDeviceInterface(ids.front(), &device).isOk());
    ASSERT_TRUE(device);
    auto proxy = ndk::SharedRefBase::make<BpCameraDevice>(device->asBinder());
    auto cb = ndk::SharedRefBase::make<Callback>();

    StreamConfiguration config;
    config.streams = {stream(5, PixelFormat::YCBCR_420_888), stream(9, PixelFormat::BLOB)};
    bool supported = false;
    ASSERT_TRUE(proxy->isStreamCombinationSupported(config, &supported).isOk());
    ASSERT_TRUE(supported);
    config.streams[0].format = PixelFormat::IMPLEMENTATION_DEFINED;
    ASSERT_TRUE(proxy->isStreamCombinationSupported(config, &supported).isOk());
    EXPECT_FALSE(supported);
    config.streams[0].format = PixelFormat::YCBCR_420_888;

    std::shared_ptr<ICameraDeviceSession> session, competing;
    ASSERT_TRUE(proxy->open(cb, &session).isOk());
    EXPECT_EQ(proxy->open(cb, &competing).getServiceSpecificError(), static_cast<int32_t>(Status::CAMERA_IN_USE));
    ASSERT_TRUE(session);
    auto sp = ndk::SharedRefBase::make<BpCameraDeviceSession>(session->asBinder());
    ConfigureStreamsRet streams;
    ASSERT_TRUE(sp->configureStreamsV2(config, &streams).isOk());
    ASSERT_EQ(streams.halStreams.size(), 2u);
    EXPECT_FALSE(streams.halStreams[0].enableHalBufferManager);
    EXPECT_EQ(backend.starts.load(), 0);

    auto yuv = allocateBuffer(AHARDWAREBUFFER_FORMAT_Y8Cb8Cr8_420, kMode.width, kMode.height);
    auto jpeg = allocateBuffer(AHARDWAREBUFFER_FORMAT_BLOB, kBlobSize, 1);
    ASSERT_TRUE(yuv && jpeg);
    std::vector<CaptureRequest> requests(1);
    auto& request = requests.front();
    request.inputBuffer.streamId = -1;
    ASSERT_TRUE(sp->constructDefaultRequestSettings(RequestTemplate::STILL_CAPTURE, &request.settings).isOk());
    request.outputBuffers.push_back(buffer(5, 1, yuv.get()));
    request.outputBuffers.push_back(buffer(9, 2, jpeg.get()));
    int32_t accepted = 0;
    ASSERT_TRUE(sp->processCaptureRequest(requests, {}, &accepted).isOk());
    ASSERT_EQ(accepted, 1);
    ASSERT_TRUE(cb->waitFor(1));
    {
        std::lock_guard lock(cb->mutex);
        EXPECT_EQ(cb->completed[0].partialResult, 1);
        EXPECT_TRUE(cb->completed[0].hasMetadata);
        EXPECT_EQ(cb->completed[0].buffers, (std::vector{BufferStatus::OK, BufferStatus::OK}));
        ASSERT_FALSE(cb->notifications.empty());
        EXPECT_EQ(cb->notifications.front().getTag(), NotifyMsg::Tag::shutter);
        for (const auto& fence : cb->completed[0].releaseFences) {
            pollfd event{fence.get(), POLLIN, 0};
            ASSERT_EQ(poll(&event, 1, 2000), 1);
            ASSERT_TRUE(event.revents & POLLIN);
        }
    }

    AHardwareBuffer_Planes planes{};
    ASSERT_EQ(AHardwareBuffer_lockPlanes(yuv.get(), AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN, -1, nullptr, &planes), 0);
    EXPECT_EQ(*static_cast<const uint8_t*>(planes.planes[0].data), 82);
    EXPECT_EQ(AHardwareBuffer_unlock(yuv.get(), nullptr), 0);
    void* bytes = nullptr;
    ASSERT_EQ(AHardwareBuffer_lock(jpeg.get(), AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN, -1, nullptr, &bytes), 0);
    const auto* data = static_cast<const uint8_t*>(bytes);
    EXPECT_EQ(data[0], 0xff);
    EXPECT_EQ(data[1], 0xd8);
    CameraBlob footer{};
    std::memcpy(&footer, data + kBlobSize - sizeof(footer), sizeof(footer));
    EXPECT_EQ(footer.blobId, CameraBlobId::JPEG);
    EXPECT_GT(footer.blobSizeBytes, 2);
    EXPECT_LE(footer.blobSizeBytes, kBlobSize - detail::kJpegFooterSize);
    EXPECT_EQ(AHardwareBuffer_unlock(jpeg.get(), nullptr), 0);

    // Reuse cached gralloc handles and inline settings. No frame from the host
    // is an error result with every accepted buffer returned, never invented pixels.
    backend.drop = true;
    ++request.frameNumber;
    request.settings = {};
    request.outputBuffers.clear();
    request.outputBuffers.push_back(buffer(5, 1));
    ASSERT_TRUE(sp->processCaptureRequest(requests, {}, &accepted).isOk());
    ASSERT_TRUE(cb->waitFor(2));
    {
        std::lock_guard lock(cb->mutex);
        EXPECT_EQ(cb->completed[1].frameNumber, 1);
        EXPECT_EQ(cb->completed[1].partialResult, 0);
        EXPECT_FALSE(cb->completed[1].hasMetadata);
        EXPECT_EQ(cb->completed[1].buffers, (std::vector{BufferStatus::ERROR}));
        ASSERT_EQ(cb->notifications.back().getTag(), NotifyMsg::Tag::error);
        EXPECT_EQ(cb->notifications.back().get<NotifyMsg::Tag::error>().errorCode, ErrorCode::ERROR_REQUEST);
    }
    ASSERT_TRUE(sp->flush().isOk());
    EXPECT_EQ(backend.stops.load(), 1);
    ASSERT_TRUE(sp->close().isOk());
    EXPECT_EQ(sp->processCaptureRequest({}, {}, &accepted).getServiceSpecificError(),
              static_cast<int32_t>(Status::CAMERA_DISCONNECTED));
    ASSERT_TRUE(proxy->open(cb, &competing).isOk());
    ASSERT_TRUE(competing->close().isOk());
}

}  // namespace
}  // namespace pengudroid::camera
