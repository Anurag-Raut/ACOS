package dev.acos.fixtures.procb;

import android.app.Application;
import android.os.Binder;
import android.os.Process;
import android.util.Log;

/**
 * MPROC7: the second process's `Application`, so a **new process instance** is
 * visible in the guest log.
 *
 * <p>`onCreate` runs once per guest process. A scenario that proves the idle
 * kill needs that distinction: the Activity's `created` line reappears every
 * time an instance is created (even in the same process), so counting it does
 * not prove the process was respawned. Counting `process-start` lines does.
 */
public class ProcBApp extends Application {
    private static final String TAG = "AcosProcB";

    static {
        System.loadLibrary("procb");
    }

    private native String nativeArch();

    @Override
    public void onCreate() {
        super.onCreate();
        Log.i(TAG, "ACOSPROBE b arch=" + nativeArch());
        Log.i(TAG, "ACOSPROBE b process-start pid=" + Process.myPid()
                + " pkg=" + getPackageName());
        // BINDERPID: B's own uid is its package's (a second uid in one session),
        // and the per-uid permission answer must be B's, not A's.
        int uid = Process.myUid();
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
        // PROCUID: B's own data directory exists and belongs to B's uid — the
        // same check A makes, against the uid this process runs as (10193).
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
        Log.i(TAG, "ACOSPROBE b identity pkg=" + getPackageName()
                + " uid=" + uid + " pid=" + Process.myPid()
                + " calling-uid=" + Binder.getCallingUid()
                + " calling-pid=" + Binder.getCallingPid()
                + " uid-pkg=" + owner
                + " internet=" + perm + " self=" + self
                + " data=" + dataPath + " data-exists=" + dataExists
                + " data-owner=" + dataOwner);
        Log.i(TAG, "ACOSPROBE b pid-view " + pidView(this));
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
