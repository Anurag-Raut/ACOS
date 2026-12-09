package dev.acos.fixtures.gmsprobe;

import android.app.Service;
import android.content.Intent;
import android.os.Binder;
import android.os.IBinder;
import android.util.Log;

/** The probe's own bound service; counts its lifecycle so SameBindActivity can assert AOSP's order. */
public class SameBindService extends Service {
    static final String TAG = "AcosSameBind";
    static volatile int created, destroyed, bound, unbound, rebound, started;

    static void reset() {
        created = 0; destroyed = 0; bound = 0; unbound = 0; rebound = 0; started = 0;
    }

    private final IBinder binder = new Binder();

    @Override public void onCreate() { created++; Log.i(TAG, "service onCreate"); }

    @Override public IBinder onBind(Intent intent) { bound++; Log.i(TAG, "service onBind"); return binder; }

    @Override public boolean onUnbind(Intent intent) { unbound++; Log.i(TAG, "service onUnbind"); return false; }

    @Override public void onRebind(Intent intent) { rebound++; Log.i(TAG, "service onRebind"); }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        started++;
        Log.i(TAG, "service onStartCommand");
        return START_NOT_STICKY;
    }

    @Override public void onDestroy() { destroyed++; Log.i(TAG, "service onDestroy"); }
}
