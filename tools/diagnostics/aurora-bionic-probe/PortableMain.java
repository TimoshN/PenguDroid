// Core-only DEX fixture. Deliberately uses no Android framework classes.
public final class PortableMain {
    private static native String readSdk(int visit);

    public static void main(String[] args) throws Exception {
        System.loadLibrary("pdprobejni");
        if (!"37".equals(readSdk(1))) throw new AssertionError("JNI or properties");
        String lib = System.getProperty("java.library.path");
        boolean art = false, bionic = false;
        String dir = new java.io.File(lib).getCanonicalPath();
        try (java.io.BufferedReader maps = new java.io.BufferedReader(new java.io.FileReader("/proc/self/maps"))) {
            for (String line; (line = maps.readLine()) != null;) {
                if (line.endsWith("/libart.so") || line.endsWith("/libc.so")) {
                    if (!line.contains(" " + dir + "/")) throw new AssertionError("foreign runtime");
                    art |= line.endsWith("/libart.so");
                    bionic |= line.endsWith("/libc.so");
                }
            }
        }
        if (!art || !bionic) throw new AssertionError("missing ART or Bionic");
        System.out.println("portable-dex: mapped ART and Bionic from " + dir);
        if (!"Dalvik".equals(System.getProperty("java.vm.name"))) throw new AssertionError("VM");
        java.util.concurrent.FutureTask<String> other =
                new java.util.concurrent.FutureTask<>(() -> readSdk(1));
        Thread t = new Thread(other);
        t.start();
        t.join();
        if (!"37".equals(other.get()) || !"37".equals(readSdk(2)))
            throw new AssertionError("JNI worker or TLS");
        System.out.println("portable-dex: JNI_OnLoad, API 37 and worker TLS OK");
        System.out.println("portable-dex: ART " + System.getProperty("java.vm.version") + " OK");
    }
}
