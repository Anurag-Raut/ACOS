package dev.acos.fixtures.startflags;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

/**
 * Shared screen for the start-flag probe: shows the flag screen title, the
 * flags/task/instance state and a step button for multi-activity flag paths.
 * One subclass or intent label names one flag screen.
 */
public class FlagActivity extends Activity {
    public static final String TAG = "AcosFlags";
    public static final String EXTRA_LABEL = "label";
    public static final String EXTRA_STEP = "step";
    public static final String EXTRA_RESULT = "result";

    public static final int REORDER_TO_FRONT = 0x0002_0000;
    public static final int FORWARD_RESULT = 0x0200_0000;
    public static final int NO_HISTORY = 0x4000_0000;
    public static final int NEW_TASK = 0x1000_0000;
    public static final int MULTIPLE_TASK = 0x0800_0000;
    public static final int NEW_DOCUMENT = 0x0008_0000;
    public static final int RETAIN_IN_RECENTS = 0x0000_2000;

    protected TextView titleView;
    protected TextView detailView;
    protected Button stepButton;
    protected String label;
    protected int newIntents;

    protected String defaultLabel() {
        return "FLAG";
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.probe);
        titleView = (TextView) findViewById(R.id.title);
        detailView = (TextView) findViewById(R.id.detail);
        stepButton = (Button) findViewById(R.id.step);
        String extra = getIntent().getStringExtra(EXTRA_LABEL);
        label = extra == null || extra.isEmpty() ? defaultLabel() : extra;
        titleView.setText(label);
        log("onCreate");
        configureStep();
        afterCreate();
    }

    /** Hook for a probe that starts another activity as soon as it is created. */
    protected void afterCreate() {}

    @Override
    protected void onResume() {
        super.onResume();
        updateDetail();
        // The old activity's onUserLeaveHint runs around the pause/resume
        // transition; refresh the counter once the transition settled.
        new Handler(Looper.getMainLooper()).postDelayed(new Runnable() {
            @Override
            public void run() {
                updateDetail();
            }
        }, 200);
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        String extra = intent.getStringExtra(EXTRA_LABEL);
        if (extra != null && !extra.isEmpty()) {
            label = extra;
        }
        newIntents++;
        titleView.setText(label);
        configureStep();
        log("onNewIntent");
    }

    @Override
    protected void onUserLeaveHint() {
        super.onUserLeaveHint();
        log("onUserLeaveHint");
    }

    @Override
    protected void onDestroy() {
        log("onDestroy");
        super.onDestroy();
    }

    private void log(String event) {
        Intent intent = getIntent();
        String data = intent.getDataString();
        String line = "ACOSFLAGS " + label + " " + event
                + " flags=0x" + Integer.toHexString(intent.getFlags())
                + " task=" + getTaskId()
                + " mainHints=" + MainActivity.userLeaveHints
                + " newIntents=" + newIntents
                + (data == null ? "" : " data=" + data);
        Log.i(TAG, line);
        updateDetail();
    }

    protected void updateDetail() {
        if (detailView == null) {
            return;
        }
        Intent intent = getIntent();
        String data = intent.getDataString();
        String result = intent.getStringExtra(EXTRA_RESULT);
        detailView.setText("flags=0x" + Integer.toHexString(intent.getFlags())
                + " task=" + getTaskId()
                + " mainHints=" + MainActivity.userLeaveHints
                + " newIntents=" + newIntents
                + (data == null ? "" : " data=" + data)
                + (result == null ? "" : " result=" + result));
    }

    private void configureStep() {
        final String step = getIntent().getStringExtra(EXTRA_STEP);
        if (step == null || step.isEmpty()) {
            stepButton.setVisibility(View.GONE);
            return;
        }
        stepButton.setVisibility(View.VISIBLE);
        stepButton.setText(step);
        stepButton.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                runStep(step);
            }
        });
    }

    protected void runStep(String step) {
        if ("reuse_doc".equals(step)) {
            Intent next = new Intent(getIntent());
            next.setClass(this, getClass());
            startActivity(next);
        } else if ("start_task_b".equals(step)) {
            Intent next = new Intent(this, TaskBActivity.class);
            next.putExtra(EXTRA_LABEL, "TASK_B");
            next.putExtra(EXTRA_STEP, "reuse_task_a");
            next.addFlags(NEW_TASK | MULTIPLE_TASK);
            startActivity(next);
        } else if ("reuse_task_a".equals(step)) {
            Intent next = new Intent(this, TaskAActivity.class);
            next.putExtra(EXTRA_LABEL, "TASK_A");
            next.putExtra(EXTRA_STEP, "start_task_b");
            // AOSP finds the task of TASK_A by its root, brings it forward
            // (BROUGHT_TO_FRONT) and delivers a new intent: CLEAR_TOP keeps a
            // singleTop target.
            next.addFlags(NEW_TASK | 0x0400_0000);
            startActivity(next);
        } else if ("start_reorder_b".equals(step)) {
            Intent next = new Intent(this, ReorderBActivity.class);
            next.putExtra(EXTRA_LABEL, "REORDER_B");
            next.putExtra(EXTRA_STEP, "reorder_a");
            startActivity(next);
        } else if ("reorder_a".equals(step)) {
            Intent next = new Intent(this, ReorderAActivity.class);
            next.putExtra(EXTRA_LABEL, "REORDER_A");
            next.putExtra(EXTRA_STEP, "start_reorder_b");
            next.addFlags(REORDER_TO_FRONT);
            startActivity(next);
        } else if ("start_child".equals(step)) {
            Intent next = new Intent(this, FlagActivity.class);
            next.putExtra(EXTRA_LABEL, "AFTER_" + label);
            startActivity(next);
        } else if ("finish_result".equals(step)) {
            setResult(RESULT_OK, new Intent().setData(Uri.parse("forwarded")));
            finish();
        } else if ("finish_self".equals(step)) {
            finish();
        }
    }
}
