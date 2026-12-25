package dev.acos.fixtures.storageprobe;

import android.app.Activity;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Intent;
import android.database.ContentObserver;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.provider.MediaStore;
import android.provider.Settings;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;

/**
 * Shared-storage probe fixture.
 *
 * <p>Exercises the MediaStore provider over the Session's shared volume:
 * Download insert/write/query/read back, image row creation by a second
 * package, all-files access state, the empty audio library query, and the
 * Settings ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION path.
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosStorage";
    private static final String SECOND_PACKAGE = "dev.acos.fixtures.storagesecond";
    private static final String SECOND_CLASS = "dev.acos.fixtures.storagesecond.SecondActivity";
    private static final String SECOND_NAME = "second-owned.jpg";
    private static final int REQUEST_SECOND = 61;
    private static final String REPORT_NAME = "acos-report.txt";
    private static final String REPORT_BODY = "acos-shared-report\n";

    private TextView managerState;
    private TextView status;
    private String secondUri;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        managerState = (TextView) findViewById(R.id.manager_state);
        status = (TextView) findViewById(R.id.status);
        ((Button) findViewById(R.id.btn_roundtrip)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                roundtrip();
            }
        });
        ((Button) findViewById(R.id.btn_second)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                startSecond();
            }
        });
        ((Button) findViewById(R.id.btn_probe_other)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                probeOther();
            }
        });
        ((Button) findViewById(R.id.btn_request_all_files)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                requestAllFiles();
            }
        });
        ((Button) findViewById(R.id.btn_audio)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                probeAudio();
            }
        });
        findViewById(R.id.btn_paths_own).setOnClickListener(
                view -> report(new PathProbe(getContentResolver()).own()));
        findViewById(R.id.btn_paths_other).setOnClickListener(
                view -> report(new PathProbe(getContentResolver()).other()));
        MoveProbe moves = new MoveProbe(getContentResolver());
        findViewById(R.id.btn_move).setOnClickListener(
                view -> moves.move("Download/moved/", this::report));
        findViewById(R.id.btn_move_refused).setOnClickListener(
                view -> moves.move("Music/", this::report));
        findViewById(R.id.btn_used_name).setOnClickListener(view -> moves.usedName(this::report));
        Log.i(TAG, "ACOSSTORAGE ready package=" + getPackageName());
    }

    @Override
    protected void onResume() {
        super.onResume();
        boolean manager = Environment.isExternalStorageManager();
        managerState.setText("manager=" + manager);
        Log.i(TAG, "ACOSSTORAGE resume manager=" + manager + " package=" + getPackageName());
    }

    private void report(String result) {
        Log.i(TAG, "ACOSSTORAGE paths " + result);
        status.setText(result);
    }

    private void roundtrip() {
        ContentResolver resolver = getContentResolver();
        try {
            byte[] payload = REPORT_BODY.getBytes(StandardCharsets.UTF_8);
            ContentValues values = new ContentValues();
            values.put(MediaStore.MediaColumns.DISPLAY_NAME, REPORT_NAME);
            values.put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/");
            values.put(MediaStore.MediaColumns.MIME_TYPE, "text/plain");
            values.put(MediaStore.MediaColumns.IS_PENDING, 1);
            Uri uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values);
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
            int updated = resolver.update(uri, done, null, null);
            String[] projection = {
                MediaStore.MediaColumns._ID,
                MediaStore.MediaColumns.DISPLAY_NAME,
                MediaStore.MediaColumns.SIZE,
                MediaStore.MediaColumns.OWNER_PACKAGE_NAME,
            };
            int count = 0;
            String name = "none";
            long size = -1;
            String owner = "none";
            try (Cursor cursor = resolver.query(
                    MediaStore.Downloads.EXTERNAL_CONTENT_URI,
                    projection,
                    MediaStore.MediaColumns.DISPLAY_NAME + "=?",
                    new String[] {REPORT_NAME},
                    null)) {
                if (cursor != null) {
                    count = cursor.getCount();
                    if (cursor.moveToFirst()) {
                        name = cursor.getString(cursor.getColumnIndexOrThrow(
                                MediaStore.MediaColumns.DISPLAY_NAME));
                        size = cursor.getLong(cursor.getColumnIndexOrThrow(
                                MediaStore.MediaColumns.SIZE));
                        owner = cursor.getString(cursor.getColumnIndexOrThrow(
                                MediaStore.MediaColumns.OWNER_PACKAGE_NAME));
                    }
                }
            }
            String read = "";
            try (InputStream in = resolver.openInputStream(uri)) {
                if (in == null) {
                    throw new IllegalStateException("openInputStream returned null");
                }
                read = new String(readAll(in), StandardCharsets.UTF_8).trim();
            }
            Log.i(TAG, "ACOSSTORAGE roundtrip uri=" + uri + " updated=" + updated
                    + " query=" + count + " name=" + name + " size=" + size
                    + " owner=" + owner + " read=" + read);
            status.setText("roundtrip query=" + count + " size=" + size + " read=" + read);
        } catch (Throwable t) {
            Log.i(TAG, "ACOSSTORAGE roundtrip error=" + t.getClass().getName()
                    + ":" + t.getMessage());
            status.setText("roundtrip error=" + t.getClass().getSimpleName());
        }
    }

    private void startSecond() {
        Intent intent = new Intent();
        intent.setClassName(SECOND_PACKAGE, SECOND_CLASS);
        try {
            startActivityForResult(intent, REQUEST_SECOND);
            Log.i(TAG, "ACOSSTORAGE second_start request=" + REQUEST_SECOND);
            status.setText("second started");
        } catch (Throwable t) {
            Log.i(TAG, "ACOSSTORAGE second_start error=" + t.getClass().getName()
                    + ":" + t.getMessage());
            status.setText("second_start error=" + t.getClass().getSimpleName());
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode != REQUEST_SECOND) {
            return;
        }
        Uri uri = data == null ? null : data.getData();
        secondUri = uri == null ? null : uri.toString();
        Log.i(TAG, "ACOSSTORAGE second_result code=" + resultCode
                + " uri=" + (secondUri == null ? "none" : secondUri));
        status.setText("second uri=" + (secondUri == null ? "none" : secondUri));
    }

    private void probeOther() {
        ContentResolver resolver = getContentResolver();
        boolean manager = Environment.isExternalStorageManager();
        try {
            int count = 0;
            try (Cursor cursor = resolver.query(
                    MediaStore.Images.Media.EXTERNAL_CONTENT_URI,
                    new String[] {
                        MediaStore.MediaColumns._ID,
                        MediaStore.MediaColumns.DISPLAY_NAME,
                        MediaStore.MediaColumns.SIZE,
                        MediaStore.MediaColumns.OWNER_PACKAGE_NAME,
                    },
                    MediaStore.MediaColumns.DISPLAY_NAME + "=?",
                    new String[] {SECOND_NAME},
                    null)) {
                if (cursor != null) {
                    count = cursor.getCount();
                }
            }
            String read = "no-uri";
            if (secondUri != null) {
                try (InputStream in = resolver.openInputStream(Uri.parse(secondUri))) {
                    if (in == null) {
                        throw new IllegalStateException("openInputStream returned null");
                    }
                    read = "ok:" + readAll(in).length;
                } catch (Throwable t) {
                    read = "error:" + t.getClass().getSimpleName();
                }
            }
            Log.i(TAG, "ACOSSTORAGE other manager=" + manager + " query=" + count
                    + " read=" + read);
            status.setText("other manager=" + manager + " query=" + count + " read=" + read);
        } catch (Throwable t) {
            Log.i(TAG, "ACOSSTORAGE other error=" + t.getClass().getName()
                    + ":" + t.getMessage());
            status.setText("other error=" + t.getClass().getSimpleName());
        }
    }

    private void requestAllFiles() {
        Intent intent = new Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION);
        intent.setData(Uri.fromParts("package", getPackageName(), null));
        try {
            startActivity(intent);
            Log.i(TAG, "ACOSSTORAGE request_all_files started");
            status.setText("request_all_files started");
        } catch (Throwable t) {
            Log.i(TAG, "ACOSSTORAGE request_all_files error=" + t.getClass().getName()
                    + ":" + t.getMessage());
            status.setText("request_all_files error=" + t.getClass().getSimpleName());
        }
    }

    private void probeAudio() {
        ContentResolver resolver = getContentResolver();
        boolean observer = true;
        try {
            ContentObserver contentObserver = new ContentObserver(new Handler()) {
                @Override
                public void onChange(boolean selfChange) {
                    Log.i(TAG, "ACOSSTORAGE audio_change");
                }
            };
            resolver.registerContentObserver(
                    MediaStore.Audio.Media.EXTERNAL_CONTENT_URI, true, contentObserver);
            resolver.registerContentObserver(
                    MediaStore.Audio.Media.INTERNAL_CONTENT_URI, true, contentObserver);
        } catch (Throwable t) {
            observer = false;
        }
        int count = -1;
        int playlists = -1;
        try (Cursor cursor = resolver.query(
                MediaStore.Audio.Media.EXTERNAL_CONTENT_URI,
                new String[] {MediaStore.Audio.Media._ID, MediaStore.Audio.Media.TITLE},
                null,
                null,
                null)) {
            if (cursor != null) {
                count = cursor.getCount();
            }
        } catch (Throwable t) {
            Log.i(TAG, "ACOSSTORAGE audio error=" + t.getClass().getName()
                    + ":" + t.getMessage());
        }
        try (Cursor cursor = resolver.query(
                MediaStore.Audio.Playlists.EXTERNAL_CONTENT_URI,
                new String[] {MediaStore.Audio.Playlists._ID, MediaStore.Audio.Playlists.NAME},
                null,
                null,
                null)) {
            if (cursor != null) {
                playlists = cursor.getCount();
            }
        } catch (Throwable t) {
            Log.i(TAG, "ACOSSTORAGE playlists error=" + t.getClass().getName()
                    + ":" + t.getMessage());
        }
        Log.i(TAG, "ACOSSTORAGE audio count=" + count + " playlists=" + playlists
                + " observer=" + (observer ? "ok" : "error"));
        status.setText("audio count=" + count + " playlists=" + playlists + " observer=" + (observer ? "ok" : "error"));
    }

    private static byte[] readAll(InputStream in) throws Exception {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buffer = new byte[1024];
        int read;
        while ((read = in.read(buffer)) != -1) {
            out.write(buffer, 0, read);
        }
        return out.toByteArray();
    }
}
