package dev.acos.fixtures.emuconfigprobe;

import android.app.Activity;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.graphics.Insets;
import android.graphics.Rect;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowMetrics;
import android.widget.Button;
import android.widget.TextView;

import java.util.ArrayList;
import java.util.List;

/**
 * U3 non-handler activity: declares no rotation configChanges, so a display
 * rotation relaunches it once with saved instance state restored.
 */
public class RelaunchActivity extends Activity {
    private static final String TAG = "AcosEmuConfig";
    private static final String KEY_COUNT = "count";

    // Process-wide lifecycle totals make one relaunch observable across the
    // destroyed and recreated Activity instances.
    private static int createCount = 0;
    private static int resumeCount = 0;
    private static int duplicateResumes = 0;
    private static boolean resumed = false;

    private TextView label;
    private int count = 0;
    private int pauseCount = 0;
    private int configChanges = 0;
    private boolean restored = false;
    private final List<String> pendingU3 = new ArrayList<>();
    private boolean u3InsetsListener = false;
    private String u3Bars = null;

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

    private String u3RelPrefix(String event) {
        Configuration cfg = getResources().getConfiguration();
        String ori = cfg.orientation == Configuration.ORIENTATION_LANDSCAPE ? "land" : "port";
        return "u3 rel event=" + event + " create=" + createCount
                + " resume=" + resumeCount
                + " dup=" + duplicateResumes
                + " cfg=" + configChanges
                + " restored=" + restored
                + " state=" + count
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
                        flushPendingU3();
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
        if (label != null && last != null) {
            label.setText(last);
        }
    }

    /** Queue a lifecycle event until layout/insets for the new configuration are current. */
    private void u3LogSettled(String event) {
        pendingU3.add(u3RelPrefix(event));
        installU3InsetsListener();
        getWindow().getDecorView().requestLayout();
    }

    private void u3Log(String event) {
        flushPendingU3();
        String line = u3RelPrefix(event) + " bars=" + settledBars();
        Log.i(TAG, line);
        if (label != null) {
            label.setText(line);
        }
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        createCount++;
        setContentView(R.layout.relaunch);
        label = (TextView) findViewById(R.id.label);
        installU3InsetsListener();
        if (savedInstanceState != null) {
            restored = true;
            count = savedInstanceState.getInt(KEY_COUNT, 0);
            Log.i(TAG, "u3 rel event=saved-state state=" + count);
        }
        ((Button) findViewById(R.id.inc)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                count++;
                u3Log("inc");
            }
        });
        ((Button) findViewById(R.id.request_portrait)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                u3Log("request-portrait");
                setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_PORTRAIT);
            }
        });
        u3LogSettled("create");
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        configChanges++;
        u3LogSettled("config");
    }

    @Override
    protected void onSaveInstanceState(Bundle outState) {
        super.onSaveInstanceState(outState);
        outState.putInt(KEY_COUNT, count);
        Log.i(TAG, "u3 rel event=save state=" + count);
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (resumed) {
            duplicateResumes++;
        }
        resumed = true;
        resumeCount++;
        u3LogSettled("resume");
    }

    @Override
    protected void onPause() {
        super.onPause();
        resumed = false;
        pauseCount++;
        Log.i(TAG, "u3 rel event=pause state=" + count + " pause=" + pauseCount);
    }

    @Override
    protected void onStop() {
        super.onStop();
        Log.i(TAG, "u3 rel event=stop state=" + count);
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        Log.i(TAG, "u3 rel event=destroy state=" + count);
    }
}
