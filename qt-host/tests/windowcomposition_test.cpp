/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
// g++ -std=c++17 windowcomposition_test.cpp -o scene-test && ./scene-test
#include "../../native/compositor/windowcomposition.h"

#include <cassert>

using namespace WindowComposition;

static std::vector<uint32_t> ids(const std::vector<Draw> &draws)
{
    std::vector<uint32_t> result;
    for (const Draw &d : draws)
        result.push_back(d.id);
    return result;
}

int main()
{
    // Clip against both an off-screen popup and the physical display. Keep
    // producer cropping and a bottom-up texture orientation through clipping.
    Quad q{{}, {0.25, 1, 0.5, -1}, 128};
    assert(place(q, {0, -2, 8, 8}, {-2, 2, 8, 4}, 8, 8));
    assert(q.dst.x == 0 && q.dst.y == 0.25 && q.dst.width == 0.75 && q.dst.height == 0.5);
    assert(q.uv.x == 0.375 && q.uv.y == 0.75 && q.uv.width == 0.375 && q.uv.height == -0.5);
    assert(!place(q, {10, 10, 1, 1}, {0, 0, 8, 8}, 8, 8));
    assert(!place(q, {0, 0, 0, 2}, {0, 0, 8, 8}, 8, 8));
    assert(!place(q, {}, {}, 0, 0));

    std::vector<Buffer> ready = {
        {1, 0, 0, 0, 0, false},     // activity
        {2, 1, 0, 65, -1, false},   // map UI submits before map
        {3, 1, 0, 51, -2, false},
        {4, 1, 50, 0, 0, false},    // menu above the viewer, arrived first
        {5, 1, 42, 74, -2, false},  // video
        {6, 1, 42, 0, 0, true},     // last usable viewer producer
        {7, 1, 42, 79, 0, false},   // above viewer
        {8, 1, 42, 78, 0, false},   // same Z, earlier control
        {9, 1, 93, 90, -1, false},  // orphan
        {10, 2, 42, 89, -1, false}, // another activity
    };
    std::vector<Plane> planes = {{0,255}, {42,128}, {50,255}};
    std::vector<Draw> draws;
    appendStack(1, planes, ready, draws);
    assert(ids(draws) == std::vector<uint32_t>({3,2,1,5,6,8,7,4}));
    assert(draws[3].owner == 6 && draws[3].opacity == 128);
    assert(draws[6].owner == 6 && draws[6].opacity == 128);

    // Replacing a viewer must not raise it above a later menu or paint
    // either the old producer or the video twice.
    ready.push_back({11,1,42,0,0,false});
    draws.clear();
    appendStack(1, planes, ready, draws);
    assert(ids(draws) == std::vector<uint32_t>({3,2,1,5,11,8,7,4}));
    assert(draws[3].owner == 11);

    // A stale frame arriving out of order never revives the old window.
    ready.push_back({6,1,42,0,0,false});
    draws.clear();
    appendStack(1, planes, ready, draws);
    assert(ids(draws) == std::vector<uint32_t>({3,2,1,5,11,8,7,4}));
    planes.pop_back();
    draws.clear();
    appendStack(1, planes, ready, draws);
    assert(ids(draws) == std::vector<uint32_t>({3,2,1,5,11,8,7}));
    planes.push_back({50,255});
    planes[1].opacity = 0;
    draws.clear();
    appendStack(1, planes, ready, draws);
    assert(ids(draws) == std::vector<uint32_t>({3,2,1,4}));

    // The first window can draw before the first scene packet. Untracked
    // legacy subsurfaces must not take over the base producer's slot.
    ready = {{1,0,0,0,0,false}, {2,1,0,0,0,false}, {3,1,0,4,-1,false}};
    draws.clear();
    appendStack(1, {}, ready, draws);
    assert(ids(draws) == std::vector<uint32_t>({3,1,2}));
}
