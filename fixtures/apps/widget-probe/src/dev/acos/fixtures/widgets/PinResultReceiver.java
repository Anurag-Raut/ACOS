package dev.acos.fixtures.widgets;

import android.appwidget.AppWidgetManager;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.util.Log;

/**
 * Receives the requestPinAppWidget success callback with its fill-in id.
 */
public class PinResultReceiver extends BroadcastReceiver {
    private static final String TAG = "AcosWidgetFixture";

    @Override
    public void onReceive(Context context, Intent intent) {
        int widgetId = intent.getIntExtra(AppWidgetManager.EXTRA_APPWIDGET_ID, -1);
        Log.i(TAG, "ACOSPROBE pin callback id=" + widgetId + " action=" + intent.getAction());
    }
}
