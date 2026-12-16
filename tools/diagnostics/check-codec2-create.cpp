// Experimental ARM32 C++ store/component smoke test, loaded by
// check-codec2-hidl-load.c in a private process, never into the user's app.
#include <C2Config.h>
#include <C2PlatformSupport.h>
#include <codec2/hidl/1.0/ComponentStore.h>
#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <dlfcn.h>
#include <hidl/HidlTransportSupport.h>
#include "codec2-decode-probe.h"
#include "codec2-encode-probe.h"

namespace hidl_c2 = android::hardware::media::c2::V1_0;
using Store = hidl_c2::utils::ComponentStore;

// Component::initListener requires a real listener even if no work is queued.
// A null listener is invalid and is dereferenced during linkToDeath().
class ProbeListener final : public hidl_c2::IComponentListener {
public:
    std::atomic<unsigned> errors{0};
    android::hardware::Return<void> onWorkDone(const hidl_c2::WorkBundle&) override {
        return android::hardware::Void();
    }
    android::hardware::Return<void> onTripped(
            const android::hardware::hidl_vec<hidl_c2::SettingResult>&) override {
        return android::hardware::Void();
    }
    android::hardware::Return<void> onError(hidl_c2::Status status, uint32_t error) override {
        ++errors;
        std::fprintf(stderr, "listener error: status=%d error=%u\n", int(status), error);
        return android::hardware::Void();
    }
    android::hardware::Return<void> onFramesRendered(
            const android::hardware::hidl_vec<RenderedFrame>&) override {
        return android::hardware::Void();
    }
    android::hardware::Return<void> onInputBuffersReleased(
            const android::hardware::hidl_vec<InputBuffer>&) override {
        return android::hardware::Void();
    }
};

extern "C" int pengudroid_check_codec2_create(const char* name) {
    const char* plugin = std::getenv("PENGUDROID_CODEC2_PROBE_FACTORY");
    std::printf("Creating real %s store\n", plugin ? "single-factory test" : "platform");
    std::fflush(stdout);
    std::shared_ptr<C2ComponentStore> platform;
    if (plugin) {
        // Use the stock VNDK's explicit test-store API with a real codec
        // factory. No fabricated traits or component implementations. The
        // default store aborts when any required software plugin is absent.
        void* handle = dlopen(plugin, RTLD_NOW | RTLD_GLOBAL);
        if (!handle) {
            std::fprintf(stderr, "factory dlopen: %s\n", dlerror());
            return 18;
        }
        auto create = reinterpret_cast<C2ComponentFactory::CreateCodec2FactoryFunc>(
            dlsym(handle, "CreateCodec2Factory"));
        auto destroy = reinterpret_cast<C2ComponentFactory::DestroyCodec2FactoryFunc>(
            dlsym(handle, "DestroyCodec2Factory"));
        if (!create || !destroy) return 19;
        platform = android::GetTestComponentStore({{plugin, create, destroy}});
    } else {
        platform = android::GetCodec2PlatformComponentStore();
    }
    if (!platform) return 10;
    std::printf("Creating real HIDL ComponentStore (sizeof=%zu)\n", sizeof(Store));
    std::fflush(stdout);
    android::sp<hidl_c2::IComponentStore> store;
    if (std::getenv("PENGUDROID_CODEC2_PROBE_IPC")) {
        std::puts("Using HIDL servicemanager/Codec2 proxy");
        std::fflush(stdout);
        android::hardware::configureRpcThreadpool(1, false);
        store = hidl_c2::IComponentStore::getService("default");
    } else {
        store = new Store(platform);
    }
    if (!store) return 21;
    bool listed = false, found = false;
    auto list = store->listComponents([&](hidl_c2::Status status, const auto& traits) {
        std::printf("listComponents: status=%d count=%zu\n", int(status), traits.size());
        listed = status == hidl_c2::Status::OK;
        for (const auto& trait : traits) {
            std::printf("  %s (%s)\n", trait.name.c_str(), trait.mediaType.c_str());
            if (trait.name == name) found = true;
        }
        std::fflush(stdout);
    });
    if (!list.isOk() || !listed) return 11;

    android::sp<ProbeListener> listener = new ProbeListener;
    bool negative = false;
    auto absent = store->createComponent("c2.pengudroid.nonexistent.decoder", listener, nullptr,
        [&](hidl_c2::Status status, const auto& component) {
            // API-37 ComponentStore.cpp casts the native C2 status directly.
            // Its C2_NOT_FOUND is +ENOENT, while the frozen HIDL enum lists
            // -ENOENT. Report that discrepancy instead of silently treating
            // the two constants as interchangeable.
            negative = status == static_cast<hidl_c2::Status>(C2_NOT_FOUND)
                && component == nullptr;
            std::printf("missing component: status=%d native_not_found=%d hidl_not_found=%d null=%d\n",
                int(status), int(C2_NOT_FOUND), int(hidl_c2::Status::NOT_FOUND), component == nullptr);
        });
    if (!absent.isOk() || !negative) return 12;
    if (!found) {
        std::printf("Requested component is not advertised: %s\n", name);
        return 13;
    }

    android::sp<hidl_c2::IComponent> component;
    bool created = false;
    auto create = store->createComponent(name, listener, nullptr,
        [&](hidl_c2::Status status, const auto& value) {
            component = value;
            created = status == hidl_c2::Status::OK && component != nullptr;
            std::printf("createComponent: status=%d null=%d\n", int(status), component == nullptr);
            std::fflush(stdout);
        });
    if (!create.isOk() || !created) return 14;
    const bool opus = std::strcmp(name, "c2.android.opus.decoder") == 0;
    if (opus || std::strcmp(name, "c2.android.aac.decoder") == 0) {
        // Native decoded blocks alone do not prove MediaCodec can publish
        // the AudioFormat keys. Its HIDL reflector must see the real factory
        // descriptors as well as the restricted store's own descriptors.
        C2StreamSampleRateInfo::output rate(0u, 48000);
        C2StreamChannelCountInfo::output channels(0u, opus ? 1 : 2);
        android::hardware::hidl_vec<uint32_t> indices = {
            rate.coreIndex().coreIndex(), channels.coreIndex().coreIndex()
        };
        bool described = false;
        auto query = store->getStructDescriptors(indices, [&](hidl_c2::Status status, const auto& descs) {
            described = status == hidl_c2::Status::OK && descs.size() == indices.size();
            for (size_t i = 0; described && i < descs.size(); ++i) {
                described = descs[i].type == indices[i] && descs[i].fields.size() != 0;
            }
            std::printf("%s output descriptors: status=%d count=%zu valid=%d\n",
                        opus ? "Opus" : "AAC", int(status), descs.size(), described);
        });
        if (!query.isOk() || !described) return 22;
    }
    auto started = component->start();
    if (!started.isOk()) {
        std::fprintf(stderr, "start transport failed: %s\n", started.description().c_str());
        return 15;
    }
    auto start_status = hidl_c2::Status(started);
    std::printf("component start status=%d\n", int(start_status));
    std::fflush(stdout);
    auto stopped = component->stop();
    if (!stopped.isOk()) return 16;
    auto stop_status = hidl_c2::Status(stopped);
    std::printf("component stop status=%d\n", int(stop_status));
    std::fflush(stdout);
    auto released = component->release();
    if (!released.isOk()) return 17;
    auto release_status = hidl_c2::Status(released);
    std::printf("component release status=%d\n", int(release_status));
    std::fflush(stdout);
    if (start_status != hidl_c2::Status::OK) return 15;
    if (stop_status != hidl_c2::Status::OK) return 16;
    if (release_status != hidl_c2::Status::OK) return 17;
    component.clear();
    if (listener->errors.load() != 0) return 20;
    store.clear();
    std::puts("Store/create/start/stop/release smoke test passed");
    if (const char* output = std::getenv("PENGUDROID_CODEC2_ENCODE_OUTPUT")) {
        return check_native_encode(platform, name, output);
    }
    if (const char* input = std::getenv("PENGUDROID_CODEC2_PROBE_INPUT")) {
        return check_native_decode(platform, name, input,
            std::getenv("PENGUDROID_CODEC2_PROBE_OUTPUT"));
    }
    platform.reset();
    std::puts("No decoding requested");
    return 0;
}
