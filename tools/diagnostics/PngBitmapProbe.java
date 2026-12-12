// Standalone ART regression for the Android software PNG decoder.
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.BitmapRegionDecoder;
import android.graphics.Rect;
import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.zip.CRC32;
import java.util.zip.DeflaterOutputStream;

public final class PngBitmapProbe {
    private static final int SIZE = 128;

    private static int pixel(int x, int y) {
        return 0xff000000 | ((x * 211 + y * 37) & 255) << 16
                | ((x * 43 ^ y * 71) & 255) << 8 | ((x * y * 17) & 255);
    }

    private static void chunk(DataOutputStream out, int type, byte[] payload) throws IOException {
        out.writeInt(payload.length);
        byte[] tag = ByteBuffer.allocate(4).putInt(type).array();
        CRC32 crc = new CRC32();
        crc.update(tag);
        crc.update(payload);
        out.write(tag);
        out.write(payload);
        out.writeInt((int) crc.getValue());
    }

    private static byte[] png() throws IOException {
        ByteArrayOutputStream raster = new ByteArrayOutputStream();
        try (DeflaterOutputStream compressed = new DeflaterOutputStream(raster)) {
            for (int y = 0; y < SIZE; y++) {
                compressed.write(0); // PNG filter None
                for (int x = 0; x < SIZE; x++) {
                    int color = pixel(x, y);
                    compressed.write(color >>> 16);
                    compressed.write(color >>> 8);
                    compressed.write(color);
                }
            }
        }
        ByteArrayOutputStream encoded = new ByteArrayOutputStream();
        try (DataOutputStream out = new DataOutputStream(encoded)) {
            out.writeLong(0x89504e470d0a1a0aL);
            chunk(out, 0x49484452, ByteBuffer.allocate(13).putInt(SIZE).putInt(SIZE)
                    .put((byte) 8).put((byte) 2).array());
            chunk(out, 0x49444154, raster.toByteArray());
            chunk(out, 0x49454e44, new byte[0]);
        }
        return encoded.toByteArray();
    }

    private static void check(Bitmap b, int left, int top, int width, int height) {
        if (b == null || b.getWidth() != width || b.getHeight() != height) {
            throw new AssertionError("unexpected bitmap geometry");
        }
        for (int y = 0; y < height; y++) {
            for (int x = 0; x < width; x++) {
                if (b.getPixel(x, y) != pixel(x + left, y + top)) {
                    throw new AssertionError("wrong pixel at " + x + "," + y);
                }
            }
        }
        b.recycle();
    }

    public static void main(String[] args) throws IOException {
        byte[] data = png();
        System.out.println("PNG BitmapFactory start: " + data.length + " bytes");
        check(BitmapFactory.decodeByteArray(data, 0, data.length), 0, 0, SIZE, SIZE);
        System.out.println("PNG BitmapRegionDecoder crop start");
        BitmapRegionDecoder decoder = BitmapRegionDecoder.newInstance(data, 0, data.length, false);
        try {
            check(decoder.decodeRegion(new Rect(7, 11, 72, 43), null), 7, 11, 65, 32);
        } finally {
            decoder.recycle();
        }
        System.out.println("PNG full and cropped pixels verified");
    }
}
