package dev.acos.fixtures.jobsprobe;

import android.app.Activity;
import android.app.AlarmManager;
import android.app.PendingIntent;
import android.app.job.JobInfo;
import android.app.job.JobScheduler;
import android.content.BroadcastReceiver;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.os.BatteryManager;
import android.os.Bundle;
import android.os.PersistableBundle;
import android.os.SystemClock;
import android.util.Log;
import android.widget.TextView;

/**
 * JobScheduler / AlarmManager state probe. Every button runs one action and
 * REPLACES the `report` text with its result, so an assertion can never match
 * an older line. `counters` is live: jobs_ran / alarms_fired only move when the
 * system actually starts a job or delivers an alarm, and
 * next_alarm_changed counts ACTION_NEXT_ALARM_CLOCK_CHANGED broadcasts.
 */
public class MainActivity extends Activity {
    static final String TAG = "AcosJobsProbe";
    static volatile int jobsRan;
    static volatile int jobsStopped;
    static volatile int alarmsFired;
    static volatile int listenerFired;
    static volatile int nextAlarmChanged;
    static volatile int powerConnected;
    static volatile int powerDisconnected;
    static volatile int batteryLow;
    static volatile int batteryOkay;
    static volatile int storageLow;
    static volatile int storageOkay;
    static volatile String lastJobStatus = "job_status=none";
    private static volatile MainActivity active;

    private BroadcastReceiver nextAlarmReceiver;
    private BroadcastReceiver transitionReceiver;

    static void notifyCountersChanged() {
        MainActivity a = active;
        if (a != null) {
            a.runOnUiThread(a::refreshCounters);
        }
    }

    private JobScheduler js;
    private AlarmManager am;
    private ComponentName jobService;
    private long clockTrigger;

    private void show(String text) {
        Log.i(TAG, text.replace('\n', ' '));
        ((TextView) findViewById(R.id.report)).setText(text);
        refreshCounters();
    }

    private void refreshCounters() {
        ((TextView) findViewById(R.id.counters)).setText(
                "jobs_ran=" + jobsRan + " alarms_fired=" + alarmsFired
                        + " listener_fired=" + listenerFired
                        + " next_alarm_changed=" + nextAlarmChanged
                        + (jobsStopped > 0 ? " jobs_stopped=" + jobsStopped : "")
                        + " power_connected=" + powerConnected
                        + " power_disconnected=" + powerDisconnected
                        + " battery_low=" + batteryLow
                        + " battery_okay=" + batteryOkay
                        + " storage_low=" + storageLow
                        + " storage_ok=" + storageOkay);
        ((TextView) findViewById(R.id.job_status)).setText(lastJobStatus);
    }

    private PendingIntent pi(int code, String tag) {
        Intent i = new Intent(this, AlarmReceiver.class).putExtra("tag", tag);
        return PendingIntent.getBroadcast(this, code, i,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    private static String name(Throwable t) { return t.getClass().getSimpleName(); }

    @Override protected void onResume() {
        super.onResume();
        active = this;
        refreshCounters();
    }

    @Override protected void onDestroy() {
        if (transitionReceiver != null) {
            unregisterReceiver(transitionReceiver);
            transitionReceiver = null;
        }
        if (nextAlarmReceiver != null) {
            unregisterReceiver(nextAlarmReceiver);
            nextAlarmReceiver = null;
        }
        if (active == this) {
            active = null;
        }
        super.onDestroy();
    }

    @Override protected void onCreate(Bundle b) {
        super.onCreate(b);
        active = this;
        setContentView(R.layout.main);
        js = (JobScheduler) getSystemService(Context.JOB_SCHEDULER_SERVICE);
        am = (AlarmManager) getSystemService(Context.ALARM_SERVICE);
        jobService = new ComponentName(this, ProbeJobService.class);

        nextAlarmReceiver = new BroadcastReceiver() {
            @Override public void onReceive(Context c, Intent i) {
                nextAlarmChanged++;
                refreshCounters();
            }
        };
        registerReceiver(nextAlarmReceiver,
                new IntentFilter(AlarmManager.ACTION_NEXT_ALARM_CLOCK_CHANGED),
                Context.RECEIVER_NOT_EXPORTED);

        IntentFilter transitions = new IntentFilter();
        transitions.addAction(Intent.ACTION_POWER_CONNECTED);
        transitions.addAction(Intent.ACTION_POWER_DISCONNECTED);
        transitions.addAction(Intent.ACTION_BATTERY_LOW);
        transitions.addAction(Intent.ACTION_BATTERY_OKAY);
        transitions.addAction(Intent.ACTION_DEVICE_STORAGE_LOW);
        transitions.addAction(Intent.ACTION_DEVICE_STORAGE_OK);
        transitionReceiver = new BroadcastReceiver() {
            @Override public void onReceive(Context c, Intent i) {
                String action = i.getAction();
                Log.i(TAG, "TRANSITION " + action);
                if (Intent.ACTION_POWER_CONNECTED.equals(action)) {
                    powerConnected++;
                } else if (Intent.ACTION_POWER_DISCONNECTED.equals(action)) {
                    powerDisconnected++;
                } else if (Intent.ACTION_BATTERY_LOW.equals(action)) {
                    batteryLow++;
                } else if (Intent.ACTION_BATTERY_OKAY.equals(action)) {
                    batteryOkay++;
                } else if (Intent.ACTION_DEVICE_STORAGE_LOW.equals(action)) {
                    storageLow++;
                } else if (Intent.ACTION_DEVICE_STORAGE_OK.equals(action)) {
                    storageOkay++;
                }
                notifyCountersChanged();
            }
        };
        registerReceiver(transitionReceiver, transitions, Context.RECEIVER_NOT_EXPORTED);

        findViewById(R.id.sched_a).setOnClickListener(v -> show("schedule_a=" + js.schedule(
                new JobInfo.Builder(1, jobService).setMinimumLatency(3_600_000L).build())));
        findViewById(R.id.sched_now).setOnClickListener(v -> show("schedule_now=" + js.schedule(
                new JobInfo.Builder(5, jobService).build())));
        findViewById(R.id.sched_ongoing).setOnClickListener(v -> {
            PersistableBundle extras = new PersistableBundle();
            extras.putInt("ongoing", 1);
            extras.putInt("reschedule", 1);
            show("schedule_ongoing=" + js.schedule(
                    new JobInfo.Builder(6, jobService)
                            .setExtras(extras)
                            .setMinimumLatency(3_600_000L)
                            .build()));
        });
        findViewById(R.id.sched_b).setOnClickListener(v -> show("schedule_b=" + js.schedule(
                new JobInfo.Builder(2, jobService)
                        .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY).build())));
        findViewById(R.id.sched_c).setOnClickListener(v -> {
            PersistableBundle extras = new PersistableBundle();
            extras.putInt("fail_reschedule", 1);
            show("schedule_c=" + js.schedule(
                    new JobInfo.Builder(7, jobService)
                            .setExtras(extras)
                            .setBackoffCriteria(10_000L, JobInfo.BACKOFF_POLICY_LINEAR)
                            .build()));
        });
        findViewById(R.id.sched_charging).setOnClickListener(v -> show("schedule_charging=" + js.schedule(
                new JobInfo.Builder(8, jobService)
                        .setRequiresCharging(true)
                        .build())));
        findViewById(R.id.cancel_b).setOnClickListener(v -> {
            js.cancel(2);
            show("cancel_b=done pending=" + js.getAllPendingJobs().size()
                    + " job2=" + (js.getPendingJob(2) == null ? "null" : "present"));
        });
        findViewById(R.id.pending).setOnClickListener(v -> {
            JobInfo one = js.getPendingJob(1);
            String detail = one == null ? "job1=null"
                    : "job1=present latency=" + one.getMinLatencyMillis()
                            + " service=" + one.getService().getClassName().replaceAll(".*\\.", "");
            JobInfo two = js.getPendingJob(2);
            String net = two == null ? "job2=null"
                    : "job2=present network=" + (two.getRequiredNetwork() != null);
            show("pending=" + js.getAllPendingJobs().size() + "\n" + detail + "\n" + net
                    + "\nreason1=" + js.getPendingJobReason(1)
                    + " reason99=" + js.getPendingJobReason(99));
        });
        findViewById(R.id.sched_bad).setOnClickListener(v -> {
            try {
                js.schedule(new JobInfo.Builder(3, new ComponentName(this, NoPermissionService.class))
                        .setMinimumLatency(1000).build());
                show("bad_perm=scheduled");
            } catch (Throwable t) {
                show("bad_perm=" + name(t));
            }
        });
        findViewById(R.id.sched_missing).setOnClickListener(v -> {
            try {
                js.schedule(new JobInfo.Builder(4, new ComponentName(this, "dev.acos.fixtures.jobsprobe.Nope"))
                        .setMinimumLatency(1000).build());
                show("missing=scheduled");
            } catch (Throwable t) {
                show("missing=" + name(t));
            }
        });
        findViewById(R.id.sched_ns).setOnClickListener(v -> {
            JobScheduler ns = js.forNamespace("probe-ns");
            int r = ns.schedule(new JobInfo.Builder(10, jobService).setMinimumLatency(3_600_000L).build());
            show("ns_schedule=" + r + " ns_pending=" + ns.getAllPendingJobs().size()
                    + " default_pending=" + js.getAllPendingJobs().size()
                    + " ns_job10=" + (ns.getPendingJob(10) != null)
                    + " default_job10=" + (js.getPendingJob(10) != null)
                    + " all_namespaces=" + js.getPendingJobsInAllNamespaces().size());
        });
        findViewById(R.id.alarm_set).setOnClickListener(v -> {
            am.set(AlarmManager.RTC, System.currentTimeMillis() + 3_600_000L, pi(1, "set"));
            boolean created = PendingIntent.getBroadcast(this, 1,
                    new Intent(this, AlarmReceiver.class).putExtra("tag", "set"),
                    PendingIntent.FLAG_NO_CREATE | PendingIntent.FLAG_IMMUTABLE) != null;
            am.cancel(pi(1, "set"));
            show("alarm_set=ok sender_exists=" + created + " alarm_cancel=ok");
        });
        findViewById(R.id.alarm_d).setOnClickListener(v -> {
            long trigger = System.currentTimeMillis() + 3_600_000L;
            am.set(AlarmManager.RTC, trigger, pi(8, "alarm-d"));
            show("alarm_d=set trigger=" + trigger);
        });
        findViewById(R.id.alarm_e).setOnClickListener(v -> {
            long trigger = SystemClock.elapsedRealtime() + 3_600_000L;
            am.set(AlarmManager.ELAPSED_REALTIME, trigger, "alarm-e", () -> {
                listenerFired++;
                Log.i(TAG, "LISTENER-FIRED alarm-e");
                notifyCountersChanged();
            }, null);
            show("alarm_e=set trigger=" + trigger);
        });
        findViewById(R.id.alarm_clock).setOnClickListener(v -> {
            clockTrigger = System.currentTimeMillis() + 3_600_000L;
            try {
                am.setAlarmClock(new AlarmManager.AlarmClockInfo(clockTrigger, pi(6, "show")), pi(7, "clock"));
                AlarmManager.AlarmClockInfo next = am.getNextAlarmClock();
                show("alarm_clock=set next_present=" + (next != null)
                        + " next_matches=" + (next != null && next.getTriggerTime() == clockTrigger)
                        + " show_intent=" + (next != null && next.getShowIntent() != null));
            } catch (Throwable t) {
                show("alarm_clock=" + name(t));
            }
        });
        findViewById(R.id.alarm_clock_cancel).setOnClickListener(v -> {
            am.cancel(pi(7, "clock"));
            show("alarm_clock_cancel=done next=" + (am.getNextAlarmClock() == null ? "null" : "present"));
        });
        findViewById(R.id.check_battery).setOnClickListener(v -> {
            Intent sticky = registerReceiver(null, new IntentFilter(Intent.ACTION_BATTERY_CHANGED));
            if (sticky == null) {
                show("battery_sticky=null");
                return;
            }
            int level = sticky.getIntExtra(BatteryManager.EXTRA_LEVEL, -1);
            int status = sticky.getIntExtra(BatteryManager.EXTRA_STATUS, -1);
            int plugged = sticky.getIntExtra(BatteryManager.EXTRA_PLUGGED, -1);
            boolean low = sticky.getBooleanExtra(BatteryManager.EXTRA_BATTERY_LOW, false);
            BatteryManager bm = getSystemService(BatteryManager.class);
            int propCap = bm != null ? bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY) : -1;
            boolean bmChg = bm != null && bm.isCharging();
            show("battery_sticky=present level=" + level + " status=" + status + " plugged=" + plugged + " low=" + low + " prop_cap=" + propCap + " bm_chg=" + bmChg);
        });
    }
}
