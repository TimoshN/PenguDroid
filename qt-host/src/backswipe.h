// Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
#ifndef QTHOST_BACKSWIPE_H
#define QTHOST_BACKSWIPE_H

#include <algorithm>
#include <cmath>

// One Qt touch sequence. Until the direction is known, Android receives the
// original events without delay. Once claimed, CANCEL replaces the first
// intercepted event and the guest must not receive the rest of the sequence.
class BackSwipe
{
public:
    struct Result {
        bool consume = false;
        bool cancelGuest = false;
        bool back = false;
    };

    void begin(int slot, double x, double y, double width, double scale)
    {
        reset();
        if (scale <= 0 || width <= 0 || x < 0 || x > width)
            return;
        const double edge = std::min(24 * scale, width * 0.08);
        if (x > edge && x < width - edge)
            return;
        m_state = Pending;
        m_slot = slot;
        m_direction = x <= edge ? 1 : -1;
        m_x = x;
        m_y = y;
        m_slop = edge / 2;
        m_threshold = std::min(56 * scale, width * 0.20);
    }

    Result update(int slot, double x, double y, long long elapsedMs, bool released)
    {
        if (m_state == Idle)
            return {};
        if (slot != m_slot)
            interrupt();
        const double dx = (x - m_x) * m_direction;
        const double dy = std::abs(y - m_y);
        bool claim = false;
        if (m_state == Pending) {
            // A long press or a scroll cannot turn into Back later on.
            if (elapsedMs > 300 || (dy >= m_slop && dy >= dx) || dx <= -m_slop) {
                reset();
                return {};
            }
            if (dx < m_slop || dx < 1.5 * dy) {
                if (released)
                    reset();
                return {};
            }
            m_state = Claimed;
            claim = true;
        }
        if (m_state == Claimed) {
            const double distance = dx >= dy ? dx : 0;
            m_progress = m_direction * std::clamp(distance / m_threshold, 0.0, 1.0);
        }
        const bool commit = released && std::abs(m_progress) >= 1;
        if (released)
            reset();
        return {true, claim, commit};
    }

    // Multitouch, a changed surface or losing the foreground disarms Back.
    // If Android already received CANCEL, drain until the next TouchBegin.
    void interrupt()
    {
        m_state = consumed() ? Draining : Idle;
        m_progress = 0;
    }
    void reset() { m_state = Idle; m_progress = 0; }
    bool consumed() const { return m_state == Claimed || m_state == Draining; }
    double progress() const { return m_progress; }
    double anchorY() const { return m_y; }

private:
    enum State { Idle, Pending, Claimed, Draining };
    State m_state = Idle;
    int m_slot = -1;
    int m_direction = 1;
    double m_x = 0, m_y = 0;
    double m_slop = 0, m_threshold = 0;
    double m_progress = 0; // positive on the left, negative on the right
};

#endif
