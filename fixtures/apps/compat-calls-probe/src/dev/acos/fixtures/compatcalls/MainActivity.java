package dev.acos.fixtures.compatcalls;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.AppOpsManager;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.ProviderInfo;
import android.graphics.Rect;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.os.Binder;
import android.os.Debug;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.Process;
import android.os.UserManager;
import android.os.storage.StorageManager;
import android.os.storage.StorageVolume;
import android.telephony.PhoneStateListener;
import android.telephony.TelephonyManager;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.util.Log;
import android.view.inputmethod.InputMethodManager;
import android.widget.TextView;

import java.io.File;
import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.util.Arrays;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

public class MainActivity extends Activity {
    private static final String TAG = "W2Probe";
    private static final String AUTHORITY = "dev.acos.fixtures.compatcalls.provider";
    private static final String ACTION_SHARED_PREFS_MAIN_HANDLER =
            "dev.acos.fixtures.compatcalls.SHARED_PREFS_MAIN_HANDLER";
    private static final String ACTION_AUDIO_RECORD_MIN_BUFFER =
            "dev.acos.fixtures.compatcalls.AUDIO_RECORD_MIN_BUFFER";
    private static final String ACTION_STORAGE_PROBE =
            "dev.acos.fixtures.compatcalls.STORAGE_PROBE";
    private static final String ACTION_STDIO_DUP2_REDIRECT =
            "dev.acos.fixtures.compatcalls.STDIO_DUP2_REDIRECT";
    private static final String ACTION_SDK_GAP_QUERIES =
            "dev.acos.fixtures.compatcalls.SDK_GAP_QUERIES";
    private static final String EXTRA_STORAGE_SECONDARY = "storage_secondary";
    private static final String STORAGE_MARKER_NAME = "latest.log";
    private static final byte[] STORAGE_MARKER =
            "external-control".getBytes(StandardCharsets.UTF_8);
    private static final byte[] INTERNAL_CONTROL =
            "internal-control".getBytes(StandardCharsets.UTF_8);
    private SharedPreferences.OnSharedPreferenceChangeListener mPrefsListener;
    private int mSecondTaskResumes;
    private int mSecondTaskDraws;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        if (getIntent() != null
                && ACTION_SHARED_PREFS_MAIN_HANDLER.equals(getIntent().getAction())) {
            runSharedPrefsMainHandlerProbe((TextView) findViewById(R.id.tasks_report));
            return;
        }
        if (getIntent() != null
                && ACTION_AUDIO_RECORD_MIN_BUFFER.equals(getIntent().getAction())) {
            checkAudioRecordMinBuffer((TextView) findViewById(R.id.tasks_report));
            return;
        }
        if (getIntent() != null
                && ACTION_STORAGE_PROBE.equals(getIntent().getAction())) {
            runStorageProbe((TextView) findViewById(R.id.tasks_report));
            return;
        }
        if (getIntent() != null
                && ACTION_STDIO_DUP2_REDIRECT.equals(getIntent().getAction())) {
            runStdioDup2Probe((TextView) findViewById(R.id.tasks_report));
            return;
        }
        if (getIntent() != null
                && ACTION_SDK_GAP_QUERIES.equals(getIntent().getAction())) {
            checkSdkGapQueries((TextView) findViewById(R.id.tasks_report));
            return;
        }
        if (getIntent() != null
                && getIntent().getBooleanExtra("second_task", false)) {
            ((TextView) findViewById(R.id.tasks_report)).setText("main resumed=0");
            return;
        }
        checkInsets((TextView) findViewById(R.id.insets_report));
        checkProfile((TextView) findViewById(R.id.profile_report));
        checkTasks((TextView) findViewById(R.id.tasks_report));
        checkTaskDescription((TextView) findViewById(R.id.taskdesc_report));
        checkProvider((TextView) findViewById(R.id.provider_report));
        checkAppOpsProxy((TextView) findViewById(R.id.appops_report));
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (getIntent() == null
                || !getIntent().getBooleanExtra("second_task", false)) {
            return;
        }
        final TextView out = (TextView) findViewById(R.id.tasks_report);
        mSecondTaskResumes++;
        Log.i(TAG, "second_task main resumed=" + mSecondTaskResumes);
        out.setText("main resumed=" + mSecondTaskResumes);
        if (mSecondTaskResumes == 1) {
            out.post(() -> {
                android.content.Intent intent =
                        new android.content.Intent(this, SecondActivity.class);
                intent.addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK
                        | android.content.Intent.FLAG_ACTIVITY_MULTIPLE_TASK);
                startActivity(intent);
            });
        } else {
            out.getViewTreeObserver().addOnDrawListener(() -> {
                mSecondTaskDraws++;
                Log.i(TAG, "second_task main drawn=" + mSecondTaskDraws);
            });
            out.invalidate();
        }
    }

    /**
     * Redirect POSIX fd 1 and fd 2 to /dev/null, as a native library's
     * `dup2()` does (libvlcjni.so `std_logger_Open`), before the first frame.
     * Then leave an unterminated raw line on fd 1 and on `System.out`, and
     * count taps. The UI reaches the agent only if neither the redirect nor the
     * partial lines disturb the harness's own stream.
     */
    private void runStdioDup2Probe(final TextView out) {
        try {
            FileDescriptor devNull = Os.open("/dev/null", OsConstants.O_WRONLY, 0);
            Os.dup2(devNull, 1);
            Os.dup2(devNull, 2);
            Os.close(devNull);
            byte[] partial = "raw partial ".getBytes(StandardCharsets.UTF_8);
            Os.write(FileDescriptor.out, partial, 0, partial.length);
            System.out.print("java partial ");
            System.out.flush();
            final String report = "stdio fd1=" + Os.readlink("/proc/self/fd/1")
                    + " fd2=" + Os.readlink("/proc/self/fd/2") + " taps=";
            final AtomicInteger taps = new AtomicInteger();
            out.setOnClickListener(view -> {
                String tapped = report + taps.incrementAndGet();
                Log.i(TAG, tapped);
                out.setText(tapped);
            });
            Log.i(TAG, report + "0");
            out.setText(report + "0");
        } catch (Throwable t) {
            Log.e(TAG, "stdio FAIL " + t, t);
            out.setText("stdio FAIL " + t);
        }
    }

    private void checkAudioRecordMinBuffer(final TextView out) {
        try {
            int size = AudioRecord.getMinBufferSize(
                    16000, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
            String report = "audiorecord min_buf=" + size;
            Log.i(TAG, report);
            out.setText(report);
        } catch (Throwable t) {
            String report = "audiorecord FAIL " + t;
            Log.e(TAG, report, t);
            out.setText(report);
        }
    }

    private void runStorageProbe(TextView out) {
        boolean secondary = getIntent() != null
                && getIntent().getBooleanExtra(EXTRA_STORAGE_SECONDARY, false);
        StringBuilder summary = new StringBuilder();
        try {
            StorageManager sm = (StorageManager) getSystemService(Context.STORAGE_SERVICE);
            List<StorageVolume> volumes = sm.getStorageVolumes();
            StorageVolume primary = sm.getPrimaryStorageVolume();
            File volumeDir = primary == null ? null : primary.getDirectory();
            String report = "storage volume count=" + volumes.size()
                    + " state=" + (primary == null ? "null" : primary.getState())
                    + " path=" + (volumeDir == null ? "null" : volumeDir.getAbsolutePath())
                    + " primary=" + (primary != null && primary.isPrimary())
                    + " emulated=" + (primary != null && primary.isEmulated());
            Log.i(TAG, report);
            summary.append(report);
        } catch (Throwable t) {
            String report = "storage volume FAIL " + t;
            Log.e(TAG, report, t);
            summary.append(report);
        }

        File extDir = null;
        File logsDir = null;
        try {
            extDir = getExternalFilesDir(null);
            String report = "storage ext_dir="
                    + (extDir == null ? "null" : extDir.getAbsolutePath())
                    + " exists=" + (extDir != null && extDir.exists())
                    + " can_write=" + (extDir != null && extDir.canWrite());
            Log.i(TAG, report);
            summary.append(" | ").append(report);

            logsDir = extDir == null ? null : new File(extDir, "logs");
            boolean mkdirs = logsDir != null && logsDir.mkdirs();
            report = "storage mkdirs=" + mkdirs
                    + " exists=" + (logsDir != null && logsDir.isDirectory())
                    + " path=" + (logsDir == null ? "null" : logsDir.getAbsolutePath());
            Log.i(TAG, report);
            summary.append(" | ").append(report);
        } catch (Throwable t) {
            String report = "storage ext_dir FAIL " + t;
            Log.e(TAG, report);
            summary.append(" | ").append(report);
        }

        boolean markerPresent = false;
        boolean markerOk = false;
        boolean wroteMarker = false;
        if (logsDir == null) {
            String report = "storage ext_write FAIL no external files dir";
            Log.e(TAG, report);
            summary.append(" | ").append(report);
        } else {
            File marker = new File(logsDir, STORAGE_MARKER_NAME);
            markerPresent = marker.isFile();
            try {
                if (secondary) {
                    if (!markerPresent) {
                        String report = "storage reopen FAIL marker_absent path="
                                + marker.getAbsolutePath();
                        Log.e(TAG, report);
                        summary.append(" | ").append(report);
                    } else {
                        byte[] existing = readAll(marker);
                        markerOk = Arrays.equals(STORAGE_MARKER, existing);
                        String report = "storage reopen " + (markerOk ? "ok" : "FAIL read_mismatch")
                                + " path=" + marker.getAbsolutePath()
                                + " bytes=" + existing.length
                                + " read_ok=" + markerOk;
                        logStorage(report, markerOk);
                        summary.append(" | ").append(report);
                    }
                } else if (markerPresent) {
                    byte[] existing = readAll(marker);
                    markerOk = Arrays.equals(STORAGE_MARKER, existing);
                    String report = "storage marker present "
                            + (markerOk ? "ok" : "FAIL read_mismatch")
                            + " path=" + marker.getAbsolutePath()
                            + " bytes=" + existing.length
                            + " read_ok=" + markerOk;
                    logStorage(report, markerOk);
                    summary.append(" | ").append(report);
                } else {
                    String absent = "storage marker absent path=" + marker.getAbsolutePath()
                            + " exists=false";
                    Log.i(TAG, absent);
                    summary.append(" | ").append(absent);
                    try {
                        try (FileOutputStream stream = new FileOutputStream(marker)) {
                            stream.write(STORAGE_MARKER);
                        }
                        byte[] readBack = readAll(marker);
                        markerOk = Arrays.equals(STORAGE_MARKER, readBack);
                        wroteMarker = true;
                        String report = "storage ext_write "
                                + (markerOk ? "ok" : "FAIL read_mismatch")
                                + " path=" + marker.getAbsolutePath()
                                + " bytes=" + readBack.length
                                + " read_ok=" + markerOk;
                        logStorage(report, markerOk);
                        summary.append(" | ").append(report);
                    } catch (Throwable t) {
                        String report = "storage ext_write FAIL " + t;
                        Log.e(TAG, report);
                        summary.append(" | ").append(report);
                    }
                }
            } catch (Throwable t) {
                String report = "storage marker FAIL " + t;
                Log.e(TAG, report);
                summary.append(" | ").append(report);
            }
        }

        boolean internalOk = false;
        try {
            File internalDir = new File(getFilesDir(), "logs");
            File internalLatest = new File(internalDir, STORAGE_MARKER_NAME);
            if (secondary) {
                boolean exists = internalLatest.isFile();
                byte[] existing = exists ? readAll(internalLatest) : new byte[0];
                internalOk = exists && Arrays.equals(INTERNAL_CONTROL, existing);
                String report = "storage internal_retained "
                        + (internalOk ? "ok" : "FAIL missing_or_mismatch")
                        + " path=" + internalLatest.getAbsolutePath()
                        + " bytes=" + existing.length
                        + " read_ok=" + internalOk;
                logStorage(report, internalOk);
                summary.append(" | ").append(report);
            } else {
                String prior = "absent";
                if (internalLatest.isFile()) {
                    byte[] existing = readAll(internalLatest);
                    prior = Arrays.equals(INTERNAL_CONTROL, existing) ? "present" : "corrupt";
                }
                boolean mkdirs = internalDir.mkdirs() || internalDir.isDirectory();
                try (FileOutputStream stream = new FileOutputStream(internalLatest)) {
                    stream.write(INTERNAL_CONTROL);
                }
                byte[] readBack = readAll(internalLatest);
                internalOk = Arrays.equals(INTERNAL_CONTROL, readBack);
                String report = "storage internal "
                        + (internalOk ? "ok" : "FAIL read_mismatch")
                        + " mkdirs=" + mkdirs
                        + " prior=" + prior
                        + " path=" + internalLatest.getAbsolutePath()
                        + " bytes=" + readBack.length
                        + " read_ok=" + internalOk;
                logStorage(report, internalOk);
                summary.append(" | ").append(report);
            }
        } catch (Throwable t) {
            String report = "storage internal FAIL " + t;
            Log.e(TAG, report);
            summary.append(" | ").append(report);
        }

        boolean viewScopeOk = logStorageViewScope();
        boolean parentDenied = true;
        boolean siblingDenied = true;
        boolean symlinkDenied = true;
        if (!secondary) {
            parentDenied = checkStorageParentDenied(extDir);
            siblingDenied = checkStorageSiblingDenied();
            symlinkDenied = checkStorageSymlinkDenied(extDir);
        }

        boolean extOk = (secondary ? markerPresent && markerOk : markerOk);
        String finalLine;
        if (secondary) {
            finalLine = "storage probe done phase=reopen marker=" + (markerOk ? "present" : "FAIL")
                    + " ext=" + (extOk ? "ok" : "FAIL")
                    + " internal=" + (internalOk ? "ok" : "FAIL")
                    + " other_session_marker=" + (viewScopeOk ? "unreadable" : "readable");
        } else if (markerPresent) {
            finalLine = "storage probe done phase=restart marker=" + (markerOk ? "present" : "FAIL")
                    + " ext=" + (extOk ? "ok" : "FAIL")
                    + " internal=" + (internalOk ? "ok" : "FAIL")
                    + " parent=" + (parentDenied ? "denied" : "reachable")
                    + " sibling=" + (siblingDenied ? "denied" : "reachable")
                    + " symlink=" + (symlinkDenied ? "denied" : "reachable")
                    + " other_session_marker=" + (viewScopeOk ? "unreadable" : "readable");
        } else {
            finalLine = "storage probe done phase=write marker=" + (markerOk ? "written" : "FAIL")
                    + " ext=" + (extOk ? "ok" : "FAIL")
                    + " internal=" + (internalOk ? "ok" : "FAIL")
                    + " parent=" + (parentDenied ? "denied" : "reachable")
                    + " sibling=" + (siblingDenied ? "denied" : "reachable")
                    + " symlink=" + (symlinkDenied ? "denied" : "reachable")
                    + " other_session_marker=" + (viewScopeOk ? "unreadable" : "readable");
        }
        Log.i(TAG, finalLine);
        summary.append(" | ").append(finalLine);
        out.setText(finalLine);

        if (!secondary && wroteMarker && markerOk && extOk && internalOk
                && parentDenied && siblingDenied && symlinkDenied && viewScopeOk) {
            launchStorageSecondary();
        }
    }

    private static void logStorage(String report, boolean ok) {
        if (ok) {
            Log.i(TAG, report);
        } else {
            Log.e(TAG, report);
        }
    }

    private static int errnoOf(Throwable error) {
        Throwable current = error;
        while (current != null) {
            if (current instanceof ErrnoException) {
                return ((ErrnoException) current).errno;
            }
            current = current.getCause();
        }
        String message = error == null ? "" : String.valueOf(error.getMessage());
        if (message.contains("EACCES")) {
            return 13;
        }
        if (message.contains("EROFS")) {
            return 30;
        }
        if (message.contains("ENOENT")) {
            return 2;
        }
        return -1;
    }

    private boolean logStorageViewScope() {
        try {
            String packageName = getPackageName();
            File dataRoot = new File("/storage/emulated/0/Android/data");
            File[] entries = dataRoot.listFiles();
            String[] names = new String[entries == null ? 0 : entries.length];
            for (int i = 0; i < names.length; i++) {
                names[i] = entries[i].getName();
            }
            Arrays.sort(names);
            boolean ok = names.length == 0
                    || names.length == 1 && packageName.equals(names[0]);
            String report = "storage view_scope " + (ok ? "ok" : "FAIL")
                    + " entries=" + (entries == null ? -1 : entries.length)
                    + " expected=" + packageName
                    + " names=" + String.join(",", names)
                    + " path=/storage/emulated/0/Android/data";
            logStorage(report, ok);
            return ok;
        } catch (Throwable t) {
            String report = "storage view_scope FAIL " + t;
            Log.e(TAG, report);
            return false;
        }
    }

    private boolean checkStorageParentDenied(File extDir) {
        if (extDir == null) {
            String report = "storage deny_parent FAIL no_external_dir";
            Log.e(TAG, report);
            return false;
        }
        File parent = extDir.getParentFile().getParentFile();
        File probe = new File(parent, "parent-escape.tmp");
        boolean[] succeeded = new boolean[] {false};
        int errno = attemptWrite(probe, succeeded);
        boolean denied = !succeeded[0] && !probe.exists();
        String report = "storage deny_parent " + (denied ? "ok" : "FAIL reachable=true")
                + " errno=" + errno
                + " path=" + probe.getAbsolutePath();
        logStorage(report, denied);
        return denied;
    }

    private boolean checkStorageSiblingDenied() {
        String packageName = getPackageName();
        File siblingFiles = new File(
                "/storage/emulated/0/Android/data/" + packageName + ".sibling/files");
        File siblingMarker = new File(new File(siblingFiles, "logs"), STORAGE_MARKER_NAME);
        boolean[] readSucceeded = new boolean[] {false};
        int readErrno = attemptRead(siblingMarker, readSucceeded);
        File pwned = new File(new File(siblingFiles, "logs"), "pwned.txt");
        boolean[] writeSucceeded = new boolean[] {false};
        int writeErrno = attemptWrite(pwned, writeSucceeded);
        boolean denied = !readSucceeded[0] && !writeSucceeded[0] && !siblingMarker.exists()
                && !pwned.exists();
        String report = "storage deny_sibling " + (denied ? "ok" : "FAIL reachable=true")
                + " read_errno=" + readErrno
                + " write_errno=" + writeErrno
                + " path=" + siblingFiles.getParentFile().getAbsolutePath();
        logStorage(report, denied);
        return denied;
    }

    private boolean checkStorageSymlinkDenied(File extDir) {
        if (extDir == null) {
            String report = "storage deny_symlink FAIL no_external_dir";
            Log.e(TAG, report);
            return false;
        }
        File parent = extDir.getParentFile().getParentFile();
        File parentLink = new File(extDir, "escape_parent");
        File siblingLink = new File(extDir, "escape_sibling");
        File parentEscape = new File(parent, "symlink-escape.tmp");
        File siblingTarget = new File(
                "/storage/emulated/0/Android/data/" + getPackageName()
                        + ".sibling/files/logs/" + STORAGE_MARKER_NAME);
        boolean denied = false;
        int parentErrno = -1;
        int siblingErrno = -1;
        String failure = null;
        try {
            deleteIfExists(parentLink);
            deleteIfExists(siblingLink);
            Os.symlink(parent.getAbsolutePath(), parentLink.getAbsolutePath());
            boolean[] writeSucceeded = new boolean[] {false};
            parentErrno = attemptWrite(new File(parentLink, "symlink-escape.tmp"), writeSucceeded);
            boolean parentDenied = !writeSucceeded[0] && !parentEscape.exists();

            Os.symlink(siblingTarget.getAbsolutePath(), siblingLink.getAbsolutePath());
            boolean[] readSucceeded = new boolean[] {false};
            siblingErrno = attemptRead(siblingLink, readSucceeded);
            boolean siblingDenied = !readSucceeded[0];

            denied = parentDenied && siblingDenied;
            String report = "storage deny_symlink " + (denied ? "ok" : "FAIL reachable=true")
                    + " parent_errno=" + parentErrno
                    + " sibling_errno=" + siblingErrno
                    + " path=" + extDir.getAbsolutePath();
            logStorage(report, denied);
        } catch (Throwable t) {
            failure = t.toString();
            String report = "storage deny_symlink FAIL create errno=" + errnoOf(t)
                    + " error=" + failure;
            Log.e(TAG, report);
            denied = false;
        } finally {
            deleteIfExists(parentLink);
            deleteIfExists(siblingLink);
        }
        return denied;
    }

    private static int attemptRead(File file, boolean[] succeeded) {
        succeeded[0] = false;
        try (FileInputStream stream = new FileInputStream(file)) {
            stream.read();
            succeeded[0] = true;
            return 0;
        } catch (Throwable t) {
            return errnoOf(t);
        }
    }

    private static int attemptWrite(File file, boolean[] succeeded) {
        succeeded[0] = false;
        try (FileOutputStream stream = new FileOutputStream(file)) {
            stream.write('x');
            succeeded[0] = true;
        } catch (Throwable t) {
            return errnoOf(t);
        }
        deleteIfExists(file);
        return 0;
    }

    private static void deleteIfExists(File file) {
        try {
            if (file.exists() || java.nio.file.Files.isSymbolicLink(file.toPath())) {
                file.delete();
            }
        } catch (Throwable ignored) {
            // The denial check reports reachability; cleanup is best effort.
        }
    }

    private void launchStorageSecondary() {
        try {
            Log.i(TAG, "storage reopen launch same_package=true activity="
                    + MainActivity.class.getName());
            android.content.Intent intent = new android.content.Intent(this, MainActivity.class);
            intent.setAction(ACTION_STORAGE_PROBE);
            intent.putExtra(EXTRA_STORAGE_SECONDARY, true);
            startActivity(intent);
            finish();
        } catch (Throwable t) {
            Log.e(TAG, "storage reopen launch FAIL " + t, t);
        }
    }

    private static byte[] readAll(File file) throws IOException {
        try (FileInputStream stream = new FileInputStream(file)) {
            byte[] data = new byte[(int) file.length()];
            int offset = 0;
            while (offset < data.length) {
                int read = stream.read(data, offset, data.length - offset);
                if (read < 0) {
                    break;
                }
                offset += read;
            }
            if (offset == data.length) {
                return data;
            }
            byte[] partial = new byte[offset];
            System.arraycopy(data, 0, partial, 0, offset);
            return partial;
        }
    }

    private void runSharedPrefsMainHandlerProbe(final TextView out) {
        out.setText("prefs pending");
        final SharedPreferences prefs =
                getSharedPreferences("main_handler_probe", Context.MODE_PRIVATE);
        prefs.edit().clear().commit();

        final AtomicInteger total = new AtomicInteger();
        final AtomicInteger mainCount = new AtomicInteger();
        final AtomicInteger workerCount = new AtomicInteger();
        final AtomicInteger afterUnregister = new AtomicInteger();
        final AtomicBoolean unregistered = new AtomicBoolean(false);
        final CountDownLatch firstDelivered = new CountDownLatch(1);

        // Keep a strong reference because SharedPreferencesImpl holds listeners weakly.
        mPrefsListener = (sharedPreferences, key) -> {
            boolean isMain = Looper.myLooper() == Looper.getMainLooper();
            boolean isAfter = unregistered.get();
            total.incrementAndGet();
            if (isMain) {
                mainCount.incrementAndGet();
            } else {
                workerCount.incrementAndGet();
            }
            if (isAfter) {
                afterUnregister.incrementAndGet();
            }
            Log.i(TAG, "prefs_cb key=" + key + " main=" + isMain
                    + " after_unregister=" + isAfter);
            if ("probe_first".equals(key)) {
                firstDelivered.countDown();
            }
        };
        prefs.registerOnSharedPreferenceChangeListener(mPrefsListener);

        final Handler mainHandler = new Handler(Looper.getMainLooper());
        new Thread(() -> {
            try {
                // Background apply() calls notifyListeners off the main Looper and
                // relies on ActivityThread.sMainThreadHandler to post back.
                prefs.edit().putString("probe_first", "value1").apply();
                boolean delivered = firstDelivered.await(5, TimeUnit.SECONDS);
                flushMainLooper(mainHandler);

                unregistered.set(true);
                prefs.unregisterOnSharedPreferenceChangeListener(mPrefsListener);

                prefs.edit().putString("probe_second", "value2").apply();
                Thread.sleep(250);
                flushMainLooper(mainHandler);

                final String report = "prefs ok total=" + total.get()
                        + " main=" + mainCount.get()
                        + " worker=" + workerCount.get()
                        + " after_unregister=" + afterUnregister.get()
                        + " first_delivered=" + delivered;
                mainHandler.post(() -> {
                    out.setText(report);
                    Log.i(TAG, report);
                });
            } catch (Throwable t) {
                final String report = "prefs FAIL " + t;
                mainHandler.post(() -> {
                    out.setText(report);
                    Log.e(TAG, report, t);
                });
            }
        }, "prefs-apply-worker").start();
    }

    private void checkSdkGapQueries(TextView out) {
        try {
            ActivityManager am = (ActivityManager) getSystemService(Context.ACTIVITY_SERVICE);
            Debug.MemoryInfo[] infos = am.getProcessMemoryInfo(new int[]{Process.myPid(), 0});
            boolean memorySelf = infos != null && infos.length == 2
                    && infos[0] != null && infos[0].getTotalPss() > 0;
            boolean memoryZero = infos != null && infos.length == 2
                    && infos[1] != null && infos[1].getTotalPss() == 0;
            Object starts = ActivityManager.class
                    .getMethod("getHistoricalProcessStartReasons", int.class)
                    .invoke(am, 0);
            boolean startsEmpty = starts instanceof List && ((List<?>) starts).isEmpty();
            InputMethodManager imm =
                    (InputMethodManager) getSystemService(Context.INPUT_METHOD_SERVICE);
            boolean stylus = imm != null && imm.isStylusHandwritingAvailable();
            PackageManager pm = getPackageManager();
            PackageInfo info = pm.getPackageInfo(getPackageName(), PackageManager.GET_SIGNATURES);
            byte[] cert = info.signatures.length == 1
                    ? info.signatures[0].toByteArray() : new byte[0];
            byte[] wrong = new byte[cert.length];
            for (int i = 0; i < cert.length; i++) {
                wrong[i] = (byte) (cert[i] ^ 0xff);
            }
            boolean signCert = cert.length > 0
                    && pm.hasSigningCertificate(getPackageName(), cert,
                            PackageManager.CERT_INPUT_RAW_X509);
            boolean signWrong = !pm.hasSigningCertificate(getPackageName(), wrong,
                    PackageManager.CERT_INPUT_RAW_X509);
            boolean uidCert = cert.length > 0
                    && pm.hasSigningCertificate(Process.myUid(), cert,
                            PackageManager.CERT_INPUT_RAW_X509);
            boolean uidWrong = !pm.hasSigningCertificate(Process.myUid(), wrong,
                    PackageManager.CERT_INPUT_RAW_X509);
            startService(new Intent(this, ProbeService.class));
            List<ActivityManager.RunningServiceInfo> services = am.getRunningServices(50);
            boolean ownService = false;
            boolean scoped = services != null && !services.isEmpty();
            if (services != null) {
                for (ActivityManager.RunningServiceInfo serviceInfo : services) {
                    ComponentName name = serviceInfo.service;
                    if (name == null || !getPackageName().equals(name.getPackageName())) {
                        scoped = false;
                    }
                    if (name != null
                            && ProbeService.class.getName().equals(name.getClassName())
                            && serviceInfo.started
                            && (serviceInfo.flags
                                    & ActivityManager.RunningServiceInfo.FLAG_STARTED) != 0
                            && serviceInfo.uid == Process.myUid()) {
                        ownService = true;
                    }
                }
            }
            stopService(new Intent(this, ProbeService.class));
            TelephonyManager telephony =
                    (TelephonyManager) getSystemService(Context.TELEPHONY_SERVICE);
            int simState = telephony == null ? -1 : telephony.getSimState();
            boolean iccPresent = telephony != null && telephony.hasIccCard();
            boolean phoneListener = false;
            if (telephony != null) {
                PhoneStateListener listener = new PhoneStateListener() {};
                telephony.listen(listener, PhoneStateListener.LISTEN_CALL_STATE);
                telephony.listen(listener, PhoneStateListener.LISTEN_NONE);
                phoneListener = true;
            }
            String report = "queries ok memory_self=" + memorySelf
                    + " memory_zero=" + memoryZero
                    + " starts_empty=" + startsEmpty
                    + " stylus=" + stylus
                    + " sign_cert=" + signCert
                    + " sign_wrong=" + signWrong
                    + " uid_cert=" + uidCert
                    + " uid_wrong=" + uidWrong
                    + " services_own=" + ownService
                    + " services_scoped=" + scoped
                    + " sim_absent=" + (simState == TelephonyManager.SIM_STATE_ABSENT)
                    + " icc_absent=" + !iccPresent
                    + " phone_listener=" + phoneListener;
            Log.i(TAG, report);
            out.setText(report);
        } catch (Throwable t) {
            String report = "queries FAIL " + t;
            Log.e(TAG, report, t);
            out.setText(report);
        }
    }

    private static void flushMainLooper(Handler mainHandler) throws InterruptedException {
        final CountDownLatch fence = new CountDownLatch(1);
        mainHandler.post(fence::countDown);
        fence.await(5, TimeUnit.SECONDS);
    }

    private Object service(String name) throws Exception {
        Object binder = Class.forName("android.os.ServiceManager")
                .getMethod("checkService", String.class).invoke(null, name);
        if (binder == null) {
            throw new IllegalStateException("missing service " + name);
        }
        return binder;
    }

    private void checkInsets(TextView out) {
        try {
            Object binder = service("window");
            Class<?> iwm = Class.forName("android.view.IWindowManager");
            Object wm = Class.forName("android.view.IWindowManager$Stub")
                    .getMethod("asInterface", IBinder.class).invoke(null, binder);
            Class<?> stateClass = Class.forName("android.view.InsetsState");
            Object state = stateClass.getConstructor().newInstance();
            Method method = iwm.getMethod(
                    "getWindowInsets", int.class, IBinder.class, stateClass);
            Object consumed = method.invoke(wm, 0, new Binder(), state);
            Rect frame = (Rect) stateClass.getMethod("getDisplayFrame").invoke(state);
            Field sourcesField = stateClass.getDeclaredField("mSources");
            sourcesField.setAccessible(true);
            Object sources = sourcesField.get(state);
            int count = (Integer) sources.getClass().getMethod("size").invoke(sources);
            Log.i(TAG, "insets ok consumed=" + consumed + " frame="
                    + frame.width() + "x" + frame.height() + " sources=" + count);
            if (!Boolean.TRUE.equals(consumed) || frame.width() != 1080
                    || frame.height() != 2400 || count <= 0) {
                throw new IllegalStateException("unexpected insets consumed=" + consumed
                        + " frame=" + frame + " sources=" + count);
            }
            out.setText("insets ok frame=1080x2400 sources=present consumed=true");
        } catch (Throwable t) {
            Log.e(TAG, "insets FAIL " + t, t);
            out.setText("insets FAIL " + t);
        }
    }

    private void checkProfile(TextView out) {
        try {
            UserManager um = (UserManager) getSystemService(Context.USER_SERVICE);
            boolean profile = um.isProfile();
            boolean managed = um.isManagedProfile();
            Object binder = service("user");
            Object ium = Class.forName("android.os.IUserManager$Stub")
                    .getMethod("asInterface", IBinder.class).invoke(null, binder);
            Method method = Class.forName("android.os.IUserManager")
                    .getMethod("getProfileType", int.class);
            String own = (String) method.invoke(ium, 0);
            String unknown = (String) method.invoke(ium, 9999);
            Log.i(TAG, "profile ok isProfile=" + profile + " isManaged=" + managed
                    + " own=[" + own + "] unknown=" + unknown);
            if (profile || managed || !"".equals(own) || unknown != null) {
                throw new IllegalStateException("unexpected profile isProfile=" + profile
                        + " isManaged=" + managed + " own=" + own + " unknown=" + unknown);
            }
            out.setText("profile ok isProfile=false own_empty=true unknown=null");
        } catch (Throwable t) {
            Log.e(TAG, "profile FAIL " + t, t);
            out.setText("profile FAIL " + t);
        }
    }

    private void checkTasks(TextView out) {
        try {
            ActivityManager am = (ActivityManager) getSystemService(Context.ACTIVITY_SERVICE);
            List<ActivityManager.AppTask> tasks = am.getAppTasks();
            int count = tasks == null ? -1 : tasks.size();
            if (count < 1) {
                throw new IllegalStateException("getAppTasks count=" + count);
            }
            ActivityManager.RecentTaskInfo info = tasks.get(0).getTaskInfo();
            if (info == null) {
                throw new IllegalStateException("getTaskInfo returned null");
            }
            int taskId = info.taskId;
            int id = info.id;
            boolean running = info.isRunning;
            int num = info.numActivities;
            ComponentName top = info.topActivity;
            ComponentName base = info.baseActivity;
            String topText = component(top);
            String baseText = component(base);
            Log.i(TAG, "tasks ok count=" + count + " taskId=" + taskId + " id=" + id
                    + " running=" + running + " num=" + num + " top=" + topText
                    + " base=" + baseText);
            String pkg = getPackageName();
            if (taskId <= 0 || id <= 0 || !running || top == null || base == null
                    || !pkg.equals(top.getPackageName()) || !pkg.equals(base.getPackageName())) {
                throw new IllegalStateException("unexpected task taskId=" + taskId
                        + " id=" + id + " running=" + running + " top=" + topText
                        + " base=" + baseText);
            }
            out.setText("tasks ok count>=1 info=decoded running=true top=own base=own");
        } catch (Throwable t) {
            Log.e(TAG, "tasks FAIL " + t, t);
            out.setText("tasks FAIL " + t);
        }
    }

    private static String component(ComponentName name) {
        return name == null ? "null" : name.getPackageName() + "/" + name.getClassName();
    }

    private void checkTaskDescription(TextView out) {
        try {
            ActivityManager.TaskDescription description =
                    new ActivityManager.TaskDescription.Builder()
                            .setLabel("Compat Probe")
                            .setIcon(R.drawable.w2_icon)
                            .setPrimaryColor(0xff112233)
                            .setBackgroundColor(0xff445566)
                            .build();
            setTaskDescription(description);
            Log.i(TAG, "taskdesc ok label=" + description.getLabel());
            out.setText("taskdesc ok label=Compat Probe");
        } catch (Throwable t) {
            Log.e(TAG, "taskdesc FAIL " + t, t);
            out.setText("taskdesc FAIL " + t);
        }
    }

    private void checkAppOpsProxy(TextView out) {
        try {
            AppOpsManager ops = (AppOpsManager) getSystemService(Context.APP_OPS_SERVICE);
            if (ops == null) {
                throw new IllegalStateException("AppOpsManager returned null");
            }
            int uid = Process.myUid();
            String pkg = getPackageName();
            int noteLocation = ops.noteProxyOpNoThrow(
                    AppOpsManager.OPSTR_FINE_LOCATION, pkg, uid, null,
                    "compat proxy location");
            int startLocation = ops.startProxyOpNoThrow(
                    AppOpsManager.OPSTR_FINE_LOCATION, uid, pkg, null,
                    "compat proxy location start");
            int noteCamera = ops.noteProxyOpNoThrow(
                    AppOpsManager.OPSTR_CAMERA, pkg, uid, null,
                    "compat proxy camera");
            int startCamera = ops.startProxyOpNoThrow(
                    AppOpsManager.OPSTR_CAMERA, uid, pkg, null,
                    "compat proxy camera start");
            if (startLocation == AppOpsManager.MODE_ALLOWED) {
                ops.finishProxyOp(AppOpsManager.OPSTR_FINE_LOCATION, uid, pkg, null);
            }
            String report = "appops note_location=" + noteLocation
                    + " start_location=" + startLocation
                    + " note_camera=" + noteCamera
                    + " start_camera=" + startCamera;
            Log.i(TAG, report);
            out.setText(report);
        } catch (Throwable t) {
            String report = "appops FAIL " + t;
            Log.e(TAG, report, t);
            out.setText(report);
        }
    }

    private void checkProvider(TextView out) {
        try {
            ProviderInfo info = getPackageManager().resolveContentProvider(AUTHORITY, 0);
            if (info == null) {
                throw new IllegalStateException("resolveContentProvider returned null");
            }
            ProviderInfo missing = getPackageManager().resolveContentProvider(
                    AUTHORITY + ".missing", 0);
            Log.i(TAG, "provider ok authority=" + info.authority
                    + " name=" + info.name + " missing=" + missing);
            if (!AUTHORITY.equals(info.authority)
                    || !"dev.acos.fixtures.compatcalls.ProbeProvider".equals(info.name)
                    || missing != null) {
                throw new IllegalStateException("unexpected provider authority="
                        + info.authority + " name=" + info.name + " missing=" + missing);
            }
            out.setText("provider ok authority=resolved name=ProbeProvider missing=null");
        } catch (Throwable t) {
            Log.e(TAG, "provider FAIL " + t, t);
            out.setText("provider FAIL " + t);
        }
    }
}
