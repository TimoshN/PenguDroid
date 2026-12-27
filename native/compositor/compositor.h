/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#pragma once

#include "windowcomposition.h"

#include <memory>

namespace WindowComposition {

struct Input {
    unsigned texture; // premultiplied GL_TEXTURE_2D, borrowed for this pass
    Quad quad;
};

// A read fence covers only input sampling, not the later presentation pass.
// Share it between all decoder buffers sampled in the same frame.
struct ReadFence;
using Fence = std::shared_ptr<ReadFence>;
Fence fenceReads();
void waitForReads(const Fence &fence);

// One instance per EGL context. The caller owns the render thread, makes
// the context current and resets GL state before returning to its renderer.
// Output row zero is the top of the display, i.e. no second flip is needed.
class Compositor {
public:
    Compositor() = default;
    Compositor(const Compositor &) = delete;
    Compositor &operator=(const Compositor &) = delete;
    ~Compositor();

    static constexpr unsigned Slots = 3;
    // Zero indicates failure. On success the texture remains owned by this
    // object until resize/destruction; sample it on the same command stream.
    unsigned compose(int width, int height, const std::vector<Input> &layers);
    unsigned slot() const { return m_slot; }
    const char *error() const { return m_error; }

private:
    bool initialize();
    void dropTargets();

    void *m_context = nullptr;
    unsigned m_program = 0, m_vertices = 0, m_fbo = 0;
    int m_dst = -1, m_uv = -1, m_alpha = -1;
    int m_width = 0, m_height = 0;
    unsigned m_slot = Slots - 1;
    unsigned m_outputs[Slots] = {};
    const char *m_error = nullptr;
};

} // namespace WindowComposition
