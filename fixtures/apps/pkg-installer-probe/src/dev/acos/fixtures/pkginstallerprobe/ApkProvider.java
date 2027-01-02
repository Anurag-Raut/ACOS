package dev.acos.fixtures.pkginstallerprobe;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;

public class ApkProvider extends ContentProvider {
    public static final String AUTHORITY = "dev.acos.fixtures.pkginstallerprobe.apkprovider";

    @Override
    public boolean onCreate() {
        return true;
    }

    private File materialize(Uri uri) throws IOException {
        String seg = uri.getLastPathSegment();
        if (seg == null || seg.isEmpty()) {
            seg = "pkg-target-v1.apk";
        }
        if ("v1.apk".equals(seg)) {
            seg = "pkg-target-v1.apk";
        }
        File out = new File(getContext().getCacheDir(), seg);
        if (!out.exists() || out.length() == 0) {
            try (InputStream in = getContext().getAssets().open(seg);
                 FileOutputStream fos = new FileOutputStream(out)) {
                byte[] buf = new byte[16384];
                int n;
                while ((n = in.read(buf)) > 0) {
                    fos.write(buf, 0, n);
                }
            }
        }
        return out;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) {
        try {
            File f = materialize(uri);
            return ParcelFileDescriptor.open(f, ParcelFileDescriptor.MODE_READ_ONLY);
        } catch (IOException e) {
            throw new RuntimeException(e);
        }
    }

    @Override
    public Cursor query(Uri uri, String[] projection, String selection, String[] selectionArgs, String sortOrder) {
        try {
            File f = materialize(uri);
            MatrixCursor cursor = new MatrixCursor(new String[]{
                    OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE
            });
            cursor.addRow(new Object[]{f.getName(), f.length()});
            return cursor;
        } catch (IOException e) {
            return null;
        }
    }

    @Override
    public String getType(Uri uri) {
        return "application/vnd.android.package-archive";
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
