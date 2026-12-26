// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

import android.graphics.Bitmap;
import android.graphics.ImageFormat;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraMetadata;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.CaptureResult;
import android.hardware.camera2.params.OutputConfiguration;
import android.hardware.camera2.params.SessionConfiguration;
import android.os.Binder;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IInterface;
import android.util.Size;
import android.view.Surface;

import java.lang.reflect.Array;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.Collection;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.concurrent.TimeUnit;

/** A process-local Camera2 device for preview and separately authorized still requests. */
final class CameraPreview {
    private static final String DEVICE = "android.hardware.camera2.ICameraDeviceUser";
    private static final String CALLBACKS = "android.hardware.camera2.ICameraDeviceCallbacks";
    private static final int NO_REQUEST = -1;
    private static final int HAL_BLOB = 33;
    private static final long TEXTURE_OR_COMPOSER = 0x900, VIDEO_ENCODER = 0x10000;
    private final CameraDiscovery service;
    private final PreviewTransport transport;
    private final boolean photoAllowed;
    // Serialize frame production, buffer returns and camera transitions on
    // one looper. A busy application UI must not hold up ImageWriter credits.
    private Handler worker;
    private final Class<?> deviceUser;
    private final Constructor<?> submitInfo, extras, queue;
    private final Field concurrentReaders;
    private final Object emptyConcurrentReaders;
    private final Method captureStarted, resultReceived, deviceError, deviceIdle;
    private final Method metadataInfo, requestSet, resultSet, requestTargets;
    private final Method surfaceSize, surfaceFormat, surfaceUsage, mirrorMode;
    private final Object emptyPhysicalResults;
    private final int disconnected, cameraInUse, deviceFailure, deviceDisconnected, requestFailure;
    private Session current;
    // Worker-only owner of physical acquisition. Both STOP and START are
    // ordered on this thread, even when the app switches cameras rapidly.
    private Session acquiring, pausedPreview;

    CameraPreview(CameraDiscovery service, int fd, boolean photoAllowed) throws Exception {
        this.service = service;
        this.photoAllowed = photoAllowed;
        Class<?> api = Class.forName("android.hardware.ICameraService");
        disconnected = api.getField("ERROR_DISCONNECTED").getInt(null);
        cameraInUse = api.getField("ERROR_CAMERA_IN_USE").getInt(null);
        deviceUser = Class.forName(DEVICE);
        queue = deviceUser.getMethod("getCaptureResultMetadataQueue").getReturnType().getConstructor();
        submitInfo = Class.forName("android.hardware.camera2.utils.SubmitInfo")
                .getConstructor(int.class, long.class);
        Class<?> extra = Class.forName("android.hardware.camera2.impl.CaptureResultExtras");
        extras = extra.getConstructor(int.class, int.class, int.class, int.class, long.class,
                int.class, int.class, String.class, long.class, long.class, long.class, boolean.class, long.class);
        // API 37 iterates this array unconditionally in onCaptureStarted.
        // The Java constructor leaves it null; a real camera parcel supplies
        // an empty array when no multi-resolution readers are configured.
        concurrentReaders = extra.getDeclaredField("multiResConcurrentReadersStartInfo");
        concurrentReaders.setAccessible(true);
        emptyConcurrentReaders = Array.newInstance(concurrentReaders.getType().getComponentType(), 0);
        Class<?> info = Class.forName("android.hardware.camera2.CameraMetadataInfo");
        Class<?> nativeMetadata = service.metadata.getDeclaringClass();
        metadataInfo = info.getMethod("metadata", nativeMetadata);
        requestSet = nativeMetadata.getMethod("set", CaptureRequest.Key.class, Object.class);
        resultSet = nativeMetadata.getMethod("set", CaptureResult.Key.class, Object.class);
        requestTargets = CaptureRequest.class.getMethod("getTargets");
        Class<?> callbacks = Class.forName(CALLBACKS);
        Class<?> physicalResult = Class.forName("android.hardware.camera2.impl.PhysicalCaptureResultInfo");
        emptyPhysicalResults = Array.newInstance(physicalResult, 0);
        captureStarted = callbacks.getMethod("onCaptureStarted", extra, long.class);
        resultReceived = callbacks.getMethod("onResultReceived", info, extra, emptyPhysicalResults.getClass());
        deviceError = callbacks.getMethod("onDeviceError", int.class, extra);
        deviceIdle = callbacks.getMethod("onDeviceIdle");
        deviceFailure = callbacks.getField("ERROR_CAMERA_DEVICE").getInt(null);
        deviceDisconnected = callbacks.getField("ERROR_CAMERA_DISCONNECTED").getInt(null);
        requestFailure = callbacks.getField("ERROR_CAMERA_REQUEST").getInt(null);
        Class<?> surfaces = Class.forName("android.hardware.camera2.utils.SurfaceUtils");
        surfaceSize = surfaces.getMethod("getSurfaceSize", Surface.class);
        surfaceFormat = surfaces.getMethod("getSurfaceFormat", Surface.class);
        surfaceUsage = surfaces.getMethod("getSurfaceUsage", Surface.class);
        mirrorMode = OutputConfiguration.class.getMethod("getMirrorMode");
        transport = new PreviewTransport(fd);
    }

    synchronized Object connect(CameraDiscovery.Mode camera, Object callbacks) throws Exception {
        if (transport.isClosed()) throw service.error(disconnected, "Host preview grant ended");
        if (current != null) throw service.error(cameraInUse, "Only one physical camera may be open");
        if (worker == null) {
            HandlerThread thread = new HandlerThread("PenguDroid Camera2");
            thread.setDaemon(true);
            thread.start();
            worker = new Handler(thread.getLooper());
        }
        Session session = new Session(camera, callbacks);
        IInterface device = (IInterface) Proxy.newProxyInstance(CameraPreview.class.getClassLoader(),
                new Class<?>[] {deviceUser}, session);
        session.binder.attachInterface(device, DEVICE);
        current = session;
        System.err.println("camera2-preview: Camera2 connected to " + camera.id);
        return device;
    }

    private synchronized void release(Session session) {
        if (current == session) current = null;
    }

    private final class Session implements InvocationHandler {
        final Binder binder = new Binder();
        final CameraDiscovery.Mode mode;
        final Object callbacks;
        final Map<Integer, Output> streams = new LinkedHashMap<>();
        final ByteBuffer i420;
        byte[] stillLuma;
        int[] stillRgba;
        Bitmap stillBitmap;
        int nextStream = 1, nextRequest = 1;
        long frameNumber = -1;
        boolean configuring, configured, closed, failed, emitted;
        Repeating repeating;
        Single single;

        Session(CameraDiscovery.Mode mode, Object callbacks) {
            this.mode = mode;
            this.callbacks = callbacks;
            i420 = ByteBuffer.allocateDirect(mode.width * mode.height * 3 / 2);
        }

        @Override public synchronized Object invoke(Object proxy, Method method, Object[] args) throws Exception {
            switch (method.getName()) {
                case "asBinder": return binder;
                case "equals": return proxy == args[0];
                case "hashCode": return System.identityHashCode(proxy);
                case "toString": return "PenguDroid Camera2 preview " + mode.id;
                case "disconnect":
                    if (!closed) {
                        closed = true;
                        repeating = null;
                        single = null;
                        Collection<Output> outputs = new ArrayList<>(streams.values());
                        streams.clear();
                        worker.post(() -> {
                            stopPhysical(this);
                            outputs.forEach(Output::close);
                            if (stillBitmap != null) stillBitmap.recycle();
                        });
                        release(this);
                    }
                    return null;
            }
            if (closed || failed || transport.isClosed()) {
                throw service.error(disconnected, "Preview device disconnected");
            }
            switch (method.getName()) {
                // No FMQ is allocated; metadata is carried inline in results.
                case "getCaptureResultMetadataQueue": return queue.newInstance();
                case "getCameraInfo": return service.characteristics(mode);
                case "isPrimaryClient": return true;
                case "getGlobalAudioRestriction": return 0;
                case "beginConfigure":
                    if (repeating != null || single != null) throw service.unsupported();
                    configuring = true;
                    configured = false;
                    return null;
                case "createStream": {
                    if (!configuring) throw service.unsupported();
                    Output output = inspectOutput((OutputConfiguration) args[0], true);
                    if (!canAdd(output, streams)) throw service.error(service.badArgument, "Unsupported camera output");
                    int stream = nextStream++;
                    streams.put(stream, output);
                    return stream;
                }
                case "deleteStream": {
                    if (!configuring) throw service.unsupported();
                    Output removed = streams.remove((Integer) args[0]);
                    if (removed == null) throw service.unsupported();
                    worker.post(removed::close);
                    return null;
                }
                case "endConfigure":
                    if (!configuring || ((Integer) args[0]) != 0) throw service.unsupported();
                    configuring = false;
                    configured = !streams.isEmpty();
                    if (configured) logConfiguration();
                    return new int[0];
                case "configureStreams": return configureBatch(method, args[0]);
                case "isSessionConfigurationSupported": {
                    SessionConfiguration config = (SessionConfiguration) args[0];
                    if (!regularSession(config)) return false;
                    Map<Integer, Output> checked = new LinkedHashMap<>();
                    for (OutputConfiguration request : config.getOutputConfigurations()) {
                        Output output = inspectOutput(request, false);
                        if (!canAdd(output, checked)) return false;
                        checked.put(checked.size(), output);
                    }
                    return checked.values().stream().anyMatch(output -> output.preview
                            || (photoAllowed && output.jpeg));
                }
                case "createDefaultRequest": {
                    int template = (Integer) args[0];
                    switch (template) {
                        case CameraDevice.TEMPLATE_PREVIEW:
                            return defaultRequest(CameraMetadata.CONTROL_CAPTURE_INTENT_PREVIEW);
                        case CameraDevice.TEMPLATE_STILL_CAPTURE:
                            return defaultRequest(CameraMetadata.CONTROL_CAPTURE_INTENT_STILL_CAPTURE);
                        case CameraDevice.TEMPLATE_RECORD:
                            // CameraX may process the PRIVATE stream before encoding.
                            return defaultRequest(CameraMetadata.CONTROL_CAPTURE_INTENT_VIDEO_RECORD);
                        default: throw service.unsupported();
                    }
                }
                case "submitRequest":
                    return submit(new CaptureRequest[] {(CaptureRequest) args[0]}, (Boolean) args[1]);
                case "submitRequestList":
                    return submit((CaptureRequest[]) args[0], (Boolean) args[1]);
                case "waitUntilIdle":
                    if (repeating != null || single != null) throw service.unsupported();
                    return null;
                case "cancelRequest":
                    if (repeating == null || repeating.id != (Integer) args[0]) {
                        throw service.error(service.badArgument, "No such repeating preview request");
                    }
                    return cancel();
                case "flush": return flushRequests();
                default:
                    System.err.println("camera2-preview: unsupported device call " + method.getName());
                    throw service.unsupported();
            }
        }

        private Object configureBatch(Method method, Object changes) throws Exception {
            if (repeating != null || single != null) throw service.unsupported();
            Class<?> type = changes.getClass();
            SessionConfiguration config = (SessionConfiguration) type.getField("sessionConfigurationDelta").get(changes);
            if (!regularSession(config)) throw service.unsupported();
            Map<Integer, Output> next = new LinkedHashMap<>(streams);
            for (int id : (int[]) type.getField("deletedStreamIds").get(changes)) {
                if (next.remove(id) == null) throw service.error(service.badArgument, "Unknown camera output");
            }
            int[] ids = new int[config.getOutputConfigurations().size()];
            int index = 0;
            for (OutputConfiguration request : config.getOutputConfigurations()) {
                Output output = inspectOutput(request, true);
                if (!canAdd(output, next)) throw service.error(service.badArgument, "Unsupported camera output");
                int id = nextStream++;
                next.put(id, output);
                ids[index++] = id;
            }
            Class<?> replyType = method.getReturnType();
            Object reply = replyType.getConstructor().newInstance();
            replyType.getField("outputStreamIds").set(reply, ids);
            replyType.getField("offlineStreamIds").set(reply, new int[0]);
            replyType.getField("inputStreamId").setInt(reply, -1);
            for (Map.Entry<Integer, Output> previous : streams.entrySet()) {
                if (!next.containsKey(previous.getKey())) worker.post(previous.getValue()::close);
            }
            streams.clear();
            streams.putAll(next);
            configured = !streams.isEmpty();
            if (configured) logConfiguration();
            return reply;
        }

        private void logConfiguration() {
            System.err.println("camera2-preview: configured " + streams.size() + " Camera2 output(s)");
        }

        private boolean regularSession(SessionConfiguration config) {
            return config != null && config.getSessionType() == SessionConfiguration.SESSION_REGULAR
                    && config.getInputConfiguration() == null;
        }

        private Output inspectOutput(OutputConfiguration output, boolean log) throws ReflectiveOperationException {
            if (output.getSurfaces().size() != 1) return null;
            Surface surface = output.getSurface();
            if (surface == null || !surface.isValid()) return null;
            Size size = (Size) surfaceSize.invoke(null, surface);
            int format = (Integer) surfaceFormat.invoke(null, surface);
            long usage = (Long) surfaceUsage.invoke(null, surface);
            if (log) System.err.println("camera2-preview: output " + size + " format=" + format
                    + " usage=0x" + Long.toHexString(usage));
            if ((usage & VIDEO_ENCODER) != 0 || size.getWidth() <= 0 || size.getHeight() <= 0
                    || size.getWidth() > 1280 || size.getHeight() > 960) return null;
            boolean preview = format == ImageFormat.PRIVATE && (usage & TEXTURE_OR_COMPOSER) != 0;
            boolean jpeg = format == HAL_BLOB || format == ImageFormat.JPEG;
            if (photoAllowed && jpeg && (size.getWidth() != mode.width || size.getHeight() != mode.height)) {
                return null;
            }
            if (preview || jpeg || format == ImageFormat.YUV_420_888) {
                return new Output(surface, preview, jpeg, preview ? (Integer) mirrorMode.invoke(output) : 0);
            }
            return null;
        }

        private boolean canAdd(Output output, Map<Integer, Output> outputs) {
            // CameraX configures an ImageReader together with preview. It is
            // never a target of repeating frames, even in photo mode.
            return output != null && outputs.values().stream().noneMatch(o -> o.preview == output.preview);
        }

        private Object defaultRequest(int captureIntent) throws ReflectiveOperationException {
            Object request = service.metadata.newInstance();
            requestSet.invoke(request, CaptureRequest.CONTROL_CAPTURE_INTENT, captureIntent);
            requestSet.invoke(request, CaptureRequest.CONTROL_MODE, CameraMetadata.CONTROL_MODE_AUTO);
            requestSet.invoke(request, CaptureRequest.CONTROL_AF_MODE, CameraMetadata.CONTROL_AF_MODE_OFF);
            requestSet.invoke(request, CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE,
                    new android.util.Range<>(mode.fps, mode.fps));
            if (captureIntent == CameraMetadata.CONTROL_CAPTURE_INTENT_STILL_CAPTURE) {
                requestSet.invoke(request, CaptureRequest.JPEG_ORIENTATION, 0);
                requestSet.invoke(request, CaptureRequest.JPEG_QUALITY, (byte) 95);
            }
            return request;
        }

        private Object submit(CaptureRequest[] requests, boolean streaming) throws Exception {
            if (!configured || requests.length != 1 || requests[0].isReprocess()) throw service.unsupported();
            CaptureRequest request = requests[0];
            Collection<?> targets = (Collection<?>) requestTargets.invoke(request);
            Output preview = null, jpeg = null;
            for (Object target : targets) {
                Output output = streams.values().stream().filter(o -> o.surface == target).findFirst().orElse(null);
                if (output == null) throw service.error(service.badArgument, "Unknown camera output");
                if (output.preview) preview = output;
                else if (output.jpeg) jpeg = output;
                else throw service.unsupported();
            }
            if (streaming) {
                if (repeating != null || preview == null || jpeg != null) throw service.unsupported();
                Repeating run = new Repeating(nextRequest++, preview);
                Object info = submitInfo.newInstance(run.id, (long) NO_REQUEST);
                repeating = run;
                worker.post(() -> drawNext(this, run));
                return info;
            }
            if (single != null || (preview == null && jpeg == null)) throw service.unsupported();
            Integer intent = request.get(CaptureRequest.CONTROL_CAPTURE_INTENT);
            if (jpeg != null && (!photoAllowed || intent == null
                    || intent != CameraMetadata.CONTROL_CAPTURE_INTENT_STILL_CAPTURE)) {
                throw service.unsupported();
            }
            if (!photoAllowed) throw service.unsupported();
            Integer rotation = request.get(CaptureRequest.JPEG_ORIENTATION);
            Byte quality = request.get(CaptureRequest.JPEG_QUALITY);
            int degrees = rotation == null ? 0 : rotation;
            int compression = quality == null ? 95 : Byte.toUnsignedInt(quality);
            if (degrees < 0 || degrees >= 360 || degrees % 90 != 0 || compression < 1 || compression > 100) {
                throw service.error(service.badArgument, "Invalid JPEG quality or rotation");
            }
            Single shot = new Single(nextRequest++, ++frameNumber, preview, jpeg, degrees, compression);
            Object info = submitInfo.newInstance(shot.id, shot.frame);
            single = shot;
            worker.post(() -> captureSingle(this, shot));
            if (jpeg != null) System.err.println("camera2-photo: accepted one still capture request");
            return info;
        }

        private long cancel() {
            Repeating old = repeating;
            if (old == null) return NO_REQUEST;
            repeating = null;
            worker.post(() -> becomeIdle(this));
            return old.lastFrame;
        }

        private long flushRequests() {
            long frame = repeating == null ? NO_REQUEST : repeating.lastFrame;
            repeating = null;
            Single shot = single;
            boolean aborted = shot != null && !shot.committed;
            if (aborted) single = null;
            worker.post(() -> {
                if (aborted) reportRequestFailure(this, shot);
                becomeIdle(this);
            });
            return shot == null ? frame : Math.max(frame, shot.frame);
        }

        synchronized boolean isActive(Repeating run) { return !closed && !failed && repeating == run; }
        synchronized boolean isActive(Single shot) { return !closed && !failed && single == shot; }

        synchronized boolean commit(Single shot) {
            if (!isActive(shot)) return false;
            shot.committed = true;
            return true;
        }
    }

    private final class Output {
        final Surface surface;
        final boolean preview, jpeg;
        final int mirrorMode;
        PhotoOutput writer; // Camera worker only.
        PreviewOutput previewWriter;
        Output(Surface surface, boolean preview, boolean jpeg, int mirrorMode) {
            this.surface = surface;
            this.preview = preview;
            this.jpeg = jpeg;
            this.mirrorMode = mirrorMode;
        }
        PreviewOutput previewWriter(CameraDiscovery.Mode mode) throws ReflectiveOperationException {
            if (previewWriter == null) previewWriter = new PreviewOutput(surface, mode, mirrorMode, worker);
            return previewWriter;
        }
        void close() {
            try {
                if (writer != null) writer.close();
                if (previewWriter != null) previewWriter.close();
            } catch (RuntimeException error) {
                System.err.println("camera2-preview: ImageWriter close failed: " + error);
            } finally {
                writer = null;
                previewWriter = null;
            }
        }
    }

    private static final class Single {
        final int id, rotation, quality;
        final long frame;
        final Output preview, jpeg;
        boolean committed; // Guarded by the Session lock.
        Single(int id, long frame, Output preview, Output jpeg, int rotation, int quality) {
            this.id = id;
            this.frame = frame;
            this.preview = preview;
            this.jpeg = jpeg;
            this.rotation = rotation;
            this.quality = quality;
        }
    }

    private static final class Repeating {
        final int id;
        final Output target;
        long lastFrame = NO_REQUEST;
        long periodStart = System.nanoTime(), inputNs, outputNs;
        long waitingSince, waitingNs;
        int emptyFrames, frames, backpressure;
        boolean waitingForFocus;
        Repeating(int id, Output target) { this.id = id; this.target = target; }

        void report(long inputTime, long outputTime) {
            frames++;
            inputNs += inputTime;
            outputNs += outputTime;
            long now = System.nanoTime();
            long elapsedMs = TimeUnit.NANOSECONDS.toMillis(now - periodStart);
            if (elapsedMs < 3000) return;
            System.err.println("camera2-preview: " + frames + " queued preview buffers in " + elapsedMs
                    + " ms; avg frame wait=" + TimeUnit.NANOSECONDS.toMicros(inputNs / frames)
                    + " us, avg convert+queue=" + TimeUnit.NANOSECONDS.toMicros(outputNs / frames)
                    + " us, release waits=" + backpressure
                    + ", release wait total=" + TimeUnit.NANOSECONDS.toMillis(waitingNs) + " ms");
            periodStart = now;
            frames = backpressure = 0;
            inputNs = outputNs = waitingNs = 0;
        }
    }

    private void startPhysical(Session session) throws Exception {
        if (acquiring == session) return;
        if (pausedPreview == session) stopPhysical(session);
        if (!transport.start(session.mode)) throw new IllegalStateException("StreamCamera rejected capture mode");
        acquiring = session;
        System.err.println("camera2-preview: StreamCamera started for " + session.mode.id);
    }

    private void drawNext(Session session, Repeating run) {
        if (!session.isActive(run)) return;
        try {
            PreviewOutput writer = run.target.previewWriter(session.mode);
            if (!writer.isReady()) {
                run.backpressure++;
                run.waitingSince = System.nanoTime();
                writer.waitForRelease(() -> {
                    run.waitingNs += System.nanoTime() - run.waitingSince;
                    drawNext(session, run);
                });
                return;
            }
            if (run.waitingForFocus) {
                if (!transport.resumePreview()) throw new IllegalStateException("StreamCamera rejected resume");
                pausedPreview = null;
                acquiring = session;
                run.waitingForFocus = false;
                run.emptyFrames = 0;
                System.err.println("camera2-preview: repeating request resumed after focus return");
                if (!session.isActive(run)) return;
            } else {
                startPhysical(session);
            }
            long pullStarted = System.nanoTime();
            long timestamp = transport.next(session.i420);
            long pulled = System.nanoTime();
            if (!session.isActive(run)) return;
            if (timestamp == 0) {
                if (++run.emptyFrames >= 10) throw new IllegalStateException("StreamCamera did not deliver frames");
            } else {
                run.emptyFrames = 0;
                long frame = NO_REQUEST;
                synchronized (session) {
                    if (!session.isActive(run)) return;
                    // A still request reserves its last frame number when
                    // submitted. Don't deliver newer preview results first.
                    if (session.single == null) {
                        frame = ++session.frameNumber;
                        run.lastFrame = frame;
                    }
                }
                if (frame != NO_REQUEST) {
                    writer.write(session.i420, timestamp);
                    run.report(pulled - pullStarted, System.nanoTime() - pulled);
                    Object details = extra(run.id, frame);
                    captureStarted.invoke(session.callbacks, details, timestamp);
                    sendResult(session, details, timestamp, null);
                    if (!session.emitted) {
                        session.emitted = true;
                        System.err.println("camera2-preview: first physical frame queued to Android Surface");
                    }
                }
            }
            // The broker returns only a newer frame, so the sensor already
            // paces this worker. Don't sleep a whole extra frame interval
            // after receiving and posting it.
            worker.post(() -> drawNext(session, run));
        } catch (PreviewTransport.FocusPaused paused) {
            acquiring = null;
            pausedPreview = session;
            if (!session.isActive(run)) {
                becomeIdle(session);
                return;
            }
            if (!run.waitingForFocus) {
                System.err.println("camera2-preview: repeating request waiting for window focus");
                run.waitingForFocus = true;
            }
            // Never block disconnect/flush or ImageWriter release callbacks.
            // drawNext checks the same Session and Repeating object again.
            worker.postDelayed(() -> drawNext(session, run), 100);
        } catch (Exception error) {
            if (session.isActive(run)) fail(session, error);
            else becomeIdle(session);
        }
    }

    private void captureSingle(Session session, Single shot) {
        if (!session.isActive(shot)) return;
        long timestamp = 0;
        try {
            startPhysical(session);
            for (int attempt = 0; attempt < 10 && timestamp == 0; attempt++) {
                if (!session.isActive(shot)) return;
                timestamp = transport.next(session.i420);
            }
            if (!session.isActive(shot)) return;
            if (timestamp == 0) throw new IllegalStateException("StreamCamera did not deliver a still frame");
        } catch (Exception failure) {
            fail(session, failure);
            return;
        }
        try {
            if (shot.jpeg != null) {
                if (shot.jpeg.writer == null) shot.jpeg.writer = new PhotoOutput(shot.jpeg.surface);
                if (!shot.jpeg.writer.isReady()) throw new IllegalStateException("JPEG reader still owns a buffer");
            }
            PreviewOutput preview = shot.preview == null ? null : shot.preview.previewWriter(session.mode);
            if (preview != null && !preview.isReady()) throw new IllegalStateException("Preview queue is busy");
            Object details = extra(shot.id, shot.frame);
            captureStarted.invoke(session.callbacks, details, timestamp);
            if (shot.jpeg != null) {
                int size = shot.jpeg.writer.write(stillBitmap(session), shot.quality, shot.rotation, timestamp,
                        transport, () -> session.isActive(shot), () -> session.commit(shot));
                if (size == 0) return; // flushed during encoding
                System.err.println("camera2-photo: queued JPEG to Android ImageReader (" + size + " bytes)");
            } else if (!session.commit(shot)) {
                return;
            }
            if (preview != null) preview.write(session.i420, timestamp);
            sendResult(session, details, timestamp, shot);
        } catch (Exception failure) {
            if (transport.isClosed() || failure instanceof PreviewTransport.Suspended) {
                fail(session, failure);
                return;
            }
            if (shot.jpeg != null) shot.jpeg.close();
            boolean report = false;
            synchronized (session) {
                if (session.isActive(shot)) {
                    session.single = null;
                    report = true;
                }
            }
            if (report) {
                System.err.println("camera2-photo: request failed: " + failure);
                reportRequestFailure(session, shot);
            }
        } finally {
            synchronized (session) {
                if (session.single == shot) session.single = null;
            }
            becomeIdle(session);
        }
    }

    private void sendResult(Session session, Object details, long timestamp, Single shot) throws Exception {
        Object result = service.metadata.newInstance();
        resultSet.invoke(result, CaptureResult.SENSOR_TIMESTAMP, timestamp);
        resultSet.invoke(result, CaptureResult.CONTROL_AF_STATE, CameraMetadata.CONTROL_AF_STATE_INACTIVE);
        if (shot != null && shot.jpeg != null) {
            resultSet.invoke(result, CaptureResult.JPEG_ORIENTATION, shot.rotation);
            resultSet.invoke(result, CaptureResult.JPEG_QUALITY, (byte) shot.quality);
        }
        resultReceived.invoke(session.callbacks, metadataInfo.invoke(null, result), details, emptyPhysicalResults);
    }

    private void reportRequestFailure(Session session, Single shot) {
        synchronized (session) {
            if (session.closed || session.failed) return;
        }
        try { deviceError.invoke(session.callbacks, requestFailure, extra(shot.id, shot.frame)); }
        catch (ReflectiveOperationException e) { fail(session, e); }
    }

    private void becomeIdle(Session session) {
        synchronized (session) {
            if (session.closed || session.failed || session.repeating != null || session.single != null) return;
        }
        stopPhysical(session);
        synchronized (session) {
            if (session.closed || session.failed || session.repeating != null || session.single != null) return;
        }
        try { deviceIdle.invoke(session.callbacks); }
        catch (ReflectiveOperationException e) { fail(session, e); }
    }

    private static Bitmap stillBitmap(Session session) {
        int width = session.mode.width, height = session.mode.height;
        if (session.stillBitmap == null) {
            session.stillBitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888);
            session.stillLuma = new byte[width * height * 3 / 2];
            session.stillRgba = new int[width * height];
        }
        session.i420.duplicate().get(session.stillLuma);
        PreviewPixels.convert(session.stillLuma, session.stillRgba, width, height);
        session.stillBitmap.setPixels(session.stillRgba, 0, width, 0, 0, width, height);
        return session.stillBitmap;
    }

    private void fail(Session session, Exception error) {
        Throwable cause = error.getCause() == null ? error : error.getCause();
        System.err.println("camera2-preview: session stopped: " + cause);
        acquiring = null;
        pausedPreview = null;
        // Only a positively acknowledged foreground suspension is recoverable.
        // Never reuse a stream after an I/O, framing or rendering failure.
        boolean suspended = error instanceof PreviewTransport.Suspended;
        if (!suspended) transport.close();
        Collection<Output> outputs;
        synchronized (session) {
            if (session.closed || session.failed) return;
            session.failed = true;
            session.repeating = null;
            session.single = null;
            outputs = new ArrayList<>(session.streams.values());
        }
        outputs.forEach(Output::close);
        try { deviceError.invoke(session.callbacks, suspended ? deviceDisconnected : deviceFailure,
                extra(NO_REQUEST, NO_REQUEST)); }
        catch (ReflectiveOperationException ignored) { }
    }

    private Object extra(int id, long frame) throws ReflectiveOperationException {
        Object result = extras.newInstance(id, 0, 0, 0, frame, 1, -1, null, frame, -1L, -1L, false, 0L);
        concurrentReaders.set(result, emptyConcurrentReaders);
        return result;
    }

    private void stopPhysical(Session session) {
        if (acquiring != session && pausedPreview != session) return;
        acquiring = null;
        pausedPreview = null;
        try {
            transport.stop();
            System.err.println("camera2-preview: physical stream stopped");
        } catch (Exception error) {
            transport.close();
            System.err.println("camera2-preview: closed transport while stopping stream: " + error);
        }
    }
}
