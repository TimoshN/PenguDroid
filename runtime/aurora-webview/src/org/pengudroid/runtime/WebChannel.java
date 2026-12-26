// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

import android.graphics.Bitmap;
import android.os.ParcelFileDescriptor;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.ArrayBlockingQueue;
import org.json.JSONException;
import org.json.JSONObject;

/** Private socketpair inherited from the Qt host. Never block a View on frame IO. */
final class WebChannel {
    interface Listener {
        void event(JSONObject event);
        void frame(int id, Bitmap bitmap);
        void disconnected();
    }

    private static final int LIMIT = 4 * 1024 * 1024;
    private final ArrayBlockingQueue<byte[]> queue = new ArrayBlockingQueue<>(128);
    private final DataInputStream input;
    private final DataOutputStream output;
    private final Listener listener;
    private volatile boolean closed;
    private int queued;

    WebChannel(int fd, Listener listener) throws IOException {
        this.listener = listener;
        input = new DataInputStream(new ParcelFileDescriptor.AutoCloseInputStream(ParcelFileDescriptor.fromFd(fd)));
        output = new DataOutputStream(new ParcelFileDescriptor.AutoCloseOutputStream(ParcelFileDescriptor.fromFd(fd)));
    }

    void start() {
        Thread reader = new Thread(this::read, "Aurora WebView input");
        Thread writer = new Thread(this::write, "Aurora WebView output");
        reader.setDaemon(true);
        writer.setDaemon(true);
        reader.start();
        writer.start();
    }

    synchronized boolean send(JSONObject request) {
        if (closed) return false;
        byte[] bytes = request.toString().getBytes(StandardCharsets.UTF_8);
        if (bytes.length > LIMIT || queued + bytes.length > 2 * LIMIT || !queue.offer(bytes)) return false;
        queued += bytes.length;
        return true;
    }

    private void write() {
        try {
            while (!closed) {
                byte[] bytes = queue.take();
                if (closed) return;
                synchronized (this) { queued -= bytes.length; }
                output.writeInt(bytes.length);
                output.write(bytes);
            }
        } catch (IOException | InterruptedException failure) {
            close();
        }
    }

    private void read() {
        // Reuse the read buffer. Bitmap owns a copy once copyPixels... returns;
        // never mutate a bitmap that HWUI may still be sampling.
        byte[] pixels = new byte[0];
        try {
            while (!closed) {
                int length = input.readInt();
                if (length > 0 && length <= LIMIT) {
                    byte[] data = new byte[length];
                    input.readFully(data);
                    listener.event(new JSONObject(new String(data, StandardCharsets.UTF_8)));
                } else if (length < 0 && length >= -LIMIT) {
                    int id = input.readInt(), w = input.readInt(), h = input.readInt();
                    if (w < 1 || h < 1 || w > 4096 || h > 4096 || w * h * 4 != -length)
                        throw new IOException("invalid WebView frame");
                    if (pixels.length < -length) pixels = new byte[-length];
                    input.readFully(pixels, 0, -length);
                    Bitmap bitmap = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
                    bitmap.copyPixelsFromBuffer(ByteBuffer.wrap(pixels, 0, -length));
                    listener.frame(id, bitmap);
                } else throw new IOException("invalid WebView packet");
            }
        } catch (IOException | JSONException failure) {
            close();
        }
    }

    private synchronized void close() {
        if (closed) return;
        closed = true;
        queue.clear();
        queue.offer(new byte[0]);
        try { input.close(); } catch (IOException ignored) {}
        try { output.close(); } catch (IOException ignored) {}
        listener.disconnected();
    }
}
