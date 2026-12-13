// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

import java.util.Arrays;

public final class PreviewPixelsTest {
    public static void main(String[] args) {
        // 4x4, distinct luma along the top rows. The last two chroma samples
        // are red and neutral respectively, covering different 2x2 blocks.
        byte[] i420 = {
            16, 16, (byte) 235, (byte) 235,
            16, 16, (byte) 235, (byte) 235,
            81, 81, (byte) 126, (byte) 126,
            81, 81, (byte) 126, (byte) 126,
            (byte) 128, (byte) 128, 90, (byte) 128,
            (byte) 128, (byte) 128, (byte) 240, (byte) 128,
        };
        int[] pixels = new int[16];
        PreviewPixels.convert(i420, pixels, 4, 4);
        int black = 0xff000000, white = 0xffffffff, red = 0xffff0000, gray = 0xff808080;
        int[] expected = {black, black, white, white, black, black, white, white,
                red, red, gray, gray, red, red, gray, gray};
        if (!Arrays.equals(expected, pixels)) throw new AssertionError(Arrays.toString(pixels));
        System.out.println("I420 preview: ARGB pixels and 2x2 chroma sampling passed");
    }
}
