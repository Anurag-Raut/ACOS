package dev.acos.fixtures.opaqueextras;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.Bundle;
import android.os.IBinder;
import android.util.Log;
import android.widget.TextView;

/**
 * Sends the extras to {@link TargetActivity} with {@code startActivityForResult}
 * and as a {@link PendingIntent} fill-in, and to {@link ProbeService} with
 * {@code startService} and {@code bindService}.
 */
public class MainActivity extends Activity {
    private final ServiceConnection connection = new ServiceConnection() {
        @Override
        public void onServiceConnected(ComponentName name, IBinder service) {
            ProbeService.Local local = (ProbeService.Local) service;
            local.onRebind = () -> show(local.bound);
            show(local.bound);
        }

        @Override
        public void onServiceDisconnected(ComponentName name) {
            show("disconnected");
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        findViewById(R.id.start).setOnClickListener(view -> startActivityForResult(
                Extras.put(new Intent(this, TargetActivity.class), "start"), 7));
        findViewById(R.id.pending).setOnClickListener(view -> sendPending());
        findViewById(R.id.bind).setOnClickListener(view -> {
            startService(Extras.put(new Intent(this, ProbeService.class), "service"));
            bind("bind");
        });
        findViewById(R.id.rebind).setOnClickListener(view -> {
            unbindService(connection);
            bind("second");
        });
    }

    private void bind(String label) {
        Intent intent = new Intent(this, ProbeService.class).setAction("probe");
        bindService(Extras.put(intent, label), connection, Context.BIND_AUTO_CREATE);
    }

    private void show(String line) {
        ((TextView) findViewById(R.id.result)).setText(line);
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
        show(line);
    }
}
