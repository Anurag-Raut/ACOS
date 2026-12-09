package dev.acos.fixtures.a11ytarget;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.view.MotionEvent;
import android.widget.TextView;

/**
 * The inspected app of the accessibility-overlay scenarios: it has its own
 * package and process, so a service in another package reads it as a foreign
 * window. A labelled text, a password field, a button per second window and a
 * notification, and a pad that counts the touches that reach it.
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosA11yTarget";
    private static final String CHANNEL_ID = "a11y-target";

    private int touches;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        Log.i(TAG, "created pid=" + android.os.Process.myPid());
        findViewById(R.id.open_second).setOnClickListener(
                v -> startActivity(new Intent(this, SecondActivity.class)));
        findViewById(R.id.open_secure).setOnClickListener(
                v -> startActivity(new Intent(this, SecureActivity.class)));
        findViewById(R.id.open_big).setOnClickListener(
                v -> startActivity(new Intent(this, BigActivity.class)));
        findViewById(R.id.open_huge).setOnClickListener(
                v -> startActivity(new Intent(this, HugeActivity.class)));
        findViewById(R.id.notify).setOnClickListener(v -> postNotification());
        final TextView count = (TextView) findViewById(R.id.touch_count);
        findViewById(R.id.pad).setOnTouchListener((view, event) -> {
            if (event.getActionMasked() == MotionEvent.ACTION_DOWN) {
                touches++;
                count.setText("target touches=" + touches);
                Log.i(TAG, "pad_touch count=" + touches);
            }
            return true;
        });
    }

    private void postNotification() {
        NotificationManager notifications = getSystemService(NotificationManager.class);
        notifications.createNotificationChannel(new NotificationChannel(
                CHANNEL_ID, "Target", NotificationManager.IMPORTANCE_DEFAULT));
        Notification notification = new Notification.Builder(this, CHANNEL_ID)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle("target-title")
                .setContentText("target-text")
                .build();
        notifications.notify("target", 11, notification);
        Log.i(TAG, "notified id=11");
    }
}
