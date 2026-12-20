package org.pengudroid.runtime;

import java.io.IOException;
import java.nio.file.FileAlreadyExistsException;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;
import java.util.LinkedHashMap;
import java.util.Locale;
import java.util.Map;
import java.util.zip.ZipFile;

/** A single download. No installer, package registration or APK rewriting. */
final class ApkExport {
    final String packageName;
    private final Path destination;
    private final Map<Path, Long> files = new LinkedHashMap<>();
    private Path staging;

    ApkExport(Path downloads, String packageName) {
        if (packageName == null || packageName.length() > 200
                || !packageName.matches("[A-Za-z][A-Za-z0-9_]*(\\.[A-Za-z][A-Za-z0-9_]*)*")) {
            throw new IllegalArgumentException("Invalid package name");
        }
        this.packageName = packageName;
        destination = downloads.resolve("RuStore");
    }

    Path create(String name, long offset, long size) throws IOException {
        if (offset != 0 || size < -1 || files.size() >= 256 || name == null
                || !name.matches("[A-Za-z0-9_][A-Za-z0-9_.+@-]{0,239}")) {
            throw new IOException("Invalid session entry");
        }
        if (staging == null) {
            try {
                Files.createDirectory(destination);
            } catch (FileAlreadyExistsException e) {
                if (!Files.isDirectory(destination, LinkOption.NOFOLLOW_LINKS)) throw e;
            }
            // Same filesystem as the final name. No partly written APK is published.
            staging = Files.createTempDirectory(destination, ".pending-");
        }
        Path file = Files.createFile(staging.resolve(name));
        files.put(file, size);
        return file;
    }

    Path publish() throws IOException {
        Path single = null;
        int count = 0;
        for (Map.Entry<Path, Long> entry : files.entrySet()) {
            Path file = entry.getKey();
            // RuStore may send a baseline profile (.dm) alongside the APKs.
            if (!file.getFileName().toString().toLowerCase(Locale.ROOT).endsWith(".apk")) {
                Files.delete(file);
                continue;
            }
            if (!Files.isRegularFile(file, LinkOption.NOFOLLOW_LINKS)
                    || (entry.getValue() >= 0 && Files.size(file) != entry.getValue())) {
                throw new IOException("Incomplete APK");
            }
            try (ZipFile apk = new ZipFile(file.toFile())) {
                if (apk.getEntry("AndroidManifest.xml") == null) throw new IOException("Missing APK manifest");
            }
            single = file;
            count++;
        }
        if (count == 0) throw new IOException("No APK in session");
        Path output = publishUnique(destination, packageName, count == 1 ? single : staging, count == 1);
        if (count > 1) staging = null; // moved the whole set, keeping the split names
        return output;
    }

    // Serialize the name selection and move across simultaneous workers.
    private static synchronized Path publishUnique(Path destination, String packageName, Path source,
                                                   boolean single) throws IOException {
        for (int copy = 1; copy <= 1000; copy++) {
            String suffix = copy == 1 ? "" : "-" + copy;
            Path output = destination.resolve(packageName + suffix + (single ? ".apk" : ""));
            try {
                // No REPLACE_EXISTING: a repeat download must not clobber a user's file.
                return Files.move(source, output);
            } catch (FileAlreadyExistsException exists) {
                // Try the next suffix.
            }
        }
        throw new IOException("Too many copies of this package");
    }

    void discard() {
        if (staging == null) return;
        for (Path file : files.keySet()) file.toFile().delete();
        staging.toFile().delete();
        staging = null;
    }
}
