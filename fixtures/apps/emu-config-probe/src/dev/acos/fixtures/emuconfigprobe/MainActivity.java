package dev.acos.fixtures.emuconfigprobe;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.res.Configuration;
import android.graphics.Rect;
import android.os.Bundle;
import android.util.DisplayMetrics;
import android.util.Log;
import android.view.View;
import android.view.ViewConfiguration;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "AcosEmuConfig";
    private static final String ACTION_DISPLAY_BOUNDS =
            "dev.acos.fixtures.emuconfigprobe.DISPLAY_BOUNDS";

    private TextView label;
    private boolean boundsMode = false;
    private int configChanges = 0;
    private int localeBroadcasts = 0;
    private final BroadcastReceiver localeReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            localeBroadcasts++;
            Log.i(TAG, "locale_broadcast count=" + localeBroadcasts + " action=" + intent.getAction());
            applyState("broadcast");
        }
    };

    private String rectText(Rect r) {
        if (r == null) return "null";
        return r.left + "," + r.top + "," + r.right + "," + r.bottom;
    }

    private String boundsState() {
        Configuration cfg = getResources().getConfiguration();
        String ori = cfg.orientation == Configuration.ORIENTATION_LANDSCAPE ? "land" : "port";
        int cache = ViewConfiguration.get(this).getScaledMaximumDrawingCacheSize();
        String bounds = "err";
        String app = "err";
        String max = "err";
        try {
            java.lang.reflect.Field f = Configuration.class.getDeclaredField("windowConfiguration");
            f.setAccessible(true);
            Object wc = f.get(cfg);
            if (wc != null) {
                bounds = rectText((Rect) wc.getClass().getMethod("getBounds").invoke(wc));
                app = rectText((Rect) wc.getClass().getMethod("getAppBounds").invoke(wc));
                max = rectText((Rect) wc.getClass().getMethod("getMaxBounds").invoke(wc));
            } else {
                bounds = "null";
                app = "null";
                max = "null";
            }
        } catch (Throwable t) {
            Log.e(TAG, "windowConfiguration read failed", t);
        }
        return "ori=" + ori
                + " cache=" + cache
                + " bounds=" + bounds
                + " app=" + app
                + " max=" + max
                + " cb=" + configChanges;
    }

    private String state() {
        if (boundsMode) {
            return boundsState();
        }
        Configuration cfg = getResources().getConfiguration();
        DisplayMetrics dm = getResources().getDisplayMetrics();
        String tags = cfg.getLocales().isEmpty() ? "" : cfg.getLocales().toLanguageTags();
        String dir = cfg.getLayoutDirection() == View.LAYOUT_DIRECTION_RTL ? "rtl" : "ltr";
        String vdir = label.getLayoutDirection() == View.LAYOUT_DIRECTION_RTL ? "rtl" : "ltr";
        int dim = getResources().getDimensionPixelSize(R.dimen.probe_100dp);
        String ori = cfg.orientation == Configuration.ORIENTATION_LANDSCAPE ? "land" : "port";
        return "loc=" + tags
                + " res=" + getString(R.string.greeting)
                + " dir=" + dir + "/" + vdir
                + " layout=0x" + Integer.toHexString(cfg.screenLayout)
                + " dpi=" + dm.densityDpi + "/" + cfg.densityDpi
                + " density=" + String.format(java.util.Locale.ROOT, "%.2f", dm.density)
                + " dim=" + dim
                + " ori=" + ori
                + " w=" + cfg.screenWidthDp + " h=" + cfg.screenHeightDp
                + " sw=" + cfg.smallestScreenWidthDp
                + " cb=" + configChanges
                + " bc=" + localeBroadcasts;
    }

    private void applyState(String source) {
        label.setText(state());
        Log.i(TAG, source + " " + state());
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        label = (TextView) findViewById(R.id.label);
        Intent intent = getIntent();
        boundsMode = intent != null && ACTION_DISPLAY_BOUNDS.equals(intent.getAction());
        registerReceiver(localeReceiver, new IntentFilter(Intent.ACTION_LOCALE_CHANGED),
                Context.RECEIVER_EXPORTED);
        applyState("create");
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        configChanges++;
        applyState("config");
    }

    @Override
    protected void onDestroy() {
        try {
            unregisterReceiver(localeReceiver);
        } catch (IllegalArgumentException ignored) {
        }
        super.onDestroy();
        Log.i(TAG, "destroy");
    }
}
