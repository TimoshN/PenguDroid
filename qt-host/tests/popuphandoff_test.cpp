/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
// g++ -std=c++17 popuphandoff_test.cpp -o popuphandoff-test && ./popuphandoff-test
#include "../src/popuphandoff.h"

#include <cassert>
#include <map>
#include <vector>

struct TestLayer
{
    unsigned parent, windowRoot, control;
    bool hasFrame = true;
    bool texture = true;
    bool closing = false;
};

int main()
{
    std::map<unsigned, TestLayer> layers = {
        {1, {0, 0, 0}},       // Activity
        {2, {1, 42, 74}},     // Video
        {3, {1, 42, 0, true, true, true}}, // Retiring viewer
    };
    std::vector<unsigned> order{1, 2, 3};
    auto hold = [&](unsigned id) {
        return holdPopupFrame(id, order, [&](unsigned key) -> const TestLayer & {
            return layers.at(key);
        });
    };
    assert(hold(3));
    assert(!hold(1) && !hold(2));
    std::vector<WindowComposition::Plane> scene{{0,255}, {42,255}};
    auto retained = [&] {
        return holdPopupFrame(3, order, [&](unsigned key) -> const TestLayer & {
            return layers.at(key);
        }, &scene);
    };
    layers[2].closing = true;
    assert(retained()); // The window exists even without a child buffer.
    layers[2].closing = false;
    scene.back().opacity = 0;
    assert(!retained());
    scene.pop_back();
    assert(!retained()); // Explicit removal wins over a still-queued video.
    scene.push_back({42,255});
    layers[4] = {1, 42, 0, false, false};
    order.push_back(4);
    assert(hold(3)); // First buffer queued, not imported.
    layers[4].hasFrame = true;
    assert(hold(3)); // Failed texture import.
    layers[4].texture = true;
    assert(!hold(3) && !retained()); // The new frame takes over in the same sync.

    layers[4].windowRoot = 43;
    assert(hold(3)); // Unrelated popup on top.
    layers[4].windowRoot = 42;
    layers[4].closing = true;
    assert(!hold(3) && hold(4)); // Multiple replacements during one sync.
    layers[2].closing = true;
    assert(!hold(4)); // Dismissal, not relayout.
    layers[2].closing = false;
    layers[2].parent = 9;
    assert(!hold(4));
    layers[2].parent = 1;
    layers[2].windowRoot = 43;
    assert(!hold(4));
    layers[2].windowRoot = 42;
    layers[1].closing = true;
    assert(!hold(4));
}
