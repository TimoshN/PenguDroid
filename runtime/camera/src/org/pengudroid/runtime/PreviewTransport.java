// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

import android.os.ParcelFileDescriptor;
import android.os.SystemClock;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.system.StructPollfd;

import java.io.EOFException;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;

/** Guest end of the PDC1 protocol in native/camera-provider/streamcamera/bridge.cpp. */
final class PreviewTransport {
    private static final int MAGIC = 0x31434450;
    private static final int START = 2, NEXT = 3, STOP = 4;
    private static final int OK = 6, PIXELS = 7, NO_FRAME = 8, LOST = 9, REJECTED = 10;
    private static final int SUSPENDED = 11, CHECK = 12, FOCUS_PAUSED = 13, RESUME = 14;

    // A complete, framed response: the sensor has stopped, but a new
    // foreground session may use this same authenticated socket.
    static class Suspended extends IOException {
        Suspended() { super("Camera left foreground"); }
    }

    // The host has released the sensor but the page is still visible.
    // Only the same live repeating request may retry, never a still capture.
    static final class FocusPaused extends Suspended {}

    private static final long CONTROL_TIMEOUT_MS = 3200, FRAME_TIMEOUT_MS = 500;
    private final ParcelFileDescriptor socket;
    private final ByteBuffer request = bytes(32);
    private final ByteBuffer header = bytes(12);
    private final ByteBuffer stamp = bytes(8);
    private final StructPollfd entry = new StructPollfd();
    private final StructPollfd[] poll = {entry};
    private volatile boolean closed;

    PreviewTransport(int inheritedFd) throws IOException, ErrnoException {
        // Duplicate: Rust closes its copy after the service is published.
        socket = ParcelFileDescriptor.fromFd(inheritedFd);
        entry.fd = socket.getFileDescriptor();
        try {
            Os.fcntlInt(entry.fd, OsConstants.F_SETFL, OsConstants.O_NONBLOCK);
        } catch (ErrnoException error) {
            close();
            throw error;
        }
    }

    boolean isClosed() { return closed; }

    void checkAvailable() throws IOException, ErrnoException {
        if (closed) throw new EOFException("Host camera grant ended");
        // A live socket no longer proves the capture survived JPEG encoding.
        long deadline = SystemClock.elapsedRealtime() + CONTROL_TIMEOUT_MS;
        try {
            send(CHECK, null, deadline);
            if (receive(0, deadline) != OK) throw new IOException("Invalid camera CHECK reply");
        } catch (Suspended paused) {
            throw paused;
        } catch (IOException | ErrnoException failure) {
            close();
            throw failure;
        }
    }

    // Only the camera worker uses the stream. On a partial transfer, timeout,
    // or malformed response, close rather than attempting to resynchronize.
    boolean start(CameraDiscovery.Mode mode) throws IOException, ErrnoException {
        long deadline = SystemClock.elapsedRealtime() + CONTROL_TIMEOUT_MS;
        send(START, mode, deadline);
        return started(deadline);
    }

    boolean resumePreview() throws IOException, ErrnoException {
        long deadline = SystemClock.elapsedRealtime() + CONTROL_TIMEOUT_MS;
        send(RESUME, null, deadline);
        return started(deadline);
    }

    private boolean started(long deadline) throws IOException, ErrnoException {
        int op = receive(0, deadline);
        if (op == OK) return true;
        if (op == REJECTED) return false;
        throw new IOException("Unexpected camera START reply");
    }

    long next(ByteBuffer i420) throws IOException, ErrnoException {
        // A foreground transition may race NEXT. The host drains the
        // physical camera before acknowledging SUSPENDED, just as on STOP.
        // Do not mistake a slow vendor stop for a broken frame transfer.
        long control = SystemClock.elapsedRealtime() + CONTROL_TIMEOUT_MS;
        send(NEXT, null, control);
        int sizeWithTimestamp = i420.capacity() + 8;
        int op = receive(sizeWithTimestamp, control);
        int size = header.getInt(8);
        if (op == NO_FRAME && size == 0) return 0;
        if (op == LOST && size == 0) throw new EOFException("StreamCamera lost");
        if (op != PIXELS || size != sizeWithTimestamp) throw new IOException("Invalid camera frame");
        long deadline = SystemClock.elapsedRealtime() + FRAME_TIMEOUT_MS;
        stamp.clear();
        transfer(stamp, false, deadline);
        long time = stamp.getLong(0);
        if (time <= 0) throw new IOException("Invalid camera timestamp");
        i420.clear();
        transfer(i420, false, deadline);
        i420.flip();
        return time;
    }

    void stop() throws IOException, ErrnoException {
        // Vendor stop drains camera callbacks before the broker replies.
        long deadline = SystemClock.elapsedRealtime() + CONTROL_TIMEOUT_MS;
        send(STOP, null, deadline);
        if (receive(0, deadline) != OK) throw new IOException("Invalid camera STOP reply");
    }

    void close() {
        if (closed) return;
        closed = true;
        try { socket.close(); } catch (IOException ignored) { }
    }

    private void send(int op, CameraDiscovery.Mode mode, long deadline) throws IOException, ErrnoException {
        request.clear();
        request.putInt(MAGIC).putInt(op).putInt(mode == null ? 0 : 20);
        if (mode != null) {
            request.putInt(mode.width).putInt(mode.height).putInt(mode.fps)
                    .putInt(Integer.parseInt(mode.id)).putInt(mode.orientation);
        }
        request.flip();
        transfer(request, true, deadline);
    }

    private int receive(int maxBytes, long deadline) throws IOException, ErrnoException {
        header.clear();
        transfer(header, false, deadline);
        int size = header.getInt(8);
        if (header.getInt(0) != MAGIC || size < 0 || size > maxBytes) {
            throw new IOException("Invalid camera reply header");
        }
        int op = header.getInt(4);
        if (op == SUSPENDED && size == 0) throw new Suspended();
        if (op == FOCUS_PAUSED && size == 0) throw new FocusPaused();
        return op;
    }

    private void transfer(ByteBuffer data, boolean write, long deadline) throws IOException, ErrnoException {
        while (data.hasRemaining()) {
            long left = deadline - SystemClock.elapsedRealtime();
            if (left <= 0) throw new IOException("Camera transport timed out");
            entry.events = (short) (write ? OsConstants.POLLOUT : OsConstants.POLLIN);
            try {
                if (Os.poll(poll, (int) left) == 0) throw new IOException("Camera transport timed out");
                if ((entry.revents & entry.events) == 0) throw new EOFException("Host camera grant ended");
                if (write) Os.write(entry.fd, data);
                else if (Os.read(entry.fd, data) == 0) throw new EOFException("Host camera grant ended");
            } catch (ErrnoException error) {
                if (error.errno != OsConstants.EINTR && error.errno != OsConstants.EAGAIN) throw error;
            }
        }
    }

    private static ByteBuffer bytes(int capacity) {
        return ByteBuffer.allocate(capacity).order(ByteOrder.LITTLE_ENDIAN);
    }
}
