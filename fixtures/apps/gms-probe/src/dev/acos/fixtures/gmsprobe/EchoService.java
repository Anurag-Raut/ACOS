package dev.acos.fixtures.gmsprobe;

import android.app.Service;
import android.content.Intent;
import android.os.Binder;
import android.os.IBinder;

/** Control: a service the probe itself declares, so its own bind and start must succeed. */
public class EchoService extends Service {
    private final IBinder binder = new Binder();

    @Override public IBinder onBind(Intent intent) { return binder; }

    @Override public int onStartCommand(Intent intent, int flags, int startId) { return START_NOT_STICKY; }
}
