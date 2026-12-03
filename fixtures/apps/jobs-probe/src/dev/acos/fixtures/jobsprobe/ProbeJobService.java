package dev.acos.fixtures.jobsprobe;

import android.app.job.JobParameters;
import android.app.job.JobService;
import android.util.Log;

/** Counts started jobs (they only start when something runs them). */
public class ProbeJobService extends JobService {
    @Override public boolean onStartJob(JobParameters p) {
        MainActivity.jobsRan++;
        MainActivity.notifyCountersChanged();
        Log.i(MainActivity.TAG, "JOB-STARTED id=" + p.getJobId());
        return false; // finished synchronously
    }

    @Override public boolean onStopJob(JobParameters p) {
        Log.i(MainActivity.TAG, "JOB-STOPPED id=" + p.getJobId());
        return false;
    }
}
