#include "../src/cameraimport.h"

#include <cassert>
#include <cstddef>
#if __has_include(<gbm.h>)
#include <gbm.h>
static_assert(sizeof(cameraImport::GbmImportData) == sizeof(gbm_import_fd_modifier_data));
static_assert(offsetof(cameraImport::GbmImportData, numFds) == offsetof(gbm_import_fd_modifier_data, num_fds));
static_assert(offsetof(cameraImport::GbmImportData, modifier) == offsetof(gbm_import_fd_modifier_data, modifier));
#endif

int main()
{
    using cameraImport::dmaBufAttributes;
    cameraImport::GbmImportData data{640, 480, 0x3231564e, 2,
                                    {3, 3}, {672, 672}, {0, 322560}, 0};
    const std::vector<EGLint> nv12{EGL_WIDTH, 640, EGL_HEIGHT, 480,
        EGL_LINUX_DRM_FOURCC_EXT, 0x3231564e,
        0x3272, 3, 0x3273, 0, 0x3274, 672,
        0x3275, 3, 0x3276, 322560, 0x3277, 672, EGL_NONE};
    assert(dmaBufAttributes(data, 640, 480, false) == nv12);
    data.modifier = 0x00ffffffffffffffULL;
    assert(dmaBufAttributes(data, 640, 480, true) == nv12);

    data.modifier = 0x1000000200000003ULL;
    assert(dmaBufAttributes(data, 640, 480, false).empty());
    const std::vector<EGLint> tiled{EGL_WIDTH, 640, EGL_HEIGHT, 480,
        EGL_LINUX_DRM_FOURCC_EXT, 0x3231564e,
        0x3272, 3, 0x3273, 0, 0x3274, 672, 0x3443, 3, 0x3444, 0x10000002,
        0x3275, 3, 0x3276, 322560, 0x3277, 672, 0x3445, 3, 0x3446, 0x10000002, EGL_NONE};
    assert(dmaBufAttributes(data, 640, 480, true) == tiled);
    assert(dmaBufAttributes(data, 640, 481, true).empty());
    data.fds[1] = -1;
    assert(dmaBufAttributes(data, 640, 480, true).empty());
    data.numFds = 5;
    assert(dmaBufAttributes(data, 640, 480, true).empty());
}
