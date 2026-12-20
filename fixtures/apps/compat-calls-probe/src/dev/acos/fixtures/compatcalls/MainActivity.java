package dev.acos.fixtures.compatcalls;

import android.app.Activity;
import android.app.ActivityManager;
import android.content.ComponentName;
import android.content.Context;
import android.content.SharedPreferences;
import android.content.pm.ProviderInfo;
import android.graphics.Rect;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.os.Binder;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.UserManager;
import android.os.storage.StorageManager;
import android.os.storage.StorageVolume;
import android.util.Log;
import android.widget.TextView;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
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
                && getIntent().getBooleanExtra("second_task", false)) {
            ((TextView) findViewById(R.id.tasks_report)).setText("main resumed=0");
            return;
        }
        checkInsets((TextView) findViewById(R.id.insets_report));
        checkProfile((TextView) findViewById(R.id.profile_report));
        checkTasks((TextView) findViewById(R.id.tasks_report));
        checkTaskDescription((TextView) findViewById(R.id.taskdesc_report));
        checkProvider((TextView) findViewById(R.id.provider_report));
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

        try {
            File extDir = getExternalFilesDir(null);
            String report = "storage ext_dir="
                    + (extDir == null ? "null" : extDir.getAbsolutePath())
                    + " exists=" + (extDir != null && extDir.exists())
                    + " can_write=" + (extDir != null && extDir.canWrite());
            Log.i(TAG, report);
            summary.append(" | ").append(report);

            File logsDir = extDir == null ? null : new File(extDir, "logs");
            boolean mkdirs = logsDir != null && logsDir.mkdirs();
            report = "storage mkdirs=" + mkdirs
                    + " path=" + (logsDir == null ? "null" : logsDir.getAbsolutePath());
            Log.i(TAG, report);
            summary.append(" | ").append(report);

            if (logsDir == null) {
                report = "storage ext_write FAIL no external files dir";
                Log.e(TAG, report);
            } else {
                File latest = new File(logsDir, "latest.log");
                byte[] payload = "external-control".getBytes(StandardCharsets.UTF_8);
                try {
                    try (FileOutputStream stream = new FileOutputStream(latest)) {
                        stream.write(payload);
                    }
                    byte[] readBack = readAll(latest);
                    boolean ok = java.util.Arrays.equals(payload, readBack);
                    report = "storage ext_write " + (ok ? "ok" : "FAIL read_mismatch")
                            + " path=" + latest.getAbsolutePath()
                            + " bytes=" + readBack.length
                            + " read_ok=" + ok;
                    if (ok) {
                        Log.i(TAG, report);
                    } else {
                        Log.e(TAG, report);
                    }
                } catch (Throwable t) {
                    report = "storage ext_write FAIL " + t;
                    Log.e(TAG, report);
                }
            }
            summary.append(" | ").append(report);
        } catch (Throwable t) {
            String report = "storage ext_dir FAIL " + t;
            Log.e(TAG, report);
            summary.append(" | ").append(report);
        }

        try {
            File internalDir = new File(getFilesDir(), "logs");
            boolean mkdirs = internalDir.mkdirs() || internalDir.isDirectory();
            File latest = new File(internalDir, "latest.log");
            byte[] payload = "internal-control".getBytes(StandardCharsets.UTF_8);
            byte[] readBack;
            try (FileOutputStream stream = new FileOutputStream(latest)) {
                stream.write(payload);
            }
            readBack = readAll(latest);
            boolean ok = java.util.Arrays.equals(payload, readBack);
            String report = "storage internal " + (ok ? "ok" : "FAIL read_mismatch")
                    + " mkdirs=" + mkdirs
                    + " path=" + latest.getAbsolutePath()
                    + " bytes=" + readBack.length
                    + " read_ok=" + ok;
            if (ok) {
                Log.i(TAG, report);
            } else {
                Log.e(TAG, report);
            }
            summary.append(" | ").append(report);
        } catch (Throwable t) {
            String report = "storage internal FAIL " + t;
            Log.e(TAG, report);
            summary.append(" | ").append(report);
        }

        out.setText(summary.toString());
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
