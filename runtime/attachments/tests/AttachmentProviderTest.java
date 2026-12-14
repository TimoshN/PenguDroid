package org.pengudroid.runtime;

import android.content.ContentUris;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.os.SystemClock;
import java.io.File;
import java.io.FileNotFoundException;

/** Run in ART against temporary directories containing only synthetic media. */
public final class AttachmentProviderTest {
    private static void check(boolean ok, String message) {
        if (!ok) throw new AssertionError(message);
    }

    private static void checkAlbum(AttachmentProvider provider, Uri album) throws Exception {
        String[] columns = {"_id", "_data", "mime_type", "media_type", "_display_name"};
        long id;
        try (Cursor cursor = provider.query(album, columns, "_data IS NOT NULL AND _data != ''",
                null, "date_modified DESC")) {
            check(cursor.getCount() == 1 && cursor.moveToFirst(), "one item in " + album);
            check(cursor.getString(1).endsWith("/sample.png"), "usable path");
            check("image/png".equals(cursor.getString(2)), "MIME type");
            check(cursor.getInt(3) == 1, "media_type");
            check("sample.png".equals(cursor.getString(4)), "display name");
            id = cursor.getInt(0);
            check(id > 0, "positive int ID");
        }
        Uri item = ContentUris.withAppendedId(album, id);
        check("image/png".equals(provider.getType(item)), "item MIME type");
        try (ParcelFileDescriptor fd = provider.openFile(item, "r")) {
            check(fd.getStatSize() > 0, "read-only media descriptor");
        }
        try {
            provider.openFile(item, "w").close();
            throw new AssertionError("write open accepted");
        } catch (FileNotFoundException expected) { }
    }

    public static void main(String[] args) throws Exception {
        File fixture = new File(System.getenv("PENGUDROID_ATTACHMENTS_FIXTURE"));
        AttachmentProvider provider = new AttachmentProvider();
        provider.setDirectories(fixture.getPath(), new File(fixture, "Pictures").getPath());
        Uri external = Uri.parse("content://media/external/images/media");
        Uri primary = Uri.parse("content://media/external_primary/images/media");
        checkAlbum(provider, external);
        checkAlbum(provider, primary);
        try (Cursor bounds = provider.query(external, new String[]{"width", "height"}, null, null, null)) {
            check(bounds.moveToFirst(), "image metadata row");
            check(bounds.getInt(0) == 64 && bounds.getInt(1) == 48, "PNG dimensions");
        }
        Bundle volume = new Bundle();
        volume.putString(Intent.EXTRA_TEXT, "external_primary");
        String version = provider.call("media", "get_version", null, volume).getString(Intent.EXTRA_TEXT);
        check(version != null && !version.isEmpty(), "catalog version present");
        Bundle generation = provider.call("media", "get_generation", null, volume);
        check(generation.containsKey(Intent.EXTRA_INDEX) && generation.getLong(Intent.EXTRA_INDEX) == 0,
                "catalog generation present");
        check(provider.call("org.pengudroid.attachments", "get_version", null, volume) == null,
                "media calls aren't served on the attachment authority");
        check(provider.call("media", "unknown", null, volume) == null, "unknown call unchanged");
        try (Cursor unchanged = provider.query(external, new String[]{"_id"},
                "generation_modified > ?", new String[]{"0"}, null)) {
            check(unchanged.getCount() == 0, "incremental read of unchanged version returns no rows");
        }
        SystemClock.sleep(2100);
        check(version.equals(provider.call("media", "get_version", null, volume).getString(Intent.EXTRA_TEXT)),
                "version stable across a rescan of unchanged files");
        File photo = new File(fixture, "Pictures/sample.png");
        check(photo.setLastModified(photo.lastModified() - 3000), "fixture mtime changed");
        SystemClock.sleep(2100);
        check(!version.equals(provider.call("media", "get_version", null, volume).getString(Intent.EXTRA_TEXT)),
                "catalog version changes when file metadata changes");
        provider = new AttachmentProvider();
        provider.setDirectories(fixture.getPath(), new File(fixture, "Unavailable").getPath());
        try (Cursor denied = provider.query(external, null, null, null, null)) {
            check(denied.getCount() == 0, "inaccessible pictures tree yields no rows");
        }
        System.out.println("AttachmentProviderTest passed");
    }
}
