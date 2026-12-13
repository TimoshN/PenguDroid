// SPDX-License-Identifier: Apache-2.0

#include "camera_device_internal.h"

#include <aidl/android/hardware/camera/common/Status.h>
#include <aidl/android/hardware/camera/device/BnCameraDevice.h>
#include <aidl/android/hardware/camera/device/BnCameraDeviceSession.h>

#include <atomic>
#include <cerrno>
#include <condition_variable>
#include <deque>
#include <map>
#include <mutex>
#include <set>
#include <thread>
#include <utility>
#include <fcntl.h>
#include <poll.h>

namespace pengudroid::camera {
namespace {

using namespace detail::device;
using aidl::android::hardware::camera::common::CameraResourceCost;
using aidl::android::hardware::camera::common::Status;
using aidl::android::hardware::common::NativeHandle;
using aidl::android::hardware::common::fmq::MQDescriptor;
using aidl::android::hardware::common::fmq::SynchronizedReadWrite;
using detail::graphics::BufferUsage;
using detail::graphics::Dataspace;
using detail::graphics::PixelFormat;
using detail::Settings;
using ndk::ScopedAStatus;
using ndk::ScopedFileDescriptor;
using namespace std::chrono_literals;

constexpr size_t kMaxCachedBuffers = 64;
constexpr auto kFrameTimeout = 300ms;
constexpr auto kFenceTimeout = 250ms;

ScopedAStatus cameraError(Status status) {
    return ScopedAStatus::fromServiceSpecificError(static_cast<int32_t>(status));
}

bool emptyHandle(const NativeHandle& handle) {
    return handle.fds.empty() && handle.ints.empty();
}

bool supported(const StreamConfiguration& config, const CameraMode& mode, bool configuring = false) {
    if (config.operationMode != StreamConfigurationMode::NORMAL_MODE ||
        config.multiResolutionInputImage || config.streams.empty() || config.streams.size() > 2) {
        return false;
    }
    std::set<int32_t> ids;
    std::set<PixelFormat> formats;
    for (const auto& stream : config.streams) {
        const auto standard = decltype(stream.dynamicRangeProfile)::ANDROID_REQUEST_AVAILABLE_DYNAMIC_RANGE_PROFILES_MAP_STANDARD;
        const auto defaultUseCase = decltype(stream.useCase)::ANDROID_SCALER_AVAILABLE_STREAM_USE_CASES_DEFAULT;
        if (stream.id < 0 || !ids.insert(stream.id).second || !formats.insert(stream.format).second ||
            stream.streamType != StreamType::OUTPUT || stream.width != mode.width ||
            stream.height != mode.height || stream.rotation != StreamRotation::ROTATION_0 ||
            !stream.physicalCameraId.empty() ||
            (static_cast<uint64_t>(stream.usage) & static_cast<uint64_t>(BufferUsage::PROTECTED)) ||
            stream.dynamicRangeProfile != standard || stream.useCase != defaultUseCase ||
            stream.colorSpace < -1 || stream.colorSpace > 0) {
            return false;
        }
        if (stream.format == PixelFormat::BLOB) {
            if ((stream.dataSpace != Dataspace::JFIF && stream.dataSpace != Dataspace::UNKNOWN) ||
                (stream.bufferSize <= detail::kJpegFooterSize && (configuring || stream.bufferSize != 0)) ||
                stream.bufferSize > detail::kMaxJpegBytes) return false;
        } else if (stream.format != PixelFormat::YCBCR_420_888 || stream.bufferSize != 0 ||
                   (stream.dataSpace != Dataspace::UNKNOWN && stream.dataSpace != Dataspace::BT601_525 &&
                    stream.dataSpace != Dataspace::BT601_625)) {
            return false;
        }
    }
    return true;
}

ScopedAStatus templateSettings(RequestTemplate type, CameraMetadata* metadata) {
    *metadata = detail::defaultSettings(type);
    return metadata->metadata.empty() ? cameraError(Status::ILLEGAL_ARGUMENT) : ScopedAStatus::ok();
}

NotifyMsg errorMsg(int32_t frameNumber, int32_t streamId, ErrorCode code) {
    return NotifyMsg::make<NotifyMsg::Tag::error>(ErrorMsg{frameNumber, streamId, code});
}

bool waitFence(int fd) {
    if (fd < 0) return true;
    pollfd event{fd, POLLIN, 0};
    const auto deadline = std::chrono::steady_clock::now() + kFenceTimeout;
    while (true) {
        const auto remaining = std::chrono::ceil<std::chrono::milliseconds>(
                deadline - std::chrono::steady_clock::now());
        if (remaining <= 0ms) return false;
        const int ret = poll(&event, 1, static_cast<int>(remaining.count()));
        if (ret < 0 && errno == EINTR) continue;
        return ret > 0 && (event.revents & POLLIN) && !(event.revents & (POLLERR | POLLNVAL | POLLHUP));
    }
}

struct Output {
    int32_t streamId;
    int64_t bufferId;
    std::shared_ptr<detail::OutputBuffer> buffer;
    ScopedFileDescriptor fence;
};

struct Work {
    int32_t number;
    Settings settings;
    std::vector<Output> outputs;
};

class Session final : public BnCameraDeviceSession {
public:
    Session(CameraMode mode, std::shared_ptr<FrameSource> source, std::shared_ptr<std::atomic_bool> busy,
            std::shared_ptr<ICameraDeviceCallback> callback)
        : mode_(mode), source_(std::move(source)), busy_(std::move(busy)), callback_(std::move(callback)),
          worker_(&Session::run, this), workerId_(worker_.get_id()) {}

    ~Session() override { close(); }

    ScopedAStatus close() override {
        if (std::this_thread::get_id() == workerId_) return cameraError(Status::INTERNAL_ERROR);
        std::lock_guard lifecycle(lifecycle_);
        if (worker_.joinable()) {
            {
                std::lock_guard lock(mutex_);
                closed_ = true;
                cv_.notify_all();
            }
            worker_.join();
            {
                std::lock_guard lock(mutex_);
                cache_.clear();
                streams_.clear();
            }
            callback_.reset();
            busy_->store(false);
        }
        return ScopedAStatus::ok();
    }

    ScopedAStatus flush() override {
        if (std::this_thread::get_id() == workerId_) return cameraError(Status::INTERNAL_ERROR);
        std::lock_guard lifecycle(lifecycle_);
        std::unique_lock lock(mutex_);
        if (closed_) return cameraError(Status::CAMERA_DISCONNECTED);
        flushing_ = true;
        cv_.notify_all();
        cv_.wait(lock, [this] { return !flushing_; });
        return ScopedAStatus::ok();
    }

    ScopedAStatus configureStreams(const StreamConfiguration& config, std::vector<HalStream>* hal) override {
        hal->clear();
        std::lock_guard lock(mutex_);
        if (closed_) return cameraError(Status::CAMERA_DISCONNECTED);
        if (flushing_ || inFlight_ || !queue_.empty()) return cameraError(Status::INTERNAL_ERROR);
        if (!supported(config, mode_, true)) return cameraError(Status::ILLEGAL_ARGUMENT);
        cache_.clear();
        streams_.clear();
        lastSettings_.reset();
        for (const auto& stream : config.streams) {
            streams_.emplace(stream.id, stream);
            HalStream response;
            response.id = stream.id;
            response.overrideFormat = stream.format;
            response.overrideDataSpace = stream.dataSpace;
            response.producerUsage = BufferUsage::CPU_WRITE_OFTEN;
            response.maxBuffers = detail::kMaxRequests;
            hal->push_back(response);
        }
        return ScopedAStatus::ok();
    }

    ScopedAStatus configureStreamsV2(const StreamConfiguration& config, ConfigureStreamsRet* ret) override {
        return configureStreams(config, &ret->halStreams);
    }

    ScopedAStatus constructDefaultRequestSettings(RequestTemplate type, CameraMetadata* metadata) override {
        return templateSettings(type, metadata);
    }

    ScopedAStatus getCaptureRequestMetadataQueue(MQDescriptor<int8_t, SynchronizedReadWrite>* queue) override {
        *queue = {};  // Metadata is inline in AIDL parcels.
        return ScopedAStatus::ok();
    }
    ScopedAStatus getCaptureResultMetadataQueue(MQDescriptor<int8_t, SynchronizedReadWrite>* queue) override {
        *queue = {};
        return ScopedAStatus::ok();
    }
    ScopedAStatus isReconfigurationRequired(const CameraMetadata&, const CameraMetadata&, bool* needed) override {
        *needed = false;  // No session parameters are advertised.
        return ScopedAStatus::ok();
    }

    ScopedAStatus processCaptureRequest(const std::vector<CaptureRequest>& requests,
                                        const std::vector<BufferCache>& remove,
                                        int32_t* accepted) override {
        *accepted = 0;
        std::lock_guard lock(mutex_);
        if (closed_) return cameraError(Status::CAMERA_DISCONNECTED);
        // Observe cache removals even on a failed submission. Pending work
        // retains its own reference to any imported buffer it still needs.
        for (const auto& cache : remove) cache_.erase({cache.streamId, cache.bufferId});
        if (flushing_ || queue_.size() + inFlight_ + requests.size() > detail::kMaxRequests) {
            return cameraError(Status::INTERNAL_ERROR);
        }

        // A service error does not return the AIDL accepted count. Validate the
        // whole batch before committing requests or changing reusable settings.
        std::vector<Work> batch;
        auto nextCache = cache_;
        auto settings = lastSettings_;
        int32_t lastNumber = lastNumber_;
        for (const auto& request : requests) {
            if (request.frameNumber <= lastNumber || request.fmqSettingsSize != 0 ||
                request.inputBuffer.streamId != -1 || !emptyHandle(request.inputBuffer.buffer) ||
                !emptyHandle(request.inputBuffer.acquireFence) || !request.physicalCameraSettings.empty() ||
                request.outputBuffers.empty() || request.outputBuffers.size() > streams_.size()) {
                return cameraError(Status::ILLEGAL_ARGUMENT);
            }
            lastNumber = request.frameNumber;
            if (!request.settings.metadata.empty()) settings = detail::readSettings(request.settings);
            if (!settings) return cameraError(Status::ILLEGAL_ARGUMENT);
            Work work{request.frameNumber, *settings, {}};
            std::set<int32_t> usedStreams;
            for (const auto& buf : request.outputBuffers) {
                if (!usedStreams.insert(buf.streamId).second || !streams_.count(buf.streamId) ||
                    buf.bufferId <= 0 || buf.status != BufferStatus::OK ||
                    !buf.acquireFence.ints.empty() || buf.acquireFence.fds.size() > 1 ||
                    !emptyHandle(buf.releaseFence)) return cameraError(Status::ILLEGAL_ARGUMENT);
                const auto key = std::make_pair(buf.streamId, buf.bufferId);
                auto entry = nextCache.find(key);
                if (!emptyHandle(buf.buffer)) {
                    if (entry != nextCache.end() || nextCache.size() >= kMaxCachedBuffers) {
                        return cameraError(Status::ILLEGAL_ARGUMENT);
                    }
                    auto imported = detail::importBuffer(streams_.at(buf.streamId), buf.buffer);
                    if (!imported) return cameraError(Status::ILLEGAL_ARGUMENT);
                    entry = nextCache.emplace(key, std::move(imported)).first;
                } else if (entry == nextCache.end()) {
                    return cameraError(Status::ILLEGAL_ARGUMENT);
                }
                ScopedFileDescriptor fence;
                if (!buf.acquireFence.fds.empty()) {
                    if (buf.acquireFence.fds[0].get() < 0) return cameraError(Status::ILLEGAL_ARGUMENT);
                    fence.set(fcntl(buf.acquireFence.fds[0].get(), F_DUPFD_CLOEXEC, 0));
                    if (fence.get() < 0) return cameraError(Status::INTERNAL_ERROR);
                }
                work.outputs.push_back({buf.streamId, buf.bufferId, entry->second, std::move(fence)});
            }
            batch.push_back(std::move(work));
        }
        lastSettings_ = settings;
        lastNumber_ = lastNumber;
        cache_.swap(nextCache);
        for (auto& work : batch) queue_.push_back(std::move(work));
        *accepted = static_cast<int32_t>(batch.size());
        cv_.notify_all();
        return ScopedAStatus::ok();
    }

    // No HAL-managed buffers, repeating request optimization or offline sessions.
    ScopedAStatus signalStreamFlush(const std::vector<int32_t>&, int32_t) override { return ScopedAStatus::ok(); }
    ScopedAStatus repeatingRequestEnd(int32_t, const std::vector<int32_t>&) override { return ScopedAStatus::ok(); }
    ScopedAStatus switchToOffline(const std::vector<int32_t>&, CameraOfflineSessionInfo*,
                                  std::shared_ptr<ICameraOfflineSession>* session) override {
        session->reset();
        return cameraError(Status::OPERATION_NOT_SUPPORTED);
    }

private:
    void run() {
        bool started = false;
        int64_t lastTimestamp = 0;
        std::unique_lock lock(mutex_);
        while (true) {
            cv_.wait(lock, [this] { return closed_ || flushing_ || !queue_.empty(); });
            if (queue_.empty()) {
                lock.unlock();
                if (started) source_->stop();
                started = false;
                lock.lock();
                flushing_ = false;
                cv_.notify_all();
                if (closed_) return;
                continue;
            }

            Work work = std::move(queue_.front());
            queue_.pop_front();
            inFlight_ = true;
            const bool cancel = closed_ || flushing_;
            lock.unlock();
            std::optional<CameraFrame> frame;
            if (!cancel) {
                if (!started) started = source_->start(mode_);
                if (started) frame = source_->nextFrame(kFrameTimeout);
            }
            const size_t area = static_cast<size_t>(mode_.width) * mode_.height;
            if (frame && (frame->i420.size() != area + area / 2 || frame->timestampNs <= lastTimestamp)) {
                frame.reset();
            }
            if (frame) lastTimestamp = frame->timestampNs;
            complete(std::move(work), frame);
            lock.lock();
            inFlight_ = false;
        }
    }

    void complete(Work work, const std::optional<CameraFrame>& frame) {
        std::vector<NotifyMsg> notifications;
        CaptureResult result;
        result.frameNumber = work.number;
        result.inputBuffer.streamId = -1;
        if (frame) result.result = detail::captureMetadata(work.settings, frame->timestampNs);
        const bool ok = frame && !result.result.metadata.empty();
        if (ok) {
            callback_->notify({NotifyMsg::make<NotifyMsg::Tag::shutter>(
                    ShutterMsg{work.number, frame->timestampNs, 0})});
            result.partialResult = 1;
        } else {
            notifications.push_back(errorMsg(work.number, -1, ErrorCode::ERROR_REQUEST));
        }
        for (auto& out : work.outputs) {
            StreamBuffer ret;
            ret.streamId = out.streamId;
            ret.bufferId = out.bufferId;
            bool wrote = false;
            ScopedFileDescriptor releaseFence;
            if (ok && waitFence(out.fence.get())) {
                wrote = out.buffer->write(*frame, work.settings, &releaseFence);
            } else {
                releaseFence = std::move(out.fence);
            }
            if (releaseFence.get() >= 0) ret.releaseFence.fds.push_back(std::move(releaseFence));
            ret.status = wrote ? BufferStatus::OK : BufferStatus::ERROR;
            if (ok && !wrote) notifications.push_back(errorMsg(work.number, out.streamId, ErrorCode::ERROR_BUFFER));
            result.outputBuffers.push_back(std::move(ret));
        }
        // Callbacks must not run while holding the session mutex.
        if (!notifications.empty()) callback_->notify(notifications);
        std::vector<CaptureResult> results;
        results.push_back(std::move(result));
        callback_->processCaptureResult(results);
    }

    const CameraMode mode_;
    const std::shared_ptr<FrameSource> source_;
    const std::shared_ptr<std::atomic_bool> busy_;
    std::shared_ptr<ICameraDeviceCallback> callback_;  // Cleared only after joining worker_.
    std::mutex lifecycle_;
    std::mutex mutex_;
    std::condition_variable cv_;
    bool closed_ = false, flushing_ = false, inFlight_ = false;
    int32_t lastNumber_ = -1;
    std::optional<Settings> lastSettings_;
    std::map<int32_t, Stream> streams_;
    std::map<std::pair<int32_t, int64_t>, std::shared_ptr<detail::OutputBuffer>> cache_;
    std::deque<Work> queue_;
    std::thread worker_;
    const std::thread::id workerId_;
};

class Device final : public BnCameraDevice {
public:
    Device(CameraMode mode, std::shared_ptr<FrameSource> source, CameraMetadata chars)
        : mode_(mode), source_(std::move(source)), chars_(std::move(chars)) {}

    ScopedAStatus getCameraCharacteristics(CameraMetadata* chars) override {
        *chars = chars_;
        return ScopedAStatus::ok();
    }
    ScopedAStatus getPhysicalCameraCharacteristics(const std::string&, CameraMetadata*) override {
        return cameraError(Status::ILLEGAL_ARGUMENT);
    }
    ScopedAStatus getResourceCost(CameraResourceCost* cost) override {
        cost->resourceCost = 100;
        cost->conflictingDevices.clear();
        return ScopedAStatus::ok();
    }
    ScopedAStatus isStreamCombinationSupported(const StreamConfiguration& config, bool* result) override {
        *result = supported(config, mode_);
        return ScopedAStatus::ok();
    }
    ScopedAStatus isStreamCombinationWithSettingsSupported(const StreamConfiguration& config, bool* result) override {
        return isStreamCombinationSupported(config, result);
    }
    ScopedAStatus getSessionCharacteristics(const StreamConfiguration& config, CameraMetadata* chars) override {
        if (!supported(config, mode_)) return cameraError(Status::ILLEGAL_ARGUMENT);
        return getCameraCharacteristics(chars);
    }
    ScopedAStatus constructDefaultRequestSettings(RequestTemplate type, CameraMetadata* metadata) override {
        return templateSettings(type, metadata);
    }
    ScopedAStatus open(const std::shared_ptr<ICameraDeviceCallback>& callback,
                       std::shared_ptr<ICameraDeviceSession>* session) override {
        session->reset();
        if (!callback) return cameraError(Status::ILLEGAL_ARGUMENT);
        if (busy_->exchange(true)) return cameraError(Status::CAMERA_IN_USE);
        *session = ndk::SharedRefBase::make<Session>(mode_, source_, busy_, callback);
        return ScopedAStatus::ok();
    }
    ScopedAStatus openInjectionSession(const std::shared_ptr<ICameraDeviceCallback>&,
                                       std::shared_ptr<ICameraInjectionSession>* session) override {
        session->reset();
        return cameraError(Status::OPERATION_NOT_SUPPORTED);
    }
    ScopedAStatus setTorchMode(bool) override { return cameraError(Status::OPERATION_NOT_SUPPORTED); }
    ScopedAStatus turnOnTorchWithStrengthLevel(int32_t) override { return setTorchMode(true); }
    ScopedAStatus getTorchStrengthLevel(int32_t*) override { return setTorchMode(false); }

private:
    const CameraMode mode_;
    const std::shared_ptr<FrameSource> source_;
    const CameraMetadata chars_;
    const std::shared_ptr<std::atomic_bool> busy_ = std::make_shared<std::atomic_bool>(false);
};

}  // namespace

std::shared_ptr<ICameraDevice> createCameraDevice(CameraMode mode, std::unique_ptr<FrameSource> source) {
    if (!source || mode.width < 2 || mode.width > 1920 || mode.width % 2 != 0 ||
        mode.height < 2 || mode.height > 1920 || mode.height % 2 != 0 || mode.fps < 1 || mode.fps > 60 ||
        (mode.facing != Facing::Front && mode.facing != Facing::Rear) || mode.sensorOrientation < 0 ||
        mode.sensorOrientation > 270 || mode.sensorOrientation % 90 != 0) return nullptr;
    auto chars = detail::characteristics(mode);
    if (chars.metadata.empty()) return nullptr;
    return ndk::SharedRefBase::make<Device>(mode, std::shared_ptr<FrameSource>(std::move(source)), std::move(chars));
}

}  // namespace pengudroid::camera
