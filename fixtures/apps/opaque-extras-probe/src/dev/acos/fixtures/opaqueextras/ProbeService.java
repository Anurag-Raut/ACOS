package dev.acos.fixtures.opaqueextras;

import android.app.Service;
import android.content.Intent;
import android.os.Binder;
import android.os.IBinder;
import android.util.Log;

/** Logs the Intent that each service callback receives. */
public class ProbeService extends Service {
    /** Gives the bound activity the lines of the callbacks. */
    final class Local extends Binder {
        String bound;
        Runnable onRebind;
    }

    private final Local local = new Local();

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        report("onStartCommand", intent);
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        local.bound = report("onBind", intent);
        return local;
    }

    @Override
    public boolean onUnbind(Intent intent) {
        report("onUnbind", intent);
        return true;
    }

    @Override
    public void onRebind(Intent intent) {
        local.bound = "rebind " + report("onRebind", intent);
        if (local.onRebind != null) {
            local.onRebind.run();
        }
    }

    private static String report(String callback, Intent intent) {
        String line = intent.getAction() + " " + Extras.describe(intent);
        Log.i(Extras.TAG, callback + " " + line);
        return line;
    }
}
