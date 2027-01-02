package dev.acos.fixtures.webviewapi;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;

/** Serves in-app files over `content://` for the WebView file-chooser probe. */
public final class ProbeFileProvider extends ContentProvider {
    static final String AUTHORITY = "dev.acos.fixtures.webviewapi.files";

    @Override
    public boolean onCreate() {
        return true;
    }

    @Override
    public Cursor query(Uri uri, String[] projection, String selection, String[] selectionArgs,
            String sortOrder) {
        String seg = uri.getLastPathSegment();
        String name = "doc".equals(seg) ? "content-note.txt" : "blob.bin";
        byte[] data = payloadFor(seg);
        String[] cols = projection != null ? projection
                : new String[] {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE};
        MatrixCursor cursor = new MatrixCursor(cols, 1);
        Object[] row = new Object[cols.length];
        for (int i = 0; i < cols.length; i++) {
            if (OpenableColumns.DISPLAY_NAME.equals(cols[i])) {
                row[i] = name;
            } else if (OpenableColumns.SIZE.equals(cols[i])) {
                row[i] = (long) data.length;
            }
        }
        cursor.addRow(row);
        return cursor;
    }

    @Override
    public String getType(Uri uri) {
        String seg = uri.getLastPathSegment();
        return "doc".equals(seg) ? "text/plain" : "application/octet-stream";
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        String seg = uri.getLastPathSegment();
        File target = new File(getContext().getFilesDir(), "provider-" + seg);
        try (FileOutputStream out = new FileOutputStream(target)) {
            out.write(payloadFor(seg));
        } catch (Exception e) {
            throw new FileNotFoundException(e.getMessage());
        }
        return ParcelFileDescriptor.open(target, ParcelFileDescriptor.MODE_READ_ONLY);
    }

    private static byte[] payloadFor(String seg) {
        if ("doc".equals(seg)) {
            return "hello from content".getBytes(StandardCharsets.UTF_8);
        }
        return new byte[] {1, 2, 3, 4};
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        return null;
    }

    @Override
    public int delete(Uri uri, String selection, String[] selectionArgs) {
        return 0;
    }

    @Override
    public int update(Uri uri, ContentValues values, String selection, String[] selectionArgs) {
        return 0;
    }
}
