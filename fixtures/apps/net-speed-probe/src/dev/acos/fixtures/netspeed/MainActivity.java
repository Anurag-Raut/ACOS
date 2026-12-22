package dev.acos.fixtures.netspeed;

import android.app.Activity;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;

/**
 * Emulator network-speed probe: one button runs a real HTTPS download and
 * upload of fixed size and reports the measured kilobits per second and a band
 * classification (`slow` at or below 640 kbps, `fast` at or above 1024 kbps).
 */
public class MainActivity extends Activity {
    private static final String TAG = "NetSpeed";
    private static final String DOWN_URL = "https://speed.cloudflare.com/__down?bytes=131072";
    private static final String UP_URL = "https://speed.cloudflare.com/__up";
    private static final int DOWN_BYTES = 131072;
    private static final int UP_BYTES = 131072;
    private static final long SLOW_MAX_KBPS = 640;
    private static final long FAST_MIN_KBPS = 1024;

    private TextView status;
    private TextView downBand;
    private TextView upBand;
    private TextView result;
    private Button run;
    private final Object lock = new Object();
    private boolean running;
    private int runCount;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        status = (TextView) findViewById(R.id.status);
        downBand = (TextView) findViewById(R.id.downband);
        upBand = (TextView) findViewById(R.id.upband);
        result = (TextView) findViewById(R.id.result);
        run = (Button) findViewById(R.id.run);
        run.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View view) {
                final int runId;
                synchronized (lock) {
                    if (running) {
                        return;
                    }
                    running = true;
                    runId = ++runCount;
                }
                run.setEnabled(false);
                status.setText(R.string.running);
                downBand.setText(R.string.pending);
                upBand.setText(R.string.pending);
                result.setText(R.string.pending);
                Log.i(TAG, "run start run=" + runId);
                new Thread(new Runnable() {
                    @Override
                    public void run() {
                        runTransfer(runId);
                    }
                }, "netspeed").start();
            }
        });
    }

    private static long kbps(long bytes, long ms) {
        return (bytes * 8L) / Math.max(ms, 1L);
    }

    private static String band(long kbps) {
        if (kbps <= SLOW_MAX_KBPS) {
            return "slow";
        }
        if (kbps >= FAST_MIN_KBPS) {
            return "fast";
        }
        return "mid";
    }

    /**
     * Every transfer needs its own TCP connection. A pooled one keeps the
     * congestion state it learned under the previous cap, so it would measure
     * the old link speed after the cap changed.
     */
    private static void closeAfterUse(HttpURLConnection conn) {
        conn.setRequestProperty("Connection", "close");
    }

    private static long[] measureDownload() throws Exception {
        HttpURLConnection conn = (HttpURLConnection) new URL(DOWN_URL).openConnection();
        conn.setConnectTimeout(15000);
        conn.setReadTimeout(120000);
        conn.setInstanceFollowRedirects(true);
        conn.setUseCaches(false);
        closeAfterUse(conn);
        long start = SystemClock.elapsedRealtime();
        int code = conn.getResponseCode();
        if (code != 200) {
            conn.disconnect();
            throw new IllegalStateException("down http " + code);
        }
        InputStream in = conn.getInputStream();
        byte[] buffer = new byte[8192];
        long total = 0;
        int n;
        while ((n = in.read(buffer)) > 0) {
            total += n;
        }
        in.close();
        long ms = SystemClock.elapsedRealtime() - start;
        conn.disconnect();
        return new long[] {total, ms};
    }

    private static long[] measureUpload() throws Exception {
        HttpURLConnection conn = (HttpURLConnection) new URL(UP_URL).openConnection();
        conn.setConnectTimeout(15000);
        conn.setReadTimeout(120000);
        conn.setUseCaches(false);
        closeAfterUse(conn);
        conn.setDoOutput(true);
        conn.setRequestMethod("POST");
        conn.setFixedLengthStreamingMode(UP_BYTES);
        conn.setRequestProperty("Content-Type", "application/octet-stream");
        byte[] chunk = new byte[8192];
        for (int i = 0; i < chunk.length; i++) {
            chunk[i] = (byte) 'u';
        }
        long start = SystemClock.elapsedRealtime();
        OutputStream out = conn.getOutputStream();
        int left = UP_BYTES;
        while (left > 0) {
            int n = Math.min(left, chunk.length);
            out.write(chunk, 0, n);
            left -= n;
        }
        out.flush();
        out.close();
        int code = conn.getResponseCode();
        InputStream in = code >= 200 && code < 400 ? conn.getInputStream() : conn.getErrorStream();
        if (in != null) {
            byte[] buffer = new byte[4096];
            while (in.read(buffer) > 0) {
            }
            in.close();
        }
        long ms = SystemClock.elapsedRealtime() - start;
        conn.disconnect();
        if (code < 200 || code >= 400) {
            throw new IllegalStateException("up http " + code);
        }
        return new long[] {UP_BYTES, ms};
    }

    private void runTransfer(int runId) {
        try {
            long[] down = measureDownload();
            long[] up = measureUpload();
            final long downKbps = kbps(down[0], down[1]);
            final long upKbps = kbps(up[0], up[1]);
            final String downLabel = band(downKbps);
            final String upLabel = band(upKbps);
            final String summary = "run=" + runId + " down_kbps=" + downKbps
                    + " up_kbps=" + upKbps;
            Log.i(TAG, "run run=" + runId + " down_bytes=" + down[0] + " down_ms=" + down[1]
                    + " down_kbps=" + downKbps + " down_band=" + downLabel
                    + " up_bytes=" + up[0] + " up_ms=" + up[1]
                    + " up_kbps=" + upKbps + " up_band=" + upLabel);
            runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    downBand.setText(downLabel);
                    upBand.setText(upLabel);
                    result.setText(summary);
                    status.setText(R.string.done);
                    run.setEnabled(true);
                    synchronized (lock) {
                        running = false;
                    }
                }
            });
        } catch (final Throwable error) {
            Log.i(TAG, "run error run=" + runId + " " + error.getClass().getName()
                    + ": " + error.getMessage());
            runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    downBand.setText("error");
                    upBand.setText("error");
                    result.setText("run=" + runId + " error=" + error.getClass().getName());
                    status.setText("error");
                    run.setEnabled(true);
                    synchronized (lock) {
                        running = false;
                    }
                }
            });
        }
    }
}
