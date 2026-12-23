package dev.acos.fixtures.notifpermprobe;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.widget.TextView;

/**
 * The custom RemoteViews button's PendingIntent target.
 */
public class CustomActivity extends Activity {
    private static final String TAG = "AcosNotifProbe";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Intent intent = getIntent();
        String from = intent == null ? "-" : String.valueOf(intent.getStringExtra("from"));
        String action = intent == null ? "-" : String.valueOf(intent.getAction());
        Log.i(TAG, "CustomActivity opened from=" + from + " action=" + action);
        TextView view = new TextView(this);
        view.setText("custom opened from=" + from + " action=" + action);
        setContentView(view);
    }
}
