// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

/** Android native-window transform for a Camera2 preview, in sensor coordinates. */
final class CameraTransform {
    private static final int FLIP_H = 1, FLIP_V = 2, INVERSE_DISPLAY = 8;
    private static final int[] ROTATE = {0, 4, 3, 7};

    private CameraTransform() { }

    static int preview(int sensorOrientation, boolean front, int mirrorMode) {
        final int mirror;
        switch (mirrorMode) {
            case 0: mirror = front ? FLIP_H : 0; break; // MIRROR_MODE_AUTO
            case 1: mirror = 0; break;                // MIRROR_MODE_NONE
            case 2: mirror = FLIP_H; break;
            case 3: mirror = FLIP_V; break;
            default: throw new IllegalArgumentException("Invalid camera mirror mode");
        }
        if (sensorOrientation < 0 || sensorOrientation >= 360 || sensorOrientation % 90 != 0) {
            throw new IllegalArgumentException("Invalid sensor orientation");
        }
        // Flips happen before rotation in BufferQueue flags. Match
        // CameraUtils::getRotationTransform instead of rotating the pixels or
        // altering SENSOR_ORIENTATION (which CameraX and JPEG still need).
        int quarterTurns = sensorOrientation / 90;
        int rotation = mirror == 0 ? ROTATE[quarterTurns] : ROTATE[(4 - quarterTurns) % 4];
        return (rotation ^ mirror) | INVERSE_DISPLAY;
    }
}
