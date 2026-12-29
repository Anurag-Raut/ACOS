package dev.acos.fixtures.proca;

import android.app.Activity;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.content.ServiceConnection;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.util.DisplayMetrics;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

/**
 * MPROC4 step 3b/3c: the app in the **first** process.
 *
 * <p>Run as `acos-art launch --apk proc-a.apk --extra-apk proc-b.apk`. Every
 * action is a real framework call to a component of the other installed package,
 * so the host has to start a second process for it:
 *
 * <ul>
 *   <li>{@code Start B} — `startActivityForResult` to
 *       `dev.acos.fixtures.procb/.ProcBActivity`. Lazy spawn: B's process exists
 *       only because of this call.</li>
 *   <li>{@code Bind B} — `bindService` to `dev.acos.fixtures.procb/.EchoService`
 *       and one `IBinder.transact` round trip through the foreign object.</li>
 *   <li>{@code Unbind B} — releases the connection (the holder release).</li>
 * </ul>
 *
 * <p>Lifecycle and result facts are printed as one `ACOSPROBE` line each, so the
 * launch reply, the log and the tree all carry the same evidence:
 *
 * <pre>
 * ACOSPROBE a ready pkg=dev.acos.fixtures.proca
 * ACOSPROBE a start-b result=0
 * ACOSPROBE a paused
 * ACOSPROBE a result request=7 code=-1 data=from-b
 * ACOSPROBE a bind-b ok
 * ACOSPROBE a transact out=echo:ping
 * </pre>
 */
public class ProcAActivity extends Activity {
    private static final String TAG = "AcosProcA";

    /** The package that must be spawned on demand. */
    public static final String PKG_B = "dev.acos.fixtures.procb";
    /** Request code carried through `startActivityForResult`. */
    public static final int REQUEST_B = 7;
    /** The note the launch intent carries (B logs it back). */
    public static final String EXTRA_NOTE = "note";
    /** Transaction code of B's echo call. */
    public static final int TRANSACTION_ECHO = IBinder.FIRST_CALL_TRANSACTION;

    private TextView status;
    private IBinder service;
    private boolean bound;
    /** U4: scenario mode requests portrait in onCreate and asks B for landscape. */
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
        DisplayMetrics dm = getResources().getDisplayMetrics();
        boolean landscape = cfg.orientation == Configuration.ORIENTATION_LANDSCAPE;
        String requested;
        try {
            requested = String.valueOf(getRequestedOrientation());
        } catch (Throwable t) {
            requested = "EX:" + t.getClass().getSimpleName();
        }
        return "ACOSPROBE a orient event=" + event
                + " token=" + tokenHex()
                + " pid=" + Process.myPid()
                + " req=" + requested
                + " cb=" + callbackCount
                + " state=" + savedState
                + " w=" + cfg.screenWidthDp
                + " h=" + cfg.screenHeightDp
                + " pxw=" + dm.widthPixels
                + " pxh=" + dm.heightPixels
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

    private final ServiceConnection connection = new ServiceConnection() {
        @Override
        public void onServiceConnected(ComponentName name, IBinder binder) {
            service = binder;
            bound = true;
            Log.i(TAG, "ACOSPROBE a bind-b ok component=" + name.flattenToShortString());
            transact();
        }

        @Override
        public void onServiceDisconnected(ComponentName name) {
            service = null;
            bound = false;
            Log.i(TAG, "ACOSPROBE a service-disconnected component="
                    + name.flattenToShortString());
        }

        @Override
        public void onBindingDied(ComponentName name) {
            Log.i(TAG, "ACOSPROBE a binding-died component=" + name.flattenToShortString());
        }

        @Override
        public void onNullBinding(ComponentName name) {
            Log.i(TAG, "ACOSPROBE a null-binding component=" + name.flattenToShortString());
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Log.i(TAG, "onCreate");
        setContentView(R.layout.main);
        status = (TextView) findViewById(R.id.status);
        if (savedInstanceState != null) {
            savedState = savedInstanceState.getInt("state", 0);
        }
        String requestedMode = getIntent() == null ? null : getIntent().getStringExtra("orientation");
        u4Mode = "portrait".equals(requestedMode);
        if (u4Mode && savedInstanceState == null) {
            setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_PORTRAIT);
        }
        ((Button) findViewById(R.id.state_inc)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                savedState++;
                logOrientation("state");
            }
        });
        ((Button) findViewById(R.id.start_b)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                startB();
            }
        });
        ((Button) findViewById(R.id.bind_b)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                bindB();
            }
        });
        ((Button) findViewById(R.id.start_svc_b)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                startSvcB();
            }
        });
        ((Button) findViewById(R.id.stop_svc_b)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                stopSvcB();
            }
        });
        ((Button) findViewById(R.id.unbind_b)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                unbindB();
            }
        });
        Log.i(TAG, "ACOSPROBE a ready pkg=" + getPackageName()
                + " pid=" + android.os.Process.myPid());
        probeIdentity();
        Log.i(TAG, "ACOSPROBE a pid-view " + pidView(this));
        status.setText("A ready");
        if (u4Mode) {
            logOrientation("create");
        }
    }

    @Override
    protected void onSaveInstanceState(Bundle outState) {
        super.onSaveInstanceState(outState);
        outState.putInt("state", savedState);
        Log.i(TAG, "ACOSPROBE a orient event=save token=" + tokenHex()
                + " pid=" + Process.myPid()
                + " state=" + savedState
                + " cb=" + callbackCount);
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        callbackCount++;
        logOrientation("config");
    }

    /**
     * BINDERPID: what this process's own binder identity is, and what the host
     * answers for it.
     *
     * <p>On a device a process's own thread answers `Binder.getCallingUid()` with
     * its own uid (`IPCThreadState`'s calling identity outside a transaction) and
     * `Context.checkCallingPermission` asks the permission service for it by uid.
     * The two apps in this session have different uids, so the permission answer
     * must differ per app: {@code granted_to} is only one of them.
     */
    private void probeIdentity() {
        int uid = Process.myUid();
        int pid = Process.myPid();
        int callingUid = Binder.getCallingUid();
        int callingPid = Binder.getCallingPid();
        // Both host answers are reported by their real result: a value, or the
        // framework's exception class when the service could not answer. Never a
        // fabricated grant.
        String owner;
        try {
            owner = String.valueOf(getPackageManager().getNameForUid(uid));
        } catch (Throwable t) {
            owner = "EX:" + t.getClass().getSimpleName();
        }
        String perm;
        try {
            perm = String.valueOf(checkCallingPermission("android.permission.INTERNET"));
        } catch (Throwable t) {
            perm = "EX:" + t.getClass().getSimpleName();
        }
        String self;
        try {
            self = String.valueOf(checkSelfPermission("android.permission.INTERNET"));
        } catch (Throwable t) {
            self = "EX:" + t.getClass().getSimpleName();
        }
        String byName;
        try {
            byName = String.valueOf(getPackageManager()
                    .checkPermission("android.permission.INTERNET", getPackageName()));
        } catch (Throwable t) {
            byName = "EX:" + t.getClass().getSimpleName();
        }
        // PROCUID: the data directory this process can write is its own, and the
        // kernel says it belongs to the uid the process runs as — `dataDir` is
        // what PMS answered for this package (`/data/user/0/<pkg>`), which is
        // also what `/data/data/<pkg>` names.
        String dataPath = "?";
        String dataExists = "?";
        String dataOwner = "?";
        try {
            java.io.File dir = getDataDir();
            dataPath = dir.getAbsolutePath();
            dataExists = dir.isDirectory() ? "1" : "0";
            dataOwner = String.valueOf(android.system.Os.stat(dataPath).st_uid);
        } catch (Throwable t) {
            dataOwner = "EX:" + t.getClass().getSimpleName();
        }
        Log.i(TAG, "ACOSPROBE a identity pkg=" + getPackageName()
                + " uid=" + uid + " pid=" + pid
                + " calling-uid=" + callingUid + " calling-pid=" + callingPid
                + " uid-pkg=" + owner
                + " internet=" + perm + " self=" + self + " by-name=" + byName
                + " data=" + dataPath + " data-exists=" + dataExists
                + " data-owner=" + dataOwner);
    }

    @Override
    protected void onResume() {
        super.onResume();
        Log.i(TAG, "ACOSPROBE a resumed");
        if (u4Mode) {
            logOrientation("resume");
        }
    }

    @Override
    protected void onPause() {
        super.onPause();
        Log.i(TAG, "ACOSPROBE a paused");
    }

    @Override
    protected void onStop() {
        super.onStop();
        Log.i(TAG, "ACOSPROBE a stopped");
    }

    /** `startActivityForResult` for B's activity: the lazy-spawn trigger. */
    private void startB() {
        Intent intent = new Intent();
        intent.setComponent(new ComponentName(PKG_B, PKG_B + ".ProcBActivity"));
        intent.putExtra(EXTRA_NOTE, "hello");
        if (u4Mode) {
            intent.putExtra("orientation", "landscape");
        }
        Log.i(TAG, "ACOSPROBE a start-b component=" + intent.getComponent().flattenToShortString());
        status.setText("A started B");
        startActivityForResult(intent, REQUEST_B);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        String value = data == null ? "" : data.getStringExtra("data");
        Log.i(TAG, "ACOSPROBE a result request=" + requestCode
                + " code=" + resultCode + " data=" + (value == null ? "none" : value));
        status.setText("A result " + resultCode + " " + value);
        if (u4Mode) {
            logOrientation("result");
        }
    }

    /** `bindService` to B's service: a binder object that lives in B. */
    private void bindB() {
        Intent intent = new Intent();
        intent.setComponent(new ComponentName(PKG_B, PKG_B + ".EchoService"));
        boolean ok = bindService(intent, connection, Context.BIND_AUTO_CREATE);
        Log.i(TAG, "ACOSPROBE a bind-b requested ok=" + ok);
        status.setText("A binding B");
        if (!ok) {
            Log.i(TAG, "ACOSPROBE a bind-b failed");
        }
    }

    private Intent svcB(String cmd) {
        Intent intent = new Intent();
        intent.setComponent(new ComponentName(PKG_B, PKG_B + ".StartedService"));
        intent.putExtra("cmd", cmd);
        return intent;
    }

    private void startSvcB() {
        ComponentName cn = startService(svcB("hello"));
        Log.i(TAG, "ACOSPROBE a start-svc-b => " + (cn == null ? "null" : cn.flattenToShortString()));
        status.setText("A started svc B");
    }

    private void stopSvcB() {
        boolean stopped = stopService(svcB(""));
        Log.i(TAG, "ACOSPROBE a stop-svc-b => " + stopped);
        status.setText("A stopped svc B");
    }

    /** One `transact` round trip through the foreign binder. */
    private void transact() {
        IBinder target = service;
        if (target == null) {
            Log.i(TAG, "ACOSPROBE a transact skipped (no binder)");
            return;
        }
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        try {
            data.writeInterfaceToken("dev.acos.fixtures.procb.IEcho");
            data.writeString("ping");
            boolean ok = target.transact(TRANSACTION_ECHO, data, reply, 0);
            reply.readException();
            String out = reply.readString();
            Log.i(TAG, "ACOSPROBE a transact ok=" + ok + " out=" + out
                    + " pid=" + android.os.Process.myPid());
            status.setText("A transact " + out);
        } catch (Throwable t) {
            Log.i(TAG, "ACOSPROBE a transact threw " + t);
            status.setText("A transact threw " + t);
        } finally {
            reply.recycle();
            data.recycle();
        }
    }

    /** Release the holder (the peer frees the synthetic node with it). */
    private void unbindB() {
        if (!bound) {
            Log.i(TAG, "ACOSPROBE a unbind-b skipped (not bound)");
            return;
        }
        try {
            unbindService(connection);
            bound = false;
            service = null;
            Log.i(TAG, "ACOSPROBE a unbind-b done");
            status.setText("A unbound B");
        } catch (Throwable t) {
            Log.i(TAG, "ACOSPROBE a unbind-b threw " + t);
        }
    }

    @Override
    protected void onDestroy() {
        if (bound) {
            try {
                unbindService(connection);
            } catch (Throwable ignored) {
            }
        }
        super.onDestroy();
        Log.i(TAG, "onDestroy");
    }

    /** An app finds its own process name through /proc or the activity manager. */
    private static String pidView(android.content.Context context) {
        int pid = Process.myPid();
        String cmdline;
        try (java.io.BufferedReader r = new java.io.BufferedReader(
                new java.io.FileReader("/proc/" + pid + "/cmdline"))) {
            cmdline = r.readLine();
            int end = cmdline.indexOf('\0');
            if (end >= 0) cmdline = cmdline.substring(0, end);
        } catch (Throwable t) {
            cmdline = "EX:" + t.getClass().getSimpleName();
        }
        String listed = "none";
        try {
            android.app.ActivityManager am =
                    context.getSystemService(android.app.ActivityManager.class);
            for (android.app.ActivityManager.RunningAppProcessInfo info
                    : am.getRunningAppProcesses()) {
                if (info.pid == pid) listed = info.processName;
            }
        } catch (Throwable t) {
            listed = "EX:" + t.getClass().getSimpleName();
        }
        return "main-tid=" + (Process.myTid() == pid) + " cmdline=" + cmdline
                + " listed=" + listed;
    }
}
