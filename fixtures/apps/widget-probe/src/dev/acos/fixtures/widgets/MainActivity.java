package dev.acos.fixtures.widgets;

import android.app.Activity;
import android.app.PendingIntent;
import android.appwidget.AppWidgetHost;
import android.appwidget.AppWidgetManager;
import android.content.ComponentName;
import android.content.Intent;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

/**
 * Launches the fixture process, shows whether a widget tap reached it, and
 * offers configure and pin buttons backed by the framework APIs.
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosWidgetFixture";
    private static final int REQUEST_CONFIGURE = 41;

    private TextView status;
    private boolean pinRequested;
    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Runnable pinPoll = new Runnable() {
        @Override
        public void run() {
            if (pinRequested) {
                return;
            }
            if (AppWidgetManager.getInstance(MainActivity.this)
                    .isRequestPinAppWidgetSupported()) {
                requestPin();
            }
            if (!pinRequested) {
                handler.postDelayed(this, 200L);
            }
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        status = (TextView) findViewById(R.id.widget_status);
        showIntent(getIntent());
        if (getIntent().getBooleanExtra("auto_pin_when_host_ready", false)) {
            handler.post(pinPoll);
        }
        Button configureButton = (Button) findViewById(R.id.configure_button);
        configureButton.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View view) {
                startConfigure();
            }
        });
        Button pinButton = (Button) findViewById(R.id.pin_button);
        pinButton.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View view) {
                requestPin();
            }
        });
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        showIntent(intent);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQUEST_CONFIGURE) {
            int widgetId = data == null
                    ? AppWidgetManager.INVALID_APPWIDGET_ID
                    : data.getIntExtra(AppWidgetManager.EXTRA_APPWIDGET_ID,
                            AppWidgetManager.INVALID_APPWIDGET_ID);
            Log.i(TAG, "ACOSPROBE configure result code=" + resultCode + " id=" + widgetId);
            status.setText("Configure result: " + resultCode + " " + widgetId);
        }
    }

    private void startConfigure() {
        int widgetId = getIntent().getIntExtra("widget_id",
                AppWidgetManager.INVALID_APPWIDGET_ID);
        status.setText("Configure requested: " + widgetId);
        try {
            AppWidgetHost host = new AppWidgetHost(this, 77);
            host.startAppWidgetConfigureActivityForResult(
                    this, widgetId, 0, REQUEST_CONFIGURE, null);
            Log.i(TAG, "ACOSPROBE configure requested id=" + widgetId);
        } catch (RuntimeException error) {
            Log.i(TAG, "ACOSPROBE configure failed " + error);
            status.setText("Configure failed: " + error);
        }
    }

    private void requestPin() {
        Intent callback = new Intent(this, PinResultReceiver.class);
        callback.setAction("dev.acos.fixtures.widgets.PIN_CALLBACK");
        PendingIntent sender = PendingIntent.getBroadcast(
                this,
                0,
                callback,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_MUTABLE);
        AppWidgetManager manager = AppWidgetManager.getInstance(this);
        boolean requested = manager.isRequestPinAppWidgetSupported()
                && manager.requestPinAppWidget(
                        new ComponentName(this, FixtureWidgetProvider.class), null, sender);
        pinRequested = requested;
        Log.i(TAG, "ACOSPROBE pin requested=" + requested);
        status.setText("Pin requested: " + requested);
    }

    @Override
    protected void onDestroy() {
        handler.removeCallbacks(pinPoll);
        super.onDestroy();
    }

    private void showIntent(Intent intent) {
        boolean tapped = intent != null && intent.getBooleanExtra("widget_tap", false);
        if (tapped) {
            int widgetId = intent.getIntExtra("widget_id", -1);
            String text = "Widget tapped: " + widgetId;
            status.setText(text);
            Log.i(TAG, "ACOSPROBE widget tap activity id=" + widgetId);
        } else {
            status.setText(R.string.widget_ready);
            Log.i(TAG, "ACOSPROBE widget activity ready");
        }
    }
}
