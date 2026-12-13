// SPDX-License-Identifier: Apache-2.0

#include "camera_device_internal.h"

#include <aidl/android/hardware/camera/device/CameraBlob.h>
#include <cutils/native_handle.h>
#include <ui/GraphicBufferMapper.h>
#include <ui/Rect.h>

#include <algorithm>
#include <cstddef>
#include <cstring>

namespace pengudroid::camera::detail {
namespace {

using device::CameraBlob;
using device::Stream;
using graphics::BufferUsage;
using graphics::PixelFormat;
using aidl::android::hardware::common::NativeHandle;

constexpr uint32_t kWrite = static_cast<uint32_t>(BufferUsage::CPU_WRITE_OFTEN);
static_assert(sizeof(CameraBlob) == kJpegFooterSize);

bool copyPlane(const uint8_t* src, void* dest, size_t rowStride, size_t pixelStride, size_t width,
               size_t height) {
    if (!dest || !pixelStride || pixelStride > 16 || rowStride <= (width - 1) * pixelStride ||
        rowStride > 65536) {
        return false;
    }
    auto* out = static_cast<uint8_t*>(dest);
    for (size_t y = 0; y < height; ++y) {
        if (pixelStride == 1) {
            std::memcpy(out + y * rowStride, src + y * width, width);
        } else {
            for (size_t x = 0; x < width; ++x) {
                out[y * rowStride + x * pixelStride] = src[y * width + x];
            }
        }
    }
    return true;
}

class GrallocBuffer final : public OutputBuffer {
public:
    GrallocBuffer(buffer_handle_t handle, const Stream& stream)
        : handle_(handle), width_(stream.width), height_(stream.height),
          size_(stream.bufferSize), jpeg_(stream.format == PixelFormat::BLOB) {}
    ~GrallocBuffer() override {
        android::GraphicBufferMapper::get().freeBuffer(handle_);
    }

    bool write(const CameraFrame& frame, const Settings& settings,
               ndk::ScopedFileDescriptor* releaseFence) override {
        auto& mapper = android::GraphicBufferMapper::get();
        bool wrote = false;
        if (jpeg_) {
            auto jpeg = encodeJpeg(frame, width_, height_, settings);
            if (!jpeg || jpeg->size > static_cast<size_t>(size_ - kJpegFooterSize)) return false;
            void* data = nullptr;
            if (mapper.lock(handle_, kWrite, android::Rect(size_, 1), &data) != 0) return false;
            if (data) {
                auto* out = static_cast<uint8_t*>(data);
                auto* footer = out + size_ - kJpegFooterSize;
                const int32_t jpegId = static_cast<int32_t>(device::CameraBlobId::JPEG);
                const int32_t bytes = static_cast<int32_t>(jpeg->size);
                std::memcpy(out, jpeg->data.get(), jpeg->size);
                std::memset(footer, 0, kJpegFooterSize);
                std::memcpy(footer + offsetof(CameraBlob, blobId), &jpegId, sizeof(jpegId));
                std::memcpy(footer + offsetof(CameraBlob, blobSizeBytes), &bytes, sizeof(bytes));
                wrote = true;
            }
        } else {
            android_ycbcr layout{};
            if (mapper.lockYCbCr(handle_, kWrite, android::Rect(width_, height_), &layout) != 0) {
                return false;
            }
            const auto* y = frame.i420.data();
            const auto* u = y + width_ * height_;
            const auto* v = u + (width_ * height_) / 4;
            wrote = copyPlane(y, layout.y, layout.ystride, 1, width_, height_) &&
                    copyPlane(u, layout.cb, layout.cstride, layout.chroma_step, width_ / 2, height_ / 2) &&
                    copyPlane(v, layout.cr, layout.cstride, layout.chroma_step, width_ / 2, height_ / 2);
        }

        android::base::unique_fd fence;
        const auto status = mapper.unlock(handle_, &fence);
        releaseFence->set(fence.release());
        return status == 0 && wrote;
    }

private:
    buffer_handle_t handle_;
    int32_t width_, height_, size_;
    bool jpeg_;
};

}  // namespace

std::shared_ptr<OutputBuffer> importBuffer(const Stream& stream, const NativeHandle& handle) {
    if (handle.fds.empty() || handle.fds.size() > 16 || handle.ints.size() > 128) return nullptr;

    // The fd slots borrow Binder's fds. importBufferNoValidate clones the
    // native handle, so delete the temporary structure without closing them.
    const std::unique_ptr<native_handle_t, decltype(&native_handle_delete)> raw(
            native_handle_create(handle.fds.size(), handle.ints.size()), native_handle_delete);
    if (!raw) return nullptr;
    for (size_t i = 0; i < handle.fds.size(); ++i) {
        if (handle.fds[i].get() < 0) return nullptr;
        raw->data[i] = handle.fds[i].get();
    }
    std::copy(handle.ints.begin(), handle.ints.end(), raw->data + handle.fds.size());

    auto& mapper = android::GraphicBufferMapper::get();
    buffer_handle_t imported = nullptr;
    if (mapper.importBufferNoValidate(raw.get(), &imported) != 0 || !imported) return nullptr;
    const bool jpeg = stream.format == PixelFormat::BLOB;
    uint64_t width = 0, height = 0, layers = 0, usage = 0, allocation = 0;
    android::ui::PixelFormat format{};
    if (mapper.getWidth(imported, &width) != 0 || width != static_cast<uint64_t>(
                jpeg ? stream.bufferSize : stream.width) ||
        mapper.getHeight(imported, &height) != 0 || height != static_cast<uint64_t>(
                jpeg ? 1 : stream.height) ||
        mapper.getLayerCount(imported, &layers) != 0 || layers != 1 ||
        mapper.getPixelFormatRequested(imported, &format) != 0 ||
        static_cast<int32_t>(format) != static_cast<int32_t>(stream.format) ||
        mapper.getUsage(imported, &usage) != 0 ||
        (usage & static_cast<uint64_t>(BufferUsage::PROTECTED)) ||
        (jpeg && (mapper.getAllocationSize(imported, &allocation) != 0 || allocation < width))) {
        mapper.freeBuffer(imported);
        return nullptr;
    }
    return std::make_shared<GrallocBuffer>(imported, stream);
}

}  // namespace pengudroid::camera::detail
