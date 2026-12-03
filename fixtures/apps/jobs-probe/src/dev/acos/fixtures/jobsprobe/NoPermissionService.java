package dev.acos.fixtures.jobsprobe;

import android.app.job.JobParameters;
import android.app.job.JobService;

/** A JobService declared without android.permission.BIND_JOB_SERVICE: the system must refuse to schedule it. */
public class NoPermissionService extends JobService {
    @Override public boolean onStartJob(JobParameters p) { return false; }
    @Override public boolean onStopJob(JobParameters p) { return false; }
}
