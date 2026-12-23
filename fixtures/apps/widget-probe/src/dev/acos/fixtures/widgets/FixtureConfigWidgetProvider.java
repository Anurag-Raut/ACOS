package dev.acos.fixtures.widgets;

import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProvider;
import android.content.Context;
import android.util.Log;
import android.widget.RemoteViews;

/**
 * Fixture provider declaring a configure activity.
 */
public class FixtureConfigWidgetProvider extends AppWidgetProvider {
    private static final String TAG = "AcosWidgetFixture";

    @Override
    public void onUpdate(Context context, AppWidgetManager manager, int[] appWidgetIds) {
        if (appWidgetIds == null) {
            return;
        }
        for (int id : appWidgetIds) {
            RemoteViews views = new RemoteViews(context.getPackageName(), R.layout.widget_layout);
            views.setTextViewText(R.id.widget_text, "Config Widget " + id);
            manager.updateAppWidget(id, views);
            Log.i(TAG, "ACOSPROBE config provider update id=" + id);
        }
    }
}
