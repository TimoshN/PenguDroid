/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#pragma once

#include "../../native/compositor/windowcomposition.h"

// Called during scene-graph sync, after importing pending frames. A live
// Android window can span multiple EGL producers, even before video starts.
// The order is bottom to top. If several producers retired in one sync,
// retain at most the last one that actually had a usable texture.
template<class Order, class Lookup>
bool holdPopupFrame(unsigned id, const Order &order, Lookup layerFor,
                    const std::vector<WindowComposition::Plane> *scene = nullptr)
{
    const auto &old = layerFor(id);
    if (!old.parent || !old.windowRoot || old.control || !old.hasFrame || !old.texture)
        return false;

    bool liveParent = false;
    bool liveChild = false;
    bool afterOld = false;
    for (auto otherId : order) {
        if (otherId == id) {
            afterOld = true;
            continue;
        }
        const auto &other = layerFor(otherId);
        if (otherId == old.parent)
            liveParent = !other.closing;
        if (other.parent != old.parent || other.windowRoot != old.windowRoot)
            continue;
        if (other.control) {
            liveChild |= !other.closing;
        } else if (other.hasFrame && other.texture && (!other.closing || afterOld)) {
            return false;
        }
    }
    if (!liveParent)
        return false;
    if (scene) {
        return std::any_of(scene->begin(), scene->end(), [&](const WindowComposition::Plane &p) {
            return p.root == old.windowRoot && p.opacity != 0;
        });
    }
    // Before the first stack packet only a live child proves ownership.
    return liveChild;
}
