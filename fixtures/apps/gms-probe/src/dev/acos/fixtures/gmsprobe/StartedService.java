package dev.acos.fixtures.gmsprobe;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.os.Binder;
import android.os.IBinder;
import android.util.Log;

/**
 * The probe's started service. Every {@code startService} intent carries {@code cmd}
 * (what onStartCommand does) and {@code ret} (what it returns), so StartedProbe can drive
 * start / stopSelf / stopSelfResult / startForeground / return-value cases from outside.
 */
public class StartedService extends Service {
    static final String TAG = "AcosStarted";
    static volatile int created, destroyed, bound, unbound, started, lastStartId, lastFlags;
    static volatile String lastCmd = "";
    static volatile int selfStale = -1, selfLast = -1;

    static void reset() {
        created = 0; destroyed = 0; bound = 0; unbound = 0; started = 0;
        lastStartId = 0; lastFlags = 0; lastCmd = ""; selfStale = -1; selfLast = -1;
    }

    private final IBinder binder = new Binder();

    @Override public void onCreate() { created++; Log.i(TAG, "started onCreate"); }

    @Override public IBinder onBind(Intent intent) { bound++; Log.i(TAG, "started onBind"); return binder; }

    @Override public boolean onUnbind(Intent intent) { unbound++; Log.i(TAG, "started onUnbind"); return false; }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        started++;
        lastStartId = startId;
        lastFlags = flags;
        String cmd = intent == null ? "null-intent" : String.valueOf(intent.getStringExtra("cmd"));
        String ret = intent == null ? "" : String.valueOf(intent.getStringExtra("ret"));
        lastCmd = cmd;
        Log.i(TAG, "started onStartCommand id=" + startId + " flags=" + flags + " cmd=" + cmd);
        if ("stopself".equals(cmd)) {
            stopSelf(startId);
        } else if ("selfresult".equals(cmd)) {
            selfStale = stopSelfResult(startId - 1) ? 1 : 0;
            selfLast = stopSelfResult(startId) ? 1 : 0;
        } else if ("fg".equals(cmd)) {
            NotificationManager nm = getSystemService(NotificationManager.class);
            nm.createNotificationChannel(new NotificationChannel("fg", "Foreground", NotificationManager.IMPORTANCE_LOW));
            Notification n = new Notification.Builder(this, "fg")
                    .setContentTitle("Foreground title").setContentText("Foreground text")
                    .setSmallIcon(android.R.drawable.ic_dialog_info).build();
            startForeground(42, n);
        }
        switch (ret) {
            case "sticky": return START_STICKY;
            case "redeliver": return START_REDELIVER_INTENT;
            default: return START_NOT_STICKY;
        }
    }

    @Override public void onDestroy() { destroyed++; Log.i(TAG, "started onDestroy"); }
}
