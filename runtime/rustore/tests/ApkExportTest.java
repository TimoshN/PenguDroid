package org.pengudroid.runtime;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.Arrays;
import java.util.zip.ZipEntry;
import java.util.zip.ZipOutputStream;

public final class ApkExportTest {
    private static void check(boolean test) {
        if (!test) throw new AssertionError();
    }

    private interface Operation { void run() throws IOException; }
    private static void reject(Operation op) throws IOException {
        try { op.run(); } catch (IOException | IllegalArgumentException expected) { return; }
        throw new AssertionError("Expected rejection");
    }

    private static byte[] apk(String name) throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (ZipOutputStream zip = new ZipOutputStream(bytes)) {
            zip.putNextEntry(new ZipEntry("AndroidManifest.xml"));
            zip.write(name.getBytes("UTF-8"));
        }
        return bytes.toByteArray();
    }

    public static void main(String[] args) throws IOException {
        Path downloads = Files.createDirectory(Paths.get(args[0], "Downloads"));
        Path folder = downloads.resolve("RuStore");
        byte[] base = apk("base"), split = apk("split");
        reject(() -> new ApkExport(downloads, "../escape"));
        ApkExport single = new ApkExport(downloads, "example.app");
        reject(() -> single.create("../escape.apk", 0, -1));
        reject(() -> single.create("base.apk", 1, -1));
        Files.write(single.create("base.apk", 0, base.length), base);
        Files.write(single.create("base.dm", 0, -1), new byte[] {1});
        Path first = folder.resolve("example.app.apk");
        check(!Files.exists(first));
        check(first.equals(single.publish()));
        single.discard();
        ApkExport another = new ApkExport(downloads, "example.app");
        Files.write(another.create("base.apk", 0, -1), split);
        check(another.publish().equals(folder.resolve("example.app-2.apk")));
        another.discard();
        check(Arrays.equals(base, Files.readAllBytes(first)));

        ApkExport multiple = new ApkExport(downloads, "example.app");
        Files.write(multiple.create("base.apk", 0, base.length), base);
        Files.write(multiple.create("config.arm64.apk", 0, -1), split);
        Path group = multiple.publish();
        multiple.discard();
        check(group.equals(folder.resolve("example.app")));
        check(Arrays.equals(base, Files.readAllBytes(group.resolve("base.apk"))));
        check(Arrays.equals(split, Files.readAllBytes(group.resolve("config.arm64.apk"))));

        ApkExport bad = new ApkExport(downloads, "example.bad");
        Files.write(bad.create("base.apk", 0, base.length + 1), base);
        reject(bad::publish);
        bad.discard();
        check(!Files.exists(folder.resolve("example.bad.apk")));
        try (java.util.stream.Stream<Path> files = Files.list(folder)) {
            check(files.count() == 3);
        }
        Path other = Files.createDirectory(downloads.resolve("other"));
        Files.createSymbolicLink(other.resolve("RuStore"), group.toAbsolutePath());
        reject(() -> new ApkExport(other, "example.app").create("base.apk", 0, -1));
        System.out.println("ApkExportTest: PASS");
    }
}
