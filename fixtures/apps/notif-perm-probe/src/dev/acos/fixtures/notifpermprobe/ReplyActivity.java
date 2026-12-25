package dev.acos.fixtures.notifpermprobe;

import android.app.Activity;
import android.app.RemoteInput;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.widget.TextView;

/**
 * The inline-reply target. It reads the {@link RemoteInput} results the shade
 * placed in the fill-in intent's ClipData.
 */
public class ReplyActivity extends Activity {
    private static final String TAG = "AcosNotifProbe";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Intent intent = getIntent();
        String from = intent == null ? "-" : String.valueOf(intent.getStringExtra("from"));
        Bundle results = intent == null ? null : RemoteInput.getResultsFromIntent(intent);
        String reply = results == null
                ? "-"
                : String.valueOf(results.getCharSequence("reply_key"));
        Log.i(TAG, "ReplyActivity reply=" + reply + " from=" + from);
        TextView view = new TextView(this);
        view.setText("reply=" + reply);
        setContentView(view);
    }
}
