import java.io.BufferedReader;
import java.io.FileReader;
import java.util.concurrent.FutureTask;

public final class BionicSmoke {
    private static native int visit(int expected);
    private static native double add(double x, double y);

    public static void main(String[] args) throws Exception {
        if (args.length != 2 || !args[1].equals("a b")) throw new AssertionError("argv");
        if (System.getenv("PENGUDROID_ORIGINAL_LIB_DIR") != null || System.getenv("LD_PRELOAD") != null)
            throw new AssertionError("host environment");
        String boot = System.getenv("BOOTCLASSPATH");
        if (!"/system".equals(System.getenv("ANDROID_ROOT"))
                || !"/data".equals(System.getenv("ANDROID_DATA"))
                || !"/apex/com.android.runtime".equals(System.getenv("ANDROID_RUNTIME_ROOT"))
                || !"/apex/com.android.art".equals(System.getenv("ANDROID_ART_ROOT"))
                || System.getenv("ANDROID_PROPERTY_WORKSPACE") != null
                || boot == null || boot.contains("/host-only/") || !boot.contains("/system/framework/framework.jar"))
            throw new AssertionError("guest inherited host Android configuration");
        // A core-only VM can run a main class but cannot resolve this.
        Class.forName("android.app.ActivityThread", false, BionicSmoke.class.getClassLoader());
        System.loadLibrary("pdprobe");
        int tid = visit(1);
        FutureTask<Integer> worker = new FutureTask<>(() -> visit(1));
        Thread t = new Thread(worker);
        t.start();
        t.join();
        if (tid <= 0 || worker.get() <= 0 || tid == worker.get() || visit(2) != tid)
            throw new AssertionError("guest TLS or pthread identity");
        if (add(0.25, 2.5) != 2.75) throw new AssertionError("floating point ABI");
        String dir = args[0].equals("arm") ? "lib" : "lib64";
        boolean libc = false, art = false, app = false;
        try (BufferedReader r = new BufferedReader(new FileReader("/proc/self/maps"))) {
            for (String line; (line = r.readLine()) != null;) {
                if (line.contains("libpengudroid_shim") || line.contains("libc.so.6"))
                    throw new AssertionError("host DSO in guest");
                libc |= line.endsWith("/com.android.runtime/" + dir + "/bionic/libc.so");
                art |= line.endsWith("/com.android.art/" + dir + "/libart.so");
                app |= line.endsWith("/app/lib/libpdprobe.so");
            }
        }
        if (!libc || !art || !app) throw new AssertionError("maps: " + libc + "/" + art + "/" + app);
        System.out.println("BionicSmoke: " + args[0] + " ART, JNI, TLS, FP and original mappings OK");
    }
}
