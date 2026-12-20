package dev.acos.fixtures.gmsfcm;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/**
 * Non-exported receiver. It must receive the same-UID control broadcast and
 * must never receive a push from the synthetic GMS UID.
 */
public class PrivateReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        String messageId = intent.getStringExtra("google.message_id");
        if (messageId == null || messageId.isEmpty()) {
            int count = ProbeState.recordControl("private");
            MainActivity.emitLine("control receiver=private count=" + count);
            return;
        }
        int count = ProbeState.recordPush("private");
        String from = intent.getStringExtra("from");
        String data = ProbeState.describeData(intent);
        MainActivity.emitLine("push-private id=" + messageId + " from=" + from + " data=" + data
                + " receiver=private private=" + count);
    }
}
