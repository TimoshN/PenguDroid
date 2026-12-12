// Source-compiled C ABI boundary for the opt-in ARM32 Android player.
// Real Codec2 factories, objects and CPU allocations; no fabricated codecs.
#include <C2PlatformSupport.h>
#include <C2DmaBufAllocator.h>
#include <codec2/hidl/1.0/ComponentStore.h>
#include <cutils/ashmem.h>
#include <cutils/native_handle.h>
#include <dlfcn.h>
#include <cstdio>
#include <unistd.h>

extern "C" void* pengudroid_codec2_arm32_store() {
    using Store = android::hardware::media::c2::V1_0::utils::ComponentStore;
    static android::sp<Store> store = []() -> android::sp<Store> {
        void* plugin = dlopen("libcodec2_soft_avcdec.so", RTLD_NOW | RTLD_GLOBAL);
        if (!plugin) { std::fprintf(stderr, "[codec2-arm32] AVC load: %s\n", dlerror()); return nullptr; }
        auto create = reinterpret_cast<C2ComponentFactory::CreateCodec2FactoryFunc>(
            dlsym(plugin, "CreateCodec2Factory"));
        auto destroy = reinterpret_cast<C2ComponentFactory::DestroyCodec2FactoryFunc>(
            dlsym(plugin, "DestroyCodec2Factory"));
        if (!create || !destroy) return nullptr;
        auto platform = android::GetTestComponentStore({{"libcodec2_soft_avcdec.so", create, destroy}});
        return platform ? new Store(platform) : nullptr;
    }();
    return store.get();
}

// Called only by the ARM32 shim's explicit experimental-player interposition.
// C++ owns std::shared_ptr construction and C2MemoryUsage argument lowering.
extern "C" c2_status_t pengudroid_codec2_arm32_import(
        const C2Handle* handle, std::shared_ptr<C2LinearAllocation>* output) {
    if (!output) return C2_BAD_VALUE;
    android::C2DmaBufAllocator allocator(android::C2PlatformAllocatorStore::ION);
    return allocator.priorLinearAllocation(handle, output);
}

extern "C" c2_status_t pengudroid_codec2_arm32_allocate(
        uint32_t capacity, C2MemoryUsage usage, std::shared_ptr<C2LinearAllocation>* output) {
    if (!output || !capacity || capacity > 64 * 1024 * 1024) return C2_BAD_VALUE;
    // CPU input buffers only; no dma_heap/ION allocation or DMA claim.
    if (usage.expected & ~(C2MemoryUsage::CPU_READ | C2MemoryUsage::CPU_WRITE)) return C2_CANNOT_DO;
    *output = nullptr;
    int fd = ashmem_create_region("codec2-arm32-input", capacity);
    if (fd < 0) return C2_NO_MEMORY;
    native_handle_t* handle = native_handle_create(1, 3);
    if (!handle) { close(fd); return C2_NO_MEMORY; }
    handle->data[0] = fd;
    handle->data[1] = capacity;
    handle->data[2] = 0;
    handle->data[3] = 0xc2696f00; // API-37 C2HandleBuf (also ION's handle header).
    c2_status_t status = pengudroid_codec2_arm32_import(reinterpret_cast<C2Handle*>(handle), output);
    if (status != C2_OK) { native_handle_close(handle); native_handle_delete(handle); }
    return status;
}
