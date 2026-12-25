package com.acos.launcher;

import android.app.Activity;
import android.appwidget.AppWidgetHost;
import android.appwidget.AppWidgetHostView;
import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProviderInfo;
import android.content.Intent;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.widget.LinearLayout;
import java.util.Arrays;

/**
 * Hosts home screen widget views with the stock {@link AppWidgetHost}.
 */
public class WidgetHostActivity extends Activity {
    private static final String TAG = "AcosWidgetHost";
    private static final int HOST_ID = 0;

    private static final long POLL_MS = 200L;

    private AppWidgetHost host;
    private LinearLayout container;
    private int[] shownIds;
    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Runnable poll = new Runnable() {
        @Override
        public void run() {
            if (host == null) {
                return;
            }
            int[] ids = host.getAppWidgetIds();
            if (!Arrays.equals(shownIds, ids)) {
                refreshWidgets();
            }
            handler.postDelayed(this, POLL_MS);
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.widget_host);
        container = (LinearLayout) findViewById(R.id.widget_host_container);
        host = new AppWidgetHost(this, HOST_ID);
    }

    @Override
    protected void onStart() {
        super.onStart();
        refreshWidgets();
        handler.postDelayed(poll, POLL_MS);
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        refreshWidgets();
    }

    @Override
    protected void onStop() {
        handler.removeCallbacks(poll);
        super.onStop();
    }

    @Override
    protected void onDestroy() {
        handler.removeCallbacks(poll);
        if (host != null) {
            host.stopListening();
        }
        super.onDestroy();
    }

    private void refreshWidgets() {
        host.startListening();
        int[] ids = host.getAppWidgetIds();
        shownIds = ids == null ? new int[0] : ids.clone();
        AppWidgetManager manager = AppWidgetManager.getInstance(this);
        StringBuilder summary = new StringBuilder();
        container.removeAllViews();
        if (ids != null) {
            for (int id : ids) {
                AppWidgetProviderInfo info = manager.getAppWidgetInfo(id);
                summary.append(id).append(info == null ? ":missing" : ":ok").append(',');
                if (info == null) {
                    continue;
                }
                AppWidgetHostView view = host.createView(this, id, info);
                container.addView(view, new LinearLayout.LayoutParams(
                        LinearLayout.LayoutParams.MATCH_PARENT,
                        LinearLayout.LayoutParams.WRAP_CONTENT));
            }
        }
        host.startListening();
        Log.i(TAG, "ACOSPROBE widget_host ids=" + summary);
    }
}
