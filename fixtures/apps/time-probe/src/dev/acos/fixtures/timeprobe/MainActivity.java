package dev.acos.fixtures.timeprobe;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.os.Bundle;
import android.os.SystemClock;
import android.provider.Settings;
import android.util.Log;
import android.widget.TextView;

import java.text.SimpleDateFormat;
import java.util.Date;
import java.util.Locale;
import java.util.TimeZone;

public class MainActivity extends Activity {
    private static final String TAG = "AcosTimeProbe";

    static {
        System.loadLibrary("timeprobe");
    }

    private native long nativeTime();
    private native long nativeGettimeofdayMs();
    private native long nativeClockRealtimeMs();
    private native long nativeClockMonotonicMs();

    private TextView label;
    private int tzRx = 0;
    private int timeRx = 0;
    private int jumps = 0;
    private final StringBuilder order = new StringBuilder();
    private long lastWallMs = -1L;
    private long lastElapsedMs = -1L;
    private long lastMonoMs = -1L;
    private boolean monoOk = true;

    private String orderText() {
        return order.length() == 0 ? "none" : order.toString();
    }

    private void updateLabel() {
        long now = System.currentTimeMillis();
        long elapsed = SystemClock.elapsedRealtime();
        long nativeGettimeofday = nativeGettimeofdayMs();
        long nativeRealtime = nativeClockRealtimeMs();
        long nativeTimeMs = nativeTime();
        long nativeMono = nativeClockMonotonicMs();
        if (elapsed <= 0L || nativeMono <= 0L) {
            monoOk = false;
        }
        if (lastWallMs != -1L) {
            long wallDelta = now - lastWallMs;
            long elapsedDelta = elapsed - lastElapsedMs;
            long monoDelta = nativeMono - lastMonoMs;
            if (elapsedDelta < 0L || monoDelta < 0L) {
                monoOk = false;
            }
            if (Math.abs(wallDelta) > 60000L) {
                jumps++;
                if (elapsedDelta > 60000L || monoDelta > 60000L) {
                    monoOk = false;
                }
            }
        }
        lastWallMs = now;
        lastElapsedMs = elapsed;
        lastMonoMs = nativeMono;
        boolean javaOk = Math.abs(now - nativeGettimeofday) <= 2000L;
        boolean nativeOk = Math.abs(nativeTimeMs - nativeRealtime) <= 2000L
                && Math.abs(nativeGettimeofday - nativeRealtime) <= 2000L
                && Math.abs(nativeTimeMs - nativeGettimeofday) <= 2000L;
        TimeZone zone = TimeZone.getDefault();
        SimpleDateFormat format = new SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.US);
        format.setTimeZone(zone);
        String date = format.format(new Date(now));
        int autoTz = Settings.Global.getInt(getContentResolver(), Settings.Global.AUTO_TIME_ZONE, -1);
        int autoT = Settings.Global.getInt(getContentResolver(), Settings.Global.AUTO_TIME, -1);
        String text = "tz=" + zone.getID()
                + " date=" + date
                + " auto_tz=" + autoTz
                + " auto_t=" + autoT
                + " tz_rx=" + tzRx
                + " time_rx=" + timeRx
                + " order=" + orderText()
                + " jumps=" + jumps
                + " java_ok=" + javaOk
                + " native_ok=" + nativeOk
                + " mono_ok=" + monoOk;
        label.setText(text);
        Log.i(TAG, "label " + text);
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        label = (TextView) findViewById(R.id.label);
        Log.i(TAG, "onCreate");
        updateLabel();
        BroadcastReceiver receiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                String action = intent.getAction();
                if (Intent.ACTION_TIMEZONE_CHANGED.equals(action)) {
                    tzRx++;
                    if (order.length() > 0) {
                        order.append(',');
                    }
                    order.append("TZ");
                    String extra = intent.getStringExtra("time-zone");
                    String defaultZone = TimeZone.getDefault().getID();
                    Log.i(TAG, "tz_rx count=" + tzRx + " extra=" + extra
                            + " default=" + defaultZone);
                } else if (Intent.ACTION_TIME_CHANGED.equals(action)) {
                    timeRx++;
                    if (order.length() > 0) {
                        order.append(',');
                    }
                    order.append("TIME");
                    Log.i(TAG, "time_rx count=" + timeRx);
                }
                updateLabel();
            }
        };
        IntentFilter filter = new IntentFilter();
        filter.addAction(Intent.ACTION_TIMEZONE_CHANGED);
        filter.addAction(Intent.ACTION_TIME_CHANGED);
        registerReceiver(receiver, filter, Context.RECEIVER_EXPORTED);
    }
}
