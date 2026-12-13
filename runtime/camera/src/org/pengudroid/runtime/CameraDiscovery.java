// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

import android.graphics.ImageFormat;
import android.graphics.Rect;
import android.hardware.camera2.CameraCharacteristics;
import android.os.Binder;
import android.os.IBinder;
import android.os.IInterface;

import java.lang.reflect.Array;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * Opt-in Camera2 service. Discovery alone never opens the physical camera.
 * The hidden Binder and metadata classes come from the running framework.
 */
public final class CameraDiscovery implements InvocationHandler {
    private static final String DESCRIPTOR = "android.hardware.ICameraService";
    private static final int HAL_BLOB = 33;
    private static final int[] PROBE_FORMATS = {ImageFormat.PRIVATE, ImageFormat.YUV_420_888, HAL_BLOB};
    private final Binder binder = new Binder();
    private final Map<String, Mode> cameras = new LinkedHashMap<>();
    private final Class<?> cameraStatus;
    final Constructor<?> metadata;
    private final Constructor<?> streamConfiguration;
    private final Constructor<?> streamDuration;
    private final CameraCharacteristics.Key<?> configsKey;
    private final CameraCharacteristics.Key<?> minDurationKey;
    private final CameraCharacteristics.Key<?> stallDurationKey;
    private final Constructor<? extends RuntimeException> serviceException;
    private final Field[] statusFields;
    private final Method set;
    private final int present;
    final int badArgument;
    private final int disabled;
    private final int unsupported;
    private final CameraPreview preview;
    private final boolean video;

    public static IBinder create(String encodedModes, int previewFd, boolean photo, boolean video)
            throws Exception {
        return new CameraDiscovery(encodedModes, previewFd, photo, video).binder;
    }

    private CameraDiscovery(String encodedModes, int previewFd, boolean photo, boolean video)
            throws Exception {
        this.video = previewFd >= 0 && photo && video;
        for (String line : encodedModes.split(";", -1)) {
            Mode camera = Mode.parse(line);
            if (cameras.put(camera.id, camera) != null) {
                throw new IllegalArgumentException("Duplicate camera ID");
            }
        }
        Class<?> service = Class.forName(DESCRIPTOR);
        serviceException = Class.forName("android.os.ServiceSpecificException")
                .asSubclass(RuntimeException.class).getConstructor(int.class, String.class);
        cameraStatus = Class.forName("android.hardware.CameraStatus");
        statusFields = new Field[] {
            cameraStatus.getField("cameraId"), cameraStatus.getField("status"),
            cameraStatus.getField("deviceId"), cameraStatus.getField("clientPackage"),
            cameraStatus.getField("unavailablePhysicalCameras"),
        };
        present = Class.forName("android.hardware.ICameraServiceListener")
                .getField("STATUS_PRESENT").getInt(null);
        badArgument = service.getField("ERROR_ILLEGAL_ARGUMENT").getInt(null);
        disabled = service.getField("ERROR_DISABLED").getInt(null);
        unsupported = service.getField("ERROR_INVALID_OPERATION").getInt(null);

        Class<?> nativeClass = Class.forName("android.hardware.camera2.impl.CameraMetadataNative");
        metadata = nativeClass.getConstructor();
        Class<?> stream = Class.forName("android.hardware.camera2.params.StreamConfiguration");
        streamConfiguration = stream.getConstructor(int.class, int.class, int.class, boolean.class);
        Class<?> duration = Class.forName("android.hardware.camera2.params.StreamConfigurationDuration");
        streamDuration = duration.getConstructor(int.class, int.class, int.class, long.class);
        configsKey = key("SCALER_AVAILABLE_STREAM_CONFIGURATIONS");
        minDurationKey = key("SCALER_AVAILABLE_MIN_FRAME_DURATIONS");
        stallDurationKey = key("SCALER_AVAILABLE_STALL_DURATIONS");
        set = nativeClass.getMethod("set", CameraCharacteristics.Key.class, Object.class);
        Constructor<CameraCharacteristics> wrap = CameraCharacteristics.class.getConstructor(nativeClass);
        for (Mode mode : cameras.values()) {
            // Validate the actual framework/metadata ABI before publishing a
            // Binder. Include the synthetic map that CameraX reads on init.
            cameraStatus.getConstructor().newInstance();
            CameraCharacteristics chars = wrap.newInstance(characteristics(mode));
            if (chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) == null) {
                throw new IllegalStateException("No camera stream map");
            }
        }
        IInterface local = (IInterface) Proxy.newProxyInstance(
                CameraDiscovery.class.getClassLoader(), new Class<?>[] {service}, this);
        binder.attachInterface(local, DESCRIPTOR);
        preview = previewFd < 0 ? null : new CameraPreview(this, previewFd, photo);
    }

    @Override public Object invoke(Object proxy, Method method, Object[] args) throws Exception {
        switch (method.getName()) {
            case "asBinder":
                return binder;
            case "equals":
                return proxy == args[0];
            case "hashCode":
                return System.identityHashCode(proxy);
            case "toString":
                return "PenguDroid Camera2 discovery";
            case "addListener":
                Object statuses = Array.newInstance(cameraStatus, cameras.size());
                int i = 0;
                for (Mode mode : cameras.values()) {
                    Object status = cameraStatus.getConstructor().newInstance();
                    statusFields[0].set(status, mode.id);
                    statusFields[1].setInt(status, present);
                    statusFields[2].setInt(status, 0); // Default Android device, not a virtual display.
                    statusFields[3].set(status, "");
                    statusFields[4].set(status, new String[0]);
                    Array.set(statuses, i++, status);
                }
                System.err.println("camera2-discovery: Camera2 addListener returned " + i + " physical modes");
                return statuses;
            case "removeListener":
                return null;
            case "getNumberOfCameras":
                // These are Camera2-only modes, not legacy Camera1 devices.
                return ((Integer) args[0]) == 1 ? cameras.size() : 0;
            case "getConcurrentCameraIds":
                return Array.newInstance(method.getReturnType().getComponentType(), 0);
            case "isConcurrentSessionConfigurationSupported":
            case "isHiddenPhysicalCamera":
            case "isCameraDeviceSetupSupported":
                return false;
            case "supportsCameraApi":
                return cameras.containsKey(args[0]) && ((Integer) args[1]) == 2;
            case "getCameraCharacteristics":
                Mode camera = cameras.get(args[0]);
                if (camera == null) throw serviceException.newInstance(badArgument, "Unknown camera ID");
                System.err.println("camera2-discovery: Camera2 requested characteristics for " + camera.id);
                return characteristics(camera);
            case "connectDevice":
                if (preview != null) {
                    Mode mode = cameras.get(args[1]);
                    if (mode == null || args[0] == null) throw error(badArgument, "Invalid preview client or ID");
                    // API 37: never grant shared/virtual devices. This instance
                    // is local to one hosted package and one physical camera.
                    if (args.length != 8 || ((Integer) args[6]) != 0 || (Boolean) args[7]) {
                        throw unsupported();
                    }
                    return preview.connect(mode, args[0]);
                }
                // fall through
            case "connect":
                System.err.println("camera2-discovery: camera open denied (discovery only or legacy API)");
                throw error(disabled, "No host preview grant for this Camera API");
            default:
                throw unsupported();
        }
    }

    RuntimeException error(int code, String message) throws ReflectiveOperationException {
        return serviceException.newInstance(code, message);
    }

    RuntimeException unsupported() throws ReflectiveOperationException {
        return error(unsupported, "Not supported by the PenguDroid Camera2 probe");
    }

    Object characteristics(Mode mode) throws ReflectiveOperationException {
        Object result = metadata.newInstance();
        set.invoke(result, CameraCharacteristics.LENS_FACING, mode.facing);
        set.invoke(result, CameraCharacteristics.SENSOR_ORIENTATION, mode.orientation);
        // StreamCamera stamps delivery in the host monotonic domain, not
        // Android's elapsedRealtimeNanos() clock (which includes suspend).
        set.invoke(result, CameraCharacteristics.SENSOR_INFO_TIMESTAMP_SOURCE,
                CameraCharacteristics.SENSOR_INFO_TIMESTAMP_SOURCE_UNKNOWN);
        set.invoke(result, CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES,
                new android.util.Range<?>[] {new android.util.Range<>(mode.fps, mode.fps)});
        set.invoke(result, CameraCharacteristics.SENSOR_INFO_PIXEL_ARRAY_SIZE,
                new android.util.Size(mode.width, mode.height));
        set.invoke(result, CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE,
                new Rect(0, 0, mode.width, mode.height));
        // The hosted video device only implements basic camera controls. Use
        // CameraX's legacy compatibility path, which selects a TextureView
        // instead of a separate SurfaceView for preview. The TextureView is
        // composed by Android HWUI and respects the app's circular outline.
        set.invoke(result, CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL,
                video ? CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_LEGACY
                      : CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_LIMITED);
        set.invoke(result, CameraCharacteristics.FLASH_INFO_AVAILABLE, false);
        set.invoke(result, CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES, new int[0]);
        set.invoke(result, CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE, 0f);
        set.invoke(result, CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES, new int[] {0});
        set.invoke(result, CameraCharacteristics.JPEG_AVAILABLE_THUMBNAIL_SIZES,
                new android.util.Size[] {new android.util.Size(0, 0)});
        set.invoke(result, CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE, new android.util.Range<>(1f, 1f));
        set.invoke(result, CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM, 1f);

        // Camera2 requires populated min/stall duration arrays and a PRIVATE
        // entry to construct a regular StreamConfigurationMap. The probe
        // publishes the intended stream layout; grants enable PRIVATE preview
        // and optionally JPEG. Analysis streams are not wired.
        int count = PROBE_FORMATS.length;
        Object configs = Array.newInstance(streamConfiguration.getDeclaringClass(), count);
        Object durations = Array.newInstance(streamDuration.getDeclaringClass(), count);
        Object stalls = Array.newInstance(streamDuration.getDeclaringClass(), count);
        for (int i = 0; i < count; ++i) {
            int format = PROBE_FORMATS[i];
            Array.set(configs, i, streamConfiguration.newInstance(format, mode.width, mode.height, false));
            Array.set(durations, i, streamDuration.newInstance(format, mode.width, mode.height,
                    1_000_000_000L / mode.fps));
            Array.set(stalls, i, streamDuration.newInstance(format, mode.width, mode.height,
                    format == HAL_BLOB ? 250_000_000L : 0L));
        }
        set.invoke(result, configsKey, configs);
        set.invoke(result, minDurationKey, durations);
        set.invoke(result, stallDurationKey, stalls);
        return result;
    }

    private static CameraCharacteristics.Key<?> key(String name) throws ReflectiveOperationException {
        return (CameraCharacteristics.Key<?>) CameraCharacteristics.class.getField(name).get(null);
    }

    static final class Mode {
        final String id;
        final int facing, width, height, fps, orientation;

        static Mode parse(String line) {
            String[] parts = line.split(",");
            if (parts.length != 5) throw new IllegalArgumentException("Bad camera mode");
            int id = Integer.parseInt(parts[0]);
            int width = Integer.parseInt(parts[1]);
            int height = Integer.parseInt(parts[2]);
            int fps = Integer.parseInt(parts[3]);
            int angle = Integer.parseInt(parts[4]);
            if (id < 0 || id > 1 || width < 2 || width > 1280 || (width & 1) != 0 ||
                    height < 2 || height > 960 || (height & 1) != 0 || fps < 1 || fps > 60 ||
                    angle < 0 || angle > 270 || angle % 90 != 0) {
                throw new IllegalArgumentException("Unsupported camera mode");
            }
            return new Mode(id, width, height, fps, angle);
        }

        Mode(int id, int width, int height, int fps, int orientation) {
            this.id = Integer.toString(id);
            this.facing = id == 0 ? CameraCharacteristics.LENS_FACING_BACK : CameraCharacteristics.LENS_FACING_FRONT;
            this.width = width;
            this.height = height;
            this.fps = fps;
            this.orientation = orientation;
        }
    }
}
