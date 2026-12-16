// Synthetic ARM32 encoder check. No camera, microphone, APK or network.
// Output: Annex B AVC or ADTS AAC-LC for independent FFmpeg validation.
#pragma once
#include "codec2-decode-probe.h"
#include <cmath>

class EncodeListener final : public C2Component::Listener {
public:
    explicit EncodeListener(bool video) : video(video) {}
    const bool video;
    std::mutex mutex;
    std::condition_variable changed;
    bool eos = false, failed = false;
    std::vector<uint8_t> header;
    std::vector<std::vector<uint8_t>> packets;

    void onWorkDone_nb(std::weak_ptr<C2Component>,
                       std::list<std::unique_ptr<C2Work>> work) override {
        std::lock_guard<std::mutex> guard(mutex);
        for (const auto& item : work) {
            if (item->result != C2_OK) {
                std::fprintf(stderr, "encode work status=%d\n", int(item->result));
                failed = true;
            }
            for (const auto& w : item->worklets) {
                if (w->output.flags & C2FrameData::FLAG_END_OF_STREAM) eos = true;
                for (const auto& param : w->output.configUpdate) {
                    auto csd = C2StreamInitDataInfo::output::From(param.get());
                    if (csd) header.assign(csd->m.value, csd->m.value + csd->flexCount());
                }
                for (const auto& buf : w->output.buffers) {
                    auto blocks = buf->data().linearBlocks();
                    if (blocks.size() != 1) { failed = true; continue; }
                    auto view = blocks.front().map().get();
                    if (view.error() || !view.data() || !view.capacity()) {
                        failed = true;
                        continue;
                    }
                    packets.emplace_back(view.data(), view.data() + view.capacity());
                }
            }
        }
        changed.notify_all();
    }
    void onTripped_nb(std::weak_ptr<C2Component> c,
                      std::vector<std::shared_ptr<C2SettingResult>>) override { onError_nb(c, 0); }
    void onError_nb(std::weak_ptr<C2Component>, uint32_t error) override {
        std::lock_guard<std::mutex> guard(mutex);
        std::fprintf(stderr, "encode listener error=%u\n", error);
        failed = true;
        changed.notify_all();
    }
    bool write(FILE* out) const {
        if (video) {
            if (std::fwrite(header.data(), 1, header.size(), out) != header.size()) return false;
        } else if (header.size() < 2 || header[0] != 0x12 || (header[1] & 0xf8) != 8) {
            return false; // expected AudioSpecificConfig: AAC-LC, 44100 Hz mono
        }
        for (const auto& packet : packets) {
            if (!video) {
                size_t len = packet.size() + 7;
                if (len >= 8192) return false;
                uint8_t adts[] = {0xff, 0xf1, 0x50, uint8_t(0x40 | (len >> 11)),
                    uint8_t(len >> 3), uint8_t((len << 5) | 0x1f), 0xfc};
                if (std::fwrite(adts, 1, sizeof(adts), out) != sizeof(adts)) return false;
            }
            if (std::fwrite(packet.data(), 1, packet.size(), out) != packet.size()) return false;
        }
        return true;
    }
};

static int check_native_encode(const std::shared_ptr<C2ComponentStore>& store,
                               const char* name, const char* output) {
    constexpr unsigned size = 352;
    const bool video = std::strcmp(name, "c2.android.avc.encoder") == 0;
    if (!video && std::strcmp(name, "c2.android.aac.encoder")) return 50;
    std::shared_ptr<C2Component> component;
    auto listener = std::make_shared<EncodeListener>(video);
    if (store->createComponent(name, &component) != C2_OK || !component ||
        component->setListener_vb(listener, C2_DONT_BLOCK) != C2_OK) return 51;
    std::shared_ptr<C2BlockPool> pool;
    if (video) {
        C2StreamPictureSizeInfo::input dims(0u, size, size);
        C2StreamFrameRateInfo::output fps(0u, 25.0f);
        C2StreamBitrateInfo::output bitrate(0u, 400000);
        std::vector<std::unique_ptr<C2SettingResult>> failures;
        if (component->intf()->config_vb({&dims, &fps, &bitrate}, C2_MAY_BLOCK, &failures)
                != C2_OK || !failures.empty()) return 52;
        if (android::GetCodec2BlockPool(C2BlockPool::BASIC_GRAPHIC, component, &pool)
                != C2_OK || !pool) return 53;
    }
    std::list<std::unique_ptr<C2Work>> work;
    constexpr unsigned count = 12;
    for (unsigned i = 0; i <= count; ++i) {
        auto item = std::make_unique<C2Work>();
        item->input.ordinal.frameIndex = i;
        item->input.ordinal.timestamp = video ? i * 40000ll : i * 1024000000ll / 44100;
        item->input.flags = i == count ? C2FrameData::FLAG_END_OF_STREAM : C2FrameData::flags_t(0);
        if (i < count && video) {
            std::shared_ptr<C2GraphicBlock> block;
            auto status = pool->fetchGraphicBlock(size, size, 1 /* RGBA_8888 */,
                    C2MemoryUsage(C2MemoryUsage::CPU_READ | C2MemoryUsage::CPU_WRITE), &block);
            if (status != C2_OK || !block) return 54;
            {
                auto pixels = block->map().get();
                if (pixels.error()) {
                    std::fprintf(stderr, "map RGBA error=%d\n", int(pixels.error()));
                    return 55;
                }
                if (pixels.layout().type != C2PlanarLayout::TYPE_RGBA &&
                    pixels.layout().type != C2PlanarLayout::TYPE_RGB) {
                    std::fprintf(stderr, "bad RGB layout=%u\n", unsigned(pixels.layout().type));
                    return 55;
                }
                auto layout = pixels.layout();
                for (unsigned p = 0; p < layout.numPlanes; ++p) {
                    const auto& plane = layout.planes[p];
                    for (int y = 0; y < int(size); ++y)
                        for (int x = 0; x < int(size); ++x)
                            pixels.data()[p][y * plane.rowInc + x * plane.colInc] =
                                    p == 3 ? 255 : (x + y + i * 12 + p * 35) & 255;
                }
            }
            item->input.buffers.push_back(C2Buffer::CreateGraphicBuffer(
                    block->share(C2Rect(size, size), C2Fence())));
        } else if (i < count) {
            std::vector<uint8_t> pcm(2048);
            for (unsigned s = 0; s < 1024; ++s) {
                int16_t v = 9000 * std::sin((i * 1024 + s) * 6.283185307 * 997 / 44100);
                std::memcpy(&pcm[2*s], &v, 2);
            }
            auto allocation = make_probe_input(pcm);
            if (!allocation) return 56;
            auto block = _C2BlockFactory::CreateLinearBlock(allocation);
            if (!block) return 57;
            item->input.buffers.push_back(C2Buffer::CreateLinearBuffer(block->share(0, pcm.size(), C2Fence())));
        }
        item->worklets.emplace_back(new C2Worklet);
        work.push_back(std::move(item));
    }
    if (component->start() != C2_OK) return 58;
    auto status = component->queue_nb(&work);
    if (status == C2_OK) {
        std::unique_lock<std::mutex> lock(listener->mutex);
        listener->changed.wait_for(lock, std::chrono::seconds(15), [&] {
            return listener->eos || listener->failed;
        });
    }
    auto stopped = component->stop();
    auto released = component->release();
    component.reset();
    std::lock_guard<std::mutex> guard(listener->mutex);
    std::printf("encode %s packets=%zu csd=%zu eos=%d failed=%d\n", name,
                listener->packets.size(), listener->header.size(), listener->eos, listener->failed);
    if (status || stopped || released || !listener->eos || listener->failed ||
        listener->packets.size() < count || listener->header.empty()) return 59;
    FILE* file = std::fopen(output, "wb");
    if (!file) return 60;
    bool ok = listener->write(file);
    return std::fclose(file) == 0 && ok ? 0 : 61;
}
