// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

/** Tight I420 to opaque ARGB8888 using the usual limited-range BT.601 matrix. */
final class PreviewPixels {
    private PreviewPixels() { }

    static void convert(byte[] i420, int[] rgba, int width, int height) {
        final int ySize = width * height, chromaSize = ySize / 4;
        for (int row = 0; row < height; row += 2) {
            int luma = row * width;
            int chroma = ySize + (row / 2) * (width / 2);
            for (int x = 0; x < width; x += 2, luma++, chroma++) {
                int u = (i420[chroma] & 255) - 128;
                int v = (i420[chroma + chromaSize] & 255) - 128;
                int red = 409 * v + 128;
                int green = -100 * u - 208 * v + 128;
                int blue = 516 * u + 128;
                int lower = luma + width;
                rgba[luma] = argb(i420[luma], red, green, blue);
                rgba[++luma] = argb(i420[luma], red, green, blue);
                rgba[lower] = argb(i420[lower], red, green, blue);
                rgba[lower + 1] = argb(i420[lower + 1], red, green, blue);
            }
        }
    }

    private static int argb(byte luma, int r, int g, int b) {
        int y = 298 * Math.max(0, (luma & 255) - 16);
        return 0xff000000 | clip((y + r) >> 8) << 16 | clip((y + g) >> 8) << 8 | clip((y + b) >> 8);
    }

    private static int clip(int n) { return n < 0 ? 0 : Math.min(n, 255); }
}
