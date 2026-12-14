#pragma once

#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <cstdint>
#include <vector>

namespace cameraImport {
// StreamCamera's C API uses the public struct gbm_import_fd_modifier_data
// for SC_HANDLE_TYPE_GBM_IMPORT_DATA. The SDK need not provide gbm.h: we
// only read the descriptor and EGL imports it without linking libgbm.
struct GbmImportData {
    uint32_t width, height, format, numFds;
    int fds[4], strides[4], offsets[4];
    uint64_t modifier;
};

inline std::vector<EGLint> dmaBufAttributes(const GbmImportData &data, uint16_t width,
                                            uint16_t height, bool supportsModifiers)
{
    constexpr uint64_t invalidModifier = 0x00ffffffffffffffULL; // DRM_FORMAT_MOD_INVALID
    if (!width || !height || data.width != width || data.height != height || !data.format ||
            !data.numFds || data.numFds > 4 || (data.numFds == 4 && !supportsModifiers) ||
            (!supportsModifiers && data.modifier != 0 && data.modifier != invalidModifier))
        return {};
    constexpr EGLint fd[] = {0x3272, 0x3275, 0x3278, 0x3440};
    constexpr EGLint offset[] = {0x3273, 0x3276, 0x3279, 0x3441};
    constexpr EGLint pitch[] = {0x3274, 0x3277, 0x327a, 0x3442};
    constexpr EGLint modifierLo[] = {0x3443, 0x3445, 0x3447, 0x3449};
    std::vector<EGLint> attributes{EGL_WIDTH, width, EGL_HEIGHT, height,
                                    EGL_LINUX_DRM_FOURCC_EXT, EGLint(data.format)};
    for (uint32_t i = 0; i < data.numFds; ++i) {
        if (data.fds[i] < 0 || data.offsets[i] < 0 || data.strides[i] <= 0)
            return {};
        attributes.insert(attributes.end(), {fd[i], data.fds[i], offset[i], data.offsets[i],
                                            pitch[i], data.strides[i]});
        if (supportsModifiers && data.modifier != invalidModifier)
            attributes.insert(attributes.end(), {modifierLo[i], EGLint(data.modifier & 0xffffffff),
                                                modifierLo[i] + 1, EGLint(data.modifier >> 32)});
    }
    attributes.push_back(EGL_NONE);
    return attributes;
}
}
