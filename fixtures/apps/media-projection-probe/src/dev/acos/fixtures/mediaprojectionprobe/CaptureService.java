package dev.acos.fixtures.mediaprojectionprobe;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.IBinder;
import android.util.Log;

public class CaptureService extends Service {
    private static final String TAG = "AcosMpFgs";

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        NotificationManager nm = getSystemService(NotificationManager.class);
        nm.createNotificationChannel(new NotificationChannel(
                "capture", "Screen capture", NotificationManager.IMPORTANCE_LOW));
        Notification n = new Notification.Builder(this, "capture")
                .setContentTitle("Screen capture")
                .setContentText("MediaProjection probe")
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .build();
        int type = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION;
        startForeground(42, n, type);
        Log.i(TAG, "started type=" + type);
        return START_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
