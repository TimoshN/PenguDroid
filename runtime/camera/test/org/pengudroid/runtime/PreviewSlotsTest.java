// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

public final class PreviewSlotsTest {
    public static void main(String[] args) {
        PreviewSlots slots = new PreviewSlots();
        slots.acquire();
        slots.acquire();
        check(!slots.ready());
        Runnable first = () -> {};
        Runnable second = () -> {};
        slots.waitForRelease(first);
        slots.waitForRelease(second);
        check(slots.release() == second && slots.ready());
        check(slots.release() == null);
        check(slots.release() == null);
        slots.acquire();
        slots.acquire();
        check(!slots.ready());
        slots.waitForRelease(first);
        slots.cancel();
        check(slots.release() == null && slots.ready());
        System.out.println("PreviewSlots: passed");
    }

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError();
    }
}
