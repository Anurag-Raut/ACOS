package dev.acos.fixtures.startflags;

import android.app.ActivityManager;
import android.content.Context;
import android.util.Log;

public class AppTaskProbeActivity extends FlagActivity {
    @Override
    protected String defaultLabel() {
        return "APP_TASK";
    }

    @Override
    protected void updateDetail() {
        // Keep the task query text set by afterCreate; the generic flag
        // detail would overwrite it on the delayed onResume refresh.
    }

    @Override
    protected void afterCreate() {
        try {
            ActivityManager am =
                    (ActivityManager) getSystemService(Context.ACTIVITY_SERVICE);
            int appCount = am.getAppTasks().size();
            int runningCount = am.getRunningTasks(16).size();
            int recentCount = am.getRecentTasks(16, 0).size();
            boolean topOwn = false;
            if (appCount > 0) {
                ActivityManager.RecentTaskInfo info = am.getAppTasks().get(0).getTaskInfo();
                topOwn = info != null && info.topActivity != null
                        && getPackageName().equals(info.topActivity.getPackageName());
            }
            Log.i(TAG, "ACOSFLAGS APP_TASK tasks appTasks=" + appCount
                    + " running=" + runningCount + " recent=" + recentCount
                    + " topOwn=" + topOwn);
            detailView.setText("appTasks=" + appCount + " running=" + runningCount
                    + " recent=" + recentCount + " topOwn=" + topOwn);
        } catch (Throwable t) {
            Log.e(TAG, "ACOSFLAGS APP_TASK failed " + t, t);
            detailView.setText("failed=" + t);
        }
    }
}
