package dev.acos.fixtures.opaqueextras;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.widget.TextView;

/**
 * Sends app-defined Parcelable and Serializable extras to {@link TargetActivity}
 * with {@code startActivityForResult} and as a {@link PendingIntent} fill-in.
 */
public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        findViewById(R.id.start).setOnClickListener(view -> startActivityForResult(
                Extras.put(new Intent(this, TargetActivity.class), "start"), 7));
        findViewById(R.id.pending).setOnClickListener(view -> sendPending());
    }

    private void sendPending() {
        PendingIntent pending = PendingIntent.getActivity(
                this, 1, new Intent(this, TargetActivity.class), PendingIntent.FLAG_MUTABLE);
        try {
            pending.send(this, 0, Extras.put(new Intent(), "fill-in"));
        } catch (PendingIntent.CanceledException e) {
            throw new IllegalStateException(e);
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        String line = data == null ? "no data" : Extras.describe(data);
        Log.i(Extras.TAG, "onActivityResult " + requestCode + " " + line);
        ((TextView) findViewById(R.id.result)).setText(line);
    }
}
