// An ART class-resolution check, not an Application or Activity launcher.
public final class ArchiveProbe {
    public static void main(String[] args) throws Exception {
        ClassLoader loader = ArchiveProbe.class.getClassLoader();
        Class<?> application = Class.forName("android.app.Application", false, loader);
        Class<?> factory = Class.forName("android.app.AppComponentFactory", false, loader);
        if (args.length > 2) throw new IllegalArgumentException("expected Application [AppComponentFactory]");
        if (args.length > 0) Class.forName(args[0], false, loader).asSubclass(application);
        if (args.length > 1) Class.forName(args[1], false, loader).asSubclass(factory);
        System.out.println("ArchiveProbe: framework and " + args.length + " declared classes resolved without initialization");
    }
}
