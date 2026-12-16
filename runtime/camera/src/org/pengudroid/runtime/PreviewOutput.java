// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

import android.hardware.DataSpace;
import android.hardware.HardwareBuffer;
import android.media.Image;
import android.media.ImageWriter;
import android.os.Handler;
import android.view.Surface;

import java.io.IOException;
import java.lang.reflect.Field;
import java.nio.ByteBuffer;

/** A bounded RGBA producer using the camera API's native-window transform. */
final class PreviewOutput implements AutoCloseable {
    private final PreviewSlots slots = new PreviewSlots();
    private final ImageWriter writer;
    private final Field transformField;
    private final int width, height, transform;

    PreviewOutput(Surface sink, CameraDiscovery.Mode mode, int mirrorMode, Handler worker) throws ReflectiveOperationException {
        width = mode.width;
        height = mode.height;
        transform = CameraTransform.preview(mode.orientation, "1".equals(mode.id), mirrorMode);
        transformField = Class.forName("android.media.ImageWriter$WriterSurfaceImage").getDeclaredField("mTransform");
        transformField.setAccessible(true);
        writer = new ImageWriter.Builder(sink)
                .setWidthAndHeight(width, height)
                .setHardwareBufferFormat(HardwareBuffer.RGBA_8888)
                .setDataSpace(DataSpace.DATASPACE_SRGB)
                .setMaxImages(PreviewSlots.CAPACITY)
                .build();
        writer.setOnImageReleasedListener(w -> {
            Runnable resume = slots.release();
            if (resume != null) worker.post(resume);
        }, worker);
        System.err.println("camera2-preview: " + width + "x" + height + " buffer transform=0x"
                + Integer.toHexString(transform));
    }

    boolean isReady() { return slots.ready(); }

    void waitForRelease(Runnable resume) { slots.waitForRelease(resume); }

    void write(ByteBuffer i420, long timestamp) throws Exception {
        slots.acquire();
        boolean queued = false;
        try (Image target = writer.dequeueInputImage()) {
            Image.Plane[] planes = target.getPlanes();
            if (planes.length != 1 || planes[0].getPixelStride() != 4
                    || !writeRgba(i420, planes[0].getBuffer(), width, height, planes[0].getRowStride())) {
                throw new IOException("Could not convert I420 into preview buffer");
            }
            target.setTimestamp(timestamp);
            transformField.setInt(target, transform);
            writer.queueInputImage(target);
            queued = true;
        } finally {
            if (!queued) slots.release();
        }
    }

    private static native boolean writeRgba(ByteBuffer src, ByteBuffer dst, int width, int height, int rowStride);

    @Override public void close() {
        slots.cancel();
        writer.close();
    }
}
