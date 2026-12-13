// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

import java.awt.image.BufferedImage;
import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.Arrays;
import javax.imageio.ImageIO;

public final class JpegBlobTest {
    public static void main(String[] args) throws Exception {
        BufferedImage fixture = new BufferedImage(32, 24, BufferedImage.TYPE_INT_RGB);
        for (int y = 0; y < 24; y++) {
            for (int x = 0; x < 32; x++) fixture.setRGB(x, y, x < 16 ? 0x3355ff : 0xe11a38);
        }
        ByteArrayOutputStream encoded = new ByteArrayOutputStream();
        if (!ImageIO.write(fixture, "jpeg", encoded)) throw new AssertionError("No JDK JPEG encoder");
        byte[] source = encoded.toByteArray();
        ByteBuffer carrier = ByteBuffer.allocateDirect(4096).order(ByteOrder.LITTLE_ENDIAN);
        int span = 4096 - 24; // The allocator's last row includes stride padding.
        carrier.putInt(span, 0x11223344);
        int[] orientations = {1, 6, 3, 8};
        for (int i = 0; i < orientations.length; ++i) {
            int size = JpegBlob.write(carrier, span, source, i * 90);
            if (size != source.length + (i == 0 ? 0 : 36)
                    || carrier.getInt(span - 8) != 0xff || carrier.getInt(span - 4) != size
                    || carrier.getInt(span) != 0x11223344) throw new AssertionError("Bad CameraBlob footer");
            byte[] delivered = new byte[size];
            carrier.position(0);
            carrier.get(delivered);
            if (i == 0 && !Arrays.equals(delivered, source)
                    || i != 0 && (carrier.get(3) != (byte) 0xe1 || carrier.getShort(30) != orientations[i])) {
                throw new AssertionError("Bad EXIF data");
            }
            BufferedImage decoded = ImageIO.read(new ByteArrayInputStream(delivered));
            if (decoded.getWidth() != 32 || decoded.getHeight() != 24
                    || (decoded.getRGB(7, 7) & 255) < 225) throw new AssertionError("Invalid decoded JPEG");
        }
        try {
            JpegBlob.write(carrier, source.length + 7, source, 0);
            throw new AssertionError("JPEG overwrote the footer");
        } catch (IllegalArgumentException expected) { }
        System.out.println("JPEG carrier: decoded payload, EXIF rotations, footer, padded span passed");
    }
}
