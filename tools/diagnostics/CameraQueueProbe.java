// Standalone ART check for PreviewSlots. Compile with PreviewSlots.java and
// run with PENGUDROID_PROBE_MAIN_THREAD=1. No APK, microphone or camera.
package org.pengudroid.runtime;

import android.graphics.PixelFormat;
import android.hardware.DataSpace;
import android.hardware.HardwareBuffer;
import android.media.Image;
import android.media.ImageReader;
import android.media.ImageWriter;
import android.os.Handler;
import android.os.HandlerThread;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;

public final class CameraQueueProbe {
    private static final int COUNT = 24;
    private static final int WIDTH = 640, HEIGHT = 480;
    private final PreviewSlots slots = new PreviewSlots();
    private final CountDownLatch done = new CountDownLatch(1);
    private final AtomicReference<Throwable> failure = new AtomicReference<>();
    private int queued, released, waits, received;

    private void fail(Throwable error) {
        failure.compareAndSet(null, error);
        done.countDown();
    }

    private void produce(Handler worker, ImageWriter writer) {
        try {
            if (queued >= COUNT || failure.get() != null) return;
            if (!slots.ready()) {
                waits++;
                slots.waitForRelease(() -> produce(worker, writer));
                return;
            }
            slots.acquire();
            try (Image frame = writer.dequeueInputImage()) {
                frame.getPlanes()[0].getBuffer().put(0, (byte) queued);
                frame.setTimestamp(1_000_000L + queued);
                queued++;
                writer.queueInputImage(frame);
            }
            worker.post(() -> produce(worker, writer));
        } catch (Throwable error) {
            fail(error);
        }
    }

    private void run() throws Exception {
        HandlerThread thread = new HandlerThread("Camera queue producer");
        HandlerThread consumer = new HandlerThread("Camera queue consumer");
        thread.start();
        consumer.start();
        Handler worker = new Handler(thread.getLooper());
        try (ImageReader reader = ImageReader.newInstance(WIDTH, HEIGHT, PixelFormat.RGBA_8888, 2);
             ImageWriter writer = new ImageWriter.Builder(reader.getSurface())
                     .setWidthAndHeight(WIDTH, HEIGHT)
                     .setHardwareBufferFormat(HardwareBuffer.RGBA_8888)
                     .setDataSpace(DataSpace.DATASPACE_SRGB)
                     .setMaxImages(PreviewSlots.CAPACITY).build()) {
            reader.setOnImageAvailableListener(r -> {
                try (Image image = r.acquireNextImage()) {
                    if (image == null || image.getTimestamp() != 1_000_000L + received ||
                        image.getPlanes()[0].getBuffer().get(0) != (byte) received)
                        throw new AssertionError("out-of-order camera buffer");
                    received++;
                    Thread.sleep(15); // force queue saturation
                } catch (Throwable error) {
                    fail(error);
                }
            }, new Handler(consumer.getLooper()));
            writer.setOnImageReleasedListener(w -> {
                if (Thread.currentThread() != thread) {
                    fail(new AssertionError("release ran outside the camera looper"));
                    return;
                }
                Runnable resume = slots.release();
                if (resume != null) worker.post(resume);
                if (++released == COUNT) done.countDown();
            }, worker);
            worker.post(() -> produce(worker, writer));
            // No UI event dispatch: a main-looper dependency would stall.
            boolean complete = done.await(12, TimeUnit.SECONDS);
            System.out.println("CameraQueue queued=" + queued + " received=" + received
                    + " released=" + released + " waits=" + waits);
            if (failure.get() != null) throw new AssertionError(failure.get());
            if (!complete || queued != COUNT || received != COUNT || waits == 0)
                throw new AssertionError("incomplete camera queue test");
        } finally {
            thread.quitSafely();
            consumer.quitSafely();
            thread.join(2000);
            consumer.join(2000);
        }
    }

    public static void main(String[] args) throws Exception {
        new CameraQueueProbe().run();
    }
}
