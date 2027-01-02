package dev.acos.fixtures.storageprobe;

import android.app.Activity;
import android.app.DownloadManager;
import android.content.BroadcastReceiver;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.database.ContentObserver;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.ParcelFileDescriptor;
import android.provider.MediaStore;
import android.provider.Settings;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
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
    private static final byte[] DOWNLOAD_BODY =
            "acos-download-ok\n".getBytes(StandardCharsets.UTF_8);

    private TextView managerState;
    private TextView status;
    private TextView downloadStatus;
    private String secondUri;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        managerState = (TextView) findViewById(R.id.manager_state);
        status = (TextView) findViewById(R.id.status);
        downloadStatus = (TextView) findViewById(R.id.download_status);
        ((Button) findViewById(R.id.btn_download)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                startDownload();
            }
        });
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

    private void startDownload() {
        DownloadCompleteReceiver receiver = new DownloadCompleteReceiver();
        registerReceiver(receiver,
                new IntentFilter(DownloadManager.ACTION_DOWNLOAD_COMPLETE),
                Context.RECEIVER_EXPORTED);
        new Thread(() -> downloadProbe(receiver), "download-probe").start();
    }

    private void downloadProbe(DownloadCompleteReceiver receiver) {
        int port = 38123;
        try {
            ServerSocket server = new ServerSocket(0, 5, InetAddress.getByName("127.0.0.1"));
            port = server.getLocalPort();
            Thread serverThread = new Thread(() -> serveDownload(server), "download-server");
            serverThread.setDaemon(true);
            serverThread.start();
        } catch (Throwable t) {
            Log.i(TAG, "ACOSDOWNLOAD server error=" + t.getClass().getSimpleName());
        }
        long id = -1;
        int status = -1;
        int reason = -1;
        long bytes = -1;
        long total = -1;
        String content = "none";
        boolean broadcast = false;
        try {
            DownloadManager dm = (DownloadManager) getSystemService(Context.DOWNLOAD_SERVICE);
            if (dm == null) {
                throw new IllegalStateException("no download service");
            }
            String url = "http://127.0.0.1:" + port + "/acos-download";
            DownloadManager.Request request = new DownloadManager.Request(Uri.parse(url));
            request.setTitle("acos-download");
            request.setDescription("acos-download");
            id = dm.enqueue(request);
            if (id < 0) {
                throw new IllegalStateException("enqueue=" + id);
            }
            long deadline = System.currentTimeMillis() + 10000;
            while (System.currentTimeMillis() < deadline) {
                try (Cursor cursor = dm.query(new DownloadManager.Query().setFilterById(id))) {
                    if (cursor != null && cursor.moveToFirst()) {
                        status = cursor.getInt(cursor.getColumnIndexOrThrow(
                                DownloadManager.COLUMN_STATUS));
                        reason = cursor.getInt(cursor.getColumnIndexOrThrow(
                                DownloadManager.COLUMN_REASON));
                        bytes = cursor.getLong(cursor.getColumnIndexOrThrow(
                                DownloadManager.COLUMN_BYTES_DOWNLOADED_SO_FAR));
                        total = cursor.getLong(cursor.getColumnIndexOrThrow(
                                DownloadManager.COLUMN_TOTAL_SIZE_BYTES));
                    }
                }
                if (status == DownloadManager.STATUS_SUCCESSFUL
                        || status == DownloadManager.STATUS_FAILED
                        || status == DownloadManager.STATUS_PAUSED) {
                    break;
                }
                Thread.sleep(50);
            }
            if (status == DownloadManager.STATUS_PAUSED
                    || status == DownloadManager.STATUS_PENDING) {
                Thread.sleep(500);
                try (Cursor cursor = dm.query(new DownloadManager.Query().setFilterById(id))) {
                    if (cursor != null && cursor.moveToFirst()) {
                        status = cursor.getInt(cursor.getColumnIndexOrThrow(
                                DownloadManager.COLUMN_STATUS));
                        reason = cursor.getInt(cursor.getColumnIndexOrThrow(
                                DownloadManager.COLUMN_REASON));
                        bytes = cursor.getLong(cursor.getColumnIndexOrThrow(
                                DownloadManager.COLUMN_BYTES_DOWNLOADED_SO_FAR));
                        total = cursor.getLong(cursor.getColumnIndexOrThrow(
                                DownloadManager.COLUMN_TOTAL_SIZE_BYTES));
                    }
                }
                broadcast = receiver.completedId == id;
                try (ParcelFileDescriptor fd = dm.openDownloadedFile(id)) {
                    if (fd == null) {
                        content = "fd=null";
                    } else {
                        try (InputStream in = new ParcelFileDescriptor.AutoCloseInputStream(fd)) {
                            content = new String(readAll(in), StandardCharsets.UTF_8).trim();
                        }
                    }
                } catch (java.io.FileNotFoundException e) {
                    content = "fnf";
                } catch (Throwable t) {
                    content = "error:" + t.getClass().getSimpleName();
                }
            }
            if (status == DownloadManager.STATUS_SUCCESSFUL) {
                long broadcastDeadline = System.currentTimeMillis() + 5000;
                while (receiver.completedId != id && System.currentTimeMillis() < broadcastDeadline) {
                    Thread.sleep(25);
                }
                broadcast = receiver.completedId == id;
                try (Cursor cursor = dm.query(new DownloadManager.Query().setFilterById(id))) {
                    if (cursor != null && cursor.moveToFirst()) {
                        status = cursor.getInt(cursor.getColumnIndexOrThrow(
                                DownloadManager.COLUMN_STATUS));
                        reason = cursor.getInt(cursor.getColumnIndexOrThrow(
                                DownloadManager.COLUMN_REASON));
                        bytes = cursor.getLong(cursor.getColumnIndexOrThrow(
                                DownloadManager.COLUMN_BYTES_DOWNLOADED_SO_FAR));
                        total = cursor.getLong(cursor.getColumnIndexOrThrow(
                                DownloadManager.COLUMN_TOTAL_SIZE_BYTES));
                    }
                }
                try (ParcelFileDescriptor fd = dm.openDownloadedFile(id)) {
                    if (fd == null) {
                        content = "fd=null";
                    } else {
                        try (InputStream in = new ParcelFileDescriptor.AutoCloseInputStream(fd)) {
                            content = new String(readAll(in), StandardCharsets.UTF_8).trim();
                        }
                    }
                } catch (Throwable t) {
                    content = "error:" + t.getClass().getSimpleName();
                }
            }
            String result = "download status=" + status + " reason=" + reason
                    + " bytes=" + bytes + " total=" + total
                    + " broadcast=" + broadcast + " content=" + content;
            Log.i(TAG, "ACOSDOWNLOAD result id=" + id
                    + " status=" + status + " reason=" + reason
                    + " bytes=" + bytes + " total=" + total
                    + " broadcast=" + broadcast + " content=" + content);
            runOnUiThread(() -> downloadStatus.setText(result));
        } catch (Throwable t) {
            Log.i(TAG, "ACOSDOWNLOAD error=" + t.getClass().getName() + ":" + t.getMessage());
            runOnUiThread(() -> downloadStatus.setText(
                    "download error=" + t.getClass().getSimpleName()));
        } finally {
            try {
                unregisterReceiver(receiver);
            } catch (Throwable ignored) {
            }
        }
    }

    private void serveDownload(ServerSocket server) {
        try (ServerSocket ignored = server) {
            server.setSoTimeout(20000);
            try (Socket socket = server.accept()) {
                socket.setSoTimeout(5000);
                InputStream in = socket.getInputStream();
                ByteArrayOutputStream head = new ByteArrayOutputStream();
                while (true) {
                    int value = in.read();
                    if (value == -1) {
                        break;
                    }
                    head.write(value);
                    byte[] tail = head.toByteArray();
                    int len = tail.length;
                    if (len >= 4 && tail[len - 4] == '\r' && tail[len - 3] == '\n'
                            && tail[len - 2] == '\r' && tail[len - 1] == '\n') {
                        break;
                    }
                }
                OutputStream out = socket.getOutputStream();
                String header = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: "
                        + DOWNLOAD_BODY.length + "\r\nConnection: close\r\n\r\n";
                out.write(header.getBytes(StandardCharsets.US_ASCII));
                // DownloadProvider stores the size 0 when the first download of its
                // process ends before its close listener thread runs.
                Thread.sleep(100);
                out.write(DOWNLOAD_BODY);
                out.flush();
            }
        } catch (Throwable t) {
            Log.i(TAG, "ACOSDOWNLOAD server error=" + t.getClass().getSimpleName());
        }
    }

    private static final class DownloadCompleteReceiver extends BroadcastReceiver {
        volatile long completedId = -1;

        @Override
        public void onReceive(Context context, Intent intent) {
            long id = intent.getLongExtra(DownloadManager.EXTRA_DOWNLOAD_ID, -1);
            if (id >= 0) {
                completedId = id;
            }
        }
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
