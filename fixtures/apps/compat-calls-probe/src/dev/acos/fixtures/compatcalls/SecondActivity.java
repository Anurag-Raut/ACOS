package dev.acos.fixtures.compatcalls;

import android.app.Activity;
import android.app.ActivityManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.widget.TextView;

import java.util.List;

public class SecondActivity extends Activity {
    private static final String TAG = "W2Probe";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        TextView v = new TextView(this);
        v.setText("second task");
        setContentView(v);
    }

    @Override
    protected void onResume() {
        super.onResume();
        Log.i(TAG, "second_task second resumed");
        new Handler(Looper.getMainLooper()).postDelayed(this::finishAndRemoveTopTask, 300);
    }

    private void finishAndRemoveTopTask() {
        try {
            ActivityManager am =
                    (ActivityManager) getSystemService(ACTIVITY_SERVICE);
            List<ActivityManager.AppTask> tasks = am.getAppTasks();
            Log.i(TAG, "second_task tasks=" + tasks.size());
            ActivityManager.AppTask top = null;
            for (ActivityManager.AppTask task : tasks) {
                ActivityManager.RecentTaskInfo info = task.getTaskInfo();
                if (info != null && info.topActivity != null
                        && SecondActivity.class.getName().equals(
                                info.topActivity.getClassName())) {
                    top = task;
                }
            }
            if (top == null) {
                Log.e(TAG, "second_task no top task");
                return;
            }
            top.finishAndRemoveTask();
            Log.i(TAG, "second_task finishAndRemoveTask called");
        } catch (Throwable t) {
            Log.e(TAG, "second_task finishAndRemoveTask FAILED " + t, t);
        }
    }
}
