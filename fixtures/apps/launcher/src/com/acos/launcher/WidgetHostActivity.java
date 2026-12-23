package com.acos.launcher;

import android.app.Activity;
import android.appwidget.AppWidgetHost;
import android.appwidget.AppWidgetHostView;
import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProviderInfo;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.widget.LinearLayout;

/**
 * Hosts home screen widget views with the stock {@link AppWidgetHost}.
 */
public class WidgetHostActivity extends Activity {
    private static final String TAG = "AcosWidgetHost";
    private static final int HOST_ID = 0;

    private AppWidgetHost host;
    private LinearLayout container;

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
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        refreshWidgets();
    }

    @Override
    protected void onStop() {
        if (host != null) {
            host.stopListening();
        }
        super.onStop();
    }

    private void refreshWidgets() {
        host.startListening();
        int[] ids = host.getAppWidgetIds();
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
