package dev.acos.fixtures.procb;

import android.app.Service;
import android.content.Intent;
import android.os.IBinder;
import android.util.Log;

public class StartedService extends Service {
    private static final String TAG = "AcosProcB";

    @Override
    public void onCreate() {
        super.onCreate();
        Log.i(TAG, "ACOSPROBE b started-create pid=" + android.os.Process.myPid());
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String cmd = intent == null ? "null" : String.valueOf(intent.getStringExtra("cmd"));
        Log.i(TAG, "ACOSPROBE b started-command id=" + startId + " flags=" + flags + " cmd=" + cmd
                + " pid=" + android.os.Process.myPid());
        if ("stopself".equals(cmd)) {
            stopSelf(startId);
        }
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        Log.i(TAG, "ACOSPROBE b started-destroy pid=" + android.os.Process.myPid());
        super.onDestroy();
    }
}
