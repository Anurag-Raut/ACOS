package dev.acos.fixtures.taskstart;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.util.Log;
import android.widget.TextView;

import java.util.HashMap;
import java.util.Map;

/**
 * Logs every lifecycle callback with the instance number and the task, and starts
 * the other activities with the flags, launch modes and PendingIntents under test.
 */
public abstract class ProbeActivity extends Activity {
    static final String TAG = "AcosTaskStart";

    private static final Map<String, Integer> INSTANCES = new HashMap<>();
    private static int firstTask = -1;

    private String name;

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
        findViewById(R.id.close).setOnClickListener(view -> finish());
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
        report("onActivityResult " + requestCode + " " + resultCode);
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
    }
}
