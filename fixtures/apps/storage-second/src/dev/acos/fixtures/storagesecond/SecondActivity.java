package dev.acos.fixtures.storagesecond;

import android.app.Activity;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.Environment;
import android.os.Process;
import android.provider.MediaStore;
import android.util.Log;
import android.widget.TextView;

import java.io.FileOutputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;

/**
 * Second-package fixture: inserts an image row it owns into MediaStore, writes
 * its bytes, and returns the item URI to the caller so that the caller can be
 * checked for scoped-storage refusal or all-files access.
 */
public class SecondActivity extends Activity {
    private static final String TAG = "AcosStorageSecond";
    private static final String NAME = "second-owned.jpg";
    private static final String BODY = "second-shared\n";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.second);
        TextView status = (TextView) findViewById(R.id.second_status);
        ContentResolver resolver = getContentResolver();
        try {
            byte[] payload = BODY.getBytes(StandardCharsets.UTF_8);
            ContentValues values = new ContentValues();
            values.put(MediaStore.MediaColumns.DISPLAY_NAME, NAME);
            values.put(MediaStore.MediaColumns.RELATIVE_PATH, "Pictures/");
            values.put(MediaStore.MediaColumns.MIME_TYPE, "image/jpeg");
            values.put(MediaStore.MediaColumns.IS_PENDING, 1);
            Uri uri = resolver.insert(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, values);
            if (uri == null) {
                throw new IllegalStateException("insert returned null");
            }
            try (OutputStream out = resolver.openOutputStream(uri, "w")) {
                if (out == null) {
                    throw new IllegalStateException("openOutputStream returned null");
                }
                out.write(payload);
            }
            ContentValues done = new ContentValues();
            done.put(MediaStore.MediaColumns.IS_PENDING, 0);
            resolver.update(uri, done, null, null);
            for (String path : new String[] {
                "/Download/second-path.txt", "/Pictures/second-path.jpg"
            }) {
                try (FileOutputStream out = new FileOutputStream(
                        Environment.getExternalStorageDirectory() + path)) {
                    out.write("second".getBytes(StandardCharsets.UTF_8));
                }
            }
            int count = 0;
            long size = -1;
            try (Cursor cursor = resolver.query(
                    MediaStore.Images.Media.EXTERNAL_CONTENT_URI,
                    new String[] {
                        MediaStore.MediaColumns._ID,
                        MediaStore.MediaColumns.SIZE,
                    },
                    MediaStore.MediaColumns.DISPLAY_NAME + "=?",
                    new String[] {NAME},
                    null)) {
                if (cursor != null) {
                    count = cursor.getCount();
                    if (cursor.moveToFirst()) {
                        size = cursor.getLong(cursor.getColumnIndexOrThrow(
                                MediaStore.MediaColumns.SIZE));
                    }
                }
            }
            Log.i(TAG, "ACOSSTORAGE second package=" + getPackageName()
                    + " uid=" + Process.myUid() + " uri=" + uri + " bytes=" + payload.length);
            Log.i(TAG, "ACOSSTORAGE second query=" + count + " size=" + size);
            status.setText("second uri=" + uri + " size=" + size);
            Intent result = new Intent();
            result.setData(uri);
            setResult(RESULT_OK, result);
        } catch (Throwable t) {
            Log.i(TAG, "ACOSSTORAGE second error=" + t.getClass().getName()
                    + ":" + t.getMessage());
            status.setText("second error=" + t.getClass().getSimpleName());
            Intent result = new Intent();
            result.putExtra("error", t.getClass().getName());
            setResult(RESULT_CANCELED, result);
        }
        status.post(new Runnable() {
            @Override
            public void run() {
                finish();
            }
        });
    }
}
