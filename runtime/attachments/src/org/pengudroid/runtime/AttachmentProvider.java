// Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
package org.pengudroid.runtime;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Intent;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.provider.MediaStore;
import android.util.Base64;
import android.webkit.MimeTypeMap;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;

/** Read-only bridge for picked files and the permitted Pictures directory. */
public final class AttachmentProvider extends ContentProvider {
    private static final String ATTACHMENTS = "org.pengudroid.attachments";
    private static final String[] FILE_COLUMNS = {"_display_name", "_size"};
    private static final String[] IMAGE_COLUMNS = {
        "_id", "_display_name", "_size", "mime_type", "date_added", "date_modified",
        "datetaken", "bucket_id", "bucket_display_name", "width", "height"
    };
    private File picked;
    private File pictures;
    private final Map<Long, File> images = new HashMap<>();
    private long refreshedAt = -1;
    private String version;

    public void setDirectories(String pickedPath, String picturesPath) throws IOException {
        picked = new File(pickedPath).getCanonicalFile();
        pictures = picturesPath.isEmpty() ? null : new File(picturesPath).getCanonicalFile();
    }

    @Override public boolean onCreate() { return true; }

    private static boolean inside(File directory, File file) {
        return file.getPath().startsWith(directory.getPath() + File.separator);
    }

    private File pickedFile(Uri uri) {
        List<String> segments = uri.getPathSegments();
        if (segments.size() != 2 || picked == null || !segments.get(0).matches("[0-9]+-[0-9]+")) {
            return null;
        }
        try {
            File batch = new File(picked, segments.get(0));
            File file = new File(batch, segments.get(1)).getCanonicalFile();
            return file.getParentFile().equals(batch) && file.isFile() ? file : null;
        } catch (IOException e) {
            return null;
        }
    }

    private static String mime(File file) {
        String name = file.getName();
        int dot = name.lastIndexOf('.');
        String extension = dot < 0 ? "" : name.substring(dot + 1).toLowerCase(Locale.ROOT);
        // Minimal guest runtimes can have an incomplete system MIME database.
        switch (extension) {
            case "jpg": case "jpeg": return "image/jpeg";
            case "png": return "image/png";
            case "webp": return "image/webp";
            case "gif": return "image/gif";
            case "bmp": return "image/bmp";
            case "avif": return "image/avif";
            case "heic": return "image/heic";
            case "heif": return "image/heif";
            case "tif": case "tiff": return "image/tiff";
            default: break;
        }
        String type = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension);
        return type == null ? "application/octet-stream" : type;
    }

    private static long imageId(File file) {
        // Stable across queries and restarts; fits consumers that use getInt().
        return (file.getPath().hashCode() & 0x7fffffffL) + 1;
    }

    private void scan(File folder, int depth) {
        if (depth < 0 || images.size() >= 10000) return;
        File[] children = folder.listFiles();
        if (children == null || new File(folder, ".nomedia").exists()) return;
        for (File child : children) {
            if (child.isHidden()) continue;
            try {
                File file = child.getCanonicalFile();
                // Do not follow symlinks or leave the allowed directory.
                if (!file.equals(child) || !inside(pictures, file)) continue;
                if (file.isDirectory()) scan(file, depth - 1);
                else if (file.isFile() && mime(file).startsWith("image/")) {
                    images.put(imageId(file), file);
                    if (images.size() >= 10000) return;
                }
            } catch (IOException ignored) { }
        }
    }

    private synchronized void refreshImages() {
        long now = android.os.SystemClock.elapsedRealtime();
        if (refreshedAt >= 0 && now - refreshedAt < 2000) return;
        refreshedAt = now;
        int previousCount = images.size();
        images.clear();
        if (pictures != null && pictures.isDirectory()) scan(pictures, 8);
        version = null;
        if (previousCount != images.size()) {
            android.util.Log.i("PenguDroidAttachments", "Published " + images.size() + " pictures");
        }
    }

    // A directory scan has no persistent per-row change journal. Treat each
    // catalog snapshot as a version and require a full read when it changes.
    private synchronized String catalogVersion() {
        refreshImages();
        if (version == null) {
            MessageDigest digest;
            try {
                digest = MessageDigest.getInstance("SHA-256");
            } catch (NoSuchAlgorithmException e) {
                throw new AssertionError(e); // SHA-256 is mandatory on Android.
            }
            ArrayList<File> files = new ArrayList<>(images.values());
            Collections.sort(files);
            for (File file : files) {
                String stamp = file.getPath() + '\0' + file.length() + '\0' + file.lastModified() + '\0';
                digest.update(stamp.getBytes(StandardCharsets.UTF_8));
            }
            version = "pengudroid-pictures-1:" + Base64.encodeToString(digest.digest(), Base64.NO_WRAP);
        }
        return version;
    }

    @Override public Bundle call(String authority, String method, String arg, Bundle extras) {
        String volume = extras == null ? null : extras.getString(Intent.EXTRA_TEXT);
        if (!MediaStore.AUTHORITY.equals(authority) || !MediaStore.VOLUME_EXTERNAL_PRIMARY.equals(volume)) {
            return super.call(authority, method, arg, extras);
        }
        Bundle result = new Bundle();
        switch (method) {
            case "get_version":
                result.putString(Intent.EXTRA_TEXT, catalogVersion());
                return result;
            case "get_generation":
                result.putLong(Intent.EXTRA_INDEX, 0L);
                return result;
            default:
                return super.call(authority, method, arg, extras);
        }
    }

    private static boolean externalMedia(Uri uri) {
        List<String> segments = uri.getPathSegments();
        return "media".equals(uri.getAuthority()) && !segments.isEmpty() &&
                ("external".equals(segments.get(0)) || "external_primary".equals(segments.get(0)));
    }

    private File resolve(Uri uri) {
        if (ATTACHMENTS.equals(uri.getAuthority())) return pickedFile(uri);
        if (!externalMedia(uri)) return null;
        refreshImages();
        try {
            synchronized (this) { return images.get(Long.parseLong(uri.getLastPathSegment())); }
        } catch (NumberFormatException e) {
            return null;
        }
    }

    @Override public String getType(Uri uri) {
        File file = resolve(uri);
        return file == null ? null : mime(file);
    }

    private static Object[] row(File file, String[] columns) {
        Object[] out = new Object[columns.length];
        String name = file.getName();
        long millis = file.lastModified();
        BitmapFactory.Options bounds = null;
        for (int i = 0; i < columns.length; ++i) {
            switch (columns[i]) {
                case "_id": out[i] = imageId(file); break;
                case "_data": out[i] = file.getPath(); break;
                case "_display_name": case "title": out[i] = name; break;
                case "_size": out[i] = file.length(); break;
                case "mime_type": out[i] = mime(file); break;
                case "media_type": out[i] = 1; break;
                case "date_added": case "date_modified": out[i] = millis / 1000; break;
                case "datetaken": out[i] = millis; break;
                case "bucket_id": out[i] = file.getParent().toLowerCase(Locale.ROOT).hashCode(); break;
                case "bucket_display_name": out[i] = file.getParentFile().getName(); break;
                case "volume_name": out[i] = "external_primary"; break;
                case "generation_added": case "generation_modified": out[i] = 0L; break;
                case "orientation": case "duration": case "is_pending": case "is_trashed": out[i] = 0; break;
                case "width": case "height":
                    if (bounds == null) {
                        bounds = new BitmapFactory.Options();
                        bounds.inJustDecodeBounds = true;
                        BitmapFactory.decodeFile(file.getPath(), bounds);
                    }
                    out[i] = "width".equals(columns[i]) ? bounds.outWidth : bounds.outHeight;
                    break;
                default: break;
            }
        }
        return out;
    }

    @Override public Cursor query(Uri uri, String[] projection, String selection,
            String[] selectionArgs, String sortOrder) {
        boolean media = "media".equals(uri.getAuthority());
        String[] columns = projection != null ? projection : media ? IMAGE_COLUMNS : FILE_COLUMNS;
        MatrixCursor cursor = new MatrixCursor(columns);
        if (externalMedia(uri) && "generation_modified > ?".equals(selection)
                && selectionArgs != null && selectionArgs.length == 1) {
            try {
                if (Long.parseLong(selectionArgs[0]) >= 0) return cursor;
            } catch (NumberFormatException ignored) { }
        }
        File file = resolve(uri);
        if (file != null) {
            cursor.addRow(row(file, columns));
        } else if (externalMedia(uri)
                && (uri.getPath().endsWith("/images/media") || uri.getPath().endsWith("/file"))) {
            refreshImages();
            ArrayList<File> files;
            synchronized (this) { files = new ArrayList<>(images.values()); }
            Collections.sort(files, (a, b) -> Long.compare(b.lastModified(), a.lastModified()));
            for (File image : files) cursor.addRow(row(image, columns));
        }
        return cursor;
    }

    @Override public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (!"r".equals(mode)) throw new FileNotFoundException("Read-only attachment");
        File file = resolve(uri);
        if (file == null) throw new FileNotFoundException();
        return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY);
    }

    @Override public Uri insert(Uri uri, ContentValues values) { throw new UnsupportedOperationException(); }
    @Override public int update(Uri uri, ContentValues values, String s, String[] a) { throw new UnsupportedOperationException(); }
    @Override public int delete(Uri uri, String s, String[] a) { throw new UnsupportedOperationException(); }
}
