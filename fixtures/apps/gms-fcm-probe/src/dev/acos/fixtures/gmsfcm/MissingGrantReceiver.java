package dev.acos.fixtures.gmsfcm;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/**
 * Exported receiver protected by a permission the synthetic GMS UID lacks.
 * It must receive the same-UID control broadcast and must never receive a
 * push from the synthetic GMS UID.
 */
public class MissingGrantReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        String messageId = intent.getStringExtra("google.message_id");
        if (messageId == null || messageId.isEmpty()) {
            int count = ProbeState.recordControl("missing_grant");
            MainActivity.emitLine("control receiver=missing_grant count=" + count);
            return;
        }
        int count = ProbeState.recordPush("missing_grant");
        String from = intent.getStringExtra("from");
        String data = ProbeState.describeData(intent);
        MainActivity.emitLine("push-missing-grant id=" + messageId + " from=" + from + " data=" + data
                + " receiver=missing_grant missing_grant=" + count);
    }
}
