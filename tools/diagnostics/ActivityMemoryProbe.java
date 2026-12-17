// SPDX-License-Identifier: Apache-2.0
// Standalone API 37 ART probe. No user APK or Activity is needed.
// Run with --register-natives libandroid_runtime.so,libhwui.so and
// PENGUDROID_PROBE_MAIN_THREAD=1, on a profile without heap overrides.
import android.app.ActivityManager;
import android.content.Context;
import android.os.Handler;
import android.os.Looper;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;

public final class ActivityMemoryProbe {
    public static void main(String[] args) throws Exception {
        if (Looper.myLooper() == null) Looper.prepare();
        Constructor<ActivityManager> ctor = ActivityManager.class
                .getDeclaredConstructor(Context.class, Handler.class);
        ctor.setAccessible(true);
        ActivityManager manager = ctor.newInstance(null, new Handler(Looper.myLooper()));
        ActivityManager.MemoryInfo info = new ActivityManager.MemoryInfo();
        manager.getMemoryInfo(info);
        Field freeMem = info.getClass().getDeclaredField("freeMem");
        freeMem.setAccessible(true);
        long free = freeMem.getLong(info);
        long limit = Runtime.getRuntime().maxMemory() >> 20;
        int normal = manager.getMemoryClass();
        int large = manager.getLargeMemoryClass();
        System.out.println("ActivityMemory: heapMiB=" + limit + " class=" + normal
                + " large=" + large + " total=" + info.totalMem + " free=" + free
                + " available=" + info.availMem + " threshold=" + info.threshold
                + " low=" + info.lowMemory);
        if (normal != limit || large != limit) {
            throw new AssertionError("ActivityManager does not match the live ART heap limit");
        }
        if (info.totalMem <= 0 || free < 0 || free > info.availMem || info.availMem > info.totalMem
                || info.threshold <= 0 || info.threshold > info.totalMem
                || info.lowMemory != (info.availMem < info.threshold)) {
            throw new AssertionError("Missing or inconsistent ActivityManager.MemoryInfo");
        }
    }
}
