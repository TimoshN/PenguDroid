// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

public final class CameraTransformTest {
    public static void main(String[] args) {
        expect(0x0c, 90, false, 0); // rear VGA, portrait
        expect(0x0d, 270, true, 0); // front with automatic horizontal mirror
        expect(0x0f, 270, true, 1); // same sensor without mirroring
        expect(0x0e, 90, false, 2);
        expect(0x0a, 0, false, 3);
        expect(0x0b, 180, false, 0);
        System.out.println("Camera2 BufferQueue rotations and mirror modes passed");
    }

    private static void expect(int flags, int orientation, boolean front, int mirror) {
        int got = CameraTransform.preview(orientation, front, mirror);
        if (got != flags) throw new AssertionError("Expected transform " + flags + ", got " + got);
    }
}
