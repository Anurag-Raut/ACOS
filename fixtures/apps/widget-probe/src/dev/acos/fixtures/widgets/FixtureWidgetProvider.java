package dev.acos.fixtures.widgets;

import android.app.PendingIntent;
import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProvider;
import android.content.Context;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.widget.RemoteViews;

/**
 * Fixture AppWidgetProvider covering the lifecycle broadcasts and a click PendingIntent.
 */
public class FixtureWidgetProvider extends AppWidgetProvider {
    private static final String TAG = "AcosWidgetFixture";

    @Override
    public void onEnabled(Context context) {
        super.onEnabled(context);
        Log.i(TAG, "ACOSPROBE widget enabled");
    }

    @Override
    public void onUpdate(Context context, AppWidgetManager manager, int[] appWidgetIds) {
        if (appWidgetIds == null) {
            return;
        }
        for (int id : appWidgetIds) {
            updateWidget(context, manager, id, "Fixture Widget " + id);
        }
    }

    @Override
    public void onDeleted(Context context, int[] appWidgetIds) {
        if (appWidgetIds != null) {
            for (int id : appWidgetIds) {
                Log.i(TAG, "ACOSPROBE widget deleted id=" + id);
            }
        }
        super.onDeleted(context, appWidgetIds);
    }

    @Override
    public void onDisabled(Context context) {
        super.onDisabled(context);
        Log.i(TAG, "ACOSPROBE widget disabled");
    }

    @Override
    public void onAppWidgetOptionsChanged(
            Context context, AppWidgetManager manager, int appWidgetId, Bundle newOptions) {
        int width = newOptions.getInt(AppWidgetManager.OPTION_APPWIDGET_MIN_WIDTH);
        int height = newOptions.getInt(AppWidgetManager.OPTION_APPWIDGET_MIN_HEIGHT);
        Log.i(TAG, "ACOSPROBE widget options id=" + appWidgetId + " size=" + width + "x" + height);
        updateWidget(context, manager, appWidgetId,
                "Fixture " + appWidgetId + " " + width + "x" + height);
    }

    private static void updateWidget(
            Context context, AppWidgetManager manager, int appWidgetId, String text) {
        RemoteViews views = new RemoteViews(context.getPackageName(), R.layout.widget_layout);
        views.setTextViewText(R.id.widget_text, text);
        Intent intent = new Intent(context, MainActivity.class);
        intent.setAction("dev.acos.fixtures.widgets.WIDGET_TAPPED");
        intent.putExtra("widget_tap", true);
        intent.putExtra("widget_id", appWidgetId);
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        PendingIntent pendingIntent = PendingIntent.getActivity(
                context,
                appWidgetId,
                intent,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        views.setOnClickPendingIntent(R.id.widget_text, pendingIntent);
        manager.updateAppWidget(appWidgetId, views);
        Log.i(TAG, "ACOSPROBE widget update id=" + appWidgetId + " text=" + text);
    }
}
