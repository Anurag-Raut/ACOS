package dev.acos.fixtures.notifpermprobe;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Intent;
import android.graphics.drawable.Icon;
import android.os.Bundle;
import android.provider.Settings;
import android.util.Log;
import android.view.MotionEvent;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.widget.Button;
import android.widget.TextView;

/**
 * notif-perm-probe: the real framework notification path, end to end.
 *
 * <p>Plain framework APIs only (no AndroidX). On start it
 * <ol>
 *   <li>creates a notification channel ({@code NotificationManager.createNotificationChannel}),
 *   <li>posts one notification with a {@code PendingIntent.getActivity} content
 *       intent and one action ({@code Notification.Action} with its own
 *       PendingIntent),
 *   <li>shows {@code areNotificationsEnabled()} and what it asked for.
 * </ol>
 *
 * <p>Nothing is caught: a stack that cannot serve {@code getIntentSender} /
 * {@code enqueueNotificationWithTag} crashes the app, which is the honest
 * signal a scenario should see. {@code areNotificationsEnabled()} is read
 * <b>before</b> the post too, so the two values are both on screen — after a
 * denial AOSP still answers {@code false}, the app just cannot see the dropped
 * notification (the module records it).
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosNotifProbe";

    /** The channel the notification is posted into. */
    public static final String CHANNEL_ID = "probe";
    /** The high-importance channel that shows a heads-up. */
    public static final String CHANNEL_HIGH = "probe-high";
    /** {@code notify(tag, id, notification)} for the heads-up notification. */
    public static final String HEADS_UP_TAG = "heads-up";
    /** The notification id the module records for the heads-up. */
    public static final int HEADS_UP_ID = 8;
    /** {@code notify(tag, id, notification)}. */
    public static final String NOTIFICATION_TAG = "probe-notification";
    /** The notification id the module records. */
    public static final int NOTIFICATION_ID = 7;
    /** The content intent's action (the sender evidence carries it). */
    public static final String ACTION_OPEN = "dev.acos.fixtures.notifpermprobe.OPEN";
    /** The action button's action. */
    public static final String ACTION_BUTTON = "dev.acos.fixtures.notifpermprobe.ACTION";

    private TextView enabledView;
    private TextView postedView;
    private TextView stateView;
    private TextView focusLossView;
    private int resumeCount;
    private int pauseCount;
    private int stopCount;
    private int focusLossCount;
    private boolean focused;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Intent launch = getIntent();
        if (launch != null && ShadeRowsActivity.ACTION_LAUNCH.equals(launch.getAction())) {
            startActivity(new Intent(this, ShadeRowsActivity.class));
            finish();
            return;
        }
        Log.i(TAG, "onCreate");
        setContentView(R.layout.main);
        enabledView = (TextView) findViewById(R.id.enabled);
        postedView = (TextView) findViewById(R.id.posted);
        stateView = (TextView) findViewById(R.id.state);
        focusLossView = (TextView) findViewById(R.id.focus_losses);
        updateState();
        Button expand = (Button) findViewById(R.id.expand);
        expand.setOnClickListener(v -> {
            try {
                Object service = getSystemService("statusbar");
                if (service == null) {
                    Log.i(TAG, "expand unavailable");
                    return;
                }
                service.getClass().getMethod("expandNotificationsPanel").invoke(service);
                Log.i(TAG, "expand requested");
            } catch (Throwable error) {
                Log.i(TAG, "expand failed " + error);
            }
        });
        Button headsUp = (Button) findViewById(R.id.heads_up);
        headsUp.setOnClickListener(v -> postHeadsUp());
        Button headsUpFsi = (Button) findViewById(R.id.heads_up_fsi);
        headsUpFsi.setOnClickListener(v -> postHeadsUpFsi());
        Button headsUpSecond = (Button) findViewById(R.id.heads_up_second);
        headsUpSecond.setOnClickListener(v -> postHeadsUpSecond());
        Button callOngoing = (Button) findViewById(R.id.call_ongoing);
        callOngoing.setOnClickListener(v -> postOngoingCall());
        Button setTimeout = (Button) findViewById(R.id.set_timeout);
        setTimeout.setOnClickListener(v -> writeUiTimeout(8000));
        Button clearTimeout = (Button) findViewById(R.id.clear_timeout);
        clearTimeout.setOnClickListener(v -> writeUiTimeout(0));
        Button statusLight = (Button) findViewById(R.id.status_light);
        statusLight.setOnClickListener(v -> setStatusIcons(true));
        Button statusDark = (Button) findViewById(R.id.status_dark);
        statusDark.setOnClickListener(v -> setStatusIcons(false));
        Button hideBars = (Button) findViewById(R.id.hide_bars);
        hideBars.setOnClickListener(v -> setBarsHidden(true));
        Button showBars = (Button) findViewById(R.id.show_bars);
        showBars.setOnClickListener(v -> setBarsHidden(false));
        NotificationManager notifications = getSystemService(NotificationManager.class);

        // 1. The channel (`createNotificationChannels`, a ParceledListSlice).
        notifications.createNotificationChannel(
                new NotificationChannel(CHANNEL_ID, "Probe", NotificationManager.IMPORTANCE_DEFAULT));
        ((TextView) findViewById(R.id.channel)).setText("channel: " + CHANNEL_ID);
        Log.i(TAG, "channel created id=" + CHANNEL_ID);

        boolean enabledBefore = notifications.areNotificationsEnabled();
        Log.i(TAG, "areNotificationsEnabled=" + enabledBefore);
        showEnabled(enabledBefore);

        // 2. The two PendingIntents: a content intent and one action intent, both
        //    explicit `getActivity` senders (FLAG_IMMUTABLE: a tap passes no
        //    fill-in; a mutable fill-in is a named ACOS gap).
        Intent target = new Intent(this, TargetActivity.class)
                .setAction(ACTION_OPEN)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra("from", "content");
        PendingIntent contentIntent = PendingIntent.getActivity(
                this, 1, target, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        Intent actionTarget = new Intent(this, TargetActivity.class)
                .setAction(ACTION_BUTTON)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra("from", "action");
        PendingIntent actionIntent = PendingIntent.getActivity(
                this, 2, actionTarget, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);

        Notification notification = new Notification.Builder(this, CHANNEL_ID)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle("Probe title")
                .setContentText("Probe text")
                .setContentIntent(contentIntent)
                .addAction(new Notification.Action.Builder(
                                Icon.createWithResource(this, android.R.drawable.ic_menu_view),
                                "Open",
                                actionIntent)
                        .build())
                .build();

        // 3. Post it. A denied POST_NOTIFICATIONS is *not* an exception: the
        //    system drops the notification and records why (the module's
        //    `dropped[]`), exactly like a device.
        notifications.notify(NOTIFICATION_TAG, NOTIFICATION_ID, notification);
        Log.i(TAG, "notified tag=" + NOTIFICATION_TAG + " id=" + NOTIFICATION_ID);
        postedView.setText("posted: id " + NOTIFICATION_ID);

        // 4. Read the gate again (AOSP answers the same after a drop).
        boolean enabledAfter = notifications.areNotificationsEnabled();
        Log.i(TAG, "areNotificationsEnabled after notify=" + enabledAfter);
        showEnabled(enabledAfter);
    }

    private void postHeadsUp() {
        NotificationManager notifications = getSystemService(NotificationManager.class);
        notifications.createNotificationChannel(new NotificationChannel(
                CHANNEL_HIGH, "High", NotificationManager.IMPORTANCE_HIGH));
        Log.i(TAG, "high channel created id=" + CHANNEL_HIGH);
        Intent target = new Intent(this, TargetActivity.class)
                .setAction(ACTION_OPEN)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra("from", "heads-up-" + HEADS_UP_ID);
        PendingIntent contentIntent = PendingIntent.getActivity(
                this, HEADS_UP_ID, target,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        Notification notification = new Notification.Builder(this, CHANNEL_HIGH)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle("Heads-up title")
                .setContentText("Heads-up text")
                .setContentIntent(contentIntent)
                .build();
        notifications.notify(HEADS_UP_TAG, HEADS_UP_ID, notification);
        Log.i(TAG, "heads-up posted id=" + HEADS_UP_ID);
    }

    private void postHeadsUpFsi() {
        NotificationManager notifications = getSystemService(NotificationManager.class);
        notifications.createNotificationChannel(new NotificationChannel(
                CHANNEL_HIGH, "High", NotificationManager.IMPORTANCE_HIGH));
        Intent target = new Intent(this, TargetActivity.class)
                .setAction(ACTION_OPEN)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra("from", "fsi-9");
        PendingIntent contentIntent = PendingIntent.getActivity(
                this, 9, target, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        Notification notification = new Notification.Builder(this, CHANNEL_HIGH)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle("FSI title")
                .setContentText("FSI text")
                .setContentIntent(contentIntent)
                .setFullScreenIntent(contentIntent, true)
                .build();
        notifications.notify("heads-up-fsi", 9, notification);
        Log.i(TAG, "heads-up-fsi posted id=9");
    }

    private void postHeadsUpSecond() {
        NotificationManager notifications = getSystemService(NotificationManager.class);
        notifications.createNotificationChannel(new NotificationChannel(
                CHANNEL_HIGH, "High", NotificationManager.IMPORTANCE_HIGH));
        Intent target = new Intent(this, TargetActivity.class)
                .setAction(ACTION_OPEN)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra("from", "heads-up-11");
        PendingIntent contentIntent = PendingIntent.getActivity(
                this, 11, target, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        Notification notification = new Notification.Builder(this, CHANNEL_HIGH)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle("Second title")
                .setContentText("Second text")
                .setContentIntent(contentIntent)
                .build();
        notifications.notify("heads-up-second", 11, notification);
        Log.i(TAG, "heads-up-second posted id=11");
    }

    private void postOngoingCall() {
        NotificationManager notifications = getSystemService(NotificationManager.class);
        notifications.createNotificationChannel(new NotificationChannel(
                CHANNEL_HIGH, "High", NotificationManager.IMPORTANCE_HIGH));
        Intent target = new Intent(this, TargetActivity.class)
                .setAction(ACTION_OPEN)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra("from", "call-10");
        PendingIntent contentIntent = PendingIntent.getActivity(
                this, 10, target, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        Notification notification = new Notification.Builder(this, CHANNEL_HIGH)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle("Call title")
                .setContentText("Call text")
                .setContentIntent(contentIntent)
                .setOngoing(true)
                .setCategory(Notification.CATEGORY_CALL)
                .build();
        notifications.notify("call-ongoing", 10, notification);
        Log.i(TAG, "call-ongoing posted id=10");
    }

    private void writeUiTimeout(int milliseconds) {
        boolean interactive = Settings.Secure.putInt(getContentResolver(),
                "accessibility_interactive_ui_timeout_ms", milliseconds);
        boolean nonInteractive = Settings.Secure.putInt(getContentResolver(),
                "accessibility_non_interactive_ui_timeout_ms", milliseconds);
        Log.i(TAG, "timeout set ms=" + milliseconds
                + " interactive=" + interactive + " non_interactive=" + nonInteractive);
    }

    private void setStatusIcons(boolean light) {
        WindowInsetsController controller = getWindow().getDecorView().getWindowInsetsController();
        if (controller == null) {
            Log.i(TAG, "status icons unavailable");
            return;
        }
        controller.setSystemBarsAppearance(
                light ? WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS : 0,
                WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS);
        Log.i(TAG, "status icons light=" + light);
    }

    private void setBarsHidden(boolean hidden) {
        WindowInsetsController controller = getWindow().getDecorView().getWindowInsetsController();
        if (controller == null) {
            Log.i(TAG, "bars unavailable");
            return;
        }
        if (hidden) {
            controller.hide(WindowInsets.Type.systemBars());
        } else {
            controller.show(WindowInsets.Type.systemBars());
        }
        Log.i(TAG, "bars hidden=" + hidden);
    }

    @Override
    public boolean dispatchTouchEvent(MotionEvent event) {
        if (event.getActionMasked() == MotionEvent.ACTION_UP) {
            Log.i(TAG, "app_tap x=" + (int) event.getRawX() + " y=" + (int) event.getRawY());
        }
        return super.dispatchTouchEvent(event);
    }

    @Override
    protected void onResume() {
        super.onResume();
        resumeCount++;
        updateState();
        Log.i(TAG, "onResume");
    }

    @Override
    protected void onPause() {
        pauseCount++;
        updateState();
        Log.i(TAG, "onPause");
        super.onPause();
    }

    @Override
    protected void onStop() {
        stopCount++;
        updateState();
        Log.i(TAG, "onStop");
        super.onStop();
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (!hasFocus && resumeCount > 0) {
            focusLossCount++;
        }
        focused = hasFocus;
        updateState();
        Log.i(TAG, "focus=" + hasFocus);
    }

    private void updateState() {
        if (stateView != null) {
            stateView.setText("resume=" + resumeCount + " pause=" + pauseCount
                    + " stop=" + stopCount + " focus=" + focused);
        }
        if (focusLossView != null) {
            focusLossView.setText("focus_losses=" + focusLossCount);
        }
    }

    private void showEnabled(boolean enabled) {
        enabledView.setText("enabled: " + enabled);
    }
}
