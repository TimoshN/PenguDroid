// Private native-C2 data-path check, not a Binder transport or presentation test.
// Input: repeated little-endian (u32 access-unit bytes, u64 PTS-us, payload).
// Compressed input uses real C2DmaBufAllocation objects importing CPU ashmem FDs.
// This does not claim that ashmem is a hardware DMA buffer.
#pragma once
#include <C2BlockInternal.h>
#include <C2DmaBufAllocator.h>
#include <C2AllocatorIon.h>
#include <C2Work.h>
#include <cutils/ashmem.h>
#include <cutils/native_handle.h>
#include <sys/mman.h>
#include <unistd.h>
#include <algorithm>
#include <chrono>
#include <condition_variable>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <vector>

static std::shared_ptr<C2LinearAllocation> make_probe_input(const std::vector<uint8_t>& bytes) {
    if (std::getenv("PENGUDROID_CODEC2_PROBE_RUNTIME_ALLOC")) {
        // Exercise the same original ION virtual entry that the old-kernel
        // platform store selects. The opt-in shim must route this to real
        // CPU allocations without depending on the incompatible ION ioctls.
        android::C2AllocatorIon allocator(android::C2PlatformAllocatorStore::ION);
        std::shared_ptr<C2LinearAllocation> result;
        auto status = allocator.newLinearAllocation(bytes.size(),
            C2MemoryUsage(C2MemoryUsage::CPU_READ | C2MemoryUsage::CPU_WRITE), &result);
        if (status != C2_OK || !result) return nullptr;
        void* memory = nullptr;
        if (result->map(0, bytes.size(), C2MemoryUsage(C2MemoryUsage::CPU_WRITE),
                        nullptr, &memory) != C2_OK || !memory) return nullptr;
        std::memcpy(memory, bytes.data(), bytes.size());
        if (result->unmap(memory, bytes.size(), nullptr) != C2_OK) return nullptr;
        return result;
    }
    int fd = ashmem_create_region("codec2-probe-input", bytes.size());
    if (fd < 0) return nullptr;
    void* memory = mmap(nullptr, bytes.size(), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (memory == MAP_FAILED) { close(fd); return nullptr; }
    std::memcpy(memory, bytes.data(), bytes.size());
    munmap(memory, bytes.size());
    native_handle_t* handle = native_handle_create(1, 3);
    if (!handle) { close(fd); return nullptr; }
    handle->data[0] = fd;
    handle->data[1] = bytes.size();
    handle->data[2] = 0;
    // API-37 C2HandleBuf: fd, sizeLo, sizeHi, '\\xc2io\\x00' magic.
    handle->data[3] = 0xc2696f00;
    // Do not select the platform's legacy ION implementation on Linux 4.9:
    // the API-37 libion ioctl dialect is incompatible there. We only import
    // CPU memory, not allocate a hardware DMA buffer or open a dma_heap.
    android::C2DmaBufAllocator allocator(android::C2PlatformAllocatorStore::ION);
    std::shared_ptr<C2LinearAllocation> result;
    if (allocator.priorLinearAllocation(reinterpret_cast<C2Handle*>(handle), &result) != C2_OK) {
        native_handle_close(handle);
        native_handle_delete(handle);
    }
    return result;
}

class DecodeListener final : public C2Component::Listener {
public:
    std::mutex mutex;
    std::condition_variable changed;
    FILE* output;
    const unsigned width, height;
    const bool audio;
    unsigned frames = 0, errors = 0, returned = 0;
    bool eos = false;
    std::vector<int64_t> timestamps;
    DecodeListener(FILE* file, unsigned w, unsigned h, bool a)
        : output(file), width(w), height(h), audio(a) {}
    void onWorkDone_nb(std::weak_ptr<C2Component>,
                       std::list<std::unique_ptr<C2Work>> work) override {
        std::lock_guard<std::mutex> guard(mutex);
        for (auto& item : work) {
            ++returned;
            if (item->result != C2_OK) {
                ++errors;
                std::fprintf(stderr, "decode work error=%d\n", int(item->result));
            }
            for (auto& worklet : item->worklets) {
                if (worklet->output.flags & C2FrameData::FLAG_END_OF_STREAM) eos = true;
                for (auto& buffer : worklet->output.buffers) {
                    if (audio) {
                        auto blocks = buffer->data().linearBlocks();
                        if (blocks.size() != 1) { ++errors; continue; }
                        auto pcm = blocks.front().map().get();
                        if (pcm.error() != C2_OK || !pcm.data() || !pcm.capacity()
                                || (pcm.capacity() & 1)
                                || std::fwrite(pcm.data(), 1, pcm.capacity(), output) != pcm.capacity()) {
                            ++errors;
                            continue;
                        }
                        const int64_t pts = worklet->output.ordinal.timestamp.peekll();
                        timestamps.push_back(pts);
                        std::printf("decoded PCM block=%u pts=%lld bytes=%u\n", ++frames,
                                    static_cast<long long>(pts), pcm.capacity());
                        std::fflush(stdout);
                        continue;
                    }
                    for (auto& block : buffer->data().graphicBlocks()) {
                        auto view = block.map().get();
                        auto crop = view.crop();
                        const auto& layout = view.layout();
                        if (view.error() != C2_OK || crop.width != width || crop.height != height
                                || layout.type != C2PlanarLayout::TYPE_YUV || layout.numPlanes != 3) {
                            ++errors;
                            std::fprintf(stderr, "bad decoded view: error=%d crop=%ux%u planes=%u\n",
                                int(view.error()), crop.width, crop.height, layout.numPlanes);
                            continue;
                        }
                        for (unsigned plane = 0; plane < 3; ++plane) {
                            const auto& info = layout.planes[plane];
                            const unsigned w = plane ? (width + 1) / 2 : width;
                            const unsigned h = plane ? (height + 1) / 2 : height;
                            if (!view.data()[plane] || info.rowInc <= 0 || info.colInc <= 0) {
                                ++errors;
                                break;
                            }
                            for (unsigned y = 0; y < h; ++y) {
                                for (unsigned x = 0; x < w; ++x) {
                                    uint8_t sample = view.data()[plane][y * info.rowInc + x * info.colInc];
                                    if (std::fwrite(&sample, 1, 1, output) != 1) ++errors;
                                }
                            }
                        }
                        const int64_t pts = worklet->output.ordinal.timestamp.peekll();
                        timestamps.push_back(pts);
                        ++frames;
                        std::printf("decoded frame=%u pts=%lld crop=%ux%u\n", frames,
                                    static_cast<long long>(pts), crop.width, crop.height);
                        std::fflush(stdout);
                    }
                }
            }
        }
        changed.notify_all();
    }
    void onTripped_nb(std::weak_ptr<C2Component>,
                       std::vector<std::shared_ptr<C2SettingResult>>) override {
        std::lock_guard<std::mutex> guard(mutex);
        ++errors;
        changed.notify_all();
    }
    void onError_nb(std::weak_ptr<C2Component>, uint32_t error) override {
        std::lock_guard<std::mutex> guard(mutex);
        ++errors;
        std::fprintf(stderr, "native listener error=%u\n", error);
        changed.notify_all();
    }
};

static int check_native_decode(const std::shared_ptr<C2ComponentStore>& store,
                                const char* name, const char* input, const char* output) {
    std::unique_ptr<FILE, int(*)(FILE*)> in(std::fopen(input, "rb"), std::fclose);
    std::unique_ptr<FILE, int(*)(FILE*)> out(
        output ? std::fopen(output, "wb") : nullptr, std::fclose);
    if (!in || !out) return 30;
    std::shared_ptr<C2Component> component;
    auto dimension = [](const char* key, unsigned fallback) -> unsigned {
        const char* text = std::getenv(key);
        if (!text) return fallback;
        char* end = nullptr;
        const auto value = std::strtoul(text, &end, 10);
        return end != text && *end == '\0' && value >= 1 && value <= 8192 ? value : 0;
    };
    const unsigned width = dimension("PENGUDROID_CODEC2_PROBE_WIDTH", 160);
    const unsigned height = dimension("PENGUDROID_CODEC2_PROBE_HEIGHT", 96);
    if (!width || !height) return 30;
    const bool opus = std::strcmp(name, "c2.android.opus.decoder") == 0;
    const bool mp3 = std::strcmp(name, "c2.android.mp3.decoder") == 0;
    const bool vorbis = std::strcmp(name, "c2.android.vorbis.decoder") == 0;
    const bool audio = opus || mp3 || vorbis || std::strcmp(name, "c2.android.flac.decoder") == 0
            || std::strcmp(name, "c2.android.aac.decoder") == 0;
    const unsigned headers = !audio || mp3 ? 0u : opus ? 3u : vorbis ? 2u : 1u;
    auto listener = std::make_shared<DecodeListener>(out.get(), width, height, audio);
    auto status = store->createComponent(name, &component);
    if (status != C2_OK || !component) return 31;
    if (component->setListener_vb(listener, C2_DONT_BLOCK) != C2_OK) return 32;
    std::list<std::unique_ptr<C2Work>> work;
    unsigned inputs = 0;
    std::vector<int64_t> expected_pts;
    while (true) {
        uint8_t header[12];
        size_t got = std::fread(header, 1, sizeof(header), in.get());
        if (got == 0 && std::feof(in.get())) break;
        if (got != sizeof(header) || inputs >= 32) return 34;
        uint32_t size = 0;
        uint64_t pts = 0;
        for (unsigned i = 0; i < 4; ++i) size |= uint32_t(header[i]) << (8 * i);
        for (unsigned i = 0; i < 8; ++i) pts |= uint64_t(header[4 + i]) << (8 * i);
        if (size == 0 || size > 256 * 1024 || pts > 60000000) return 35;
        std::vector<uint8_t> bytes(size);
        if (std::fread(bytes.data(), 1, size, in.get()) != size) return 36;
        auto allocation = make_probe_input(bytes);
        if (!allocation) return 37;
        auto block = _C2BlockFactory::CreateLinearBlock(allocation);
        if (!block) return 37;
        auto item = std::make_unique<C2Work>();
        // AAC has one AudioSpecificConfig. Opus has OpusHead, codec delay
        // and seek pre-roll in ns. Supply post-pre-skip PTS for Opus data.
        const bool config = inputs < headers;
        item->input.flags = config ? C2FrameData::FLAG_CODEC_CONFIG : C2FrameData::flags_t(0);
        // The first Vorbis packet primes overlap-add and yields no PCM.
        if (!config && !(vorbis && inputs == headers)) expected_pts.push_back(pts);
        item->input.ordinal.timestamp = pts;
        item->input.ordinal.frameIndex = inputs++;
        item->input.buffers.push_back(C2Buffer::CreateLinearBuffer(block->share(0, size, C2Fence())));
        auto input_view = item->input.buffers.back()->data().linearBlocks().front().map().get();
        std::printf("input frame=%u bytes=%u allocation=%u block=%u view=%u map=%d\n",
            inputs - 1, size, allocation->capacity(), block->capacity(), input_view.capacity(),
            int(input_view.error()));
        std::fflush(stdout);
        if (input_view.error() != C2_OK || input_view.capacity() != size) return 39;
        item->worklets.emplace_back(new C2Worklet);
        work.push_back(std::move(item));
    }
    in.reset();
    if (expected_pts.empty()) return 34;
    // The 48 kHz MPEG-1 Layer III fixture has 1152 samples per frame.
    // PacketVideo trims 529 samples initially and drains that delay at EOS.
    if (mp3) expected_pts.push_back((inputs * 1152ll - 529) * 1000000 / 48000);
    auto end = std::make_unique<C2Work>();
    end->input.flags = C2FrameData::FLAG_END_OF_STREAM;
    end->input.ordinal.frameIndex = inputs;
    end->input.ordinal.timestamp = audio ? expected_pts.back() : int64_t(inputs) * 200000;
    end->worklets.emplace_back(new C2Worklet);
    work.push_back(std::move(end));
    if (component->start() != C2_OK) return 33;
    status = component->queue_nb(&work);
    bool completed = false;
    if (status == C2_OK) {
        std::unique_lock<std::mutex> lock(listener->mutex);
        completed = listener->changed.wait_for(lock, std::chrono::seconds(15), [&] {
            return listener->eos || listener->errors;
        });
    }
    auto stopped = component->stop();
    auto released = component->release();
    component.reset();
    std::lock_guard<std::mutex> lock(listener->mutex);
    std::sort(expected_pts.begin(), expected_pts.end());
    const bool pts_ok = listener->timestamps == expected_pts;
    bool file_ok = std::fclose(out.release()) == 0;
    std::printf("native decode: queued=%u frames=%u returned=%u eos=%d errors=%u pts_ok=%d "
                "queue=%d stop=%d release=%d completed=%d\n", inputs, listener->frames,
                listener->returned, listener->eos, listener->errors, pts_ok,
                int(status), int(stopped), int(released), completed);
    std::fflush(stdout);
    return listener->frames == expected_pts.size() && listener->eos && !listener->errors
        && pts_ok && file_ok && completed && status == C2_OK
        && stopped == C2_OK && released == C2_OK ? 0 : 38;
}
