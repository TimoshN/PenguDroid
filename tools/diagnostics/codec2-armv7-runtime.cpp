// Source-compiled C ABI boundary for the opt-in ARM32 Android player.
// Real Codec2 factories, objects and CPU allocations; no fabricated codecs.
#include <C2PlatformSupport.h>
#include <C2DmaBufAllocator.h>
#include <codec2/hidl/1.0/ComponentStore.h>
#include <cutils/ashmem.h>
#include <cutils/native_handle.h>
#include <dlfcn.h>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <unistd.h>

extern "C" void* pengudroid_codec2_arm32_store() {
    using Store = android::hardware::media::c2::V1_0::utils::ComponentStore;
    static android::sp<Store> store = []() -> android::sp<Store> {
        using Factory = std::tuple<C2String, C2ComponentFactory::CreateCodec2FactoryFunc,
                                   C2ComponentFactory::DestroyCodec2FactoryFunc>;
        std::vector<Factory> factories;
        auto enabled = [](const char* name) {
            const char* value = std::getenv(name);
            return value && std::strcmp(value, "1") == 0;
        };
        auto add = [&](const char* name) {
            // Look up each plugin's own factory without publishing its generic
            // CreateCodec2Factory/DestroyCodec2Factory into the global scope.
            void* plugin = dlopen(name, RTLD_NOW | RTLD_LOCAL);
            if (!plugin) {
                std::fprintf(stderr, "[codec2-arm32] %s load: %s\n", name, dlerror());
                return;
            }
            auto create = reinterpret_cast<C2ComponentFactory::CreateCodec2FactoryFunc>(
                dlsym(plugin, "CreateCodec2Factory"));
            auto destroy = reinterpret_cast<C2ComponentFactory::DestroyCodec2FactoryFunc>(
                dlsym(plugin, "DestroyCodec2Factory"));
            if (!create || !destroy) {
                std::fprintf(stderr, "[codec2-arm32] %s missing factory symbols\n", name);
                dlclose(plugin);
                return;
            }
            // Factory function pointers are kept for the life of this store.
            factories.emplace_back(name, create, destroy);
        };
        if (enabled("PENGUDROID_STREAMCAMERA") || enabled("PENGUDROID_CODEC2_AVC")) {
            add("libcodec2_soft_avcdec.so");
        }
        if (enabled("PENGUDROID_CODEC2_AAC")) add("libcodec2_soft_aacdec.so");
        if (factories.empty()) return nullptr;
        auto platform = android::GetTestComponentStore(std::move(factories));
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
