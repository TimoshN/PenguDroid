// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

import android.graphics.Bitmap;
import android.hardware.DataSpace;
import android.hardware.HardwareBuffer;
import android.media.Image;
import android.media.ImageWriter;
import android.os.Handler;
import android.os.Looper;
import android.view.Surface;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.concurrent.atomic.AtomicBoolean;

/** An in-memory producer for an APK-owned JPEG ImageReader. */
final class PhotoOutput implements AutoCloseable {
    // Android ImageReader accepts JPEG in a square RGBA allocation on devices
    // without reliable CPU-writable BLOB gralloc. The CameraBlob footer must
    // be at the end of the last logical row, not the end of stride padding.
    private static final int SIDE = 1024;
    private final AtomicBoolean ready = new AtomicBoolean(true);
    private final ImageWriter writer;

    PhotoOutput(Surface sink) {
        writer = new ImageWriter.Builder(sink)
                .setWidthAndHeight(SIDE, SIDE)
                .setHardwareBufferFormat(HardwareBuffer.RGBA_8888)
                .setDataSpace(DataSpace.DATASPACE_UNKNOWN)
                .setMaxImages(1)
                .build();
        writer.setOnImageReleasedListener(w -> ready.set(true), new Handler(Looper.getMainLooper()));
    }

    boolean isReady() { return ready.get(); }

    int write(Bitmap image, int quality, int orientation, long timestamp, PreviewTransport grant,
            java.util.function.BooleanSupplier active, java.util.function.BooleanSupplier commit) throws Exception {
        if (!ready.compareAndSet(true, false)) throw new IllegalStateException("JPEG reader still owns a buffer");
        boolean queued = false;
        try {
            ByteArrayOutputStream encoded = new ByteArrayOutputStream(96 * 1024);
            if (!image.compress(Bitmap.CompressFormat.JPEG, quality, encoded)) {
                throw new IOException("JPEG encoder failed");
            }
            grant.checkAvailable();
            if (!active.getAsBoolean()) return 0;
            try (Image target = writer.dequeueInputImage()) {
                Image.Plane[] planes = target.getPlanes();
                if (target.getWidth() != SIDE || target.getHeight() != SIDE
                        || planes.length != 1 || planes[0].getPixelStride() != 4) {
                    throw new IOException("Unexpected JPEG carrier buffer layout");
                }
                ByteBuffer buffer = planes[0].getBuffer();
                int rowStride = planes[0].getRowStride();
                if (rowStride < SIDE * 4 || rowStride > 65536) throw new IOException("Invalid JPEG carrier stride");
                int span = rowStride * (SIDE - 1) + SIDE * 4;
                int bytes = JpegBlob.write(buffer, span, encoded.toByteArray(), orientation);
                target.setTimestamp(timestamp);
                target.setDataSpace(DataSpace.DATASPACE_JFIF);
                grant.checkAvailable();
                if (!commit.getAsBoolean()) return 0;
                writer.queueInputImage(target);
                queued = true;
                return bytes;
            }
        } finally {
            if (!queued) ready.set(true);
        }
    }

    @Override public void close() { writer.close(); }
}
