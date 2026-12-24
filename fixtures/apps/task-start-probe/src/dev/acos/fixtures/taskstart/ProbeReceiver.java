package dev.acos.fixtures.taskstart;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.util.Log;

/** Logs a broadcast by a PendingIntent. */
public class ProbeReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        Log.i(ProbeActivity.TAG, "receiver " + intent.getAction() + " code=" + getResultCode());
    }
}
