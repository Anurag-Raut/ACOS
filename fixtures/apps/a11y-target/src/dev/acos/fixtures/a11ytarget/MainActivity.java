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

public class MainActivity extends Activity {
    private static final String TAG = "AcosA11yTarget";
    private static final String CHANNEL_ID = "a11y-target";

    private int touches;
    private int motions;
    private TextView motionCount;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        Log.i(TAG, "created pid=" + android.os.Process.myPid());
        motionCount = (TextView) findViewById(R.id.motion_count);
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

    @Override
    public boolean dispatchTouchEvent(MotionEvent event) {
        motions++;
        if (motionCount != null) {
            motionCount.setText("target motions=" + motions);
        }
        Log.i(TAG, "window_motion action=" + event.getActionMasked() + " count=" + motions);
        return super.dispatchTouchEvent(event);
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
