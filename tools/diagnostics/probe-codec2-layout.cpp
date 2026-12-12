// Compile only with Android's C2 headers and a target-matched libc++.
// This object never runs in the app and does not install a decoder hook.
#include <C2Work.h>
#include <cstddef>
#include <cstdint>
#include <functional>
#include <memory>

static_assert(sizeof(std::shared_ptr<void>) == 2 * sizeof(void*));
static_assert(sizeof(std::function<void(void*)>) == 6 * sizeof(void*));
static_assert(offsetof(C2Work, input) + offsetof(C2FrameData, ordinal)
    + offsetof(C2WorkOrdinalStruct, timestamp) == (sizeof(void*) == 4 ? 16 : 24));
static_assert(offsetof(C2Work, input) + offsetof(C2FrameData, ordinal)
    + offsetof(C2WorkOrdinalStruct, frameIndex) == (sizeof(void*) == 4 ? 24 : 32));

// Read this section with llvm-objdump -s -j .pengudroid_c2_abi. Entries are
// uint32_t values in target byte order (both Aurora ARM targets are LE).
extern "C" {
__attribute__((used, section(".pengudroid_c2_abi")))
extern const uint32_t pengudroid_codec2_layout[] = {
    1, // format version
    sizeof(void*),
    sizeof(C2Work),
    offsetof(C2Work, input),
    offsetof(C2Work, input) + offsetof(C2FrameData, ordinal)
        + offsetof(C2WorkOrdinalStruct, timestamp),
    offsetof(C2Work, input) + offsetof(C2FrameData, ordinal)
        + offsetof(C2WorkOrdinalStruct, frameIndex),
    sizeof(std::shared_ptr<void>),
    sizeof(std::function<void(void*)>),
    alignof(std::function<void(void*)>),
};
}
