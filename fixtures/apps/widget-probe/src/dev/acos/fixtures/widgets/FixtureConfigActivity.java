package dev.acos.fixtures.widgets;

import android.app.Activity;
import android.appwidget.AppWidgetManager;
import android.content.Intent;
import android.content.SharedPreferences;
import android.os.Bundle;
import android.util.Log;
import android.widget.RemoteViews;

/**
 * Fixture configure activity: records its launch and publishes configured views.
 */
public class FixtureConfigActivity extends Activity {
    private static final String TAG = "AcosWidgetFixture";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        int widgetId = getIntent().getIntExtra(AppWidgetManager.EXTRA_APPWIDGET_ID,
                AppWidgetManager.INVALID_APPWIDGET_ID);
        SharedPreferences prefs = getSharedPreferences("widget_probe", MODE_PRIVATE);
        int count = prefs.getInt("configure_count", 0) + 1;
        prefs.edit().putInt("configure_count", count).commit();
        Log.i(TAG, "ACOSPROBE configure count=" + count + " id=" + widgetId);
        if (widgetId != AppWidgetManager.INVALID_APPWIDGET_ID) {
            RemoteViews views = new RemoteViews(getPackageName(), R.layout.widget_layout);
            views.setTextViewText(R.id.widget_text, "Configured " + widgetId + " #" + count);
            AppWidgetManager.getInstance(this).updateAppWidget(widgetId, views);
        }
        Intent result = new Intent();
        result.putExtra(AppWidgetManager.EXTRA_APPWIDGET_ID, widgetId);
        setResult(RESULT_OK, result);
        finish();
    }
}
