package dev.acos.fixtures.jobsprobe;

import android.app.job.JobParameters;
import android.app.job.JobService;
import android.net.Network;
import android.util.Log;

public class ProbeJobService extends JobService {
    @Override public boolean onStartJob(JobParameters p) {
        boolean ongoing = p.getExtras().getInt("ongoing", 0) != 0;
        boolean failReschedule = p.getExtras().getInt("fail_reschedule", 0) != 0;
        Network net = p.getNetwork();
        String netStr = net == null ? "null" : net.toString();
        MainActivity.jobsRan++;
        MainActivity.lastJobStatus = "job_id=" + p.getJobId() + " network=" + netStr
                + " fail_reschedule=" + failReschedule
                + (net != null ? " synced=1" : "");
        MainActivity.notifyCountersChanged();
        Log.i(MainActivity.TAG, "JOB-STARTED id=" + p.getJobId() + " ongoing=" + ongoing
                + " network=" + netStr + " fail_reschedule=" + failReschedule);
        if (failReschedule) {
            jobFinished(p, true);
            return true;
        }
        return ongoing;
    }

    @Override public boolean onStopJob(JobParameters p) {
        boolean reschedule = p.getExtras().getInt("reschedule", 0) != 0;
        MainActivity.jobsStopped++;
        MainActivity.notifyCountersChanged();
        Log.i(MainActivity.TAG, "JOB-STOPPED id=" + p.getJobId() + " reschedule=" + reschedule);
        return reschedule;
    }
}
