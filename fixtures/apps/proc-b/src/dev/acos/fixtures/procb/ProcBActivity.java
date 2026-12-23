package dev.acos.fixtures.procb;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.ComponentName;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.os.Bundle;
import android.os.IBinder;
import android.util.DisplayMetrics;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

/**
 * MPROC4 step 3c: the activity of the **second process**.
 *
 * <p>`dev.acos.fixtures.proca` starts this activity with
 * `startActivityForResult`. On a device the activity runs in
 * `dev.acos.fixtures.procb`'s process, which is created for it; here that means
 * the launcher spawned a second guest for this package. The activity reports its
 * own lifecycle (so the host can prove the window on top belongs to process B)
 * and answers with a result when the driver taps {@code Finish}:
 *
 * <pre>
 * ACOSPROBE b resumed pkg=dev.acos.fixtures.procb note=hello
 * ACOSPROBE b finish code=-1 data=from-b
 * </pre>
 *
 * <p>Every line is the app's own log; nothing is synthesised.
 */
public class ProcBActivity extends Activity {
    private static final String TAG = "AcosProcB";

    /** The note proc-a sends with the launch intent. */
    public static final String EXTRA_NOTE = "note";
    /** The string proc-a expects back in {@link #RESULT_OK}. */
    public static final String RESULT_DATA = "from-b";

    private TextView status;
    /** U2: first process pid seen by this activity class; rotation relaunch must keep it. */
    private static int sFirstPid = -1;
    /** U4: scenario mode requests landscape in onCreate and reports orientation state. */
    private boolean u4Mode;
    private int callbackCount;
    private int savedState;

    private String tokenHex() {
        try {
            java.lang.reflect.Field f = Activity.class.getDeclaredField("mToken");
            f.setAccessible(true);
            Object token = f.get(this);
            if (token instanceof IBinder) {
                return String.format(java.util.Locale.ROOT, "0x%08x",
                        System.identityHashCode(token));
            }
        } catch (Throwable ignored) {
        }
        return "0x0";
    }

    private String orientationLine(String event) {
        Configuration cfg = getResources().getConfiguration();
        boolean landscape = cfg.orientation == Configuration.ORIENTATION_LANDSCAPE;
        String requested;
        try {
            requested = String.valueOf(getRequestedOrientation());
        } catch (Throwable t) {
            requested = "EX:" + t.getClass().getSimpleName();
        }
        return "ACOSPROBE b orient event=" + event
                + " token=" + tokenHex()
                + " pid=" + android.os.Process.myPid()
                + " req=" + requested
                + " cb=" + callbackCount
                + " state=" + savedState
                + " w=" + cfg.screenWidthDp
                + " h=" + cfg.screenHeightDp
                + " pxw=" + getResources().getDisplayMetrics().widthPixels
                + " pxh=" + getResources().getDisplayMetrics().heightPixels
                + " rot=" + (landscape ? 1 : 0)
                + " ori=" + (landscape ? "land" : "port");
    }

    private void logOrientation(String event) {
        String line = orientationLine(event);
        Log.i(TAG, line);
        if (u4Mode && status != null) {
            status.setText(line);
        }
    }

    private String geometryLine() {
        Configuration cfg = getResources().getConfiguration();
        DisplayMetrics dm = getResources().getDisplayMetrics();
        int pid = android.os.Process.myPid();
        if (sFirstPid < 0) {
            sFirstPid = pid;
        }
        boolean landscape = cfg.orientation == Configuration.ORIENTATION_LANDSCAPE;
        return "geometry pid=" + pid
                + " same_pid=" + (pid == sFirstPid)
                + " w=" + cfg.screenWidthDp + " h=" + cfg.screenHeightDp
                + " pxw=" + dm.widthPixels + " pxh=" + dm.heightPixels
                + " rot=" + (landscape ? 1 : 0)
                + " ori=" + (landscape ? "land" : "port");
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Log.i(TAG, "onCreate");
        setContentView(R.layout.main);
        status = (TextView) findViewById(R.id.status);
        if (savedInstanceState != null) {
            savedState = savedInstanceState.getInt("state", 0);
            Log.i(TAG, "ACOSPROBE b restored state=" + savedState);
        }
        String requestedMode = getIntent() == null ? null : getIntent().getStringExtra("orientation");
        u4Mode = "landscape".equals(requestedMode);
        if (u4Mode && savedInstanceState == null) {
            setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE);
        }
        ((Button) findViewById(R.id.finish)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                finishWithResult();
            }
        });
        // MPROC7 step 3: `FLAG_ACTIVITY_SINGLE_TOP` to the resumed top activity.
        // The framework reuses this instance and the host delivers
        // `NewIntentItem`; `onNewIntent` runs (never a second `onCreate`).
        ((Button) findViewById(R.id.again)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Intent intent = new Intent(ProcBActivity.this, ProcBActivity.class);
                intent.putExtra(EXTRA_NOTE, "again");
                intent.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
                Log.i(TAG, "ACOSPROBE b start-again single_top=true");
                startActivity(intent);
            }
        });
        // A second activity of this process asks for a document (the picker's
        // answer has to come back to it).
        ((Button) findViewById(R.id.pick)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                startActivity(new Intent(ProcBActivity.this, ProcBPickActivity.class));
            }
        });
        ((Button) findViewById(R.id.state_inc_b)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                savedState++;
                Log.i(TAG, "ACOSPROBE b state=" + savedState);
                status.setText("B state " + savedState);
            }
        });
        ((Button) findViewById(R.id.start_a2)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Intent intent = new Intent();
                intent.setComponent(new ComponentName(
                        "dev.acos.fixtures.proca", "dev.acos.fixtures.proca.ProcAActivity2"));
                Log.i(TAG, "ACOSPROBE b start-a2");
                startActivity(intent);
            }
        });
        ((Button) findViewById(R.id.exit)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                logOrientation("exit");
                Log.i(TAG, "ACOSPROBE b deciding process exit pid=" + android.os.Process.myPid());
                android.os.Process.killProcess(android.os.Process.myPid());
                System.exit(1);
            }
        });
        String note = getIntent() == null ? null : getIntent().getStringExtra(EXTRA_NOTE);
        String line = "ACOSPROBE b created pkg=" + getPackageName()
                + " note=" + (note == null ? "none" : note)
                + " pid=" + android.os.Process.myPid();
        Log.i(TAG, line);
        status.setText("B\n" + line);
        String geometry = geometryLine();
        ((TextView) findViewById(R.id.geometry)).setText(geometry);
        Log.i(TAG, "ACOSPROBE b " + geometry);

        SharedPreferences prefs = getSharedPreferences("mproc_reset", MODE_PRIVATE);
        int visits = prefs.getInt("visits", 0) + 1;
        prefs.edit().putInt("visits", visits).commit();
        ((TextView) findViewById(R.id.persist)).setText("persist=" + visits);
        Log.i(TAG, "ACOSPROBE b persist visits=" + visits);

        // PROCUID README §7 item 2: this process is the **second** app of the
        // session (its uid is not the primary package's), so a pending intent
        // created here must answer *this* process as its creator.
        // `PendingIntent.getCreatorUid()`/`getCreatorPackage()` both read
        // `IActivityManager.getInfoForIntentSender`, whose creator uid used to
        // be the fixture uid for every record: the verdict line said BAD for a
        // second app. The comparison is against this process's own uid and
        // package, so the check cannot be satisfied by a constant.
        showPendingIntentCreator();
        if (u4Mode) {
            logOrientation("create");
        }
    }

    @Override
    protected void onSaveInstanceState(Bundle outState) {
        super.onSaveInstanceState(outState);
        outState.putInt("state", savedState);
        Log.i(TAG, "ACOSPROBE b orient event=save token=" + tokenHex()
                + " pid=" + android.os.Process.myPid()
                + " state=" + savedState
                + " cb=" + callbackCount);
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        callbackCount++;
        String geometry = geometryLine();
        TextView geometryView = (TextView) findViewById(R.id.geometry);
        if (geometryView != null) {
            geometryView.setText(geometry);
        }
        Log.i(TAG, "ACOSPROBE b " + geometry);
        logOrientation("config");
    }

    /**
     * Create a real {@link PendingIntent} here and render the creator identity
     * the system reports for it, with the verdict of comparing it to this
     * process's own {@code Process.myUid()} / package name.
     */
    private void showPendingIntentCreator() {
        TextView creatorView = (TextView) findViewById(R.id.creator);
        Intent target = new Intent("dev.acos.fixtures.procb.PI");
        target.setPackage(getPackageName());
        int flags = PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT;
        PendingIntent pi = PendingIntent.getBroadcast(this, 7, target, flags);
        if (pi == null) {
            String none = "ACOSPROBE b pi none";
            Log.i(TAG, none);
            creatorView.setText(none);
            return;
        }
        int creatorUid = pi.getCreatorUid();
        String creatorPackage = pi.getCreatorPackage();
        boolean ok = creatorUid == android.os.Process.myUid()
                && getPackageName().equals(creatorPackage);
        String line = "ACOSPROBE b pi creator=" + creatorUid + "/" + creatorPackage
                + " mine=" + android.os.Process.myUid() + "/" + getPackageName()
                + " verdict=" + (ok ? "ok" : "BAD");
        Log.i(TAG, line);
        creatorView.setText(line);
    }

    /**
     * MPROC7 step 3: `FLAG_ACTIVITY_SINGLE_TOP` to a resumed activity is an
     * `onNewIntent` (the activity above is the same instance), so the extra the
     * host encoded into `NewIntentItem` must be visible here.
     */
    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        String note = intent == null ? null : intent.getStringExtra(EXTRA_NOTE);
        Log.i(TAG, "ACOSPROBE b newIntent note=" + (note == null ? "none" : note)
                + " pid=" + android.os.Process.myPid());
    }

    @Override
    protected void onResume() {
        super.onResume();
        Log.i(TAG, "onResume");
        Log.i(TAG, "ACOSPROBE b resumed pkg=" + getPackageName());
        if (u4Mode) {
            logOrientation("resume");
        }
    }

    @Override
    protected void onPause() {
        super.onPause();
        Log.i(TAG, "ACOSPROBE b paused");
    }

    @Override
    protected void onStop() {
        super.onStop();
        Log.i(TAG, "ACOSPROBE b stopped");
    }

    /** `setResult` + `finish`: the answer proc-a's `onActivityResult` waits for. */
    private void finishWithResult() {
        Intent data = new Intent();
        data.putExtra("data", RESULT_DATA);
        setResult(RESULT_OK, data);
        Log.i(TAG, "ACOSPROBE b finish code=" + RESULT_OK + " data=" + RESULT_DATA);
        logOrientation("finish");
        finish();
    }
}
