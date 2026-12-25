package dev.acos.fixtures.storageprobe;

import android.content.ContentResolver;
import android.content.ContentValues;
import android.database.ContentObserver;
import android.database.Cursor;
import android.net.Uri;
import android.os.Handler;
import android.os.Looper;
import android.provider.MediaStore;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.function.Consumer;

/** Renames and moves files of the app through {@code MediaStore} updates. */
final class MoveProbe {
    private static final String ROOT = "/storage/emulated/0/";
    private static final long OBSERVER_WAIT_MS = 1000;

    private final ContentResolver resolver;
    private final Handler main = new Handler(Looper.getMainLooper());

    MoveProbe(ContentResolver resolver) {
        this.resolver = resolver;
    }

    /** Give one file a new name and a new directory in one update. */
    void move(String directory, Consumer<String> report) {
        try {
            Uri uri = insert("move-before.txt", "move-body");
            int[] changes = {0};
            ContentObserver observer = new ContentObserver(main) {
                @Override
                public void onChange(boolean selfChange, Uri changed, int flags) {
                    if (uri.equals(changed) && (flags & ContentResolver.NOTIFY_UPDATE) != 0) {
                        changes[0]++;
                    }
                }
            };
            resolver.registerContentObserver(
                    MediaStore.Downloads.EXTERNAL_CONTENT_URI, true, observer);
            ContentValues values = new ContentValues();
            values.put(MediaStore.MediaColumns.DISPLAY_NAME, "move-after.txt");
            values.put(MediaStore.MediaColumns.RELATIVE_PATH, directory);
            String result;
            try {
                result = "updated=" + resolver.update(uri, values, null, null);
            } catch (IllegalArgumentException error) {
                result = "updated=IllegalArgumentException";
            }
            String update = result;
            main.postDelayed(() -> {
                resolver.unregisterContentObserver(observer);
                report.accept("move " + update + " row=" + row(uri) + " read=" + read(uri)
                        + " before=" + new File(ROOT + "Download/move-before.txt").exists()
                        + " notified=" + (changes[0] > 0));
            }, OBSERVER_WAIT_MS);
        } catch (Throwable error) {
            report.accept("move error=" + error);
        }
    }

    /** Ask for the name of a file that the second app may own. */
    void usedName(Consumer<String> report) {
        try {
            File used = new File(ROOT + "Download/second-path.txt");
            long size = used.length();
            Uri uri = insert("used-before.txt", "used-body");
            String rename = "ok";
            if (size > 0) {
                try {
                    Os.rename(ROOT + "Download/used-before.txt", used.getPath());
                } catch (ErrnoException error) {
                    rename = OsConstants.errnoName(error.errno);
                }
            }
            ContentValues values = new ContentValues();
            values.put(MediaStore.MediaColumns.DISPLAY_NAME, used.getName());
            int updated = resolver.update(uri, values, null, null);
            report.accept("used rename=" + rename + " updated=" + updated + " row=" + row(uri)
                    + " read=" + read(uri) + " other=" + size + "/" + used.length());
        } catch (Throwable error) {
            report.accept("used error=" + error);
        }
    }

    private Uri insert(String name, String body) throws Exception {
        ContentValues values = new ContentValues();
        values.put(MediaStore.MediaColumns.DISPLAY_NAME, name);
        values.put(MediaStore.MediaColumns.MIME_TYPE, "text/plain");
        Uri uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values);
        try (OutputStream out = resolver.openOutputStream(uri, "w")) {
            out.write(body.getBytes(StandardCharsets.UTF_8));
        }
        return uri;
    }

    private String row(Uri uri) {
        try (Cursor cursor = resolver.query(uri, new String[] {MediaStore.MediaColumns.DATA},
                null, null, null)) {
            return cursor.moveToFirst() ? cursor.getString(0).substring(ROOT.length()) : "none";
        }
    }

    private String read(Uri uri) {
        try (InputStream in = resolver.openInputStream(uri)) {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            for (int next = in.read(); next >= 0; next = in.read()) {
                out.write(next);
            }
            return out.toString();
        } catch (Exception error) {
            return error.getClass().getSimpleName();
        }
    }
}
