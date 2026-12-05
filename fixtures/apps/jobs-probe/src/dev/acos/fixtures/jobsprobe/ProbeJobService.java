package dev.acos.fixtures.jobsprobe;

import android.app.job.JobParameters;
import android.app.job.JobService;
import android.util.Log;

public class ProbeJobService extends JobService {
    @Override public boolean onStartJob(JobParameters p) {
        boolean ongoing = p.getExtras().getInt("ongoing", 0) != 0;
        MainActivity.jobsRan++;
        MainActivity.notifyCountersChanged();
        Log.i(MainActivity.TAG, "JOB-STARTED id=" + p.getJobId() + " ongoing=" + ongoing);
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
