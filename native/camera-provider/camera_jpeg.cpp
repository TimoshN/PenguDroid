// SPDX-License-Identifier: Apache-2.0

#include "camera_device_internal.h"

#include <algorithm>
#include <csetjmp>
#include <cstdio>
#include <jpeglib.h>
#include <utility>

namespace pengudroid::camera::detail {
namespace {

struct JpegError {
    jpeg_error_mgr base{};
    std::jmp_buf jump;
};

struct JpegEncoder {
    jpeg_compress_struct info{};
    JpegError error{};
    unsigned char* data = nullptr;
    unsigned long size = 0;

    ~JpegEncoder() {
        jpeg_destroy_compress(&info);
        std::free(data);
    }
};

void jpegError(j_common_ptr common) {
    auto* error = reinterpret_cast<JpegError*>(common->err);
    std::longjmp(error->jump, 1);
}

}  // namespace

std::optional<JpegImage> encodeJpeg(const CameraFrame& frame, int width, int height,
                                        const Settings& settings) {
    auto jpeg = std::make_unique<JpegEncoder>();
    const int rotation = settings.jpegOrientation;
    const bool sideways = rotation == 90 || rotation == 270;
    const int outWidth = sideways ? height : width;
    const int outHeight = sideways ? width : height;
    std::vector<uint8_t> rgb(outWidth * 3);
    auto* c = &jpeg->info;
    c->err = jpeg_std_error(&jpeg->error.base);
    jpeg->error.base.error_exit = jpegError;
    // Storage owning both the compressor state and the scanline is established
    // before setjmp, so a libjpeg error cannot skip a C++ destructor.
    if (setjmp(jpeg->error.jump)) return std::nullopt;
    jpeg_create_compress(c);
    jpeg_mem_dest(c, &jpeg->data, &jpeg->size);
    c->image_width = outWidth;
    c->image_height = outHeight;
    c->input_components = 3;
    c->in_color_space = JCS_RGB;
    jpeg_set_defaults(c);
    jpeg_set_quality(c, settings.jpegQuality, TRUE);
    jpeg_start_compress(c, TRUE);

    const int area = width * height;
    const auto clamp = [](int v) { return std::clamp(v / 256, 0, 255); };
    while (c->next_scanline < c->image_height) {
        const int row = static_cast<int>(c->next_scanline);
        for (int col = 0; col < outWidth; ++col) {
            int x = col;
            int y = row;
            switch (rotation) {
                case 90:  x = row; y = height - 1 - col; break;
                case 180: x = width - 1 - col; y = height - 1 - row; break;
                case 270: x = width - 1 - row; y = col; break;
            }
            const int chroma = (y / 2) * (width / 2) + x / 2;
            const int luma = 298 * std::max(0, frame.i420[y * width + x] - 16) + 128;
            const int u = frame.i420[area + chroma] - 128;
            const int v = frame.i420[area + area / 4 + chroma] - 128;
            rgb[col * 3] = clamp(luma + 409 * v);
            rgb[col * 3 + 1] = clamp(luma - 100 * u - 208 * v);
            rgb[col * 3 + 2] = clamp(luma + 516 * u);
        }
        JSAMPROW scanline = rgb.data();
        jpeg_write_scanlines(c, &scanline, 1);
    }
    jpeg_finish_compress(c);
    JpegImage result;
    result.data.reset(std::exchange(jpeg->data, nullptr));
    result.size = jpeg->size;
    return result;
}

}  // namespace pengudroid::camera::detail
