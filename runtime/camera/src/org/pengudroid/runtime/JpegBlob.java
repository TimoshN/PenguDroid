// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;

/** Android CameraBlob footer and a minimal EXIF orientation tag (no location). */
final class JpegBlob {
    private static final int TRAILER_SIZE = 8;
    private static final int JPEG_BLOB_ID = 0xff;

    private JpegBlob() { }

    static int write(ByteBuffer buffer, int span, byte[] jpeg, int rotation) {
        final short orientation;
        switch (rotation) {
            case 0: orientation = 1; break;
            case 90: orientation = 6; break;
            case 180: orientation = 3; break;
            case 270: orientation = 8; break;
            default: throw new IllegalArgumentException("Invalid JPEG orientation");
        }
        if (jpeg.length < 4 || (jpeg[0] & 255) != 0xff || (jpeg[1] & 255) != 0xd8
                || (jpeg[jpeg.length - 2] & 255) != 0xff || (jpeg[jpeg.length - 1] & 255) != 0xd9) {
            throw new IllegalArgumentException("Invalid JPEG bitstream");
        }
        final int app1Size = orientation == 1 ? 0 : 36;
        if (span > buffer.capacity() || span < TRAILER_SIZE + app1Size
                || jpeg.length > span - TRAILER_SIZE - app1Size) {
            throw new IllegalArgumentException("JPEG does not fit its Android BLOB");
        }
        ByteBuffer out = buffer.duplicate().order(ByteOrder.LITTLE_ENDIAN);
        out.clear();
        out.put(jpeg, 0, 2);
        if (app1Size != 0) {
            // Marker length is big endian; the embedded TIFF is little endian.
            out.put((byte) 0xff).put((byte) 0xe1).put((byte) 0).put((byte) 34);
            out.put((byte) 'E').put((byte) 'x').put((byte) 'i').put((byte) 'f').putShort((short) 0);
            out.put((byte) 'I').put((byte) 'I').putShort((short) 42).putInt(8);
            out.putShort((short) 1).putShort((short) 0x0112).putShort((short) 3)
                    .putInt(1).putShort(orientation).putShort((short) 0).putInt(0);
        }
        out.put(jpeg, 2, jpeg.length - 2);
        int size = out.position();
        out.putInt(span - TRAILER_SIZE, JPEG_BLOB_ID);
        out.putInt(span - 4, size);
        return size;
    }
}
