package dev.acos.fixtures.taskstart;

import android.app.Activity;
import android.app.Notification;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.widget.TextView;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * Logs every lifecycle callback with the instance number and the task, and starts
 * the other activities with the flags, launch modes and PendingIntents under test.
 */
public abstract class ProbeActivity extends Activity {
    static final String TAG = "AcosTaskStart";

    private static final Map<String, Integer> INSTANCES = new HashMap<>();
    private static int firstTask = -1;
    private static final List<PendingIntent> LIVE_SENDERS = new ArrayList<>();
    private static final List<Notification> LIVE_NOTIFICATIONS = new ArrayList<>();
    private static final String ORDERED_ACTION = "dev.acos.fixtures.taskstart.ORDERED";
    private static final String SLOW_ORDERED_ACTION = "dev.acos.fixtures.taskstart.SLOW_ORDERED";

    private String name;
    private BroadcastReceiver orderedHigh;
    private BroadcastReceiver orderedLow;
    private BroadcastReceiver slowOrdered;

    private void report(String callback) {
        Log.i(TAG, name + " " + callback);
    }

    private void show(String line) {
        ((TextView) findViewById(R.id.status)).setText(line);
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        String type = getClass().getSimpleName().replace("Activity", "");
        name = type + INSTANCES.merge(type, 1, Integer::sum);
        if (firstTask == -1) {
            firstTask = getTaskId();
        }
        report("onCreate");
        setContentView(R.layout.probe);
        registerOrderedReceivers();
        ((TextView) findViewById(R.id.title)).setText(
                name + (getTaskId() == firstTask ? " first-task" : " other-task"));
        show("created");
        int newTask = Intent.FLAG_ACTIVITY_NEW_TASK;
        int clearTop = Intent.FLAG_ACTIVITY_CLEAR_TOP;
        start(R.id.second, SecondActivity.class, 0);
        findViewById(R.id.second_result).setOnClickListener(view ->
                startActivityForResult(new Intent(this, SecondActivity.class), 5));
        start(R.id.third, ThirdActivity.class, 0);
        start(R.id.other, OtherAffinityActivity.class, newTask);
        start(R.id.main_clear_top, MainActivity.class, clearTop);
        start(R.id.main_clear_single, MainActivity.class,
                clearTop | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        start(R.id.main_new_task, MainActivity.class, newTask);
        findViewById(R.id.main_launcher).setOnClickListener(view -> startActivity(
                new Intent(Intent.ACTION_MAIN)
                        .addCategory(Intent.CATEGORY_LAUNCHER)
                        .setClass(this, MainActivity.class)
                        .setFlags(newTask)));
        findViewById(R.id.main_data).setOnClickListener(view -> startActivity(
                new Intent(this, MainActivity.class)
                        .setData(Uri.parse("probe://data"))
                        .setFlags(newTask)));
        start(R.id.second_new_task, SecondActivity.class, newTask);
        start(R.id.top_new_task, TopActivity.class, newTask);
        start(R.id.single_task, SingleTaskActivity.class, 0);
        start(R.id.single_instance, SingleInstanceActivity.class, 0);
        findViewById(R.id.pi_second).setOnClickListener(view -> send(activity(0), 0));
        findViewById(R.id.pi_cancelled).setOnClickListener(view -> {
            PendingIntent sender = activity(0);
            sender.cancel();
            send(sender, 0);
        });
        findViewById(R.id.pi_one_shot).setOnClickListener(view -> {
            PendingIntent sender = PendingIntent.getService(this, 2, service("one-shot"),
                    PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_ONE_SHOT);
            send(sender, 0);
            send(sender, 0);
        });
        findViewById(R.id.pi_broadcast).setOnClickListener(view -> {
            try {
                PendingIntent.getBroadcast(this, 3,
                        new Intent(this, ProbeReceiver.class).setAction("ping"),
                        PendingIntent.FLAG_IMMUTABLE).send();
            } catch (PendingIntent.CanceledException e) {
                report("canceled");
            }
        });
        findViewById(R.id.pi_service).setOnClickListener(view -> send(
                PendingIntent.getService(this, 4, service("work"), PendingIntent.FLAG_IMMUTABLE),
                9));
        findViewById(R.id.pi_many).setOnClickListener(view -> createManySenders());
        findViewById(R.id.pi_result).setOnClickListener(view -> sendPendingResult(100, false));
        findViewById(R.id.pi_result_cancel).setOnClickListener(view -> sendPendingResult(101, true));
        findViewById(R.id.pi_ordered).setOnClickListener(view -> sendOrderedBroadcast());
        findViewById(R.id.pi_ordered_twice).setOnClickListener(view -> sendSlowOrderedBroadcasts());
        findViewById(R.id.unordered_finish).setOnClickListener(view -> sendUnorderedThenOrdered());
        findViewById(R.id.close).setOnClickListener(view -> finish());
    }

    private void registerOrderedReceivers() {
        orderedHigh = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                Log.i(TAG, "ordered-high code=" + getResultCode());
                setResultCode(42);
                setResultData("from-high");
                Bundle extras = new Bundle();
                extras.putString("stage", "high");
                setResultExtras(extras);
            }
        };
        IntentFilter highFilter = new IntentFilter(ORDERED_ACTION);
        highFilter.setPriority(10);
        registerReceiver(orderedHigh, highFilter, Context.RECEIVER_EXPORTED);
        orderedLow = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                Bundle extras = getResultExtras(false);
                String stage = extras == null ? "null" : extras.getString("stage");
                Log.i(TAG, "ordered-low code=" + getResultCode() + " data=" + getResultData()
                        + " stage=" + stage);
                setResultCode(43);
                setResultData("from-low");
                Bundle next = new Bundle();
                next.putString("stage", "done");
                setResultExtras(next);
            }
        };
        IntentFilter lowFilter = new IntentFilter(ORDERED_ACTION);
        lowFilter.setPriority(0);
        registerReceiver(orderedLow, lowFilter, Context.RECEIVER_EXPORTED);
        slowOrdered = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                String which = intent.getStringExtra("which");
                Log.i(TAG, "slow-receive " + which + " code=" + getResultCode());
                if ("one".equals(which)) {
                    final PendingResult pending = goAsync();
                    new Handler(Looper.getMainLooper()).postDelayed(() -> {
                        Log.i(TAG, "slow-finish one");
                        pending.setResultCode(111);
                        pending.setResultData("slow");
                        pending.finish();
                    }, 800);
                } else {
                    setResultCode(222);
                    setResultData("fast");
                }
            }
        };
        registerReceiver(slowOrdered, new IntentFilter(SLOW_ORDERED_ACTION),
                Context.RECEIVER_EXPORTED);
    }

    private BroadcastReceiver slowResultReceiver(String which) {
        return new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                Log.i(TAG, "slow-result " + which + " code=" + getResultCode()
                        + " data=" + getResultData());
            }
        };
    }

    private void sendSlowOrderedBroadcasts() {
        Intent first = new Intent(SLOW_ORDERED_ACTION)
                .setPackage(getPackageName())
                .putExtra("which", "one");
        sendOrderedBroadcast(first, null, slowResultReceiver("one"), null, 1, null, null);
        Intent second = new Intent(SLOW_ORDERED_ACTION)
                .setPackage(getPackageName())
                .putExtra("which", "two");
        sendOrderedBroadcast(second, null, slowResultReceiver("two"), null, 2, null, null);
        Log.i(TAG, "slow-sent both");
    }

    /** Two unordered broadcasts to a manifest receiver, then one ordered broadcast. */
    private void sendUnorderedThenOrdered() {
        for (String which : new String[] {"a", "b"}) {
            sendBroadcast(new Intent(this, AsyncReceiver.class).putExtra("which", which));
        }
        Intent ordered = new Intent(SLOW_ORDERED_ACTION)
                .setPackage(getPackageName())
                .putExtra("which", "one");
        sendOrderedBroadcast(ordered, null, slowResultReceiver("one"), null, 1, null, null);
        Log.i(TAG, "unordered-sent");
    }

    private PendingIntent manyActivity(int requestCode) {
        return PendingIntent.getActivity(this, requestCode,
                new Intent(this, SecondActivity.class),
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    private PendingIntent manyBroadcast(int requestCode) {
        return PendingIntent.getBroadcast(this, requestCode,
                new Intent("dev.acos.fixtures.taskstart.MANY").setPackage(getPackageName()),
                PendingIntent.FLAG_IMMUTABLE);
    }

    private PendingIntent manyService(int requestCode) {
        return PendingIntent.getService(this, requestCode,
                service("many-" + requestCode), PendingIntent.FLAG_IMMUTABLE);
    }

    private void createManySenders() {
        LIVE_SENDERS.clear();
        LIVE_NOTIFICATIONS.clear();
        int count = 0;
        for (int i = 0; i < 200; i++) {
            PendingIntent sender;
            if (i < 50) {
                sender = manyActivity(1000 + i);
            } else if (i < 100) {
                sender = manyBroadcast(1000 + i);
            } else if (i < 150) {
                sender = manyService(1000 + i);
            } else {
                int pair = i - 150;
                if (pair % 2 == 0) {
                    PendingIntent content = manyActivity(5000 + pair);
                    LIVE_SENDERS.add(content);
                    count++;
                    if (pair + 1 < 50) {
                        int actionRequest = 5000 + pair + 1;
                        PendingIntent action = manyService(actionRequest);
                        LIVE_SENDERS.add(action);
                        count++;
                        Notification notification = new Notification.Builder(this, "probe")
                                .setSmallIcon(android.R.drawable.ic_dialog_info)
                                .setContentTitle("many-" + pair)
                                .setContentIntent(content)
                                .addAction(new Notification.Action.Builder(
                                        android.R.drawable.ic_dialog_info, "go", action).build())
                                .build();
                        LIVE_NOTIFICATIONS.add(notification);
                    }
                }
                continue;
            }
            if (sender != null) {
                LIVE_SENDERS.add(sender);
                count++;
            }
        }
        show("many=" + count);
    }

    private void sendPendingResult(int requestCode, boolean cancel) {
        PendingIntent sender = createPendingResult(requestCode,
                new Intent().putExtra("result", "ok"), PendingIntent.FLAG_IMMUTABLE);
        if (sender == null) {
            report("result null");
            show("result null");
            return;
        }
        if (cancel) {
            sender.cancel();
        }
        try {
            sender.send(cancel ? Activity.RESULT_CANCELED : Activity.RESULT_OK);
            report("result sent");
            if (!cancel) {
                show("result sent");
            }
        } catch (PendingIntent.CanceledException e) {
            report("result canceled");
            show("result canceled");
        }
    }

    private void sendOrderedBroadcast() {
        PendingIntent sender = PendingIntent.getBroadcast(this, 77,
                new Intent(ORDERED_ACTION).setPackage(getPackageName()),
                PendingIntent.FLAG_IMMUTABLE);
        try {
            sender.send(this, 5, null, (pending, intent, resultCode, resultData, resultExtras) -> {
                String stage = resultExtras == null ? "null" : resultExtras.getString("stage");
                Log.i(TAG, "ordered-finished code=" + resultCode + " data=" + resultData
                        + " stage=" + stage);
            }, null);
            Log.i(TAG, "ordered-sent");
        } catch (PendingIntent.CanceledException e) {
            report("ordered canceled");
            show("ordered canceled");
        }
    }

    private void start(int button, Class<?> target, int flags) {
        findViewById(button).setOnClickListener(view ->
                startActivity(new Intent(this, target).setFlags(flags)));
    }

    private PendingIntent activity(int requestCode) {
        return PendingIntent.getActivity(this, requestCode,
                new Intent(this, SecondActivity.class), PendingIntent.FLAG_IMMUTABLE);
    }

    private Intent service(String action) {
        return new Intent(this, ProbeService.class).setAction(action);
    }

    private void send(PendingIntent sender, int code) {
        try {
            sender.send(code, (intent, unused, resultCode, data, extras) -> {
                report("onSendFinished " + resultCode);
            }, null);
            report("sent");
        } catch (PendingIntent.CanceledException e) {
            report("canceled");
            show("canceled");
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        report("onNewIntent");
        show("new intent");
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        String extra = data != null && data.hasExtra("result")
                ? " result=" + data.getStringExtra("result") : "";
        report("onActivityResult " + requestCode + " " + resultCode + extra);
    }

    @Override
    protected void onRestart() {
        super.onRestart();
        report("onRestart");
    }

    @Override
    protected void onStart() {
        super.onStart();
        report("onStart");
    }

    @Override
    protected void onResume() {
        super.onResume();
        report("onResume");
    }

    @Override
    protected void onPause() {
        super.onPause();
        report("onPause");
    }

    @Override
    protected void onStop() {
        super.onStop();
        report("onStop");
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        report("onDestroy");
        if (orderedHigh != null) {
            unregisterReceiver(orderedHigh);
            orderedHigh = null;
        }
        if (orderedLow != null) {
            unregisterReceiver(orderedLow);
            orderedLow = null;
        }
        if (slowOrdered != null) {
            unregisterReceiver(slowOrdered);
            slowOrdered = null;
        }
    }
}
