// Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
// c++ -std=c++17 backswipe_test.cpp -o back-test && ./back-test
#include "../src/backswipe.h"
#include <cassert>

static void bothEdges(int direction)
{
    BackSwipe swipe;
    const int start = direction > 0 ? 20 : 1180;
    swipe.begin(5, start, 700, 1200, 2);
    assert(!swipe.update(5, start + direction * 6, 703, 20, false).consume);
    auto move = swipe.update(5, start + direction * 35, 705, 70, false);
    assert(move.consume && move.cancelGuest && !move.back);
    assert(swipe.progress() * direction > 0 && swipe.progress() * direction < 1);
    assert(swipe.anchorY() == 700);
    move = swipe.update(5, start + direction * 112, 715, 120, false);
    assert(move.consume && !move.cancelGuest && !move.back);
    assert(swipe.progress() == direction);
    auto up = swipe.update(5, start + direction * 120, 713, 360, true);
    assert(up.consume && !up.cancelGuest && up.back);
    assert(!swipe.consumed() && swipe.progress() == 0);
    assert(!swipe.update(5, start + direction * 120, 713, 380, true).back);
}

int main()
{
    bothEdges(1);
    bothEdges(-1);
    BackSwipe swipe;
    // Taps, long presses and vertical scrolling at either edge stay in Android.
    swipe.begin(1, 2, 300, 400, 1);
    assert(!swipe.update(1, 7, 302, 70, true).consume);
    swipe.begin(1, 2, 300, 400, 1);
    assert(!swipe.update(1, 90, 300, 550, true).consume);
    swipe.begin(1, 395, 300, 400, 1);
    assert(!swipe.update(1, 391, 270, 20, false).consume);
    assert(!swipe.update(1, 270, 285, 140, true).consume);
    // A horizontally scrolling carousel outside the inset never arms Back.
    swipe.begin(1, 25, 300, 400, 1);
    assert(!swipe.update(1, 180, 300, 100, true).consume);
    swipe.begin(1, 1, 300, 400, 0);
    assert(!swipe.update(1, 180, 300, 100, true).consume);
    // Tablet scaling uses the shorter side in either orientation, even on
    // a 1200 x 2000 panel that reports a pixel ratio of one.
    const double tabletScale = 1200.0 / 720;
    for (double width : {1200., 2000.}) {
        swipe.begin(1, width - 36, 500, width, tabletScale);
        assert(swipe.update(1, width - 140, 500, 140, true).back);
        swipe.begin(1, 45, 500, width, tabletScale);
        assert(!swipe.update(1, 180, 500, 140, true).consume);
    }
    // A compositor can coalesce a quick swipe into DOWN and UP.
    swipe.begin(3, 10, 300, 400, 1);
    auto up = swipe.update(3, 80, 310, 80, true);
    assert(up.cancelGuest && up.consume && up.back);
    // Pulling back below threshold consumes the release but does not navigate.
    swipe.begin(2, 2, 300, 400, 1);
    assert(swipe.update(2, 110, 310, 100, false).cancelGuest);
    up = swipe.update(2, 10, 300, 250, true);
    assert(up.consume && !up.cancelGuest && !up.back);
    // A second finger before takeover leaves the original gesture alone.
    swipe.begin(2, 2, 300, 400, 1);
    swipe.interrupt();
    assert(!swipe.update(2, 130, 300, 90, true).consume);
    // After takeover, a second finger, resize or interrupted grab cannot
    // send Back or leak an unmatched release to Android.
    swipe.begin(2, 2, 300, 400, 1);
    assert(swipe.update(2, 110, 310, 100, false).cancelGuest);
    swipe.interrupt();
    assert(swipe.progress() == 0);
    up = swipe.update(3, 120, 300, 130, true);
    assert(up.consume && !up.cancelGuest && !up.back);
    return 0;
}
