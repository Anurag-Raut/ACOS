package dev.acos.fixtures.widgets;

import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProvider;
import android.content.Context;
import android.util.Log;
import android.widget.RemoteViews;

/**
 * Fixture provider publishing a RemoteCollectionItems adapter.
 */
public class FixtureCollectionItemsWidgetProvider extends AppWidgetProvider {
    private static final String TAG = "AcosWidgetFixture";

    @Override
    public void onUpdate(Context context, AppWidgetManager manager, int[] appWidgetIds) {
        if (appWidgetIds == null) {
            return;
        }
        for (int id : appWidgetIds) {
            RemoteViews.RemoteCollectionItems.Builder builder =
                    new RemoteViews.RemoteCollectionItems.Builder();
            builder.setHasStableIds(true);
            builder.setViewTypeCount(1);
            for (int i = 0; i < 2; i++) {
                RemoteViews item = new RemoteViews(
                        context.getPackageName(), R.layout.widget_collection_item);
                item.setTextViewText(R.id.widget_item_text, "Items Entry " + i);
                builder.addItem(i + 1, item);
            }
            RemoteViews views = new RemoteViews(
                    context.getPackageName(), R.layout.widget_collection_layout);
            views.setTextViewText(R.id.widget_collection_title, "Items Widget " + id);
            views.setRemoteAdapter(R.id.widget_list, builder.build());
            manager.updateAppWidget(id, views);
            Log.i(TAG, "ACOSPROBE items widget update id=" + id);
        }
    }
}
