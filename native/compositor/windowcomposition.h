/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#pragma once

#include <algorithm>
#include <cstdint>
#include <vector>

// The window manager supplies logical window order, not buffer IDs. Resolve
// those windows onto the current set of successfully imported producers once
// per structural change. Per-frame texture and position updates do not sort.
namespace WindowComposition {

struct Plane {
    uint32_t root;
    uint8_t opacity;
};

struct Buffer {
    uint32_t id;
    uint32_t parent;
    uint32_t windowRoot;
    uint32_t control;
    int32_t subLayer;
    bool closing;
};

struct Draw {
    uint32_t id;
    uint32_t owner; // SurfaceView's window, or 0 for a window itself
    uint8_t opacity;
};

// Both presenters use the same normalized rectangles. Android's origin is
// top left. A negative source height means GL row zero is the bottom row.
struct Rect {
    constexpr Rect(double x = 0, double y = 0, double width = 1, double height = 1)
        : x(x), y(y), width(width), height(height) {}
    double x, y, width, height;
};

struct Quad {
    Rect dst;
    Rect uv;
    uint8_t opacity;
};

// dst is in the owner's pixels, owner in display pixels. The initial UVs
// already exclude padding (e.g. a decoder's visible YV12 crop).
inline bool place(Quad &quad, Rect dst, Rect owner, int width, int height)
{
    if (width <= 0 || height <= 0 || dst.width <= 0 || dst.height <= 0)
        return false;
    dst.x += owner.x;
    dst.y += owner.y;
    const double x = std::max({0., owner.x, dst.x});
    const double y = std::max({0., owner.y, dst.y});
    const double w = std::min({double(width), owner.x + owner.width, dst.x + dst.width}) - x;
    const double h = std::min({double(height), owner.y + owner.height, dst.y + dst.height}) - y;
    if (w <= 0 || h <= 0)
        return false;
    quad.dst = {x / width, y / height, w / width, h / height};
    Rect &uv = quad.uv;
    uv.x += uv.width * (x - dst.x) / dst.width;
    uv.y += uv.height * (y - dst.y) / dst.height;
    uv.width *= w / dst.width;
    uv.height *= h / dst.height;
    return true;
}

inline void appendStack(uint32_t activity, const std::vector<Plane> &planes,
                        const std::vector<Buffer> &ready, std::vector<Draw> &out)
{
    struct Window {
        Plane plane;
        const Buffer *owner;
    };
    std::vector<Window> windows;
    windows.reserve(planes.size() + 1);
    for (const Plane &plane : planes)
        windows.push_back({plane, nullptr});
    if (windows.empty())
        windows.push_back({{0, 255}, nullptr});

    // A window can draw before the main Looper publishes its first stack.
    // Once a stack is known, never display an uncommitted or removed root.
    for (const Buffer &layer : ready) {
        if (layer.control || (layer.id != activity && layer.parent != activity))
            continue;
        if (layer.parent && !layer.windowRoot) {
            // Legacy subsurfaces are independent, not the activity's producer.
            windows.push_back({{0, 255}, &layer});
            continue;
        }
        auto slot = std::find_if(windows.begin(), windows.end(), [&](const Window &w) {
            return w.plane.root == layer.windowRoot;
        });
        if (slot == windows.end()) {
            if (planes.empty())
                windows.push_back({{layer.windowRoot, 255}, &layer});
        } else if (!slot->owner || slot->owner->closing
                   || (!layer.closing && layer.id > slot->owner->id)) {
            slot->owner = &layer;
        }
    }

    std::vector<const Buffer *> children;
    for (const Window &w : windows) {
        if (!w.owner || !w.plane.opacity)
            continue;
        children.clear();
        if (w.plane.root || w.owner->id == activity) {
            for (const Buffer &layer : ready) {
                if (layer.control && layer.parent == activity && layer.windowRoot == w.plane.root)
                    children.push_back(&layer);
            }
        }
        std::sort(children.begin(), children.end(), [](const Buffer *a, const Buffer *b) {
            if (a->subLayer != b->subLayer)
                return a->subLayer < b->subLayer;
            return a->control < b->control;
        });
        // SurfaceFlinger LayerHierarchy::traverseInZOrder: negative children,
        // parent, then children at z >= 0. No child is drawn twice.
        bool drawn = false;
        for (const Buffer *child : children) {
            if (!drawn && child->subLayer >= 0) {
                out.push_back({w.owner->id, 0, w.plane.opacity});
                drawn = true;
            }
            out.push_back({child->id, w.owner->id, w.plane.opacity});
        }
        if (!drawn)
            out.push_back({w.owner->id, 0, w.plane.opacity});
    }
}

} // namespace WindowComposition
