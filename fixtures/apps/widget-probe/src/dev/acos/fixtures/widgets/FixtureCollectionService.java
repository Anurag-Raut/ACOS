package dev.acos.fixtures.widgets;

import android.appwidget.AppWidgetManager;
import android.content.Context;
import android.content.Intent;
import android.util.Log;
import android.widget.RemoteViews;
import android.widget.RemoteViewsService;

/**
 * Fixture RemoteViewsService serving three collection rows.
 */
public class FixtureCollectionService extends RemoteViewsService {
    private static final String TAG = "AcosWidgetFixture";

    @Override
    public RemoteViewsFactory onGetViewFactory(Intent intent) {
        return new FixtureCollectionFactory(getApplicationContext());
    }

    private static final class FixtureCollectionFactory implements RemoteViewsFactory {
        private final Context context;

        FixtureCollectionFactory(Context context) {
            this.context = context;
        }

        @Override
        public void onCreate() {
        }

        @Override
        public void onDataSetChanged() {
            Log.i(TAG, "ACOSPROBE collection factory data");
        }

        @Override
        public void onDestroy() {
        }

        @Override
        public int getCount() {
            return 3;
        }

        @Override
        public RemoteViews getViewAt(int position) {
            RemoteViews row = new RemoteViews(
                    context.getPackageName(), R.layout.widget_collection_item);
            row.setTextViewText(R.id.widget_item_text, "Collection Item " + position);
            return row;
        }

        @Override
        public RemoteViews getLoadingView() {
            return null;
        }

        @Override
        public int getViewTypeCount() {
            return 1;
        }

        @Override
        public long getItemId(int position) {
            return position;
        }

        @Override
        public boolean hasStableIds() {
            return true;
        }
    }
}
