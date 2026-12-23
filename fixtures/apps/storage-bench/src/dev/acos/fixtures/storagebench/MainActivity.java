package dev.acos.fixtures.storagebench;

import android.app.Activity;
import android.os.Bundle;
import android.os.Environment;
import android.util.Log;
import android.widget.TextView;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.util.Arrays;

/**
 * W-STORAGE-C item 5 benchmark: one 200 MB sequential write + read and a
 * 5,000-file directory listing on `/sdcard/Download/storage-bench` (FUSE)
 * and in the app's private `getFilesDir()` (direct filesystem).
 *
 * <p>Runs on a worker thread so the Activity main thread stays free. The
 * measured operations are the same Java calls in both locations: 64 KiB
 * buffered streams and `File.list()`.
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosStorageBench";
    private static final int ROUNDS = 3;
    private static final long FILE_BYTES = 200L * 1024L * 1024L;
    private static final int BUFFER = 64 * 1024;
    private static final int FILES = 5000;

    private TextView status;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        status = (TextView) findViewById(R.id.status);
        new Thread(this::run, "StorageBench").start();
    }

    private void show(String text) {
        runOnUiThread(() -> status.setText(text));
    }

    private void run() {
        try {
            File privateDir = new File(getFilesDir(), "bench");
            File sharedDir = new File(
                    new File(Environment.getExternalStorageDirectory(), "Download"),
                    "storage-bench");
            if (!privateDir.mkdirs() && !privateDir.isDirectory()) {
                throw new IOException("private mkdir failed: " + privateDir);
            }
            if (!sharedDir.mkdirs() && !sharedDir.isDirectory()) {
                throw new IOException("shared mkdir failed: " + sharedDir);
            }
            File privateList = new File(privateDir, "list");
            File sharedList = new File(sharedDir, "list");
            if (!privateList.mkdirs() && !privateList.isDirectory()) {
                throw new IOException("private list mkdir failed");
            }
            if (!sharedList.mkdirs() && !sharedList.isDirectory()) {
                throw new IOException("shared list mkdir failed");
            }
            long privateCreate = createFiles(privateList, FILES);
            long sharedCreate = createFiles(sharedList, FILES);
            Log.i(TAG, "BENCH create5000 private_ms=" + privateCreate
                    + " shared_ms=" + sharedCreate + " files=" + FILES);

            File privateFile = new File(privateDir, "bench-200mb.bin");
            File sharedFile = new File(sharedDir, "bench-200mb.bin");
            long[] privateWrite = new long[ROUNDS];
            long[] privateRead = new long[ROUNDS];
            long[] privateListMs = new long[ROUNDS];
            long[] sharedWrite = new long[ROUNDS];
            long[] sharedRead = new long[ROUNDS];
            long[] sharedListMs = new long[ROUNDS];
            for (int round = 0; round < ROUNDS; round++) {
                privateWrite[round] = writeFile(privateFile);
                privateRead[round] = readFile(privateFile);
                privateListMs[round] = listFiles(privateList);
                sharedWrite[round] = writeFile(sharedFile);
                sharedRead[round] = readFile(sharedFile);
                sharedListMs[round] = listFiles(sharedList);
                Log.i(TAG, "BENCH round=" + round
                        + " private write_ms=" + privateWrite[round]
                        + " read_ms=" + privateRead[round]
                        + " list5000_ms=" + privateListMs[round]
                        + " shared write_ms=" + sharedWrite[round]
                        + " read_ms=" + sharedRead[round]
                        + " list5000_ms=" + sharedListMs[round]);
            }
            Log.i(TAG, "BENCH summary private write_ms=" + median(privateWrite)
                    + " read_ms=" + median(privateRead)
                    + " list5000_ms=" + median(privateListMs)
                    + " files=" + FILES + " bytes=" + FILE_BYTES);
            Log.i(TAG, "BENCH summary shared write_ms=" + median(sharedWrite)
                    + " read_ms=" + median(sharedRead)
                    + " list5000_ms=" + median(sharedListMs)
                    + " files=" + FILES + " bytes=" + FILE_BYTES);
            privateFile.delete();
            sharedFile.delete();
            show("status=done");
        } catch (Throwable t) {
            Log.i(TAG, "BENCH error=" + t.getClass().getName() + ":" + t.getMessage());
            show("status=error " + t.getClass().getSimpleName() + ":" + t.getMessage());
        }
    }

    private static long createFiles(File dir, int count) throws IOException {
        long started = System.nanoTime();
        for (int i = 0; i < count; i++) {
            File file = new File(dir, String.format("f%05d.dat", i));
            try (FileOutputStream out = new FileOutputStream(file)) {
                // Create an empty file; only its directory entry is needed.
            }
        }
        return (System.nanoTime() - started) / 1_000_000L;
    }

    private static long writeFile(File file) throws IOException {
        byte[] buffer = new byte[BUFFER];
        for (int i = 0; i < buffer.length; i++) {
            buffer[i] = (byte) (i * 31 + 7);
        }
        long started = System.nanoTime();
        try (FileOutputStream out = new FileOutputStream(file)) {
            for (long written = 0; written < FILE_BYTES; written += buffer.length) {
                out.write(buffer);
            }
        }
        long elapsed = (System.nanoTime() - started) / 1_000_000L;
        if (file.length() != FILE_BYTES) {
            throw new IOException("short file " + file + ": " + file.length());
        }
        return elapsed;
    }

    private static long readFile(File file) throws IOException {
        byte[] buffer = new byte[BUFFER];
        long total = 0;
        long started = System.nanoTime();
        try (FileInputStream in = new FileInputStream(file)) {
            for (int count; (count = in.read(buffer)) != -1; ) {
                total += count;
            }
        }
        long elapsed = (System.nanoTime() - started) / 1_000_000L;
        if (total != FILE_BYTES) {
            throw new IOException("short read " + file + ": " + total);
        }
        return elapsed;
    }

    private static long listFiles(File dir) throws IOException {
        long started = System.nanoTime();
        String[] names = dir.list();
        long elapsed = (System.nanoTime() - started) / 1_000_000L;
        if (names == null || names.length != FILES) {
            throw new IOException("bad listing " + dir + ": "
                    + (names == null ? "null" : names.length));
        }
        Arrays.sort(names);
        return elapsed;
    }

    private static long median(long[] values) {
        long[] sorted = values.clone();
        Arrays.sort(sorted);
        return sorted[sorted.length / 2];
    }
}
