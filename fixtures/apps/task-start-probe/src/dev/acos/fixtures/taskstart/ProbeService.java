package dev.acos.fixtures.taskstart;

import android.app.Service;
import android.content.Intent;
import android.os.IBinder;
import android.util.Log;

/** Logs a start by a PendingIntent. */
public class ProbeService extends Service {
    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        Log.i(ProbeActivity.TAG, "service " + intent.getAction());
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
