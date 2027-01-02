package dev.acos.fixtures.pip;

import android.app.Activity;
import android.app.PendingIntent;
import android.app.PictureInPictureParams;
import android.app.RemoteAction;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.graphics.Rect;
import android.graphics.drawable.Icon;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.util.Rational;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;
import java.util.ArrayList;
import java.util.List;

/**
 * Picture-in-picture lifecycle fixture. Plain framework APIs only.
 *
 * Buttons set stock PictureInPictureParams or enter PiP directly; the state
 * views show isInPictureInPictureMode(), the callback count and the requested
 * params. All observables are logged under tag "AcosPip".
 *
 * The long extra "reaction_delay_ms" delays the reaction to a remote action; a
 * negative value means that the app never reacts.
 */
public class PipActivity extends Activity {
    private static final String TAG = "AcosPip";
    private static final String ACTION_PAUSE = "dev.acos.fixtures.pip.ACTION_PAUSE";
    private static final String ACTION_DISABLED = "dev.acos.fixtures.pip.ACTION_DISABLED";
    private static final String ACTION_CLOSE = "dev.acos.fixtures.pip.ACTION_CLOSE";

    private TextView stateView;
    private TextView paramsView;
    private int pipCallbacks = 0;
    private boolean lastPip = false;
    private boolean enterOnLeave = false;
    private boolean autoEnter = false;
    private boolean seamless = true;
    private int actionCount = 0;
    private boolean hint = false;
    private String ratioText = "none";
    private String lastError = "none";
    private int actionsFired = 0;

    private final BroadcastReceiver actionReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, final Intent intent) {
            final String action = intent.getAction();
            long delayMs = getIntent().getLongExtra("reaction_delay_ms", 0);
            if (delayMs == 0) {
                react(action);
            } else if (delayMs > 0) {
                new Handler(Looper.getMainLooper()).postDelayed(new Runnable() {
                    @Override
                    public void run() {
                        react(action);
                    }
                }, delayMs);
            }
        }
    };

    private void react(String action) {
        actionsFired++;
        Log.i(TAG, "actionFired action=" + action + " count=" + actionsFired);
        updateState();
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.pip);
        stateView = (TextView) findViewById(R.id.pip_state);
        paramsView = (TextView) findViewById(R.id.pip_params);
        updateState();
        updateParams();

        IntentFilter filter = new IntentFilter();
        filter.addAction(ACTION_PAUSE);
        filter.addAction(ACTION_DISABLED);
        filter.addAction(ACTION_CLOSE);
        registerReceiver(actionReceiver, filter, Context.RECEIVER_NOT_EXPORTED);

        ((Button) findViewById(R.id.btn_params)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                setParams(true);
            }
        });
        ((Button) findViewById(R.id.btn_bad_ratio)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                try {
                    PictureInPictureParams params = new PictureInPictureParams.Builder()
                            .setAspectRatio(new Rational(20, 1))
                            .build();
                    setPictureInPictureParams(params);
                    lastError = "none";
                    Log.i(TAG, "badRatio=none");
                } catch (Throwable t) {
                    lastError = t.getClass().getSimpleName();
                    Log.i(TAG, "badRatio=" + lastError);
                }
                updateParams();
            }
        });
        ((Button) findViewById(R.id.btn_auto)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                autoEnter = true;
                seamless = true;
                actionCount = 0;
                hint = false;
                ratioText = "16:9";
                try {
                    PictureInPictureParams params = new PictureInPictureParams.Builder()
                            .setAspectRatio(new Rational(16, 9))
                            .setAutoEnterEnabled(true)
                            .setSeamlessResizeEnabled(true)
                            .build();
                    setPictureInPictureParams(params);
                    lastError = "none";
                    Log.i(TAG, "params auto=true ratio=16:9");
                } catch (Throwable t) {
                    lastError = t.getClass().getSimpleName();
                    Log.i(TAG, "paramsAuto error=" + lastError);
                }
                updateParams();
            }
        });
        ((Button) findViewById(R.id.btn_leave)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                enterOnLeave = true;
                autoEnter = false;
                seamless = true;
                actionCount = 0;
                hint = false;
                ratioText = "16:9";
                try {
                    PictureInPictureParams params = new PictureInPictureParams.Builder()
                            .setAspectRatio(new Rational(16, 9))
                            .setAutoEnterEnabled(false)
                            .build();
                    setPictureInPictureParams(params);
                    lastError = "none";
                    Log.i(TAG, "leaveArmed=true auto=false");
                } catch (Throwable t) {
                    lastError = t.getClass().getSimpleName();
                    Log.i(TAG, "leaveArmed error=" + lastError);
                }
                updateParams();
            }
        });
        ((Button) findViewById(R.id.btn_enter)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                try {
                    boolean entered = enterPictureInPictureMode(
                            new PictureInPictureParams.Builder()
                                    .setAspectRatio(new Rational(16, 9))
                                    .build());
                    Log.i(TAG, "enter result=" + entered);
                } catch (Throwable t) {
                    Log.i(TAG, "enter error=" + t.getClass().getSimpleName());
                }
                updateState();
            }
        });
        ((Button) findViewById(R.id.btn_plain)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "openPlain");
                startActivity(new Intent(PipActivity.this, PlainActivity.class));
            }
        });
        ((Button) findViewById(R.id.btn_plain_task)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "openPlainTask");
                Intent intent = new Intent(PipActivity.this, PlainActivity.class);
                intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK
                        | Intent.FLAG_ACTIVITY_MULTIPLE_TASK);
                startActivity(intent);
            }
        });
    }

    private RemoteAction remoteAction(String title, String action, int requestCode,
            boolean enabled) {
        Intent intent = new Intent(action).setPackage(getPackageName());
        PendingIntent sender = PendingIntent.getBroadcast(this, requestCode, intent,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        RemoteAction remote = new RemoteAction(
                Icon.createWithResource(this, android.R.drawable.ic_media_pause),
                title,
                title + " action",
                sender);
        remote.setEnabled(enabled);
        return remote;
    }

    private void setParams(boolean full) {
        try {
            List<RemoteAction> actions = new ArrayList<RemoteAction>();
            PictureInPictureParams.Builder builder = new PictureInPictureParams.Builder()
                    .setAspectRatio(new Rational(16, 9));
            if (full) {
                actions.add(remoteAction("Pause", ACTION_PAUSE, 1, true));
                actions.add(remoteAction("Disabled", ACTION_DISABLED, 2, false));
                builder.setActions(actions)
                        .setCloseAction(remoteAction("Close", ACTION_CLOSE, 3, true))
                        .setSourceRectHint(new Rect(0, 0, 800, 1200))
                        .setAutoEnterEnabled(true)
                        .setSeamlessResizeEnabled(false);
            } else {
                builder.setAutoEnterEnabled(false);
            }
            setPictureInPictureParams(builder.build());
            ratioText = "16:9";
            autoEnter = full;
            seamless = !full;
            actionCount = actions.size();
            hint = full;
            lastError = "none";
            Log.i(TAG, "params full=" + full + " ratio=16:9 auto=" + autoEnter
                    + " seamless=" + seamless + " actions=" + actionCount + " hint=" + hint);
        } catch (Throwable t) {
            lastError = t.getClass().getSimpleName();
            Log.i(TAG, "params error=" + lastError);
        }
        updateParams();
    }

    private int windowingMode(Configuration cfg) {
        if (cfg == null) return -1;
        try {
            java.lang.reflect.Field f = Configuration.class.getDeclaredField("windowConfiguration");
            f.setAccessible(true);
            Object wc = f.get(cfg);
            if (wc == null) return -1;
            return (Integer) wc.getClass().getMethod("getWindowingMode").invoke(wc);
        } catch (Throwable t) {
            return -1;
        }
    }

    private void updateState() {
        if (stateView == null) return;
        int wmode = windowingMode(getResources().getConfiguration());
        boolean feature = getPackageManager()
                .hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE);
        stateView.setText("inPip=" + isInPictureInPictureMode()
                + " pipCb=" + pipCallbacks
                + " lastPip=" + lastPip
                + " mw=" + isInMultiWindowMode()
                + " wmode=" + wmode
                + " feature=" + feature
                + " fired=" + actionsFired);
    }

    private void updateParams() {
        if (paramsView == null) return;
        paramsView.setText("ratio=" + ratioText
                + " auto=" + autoEnter
                + " seamless=" + seamless
                + " actions=" + actionCount
                + " hint=" + hint
                + " err=" + lastError);
    }

    @Override
    public void onPictureInPictureModeChanged(boolean isInPictureInPictureMode,
            Configuration newConfig) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig);
        pipCallbacks++;
        lastPip = isInPictureInPictureMode;
        int wmode = windowingMode(newConfig);
        Log.i(TAG, "onPictureInPictureModeChanged inPip=" + isInPictureInPictureMode
                + " cb=" + pipCallbacks + " wmode=" + wmode);
        updateState();
    }

    @Override
    public void onMultiWindowModeChanged(boolean isInMultiWindowMode, Configuration newConfig) {
        super.onMultiWindowModeChanged(isInMultiWindowMode, newConfig);
        Log.i(TAG, "onMultiWindowModeChanged mw=" + isInMultiWindowMode);
        updateState();
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        Log.i(TAG, "onConfigurationChanged wmode=" + windowingMode(newConfig));
        updateState();
    }

    @Override
    protected void onUserLeaveHint() {
        super.onUserLeaveHint();
        Log.i(TAG, "onUserLeaveHint enterOnLeave=" + enterOnLeave
                + " inPip=" + isInPictureInPictureMode());
        if (enterOnLeave && !isInPictureInPictureMode()) {
            try {
                boolean entered = enterPictureInPictureMode(
                        new PictureInPictureParams.Builder()
                                .setAspectRatio(new Rational(16, 9))
                                .setAutoEnterEnabled(false)
                                .build());
                Log.i(TAG, "leaveEnter result=" + entered);
            } catch (Throwable t) {
                Log.i(TAG, "leaveEnter error=" + t.getClass().getSimpleName());
            }
            updateState();
        }
    }

    @Override
    public boolean onPictureInPictureRequested() {
        Log.i(TAG, "onPictureInPictureRequested enterOnLeave=" + enterOnLeave);
        return false;
    }

    @Override
    protected void onStart() {
        super.onStart();
        Log.i(TAG, "Pip.onStart");
        updateState();
    }

    @Override
    protected void onResume() {
        super.onResume();
        Log.i(TAG, "Pip.onResume");
        updateState();
    }

    @Override
    protected void onPause() {
        super.onPause();
        Log.i(TAG, "Pip.onPause inPip=" + isInPictureInPictureMode());
        updateState();
    }

    @Override
    protected void onStop() {
        super.onStop();
        Log.i(TAG, "Pip.onStop");
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        try {
            unregisterReceiver(actionReceiver);
        } catch (Throwable ignored) {
        }
        Log.i(TAG, "Pip.onDestroy");
    }
}
