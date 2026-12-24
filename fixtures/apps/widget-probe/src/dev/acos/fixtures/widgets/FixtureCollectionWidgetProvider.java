package dev.acos.fixtures.widgets;

import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProvider;
import android.content.Context;
import android.content.Intent;
import android.util.Log;
import android.widget.RemoteViews;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Fixture provider whose remote adapter is a RemoteViewsService.
 */
public class FixtureCollectionWidgetProvider extends AppWidgetProvider {
    private static final String TAG = "AcosWidgetFixture";
    private static final AtomicInteger REFRESH = new AtomicInteger();

    @Override
    public void onUpdate(Context context, AppWidgetManager manager, int[] appWidgetIds) {
        if (appWidgetIds == null) {
            return;
        }
        for (int id : appWidgetIds) {
            RemoteViews views = new RemoteViews(
                    context.getPackageName(), R.layout.widget_collection_layout);
            views.setTextViewText(R.id.widget_collection_title, "Collection Widget " + id);
            Intent serviceIntent = new Intent(context, FixtureCollectionService.class);
            serviceIntent.putExtra(AppWidgetManager.EXTRA_APPWIDGET_ID, id);
            views.setRemoteAdapter(R.id.widget_list, serviceIntent);
            manager.updateAppWidget(id, views);
            Log.i(TAG, "ACOSPROBE collection update id=" + id
                    + " refresh=" + REFRESH.incrementAndGet());
        }
    }
}
