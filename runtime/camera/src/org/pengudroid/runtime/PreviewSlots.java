// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

/** Producer credits owned by the camera looper, including release callbacks. */
final class PreviewSlots {
    static final int CAPACITY = 2;
    private int available = CAPACITY;
    private Runnable pending;

    boolean ready() { return available > 0; }

    void acquire() {
        if (!ready()) throw new IllegalStateException("No free preview buffer");
        available--;
    }

    // Only one repeating request is active. A replacement supersedes a
    // cancelled request that was waiting for the same output surface.
    void waitForRelease(Runnable resume) {
        if (ready()) throw new IllegalStateException("Preview buffer already available");
        pending = resume;
    }

    Runnable release() {
        if (available < CAPACITY) available++;
        Runnable resume = pending;
        pending = null;
        return resume;
    }

    void cancel() { pending = null; }
}
