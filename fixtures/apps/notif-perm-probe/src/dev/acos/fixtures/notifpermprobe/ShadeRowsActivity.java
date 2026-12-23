package dev.acos.fixtures.notifpermprobe;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Person;
import android.app.RemoteInput;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.Color;
import android.graphics.drawable.Icon;
import android.os.Bundle;
import android.util.Log;
import android.widget.RemoteViews;
import android.widget.TextView;

/**
 * Posts one notification of each shade row kind: standard, BigText,
 * BigPicture, Inbox, Messaging (with an inline reply action), progress, custom
 * RemoteViews, a group child and summary, and an ongoing notification.
 */
public class ShadeRowsActivity extends Activity {
    private static final String TAG = "AcosNotifProbe";
    public static final String CHANNEL_ID = "shade-rows";
    public static final String ACTION_REPLY = "dev.acos.fixtures.notifpermprobe.REPLY";
    public static final String ACTION_LAUNCH = "dev.acos.fixtures.notifpermprobe.SHADE_ROWS";
    public static final String ACTION_CUSTOM = "dev.acos.fixtures.notifpermprobe.CUSTOM";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        TextView view = new TextView(this);
        view.setId(R.id.posted);
        setContentView(view);
        NotificationManager manager = getSystemService(NotificationManager.class);
        manager.createNotificationChannel(new NotificationChannel(
                CHANNEL_ID, "Shade rows", NotificationManager.IMPORTANCE_DEFAULT));

        postStandard(manager);
        postBigText(manager);
        postBigPicture(manager);
        postInbox(manager);
        postMessaging(manager);
        postProgress(manager);
        postCustom(manager);
        postGroup(manager);
        postOngoing(manager);

        view.setText("rows posted");
        Log.i(TAG, "ShadeRowsActivity posted rows");
    }

    private PendingIntent contentIntent(int requestCode, String from) {
        Intent target = new Intent(this, TargetActivity.class)
                .setAction(MainActivity.ACTION_OPEN)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra("from", from);
        return PendingIntent.getActivity(this, requestCode, target,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
    }

    private PendingIntent actionIntent(int requestCode, String from) {
        Intent target = new Intent(this, TargetActivity.class)
                .setAction(MainActivity.ACTION_BUTTON)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra("from", from);
        return PendingIntent.getActivity(this, requestCode, target,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
    }

    private Notification.Builder base(int id, String title, String text) {
        return new Notification.Builder(this, CHANNEL_ID)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle(title)
                .setContentText(text)
                .setShowWhen(false)
                .setContentIntent(contentIntent(id, "content-" + id));
    }

    private void postStandard(NotificationManager manager) {
        Notification n = base(101, "Standard title", "Standard text")
                .addAction(new Notification.Action.Builder(
                        Icon.createWithResource(this, android.R.drawable.ic_menu_view),
                        "Open",
                        actionIntent(101, "action-101")).build())
                .build();
        manager.notify("std", 101, n);
    }

    private void postBigText(NotificationManager manager) {
        Notification n = base(102, "BigText title", "BigText summary")
                .setStyle(new Notification.BigTextStyle()
                        .bigText("BigText line one\nBigText line two"))
                .build();
        manager.notify("bigtext", 102, n);
    }

    private void postBigPicture(NotificationManager manager) {
        Bitmap picture = Bitmap.createBitmap(16, 16, Bitmap.Config.ARGB_8888);
        picture.eraseColor(Color.rgb(0x33, 0x66, 0x99));
        Notification n = base(103, "BigPicture title", "BigPicture summary")
                .setStyle(new Notification.BigPictureStyle().bigPicture(picture))
                .build();
        manager.notify("bigpicture", 103, n);
    }

    private void postInbox(NotificationManager manager) {
        Notification n = base(104, "Inbox title", "Inbox summary")
                .setStyle(new Notification.InboxStyle()
                        .addLine("Inbox line A")
                        .addLine("Inbox line B"))
                .build();
        manager.notify("inbox", 104, n);
    }

    private void postMessaging(NotificationManager manager) {
        Person me = new Person.Builder().setName("Me").build();
        Person alice = new Person.Builder().setName("Alice").build();
        Notification.MessagingStyle style = new Notification.MessagingStyle(me)
                .addMessage(new Notification.MessagingStyle.Message(
                        "Messaging hello", 1_700_000_000_000L, alice));
        Intent replyTarget = new Intent(this, ReplyActivity.class)
                .setAction(ACTION_REPLY)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra("from", "reply-105");
        PendingIntent replyIntent = PendingIntent.getActivity(this, 105, replyTarget,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_MUTABLE);
        RemoteInput input = new RemoteInput.Builder("reply_key")
                .setLabel("Reply")
                .build();
        Notification.Action replyAction = new Notification.Action.Builder(
                Icon.createWithResource(this, android.R.drawable.ic_menu_view),
                "Reply", replyIntent)
                .addRemoteInput(input)
                .build();
        Notification n = base(105, "Messaging title", "Messaging summary")
                .setStyle(style)
                .addAction(replyAction)
                .build();
        manager.notify("msg", 105, n);
    }

    private void postProgress(NotificationManager manager) {
        Notification n = base(106, "Progress title", "Progress text")
                .setProgress(100, 40, false)
                .setOnlyAlertOnce(true)
                .build();
        manager.notify("progress", 106, n);
    }

    private void postCustom(NotificationManager manager) {
        Intent customTarget = new Intent(this, CustomActivity.class)
                .setAction(ACTION_CUSTOM)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra("from", "custom-107");
        PendingIntent customIntent = PendingIntent.getActivity(this, 107, customTarget,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        RemoteViews custom = new RemoteViews(getPackageName(), R.layout.custom_notification);
        custom.setTextViewText(R.id.custom_text, "Custom rows text");
        custom.setImageViewResource(R.id.custom_image, android.R.drawable.ic_menu_info_details);
        custom.setOnClickPendingIntent(R.id.custom_button, customIntent);
        Notification n = base(107, "Custom title", "Custom fallback")
                .setCustomContentView(custom)
                .setCustomBigContentView(custom)
                .build();
        manager.notify("custom", 107, n);
    }

    private void postGroup(NotificationManager manager) {
        Notification child = base(108, "Group child", "Group child text")
                .setGroup("grp")
                .build();
        Notification summary = base(109, "Group summary", "Group summary text")
                .setGroup("grp")
                .setGroupSummary(true)
                .build();
        manager.notify("group-child", 108, child);
        manager.notify("group-summary", 109, summary);
    }

    private void postOngoing(NotificationManager manager) {
        Notification n = base(110, "Ongoing title", "Ongoing text")
                .setOngoing(true)
                .build();
        manager.notify("ongoing", 110, n);
    }
}
