package dev.acos.fixtures.emuconfigprobe;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.graphics.Insets;
import android.graphics.Rect;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.DisplayMetrics;
import android.util.Log;
import android.view.View;
import android.view.ViewConfiguration;
import android.view.WindowInsets;
import android.view.WindowManager;
import android.view.WindowMetrics;
import android.widget.Button;
import android.widget.TextView;

import java.util.ArrayList;
import java.util.List;

public class MainActivity extends Activity {
    private static final String TAG = "AcosEmuConfig";
    private static final String ACTION_DISPLAY_BOUNDS =
            "dev.acos.fixtures.emuconfigprobe.DISPLAY_BOUNDS";

    private TextView label;
    private boolean boundsMode = false;
    private boolean handlerMode = false;
    private int configChanges = 0;
    private int localeBroadcasts = 0;
    private int createCount = 0;
    private int resumeCount = 0;
    private int duplicateResumes = 0;
    private boolean resumed = false;
    private final List<String> pendingU3 = new ArrayList<>();
    private boolean u3InsetsListener = false;
    private String u3Bars = null;
    private boolean u3ZeroBarsPending = false;
    private int u3ZeroBarsRetries = 0;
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

    private String configBounds() {
        Configuration cfg = getResources().getConfiguration();
        try {
            java.lang.reflect.Field f = Configuration.class.getDeclaredField("windowConfiguration");
            f.setAccessible(true);
            Object wc = f.get(cfg);
            if (wc != null) {
                return rectText((Rect) wc.getClass().getMethod("getBounds").invoke(wc));
            }
            return "null";
        } catch (Throwable t) {
            Log.e(TAG, "windowConfiguration read failed", t);
            return "err";
        }
    }

    private String windowBounds() {
        try {
            WindowMetrics metrics = getWindowManager().getCurrentWindowMetrics();
            return rectText(metrics.getBounds());
        } catch (Throwable t) {
            return "err";
        }
    }

    private String windowBars() {
        try {
            WindowMetrics metrics = getWindowManager().getCurrentWindowMetrics();
            Insets bars = metrics.getWindowInsets()
                    .getInsets(WindowInsets.Type.systemBars());
            return bars.left + "," + bars.top + "," + bars.right + "," + bars.bottom;
        } catch (Throwable t) {
            try {
                WindowInsets root = getWindow().getDecorView().getRootWindowInsets();
                if (root != null) {
                    Insets bars = root.getInsets(WindowInsets.Type.systemBars());
                    return bars.left + "," + bars.top + "," + bars.right + "," + bars.bottom;
                }
            } catch (Throwable ignored) {
            }
            return "err";
        }
    }

    /** Current insets after the next layout has dispatched them to this window. */
    private String settledBars() {
        try {
            WindowInsets root = getWindow().getDecorView().getRootWindowInsets();
            if (root != null) {
                Insets bars = root.getInsets(WindowInsets.Type.systemBars());
                return bars.left + "," + bars.top + "," + bars.right + "," + bars.bottom;
            }
        } catch (Throwable ignored) {
        }
        return windowBars();
    }

    private String u3Prefix(String event) {
        Configuration cfg = getResources().getConfiguration();
        String ori = cfg.orientation == Configuration.ORIENTATION_LANDSCAPE ? "land" : "port";
        return "u3 main event=" + event + " create=" + createCount
                + " resume=" + resumeCount
                + " dup=" + duplicateResumes
                + " cb=" + configChanges
                + " ori=" + ori
                + " bounds=" + configBounds()
                + " win=" + windowBounds();
    }

    private void installU3InsetsListener() {
        if (u3InsetsListener) return;
        u3InsetsListener = true;
        getWindow().getDecorView().setOnApplyWindowInsetsListener(
                new View.OnApplyWindowInsetsListener() {
                    @Override
                    public WindowInsets onApplyWindowInsets(View v, WindowInsets insets) {
                        Insets bars = insets.getInsets(WindowInsets.Type.systemBars());
                        u3Bars = bars.left + "," + bars.top + "," + bars.right + "," + bars.bottom;
                        if (!pendingU3.isEmpty()) {
                            // The first layout after an in-place rotation can
                            // carry an all-zero stale InsetsState; wait for the
                            // next traversal to deliver the current bars.
                            if ("0,0,0,0".equals(u3Bars) && u3ZeroBarsRetries < 5) {
                                if (!u3ZeroBarsPending) {
                                    u3ZeroBarsPending = true;
                                    getWindow().getDecorView().postDelayed(new Runnable() {
                                        @Override
                                        public void run() {
                                            u3ZeroBarsPending = false;
                                            if (!pendingU3.isEmpty()) {
                                                u3ZeroBarsRetries++;
                                                getWindow().getDecorView().requestLayout();
                                            }
                                        }
                                    }, 16L);
                                }
                                return insets;
                            }
                            u3ZeroBarsRetries = 0;
                            flushPendingU3();
                        }
                        return insets;
                    }
                });
    }

    private void flushPendingU3() {
        if (pendingU3.isEmpty()) return;
        String bars = u3Bars != null ? u3Bars : settledBars();
        String last = null;
        for (String prefix : pendingU3) {
            String line = prefix + " bars=" + bars;
            Log.i(TAG, line);
            last = line;
        }
        pendingU3.clear();
        u3ZeroBarsRetries = 0;
        if (label != null && last != null) {
            label.setText(last);
        }
    }

    /** Queue a lifecycle event until layout/insets for the new configuration are current. */
    private void u3LogSettled(String event) {
        if (pendingU3.isEmpty()) {
            u3ZeroBarsRetries = 0;
        }
        pendingU3.add(u3Prefix(event));
        installU3InsetsListener();
        getWindow().getDecorView().requestLayout();
    }

    private void u3Log(String event) {
        flushPendingU3();
        String line = u3Prefix(event) + " bars=" + settledBars();
        Log.i(TAG, line);
        if (label != null) {
            label.setText(line);
        }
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
        createCount++;
        setContentView(R.layout.main);
        label = (TextView) findViewById(R.id.label);
        installU3InsetsListener();
        Intent intent = getIntent();
        boundsMode = intent != null && ACTION_DISPLAY_BOUNDS.equals(intent.getAction());
        handlerMode = !boundsMode && intent != null
                && "handler".equals(intent.getStringExtra("u3"));
        registerReceiver(localeReceiver, new IntentFilter(Intent.ACTION_LOCALE_CHANGED),
                Context.RECEIVER_EXPORTED);
        if (handlerMode) {
            ((Button) findViewById(R.id.noop)).setOnClickListener(new View.OnClickListener() {
                @Override
                public void onClick(View v) {
                    Log.i(TAG, "u3 main tap=noop");
                    u3Log("noop-request");
                    setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE);
                    new Handler(Looper.getMainLooper()).postDelayed(new Runnable() {
                        @Override
                        public void run() {
                            u3Log("noop-check");
                        }
                    }, 500L);
                }
            });
            ((Button) findViewById(R.id.start_second)).setOnClickListener(new View.OnClickListener() {
                @Override
                public void onClick(View v) {
                    Log.i(TAG, "u3 main tap=start-second");
                    u3Log("start-second");
                    finish();
                    startActivity(new Intent(MainActivity.this, RelaunchActivity.class));
                }
            });
            u3LogSettled("create");
            if (savedInstanceState == null) {
                Log.i(TAG, "u3 main request-landscape from=create");
                setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE);
            }
        } else {
            applyState("create");
        }
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        configChanges++;
        if (handlerMode) {
            u3LogSettled("config");
        } else {
            applyState("config");
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (resumed) {
            duplicateResumes++;
        }
        resumed = true;
        resumeCount++;
        if (handlerMode) {
            u3LogSettled("resume");
        }
    }

    @Override
    protected void onPause() {
        super.onPause();
        resumed = false;
        if (handlerMode) {
            u3Log("pause");
        }
    }

    @Override
    protected void onStop() {
        super.onStop();
        if (handlerMode) {
            u3Log("stop");
        }
    }

    @Override
    protected void onDestroy() {
        try {
            unregisterReceiver(localeReceiver);
        } catch (IllegalArgumentException ignored) {
        }
        super.onDestroy();
        if (handlerMode) {
            u3Log("destroy");
        } else {
            Log.i(TAG, "destroy");
        }
    }
}
