package dev.acos.fixtures.gmsfcm;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/**
 * Exported SEND-protected receiver. A same-UID broadcast without
 * google.message_id counts as control; a push logs the message ID, sender,
 * sorted data payload, receiver counts, and sends two what=2 ack requests
 * from this receiver path.
 */
public class PushReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        String messageId = intent.getStringExtra("google.message_id");
        if (messageId == null || messageId.isEmpty()) {
            int count = ProbeState.recordControl("exported");
            MainActivity.emitLine("control receiver=exported count=" + count);
            return;
        }
        int count = ProbeState.recordPush("exported");
        String from = intent.getStringExtra("from");
        String data = ProbeState.describeData(intent);
        MainActivity.emitLine("push id=" + messageId + " from=" + from + " data=" + data
                + " exported=" + count
                + " private=" + ProbeState.pushCount("private")
                + " missing_grant=" + ProbeState.pushCount("missing_grant"));
        MainActivity.sendAckRequestsFromReceiver(context.getPackageName(), messageId);
    }
}
