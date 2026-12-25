package dev.acos.fixtures.taskstart;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;

/** Finishes an unordered broadcast 300 ms after its {@code onReceive} returned. */
public class AsyncReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        String which = intent.getStringExtra("which");
        Log.i(ProbeActivity.TAG, "async-receive " + which + " ordered=" + isOrderedBroadcast());
        final PendingResult pending = goAsync();
        new Handler(Looper.getMainLooper()).postDelayed(() -> {
            Log.i(ProbeActivity.TAG, "async-finish " + which);
            pending.finish();
        }, 300);
    }
}
