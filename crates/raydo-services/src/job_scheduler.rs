//! `IJobScheduler` ("jobscheduler"): the honest core state of the job service.
//!
//! What this service does (and does not) do, in AOSP terms
//! (`JobSchedulerService.JobSchedulerStub`, android-14.0.0_r75):
//!
//! * `schedule`/`enqueue`/`scheduleAsPackage` **validate** the request like
//!   `enforceValidJobRequest` (the named service must exist, belong to the
//!   caller's uid and require `android.permission.BIND_JOB_SERVICE`, else
//!   `IllegalArgumentException`), enforce the 150-jobs-per-uid cap
//!   (`IllegalStateException`) and then **keep the job**: the decoded facts and
//!   the exact `JobInfo` bytes.
//! * `getAllPendingJobs`, `getPendingJob`, `getAllPendingJobsInNamespace`,
//!   `cancel*` answer from that one list, so what the app scheduled is what it
//!   reads back. The namespace is **argument 0** of every call (API 34); the
//!   old "package" reading of that argument was wrong.
//! * **Nothing executes.** A scheduled job is pending forever: no `JobService`
//!   is bound and no `startJob` is sent, whatever its constraints or timing.
//!   Running jobs on the agent's request is the upcoming `system.jobs` module
//!   (`docs/BACKGROUND_JOBS_PLAN.md`); this core never fakes a run.
//!
//! The caller is the transaction's process: `raydo_parcel::calling_uid()` is the
//! uid the package manager allocated for that guest process (BINDERPID).

use std::sync::{Arc, Mutex, PoisonError};

use raydo_aidl::MethodInfo;
use raydo_parcel::Parcel;

use crate::error::{Result, ServiceError};
use crate::exception::{write_no_exception, EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE, EX_NULL_POINTER, EX_SECURITY};
use crate::host::{CallResult, ServiceObject};
use crate::job_info::{read_job_info, JobInfoFacts, ParsedJobInfo, JOB_INFO_CLASS};
use crate::pms::{is_application_uid, PmsState};
use crate::value::Value;

/// `JobScheduler.RESULT_SUCCESS`.
pub const JOB_RESULT_SUCCESS: i32 = 1;
/// `JobScheduler.RESULT_FAILURE`.
pub const JOB_RESULT_FAILURE: i32 = 0;
/// `JobSchedulerService.MAX_JOBS_PER_APP` (`:188`).
pub const MAX_JOBS_PER_APP: usize = 150;
/// `JobService.PERMISSION_BIND`.
pub const PERMISSION_BIND_JOB_SERVICE: &str = "android.permission.BIND_JOB_SERVICE";
/// `JobScheduler.PENDING_JOB_REASON_INVALID_JOB_ID`.
pub const PENDING_JOB_REASON_INVALID_JOB_ID: i32 = -2;
/// `JobScheduler.PENDING_JOB_REASON_UNDEFINED`.
pub const PENDING_JOB_REASON_UNDEFINED: i32 = 0;

pub const MIN_BACKOFF_MILLIS: i64 = 10_000;
pub const MAX_BACKOFF_DELAY_MILLIS: i64 = 5 * 60 * 60 * 1000;
pub const DEFAULT_INITIAL_BACKOFF_MILLIS: i64 = 30_000;
pub const BACKOFF_POLICY_LINEAR: i32 = 0;
pub const BACKOFF_POLICY_EXPONENTIAL: i32 = 1;
pub const MIN_PERIOD_MILLIS: i64 = 15 * 60 * 1000;
pub const MIN_FLEX_MILLIS: i64 = 5 * 60 * 1000;
pub const MAX_ALLOWED_PERIOD_MS: i64 = 365 * 24 * 60 * 60 * 1000;

#[must_use]
pub fn compute_backoff_delay_ms(
    initial_backoff_ms: i64,
    backoff_policy: i32,
    attempts: u32,
) -> i64 {
    if attempts == 0 {
        return 0;
    }
    let base = initial_backoff_ms.max(MIN_BACKOFF_MILLIS);
    let raw = match backoff_policy {
        BACKOFF_POLICY_LINEAR => base.saturating_mul(i64::from(attempts)),
        _ => {
            let shift = attempts.saturating_sub(1);
            if shift >= 62 {
                MAX_BACKOFF_DELAY_MILLIS
            } else {
                base.saturating_mul(1i64 << shift)
            }
        }
    };
    raw.clamp(MIN_BACKOFF_MILLIS, MAX_BACKOFF_DELAY_MILLIS)
}

#[must_use]
pub fn compute_periodic_rearm_offset_ms(interval_ms: i64, flex_ms: i64) -> i64 {
    let period = interval_ms.clamp(MIN_PERIOD_MILLIS, MAX_ALLOWED_PERIOD_MS);
    if flex_ms > 0 && flex_ms < period {
        let flex = flex_ms.clamp(MIN_FLEX_MILLIS, period);
        period.saturating_sub(flex).max(1)
    } else {
        period
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RescheduleOutcome {
    pub attempt: u32,
    pub reschedule_in_ms: i64,
    pub eligible_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RearmOutcome {
    pub next_eligible_at_ms: u64,
    pub interval_ms: i64,
}

const DESCRIPTOR: &str = "android.app.job.IJobScheduler";

/// One job the app scheduled and has not cancelled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRecord {
    /// The job's namespace (`None` is the default namespace).
    pub namespace: Option<String>,
    /// The uid that scheduled it (`Binder.getCallingUid()`).
    pub uid: i32,
    /// The package that owns the service component.
    pub package: String,
    /// The decoded request.
    pub facts: JobInfoFacts,
    /// The exact `JobInfo.writeToParcel` bytes, replayed by the pending list.
    pub raw: Vec<u8>,
    /// How many `JobWorkItem`s were enqueued (`enqueue`); they are never run.
    pub work_items: u32,
    /// Host wall clock (ms) of the last `schedule`.
    pub scheduled_at_ms: u64,
    /// Schedule order (a replaced job takes a new sequence number).
    pub seq: u64,
    pub attempt: u32,
    pub reschedule_in_ms: Option<i64>,
    pub eligible_at_ms: Option<u64>,
}

impl JobRecord {
    /// The job id.
    #[must_use]
    pub fn id(&self) -> i32 {
        self.facts.id
    }
}

/// `IJobScheduler` state: the pending jobs this session.
#[derive(Debug, Default)]
pub struct JobState {
    /// Pending jobs in schedule order.
    pub jobs: Vec<JobRecord>,
    next_seq: u64,
}

impl JobState {
    /// New empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Jobs scheduled by `uid` (`JobStore.countJobsForUid`).
    #[must_use]
    pub fn count_for_uid(&self, uid: i32) -> usize {
        self.jobs.iter().filter(|j| j.uid == uid).count()
    }

    /// Add or replace the job `(uid, namespace, id)` (`scheduleAsPackage`
    /// "implicitly replaces the existing job record").
    pub fn schedule(&mut self, mut record: JobRecord, enqueued_work: bool) {
        self.next_seq += 1;
        record.seq = self.next_seq;
        if let Some(index) = self
            .jobs
            .iter()
            .position(|j| j.uid == record.uid && j.namespace == record.namespace && j.id() == record.id())
        {
            let old = self.jobs.remove(index);
            record.work_items = old.work_items;
        }
        if enqueued_work {
            record.work_items += 1;
        }
        self.jobs.push(record);
    }

    /// The pending job `(uid, namespace, id)`.
    #[must_use]
    pub fn get(&self, uid: i32, namespace: Option<&str>, id: i32) -> Option<&JobRecord> {
        self.jobs
            .iter()
            .find(|j| j.uid == uid && j.namespace.as_deref() == namespace && j.id() == id)
    }

    /// `JobSchedulerService.cancelJob`: remove one job.
    pub fn cancel(&mut self, uid: i32, namespace: Option<&str>, id: i32) -> bool {
        let before = self.jobs.len();
        self.jobs
            .retain(|j| !(j.uid == uid && j.namespace.as_deref() == namespace && j.id() == id));
        self.jobs.len() != before
    }

    pub fn cancel_if_seq(&mut self, uid: i32, namespace: Option<&str>, id: i32, seq: u64) -> bool {
        let before = self.jobs.len();
        self.jobs.retain(|j| {
            !(j.uid == uid && j.namespace.as_deref() == namespace && j.id() == id && j.seq == seq)
        });
        self.jobs.len() != before
    }

    pub fn record_reschedule(
        &mut self,
        uid: i32,
        namespace: Option<&str>,
        id: i32,
        seq: u64,
        now_ms: u64,
    ) -> Option<RescheduleOutcome> {
        let job = self.jobs.iter_mut().find(|j| {
            j.uid == uid && j.namespace.as_deref() == namespace && j.id() == id && j.seq == seq
        })?;
        let next_attempt = job.attempt.saturating_add(1);
        let delay_ms = compute_backoff_delay_ms(
            job.facts.initial_backoff_ms,
            job.facts.backoff_policy,
            next_attempt,
        );
        let eligible_at_ms = now_ms.saturating_add(u64::try_from(delay_ms).unwrap_or(0));
        job.attempt = next_attempt;
        job.reschedule_in_ms = Some(delay_ms);
        job.eligible_at_ms = Some(eligible_at_ms);
        job.facts.has_late_constraint = false;
        Some(RescheduleOutcome {
            attempt: next_attempt,
            reschedule_in_ms: delay_ms,
            eligible_at_ms,
        })
    }

    pub fn rearm_periodic(
        &mut self,
        uid: i32,
        namespace: Option<&str>,
        id: i32,
        seq: u64,
        now_ms: u64,
    ) -> Option<RearmOutcome> {
        let job = self.jobs.iter_mut().find(|j| {
            j.uid == uid && j.namespace.as_deref() == namespace && j.id() == id && j.seq == seq
        })?;
        if !job.facts.periodic {
            return None;
        }
        let offset_ms = compute_periodic_rearm_offset_ms(job.facts.interval_ms, job.facts.flex_ms);
        let next_eligible_at_ms = now_ms.saturating_add(u64::try_from(offset_ms).unwrap_or(0));
        job.attempt = 0;
        job.reschedule_in_ms = None;
        job.eligible_at_ms = Some(next_eligible_at_ms);
        Some(RearmOutcome {
            next_eligible_at_ms,
            interval_ms: offset_ms,
        })
    }

    /// `cancelAll` / `cancelAllInNamespace`: remove every job of `uid`, or only
    /// those of one namespace.
    pub fn cancel_all(&mut self, uid: i32, only_namespace: Option<Option<&str>>) -> usize {
        let before = self.jobs.len();
        self.jobs.retain(|j| {
            !(j.uid == uid
                && match only_namespace {
                    None => true,
                    Some(ns) => j.namespace.as_deref() == ns,
                })
        });
        before - self.jobs.len()
    }

    pub fn cancel_matching_package(&mut self, package: Option<&str>) -> usize {
        let before = self.jobs.len();
        match package {
            Some(pkg) => self.jobs.retain(|j| j.package != pkg),
            None => self.jobs.clear(),
        }
        before - self.jobs.len()
    }

    /// The namespaces `uid` has jobs in, in first-seen order.
    #[must_use]
    pub fn namespaces_for(&self, uid: i32) -> Vec<Option<String>> {
        let mut out: Vec<Option<String>> = Vec::new();
        for job in self.jobs.iter().filter(|j| j.uid == uid) {
            if !out.contains(&job.namespace) {
                out.push(job.namespace.clone());
            }
        }
        out
    }

    /// `uid`'s jobs in `namespace`, in schedule order.
    #[must_use]
    pub fn in_namespace(&self, uid: i32, namespace: Option<&str>) -> Vec<&JobRecord> {
        self.jobs
            .iter()
            .filter(|j| j.uid == uid && j.namespace.as_deref() == namespace)
            .collect()
    }
}

/// `IJobScheduler` handler.
pub struct JobSchedulerService {
    state: Arc<Mutex<JobState>>,
    pms: Option<Arc<Mutex<PmsState>>>,
}

fn android(code: i32, message: impl Into<String>) -> ServiceError {
    ServiceError::Android {
        code,
        message: message.into(),
    }
}

fn component_text(facts: &JobInfoFacts) -> String {
    format!("ComponentInfo{{{}/{}}}", facts.service_package, facts.service_class)
}

fn unsupported(interface: &str, method: &MethodInfo) -> ServiceError {
    ServiceError::UnsupportedAndroidApi {
        interface: interface.to_string(),
        code: method.code,
        method: method.name.clone(),
    }
}

/// `JobSchedulerStub.validateNamespace`.
fn validate_namespace(namespace: Option<String>) -> Result<Option<String>> {
    match namespace {
        Some(ns) if ns.is_empty() => Err(android(EX_ILLEGAL_ARGUMENT, "namespace cannot be empty")),
        Some(ns) if ns.chars().count() > 1000 => Err(android(
            EX_ILLEGAL_ARGUMENT,
            "namespace cannot be more than 1000 characters",
        )),
        other => Ok(other),
    }
}

fn caller_uid() -> i32 {
    raydo_parcel::calling_uid() as i32
}

impl JobSchedulerService {
    /// Wrap shared state (no package manager: service validation is skipped).
    #[must_use]
    pub fn new(state: Arc<Mutex<JobState>>) -> Self {
        Self { state, pms: None }
    }

    /// Wrap shared state and validate component names against `pms`.
    #[must_use]
    pub fn with_pms(state: Arc<Mutex<JobState>>, pms: Arc<Mutex<PmsState>>) -> Self {
        Self {
            state,
            pms: Some(pms),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, JobState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `JobSchedulerStub.enforceValidJobRequest`.
    fn enforce_valid_job_request(&self, uid: i32, facts: &JobInfoFacts) -> Result<()> {
        let Some(pms) = &self.pms else {
            return Ok(());
        };
        let pms = pms.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((record, service)) =
            pms.service_declaration(&facts.service_package, &facts.service_class)
        else {
            return Err(android(
                EX_ILLEGAL_ARGUMENT,
                format!(
                    "Tried to schedule job for non-existent component: {}",
                    component_text(facts)
                ),
            ));
        };
        // uid 0 is "no caller identity recorded" (a host-side call or a test);
        // every guest process carries its package's application uid.
        if is_application_uid(uid as u32) && record.app.uid != uid {
            return Err(android(
                EX_ILLEGAL_ARGUMENT,
                format!("uid {uid} cannot schedule job in {}", facts.service_package),
            ));
        }
        if service.permission != PERMISSION_BIND_JOB_SERVICE {
            return Err(android(
                EX_ILLEGAL_ARGUMENT,
                format!(
                    "Scheduled service {} does not require {PERMISSION_BIND_JOB_SERVICE} permission",
                    component_text(facts)
                ),
            ));
        }
        if !pms.is_service_enabled(&facts.service_package, &facts.service_class) {
            return Err(android(
                EX_ILLEGAL_ARGUMENT,
                format!("Scheduled service {} is disabled", component_text(facts)),
            ));
        }
        Ok(())
    }

    fn may_schedule_for_others(&self, uid: i32) -> bool {
        // `UPDATE_DEVICE_STATS` is a signature permission an app never holds;
        // the system uid (a host-originated call) does.
        if uid == 1000 {
            return true;
        }
        let Some(pms) = &self.pms else {
            return false;
        };
        let pms = pms.lock().unwrap_or_else(PoisonError::into_inner);
        pms.packages_for_uid(uid).iter().any(|package| {
            pms.check_permission_for(Some(package), "android.permission.UPDATE_DEVICE_STATS") == 0
        })
    }

    fn do_schedule(
        &mut self,
        name: &str,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<()> {
        let uid = caller_uid();
        let namespace = data.read_string16()?;
        if data.read_int32()? == 0 {
            return Err(android(EX_NULL_POINTER, "job is null"));
        }
        let ParsedJobInfo { facts, raw } = read_job_info(data, name == "schedule")?;
        // `RAYDO_PARCEL_DUMP=<base>`: keep the image's own JobInfo bytes (the golden
        // fixtures in the tests below were captured this way). Inert when unset.
        let _ = crate::parcel_dump::dump_bytes(&format!("jobinfo-{name}"), &raw);
        let mut work = false;
        match name {
            "enqueue" => {
                // The JobWorkItem is the last argument and is never executed;
                // only its presence is kept (`enqueue` requires it).
                if data.read_int32()? == 0 {
                    return Err(android(EX_NULL_POINTER, "work is null"));
                }
                data.set_data_position(data.data_size());
                work = true;
            }
            "scheduleAsPackage" => {
                let package = data.read_string16()?;
                let _user_id = data.read_int32()?;
                let _tag = data.read_string16()?;
                if package.is_none() {
                    return Err(android(
                        EX_NULL_POINTER,
                        "Must specify a package for scheduleAsPackage()",
                    ));
                }
                if !self.may_schedule_for_others(uid) {
                    return Err(android(
                        EX_SECURITY,
                        format!("Caller uid {uid} not permitted to schedule jobs for other apps"),
                    ));
                }
            }
            _ => {}
        }
        self.enforce_valid_job_request(uid, &facts)?;
        let namespace = validate_namespace(namespace)?;
        let mut state = self.lock();
        // `scheduleAsPackage` jobs on behalf of others skip the cap; for the
        // rest AOSP throws once the uid already holds more than 150 jobs.
        if name != "scheduleAsPackage" && state.count_for_uid(uid) > MAX_JOBS_PER_APP {
            return Err(android(
                EX_ILLEGAL_STATE,
                format!("Apps may not schedule more than {MAX_JOBS_PER_APP} distinct jobs"),
            ));
        }
        let package = facts.service_package.clone();
        let scheduled_at_ms = crate::intents::now_ms();
        let eligible_at_ms = (facts.min_latency_ms > 0 && !facts.periodic)
            .then(|| scheduled_at_ms.saturating_add(u64::try_from(facts.min_latency_ms).unwrap_or(0)));
        state.schedule(
            JobRecord {
                namespace,
                uid,
                package,
                facts,
                raw,
                work_items: 0,
                scheduled_at_ms,
                seq: 0,
                attempt: 0,
                reschedule_in_ms: None,
                eligible_at_ms,
            },
            work,
        );
        drop(state);
        write_no_exception(reply);
        reply.write_int32(JOB_RESULT_SUCCESS);
        Ok(())
    }

    fn write_slice(reply: &mut Parcel, jobs: &[&JobRecord]) -> Result<()> {
        // `ParceledListSlice.writeToParcel`: count, element class name, then
        // each element as a typed object (presence marker + payload).
        reply.write_int32(i32::try_from(jobs.len()).map_err(|_| android(EX_ILLEGAL_STATE, "too many jobs"))?);
        if jobs.is_empty() {
            return Ok(());
        }
        reply.write_string16(JOB_INFO_CLASS)?;
        for job in jobs {
            reply.write_int32(1);
            reply.write_raw_bytes(&job.raw);
        }
        Ok(())
    }
}

impl ServiceObject for JobSchedulerService {
    fn serves_raw(&self, interface: &str, method: &str) -> bool {
        interface == DESCRIPTOR
            && matches!(
                method,
                "schedule"
                    | "enqueue"
                    | "scheduleAsPackage"
                    | "getPendingJob"
                    | "getAllPendingJobs"
                    | "getAllPendingJobsInNamespace"
            )
    }

    /// The methods whose argument or reply carries a `JobInfo` (a nested,
    /// variable-length parcelable the generic codec does not model) are served
    /// here byte for byte; see [`crate::job_info`].
    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != DESCRIPTOR {
            return Ok(false);
        }
        let Some(method) = raydo_aidl::lookup(interface, code) else {
            return Ok(false);
        };
        let uid = caller_uid();
        match method.name.as_str() {
            name @ ("schedule" | "enqueue" | "scheduleAsPackage") => {
                self.do_schedule(name, data, reply)?;
                Ok(true)
            }
            "getPendingJob" => {
                let namespace = validate_namespace(data.read_string16()?)?;
                let id = data.read_int32()?;
                let state = self.lock();
                write_no_exception(reply);
                match state.get(uid, namespace.as_deref(), id) {
                    Some(job) => {
                        reply.write_int32(1);
                        reply.write_raw_bytes(&job.raw);
                    }
                    None => reply.write_int32(0),
                }
                Ok(true)
            }
            "getAllPendingJobsInNamespace" => {
                let namespace = validate_namespace(data.read_string16()?)?;
                let state = self.lock();
                let jobs = state.in_namespace(uid, namespace.as_deref());
                write_no_exception(reply);
                reply.write_int32(1);
                Self::write_slice(reply, &jobs)?;
                Ok(true)
            }
            "getAllPendingJobs" => {
                // `Map<String, ParceledListSlice<JobInfo>>`: count, then per
                // entry the namespace (null for the default) and the slice.
                let state = self.lock();
                let namespaces = state.namespaces_for(uid);
                write_no_exception(reply);
                reply.write_int32(i32::try_from(namespaces.len()).map_err(|_| android(EX_ILLEGAL_STATE, "too many namespaces"))?);
                for namespace in &namespaces {
                    reply.write_string16_opt(namespace.as_deref())?;
                    reply.write_int32(1);
                    Self::write_slice(reply, &state.in_namespace(uid, namespace.as_deref()))?;
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != DESCRIPTOR {
            return Err(unsupported(interface, method));
        }
        let uid = caller_uid();
        let namespace_arg = |index: usize| -> Result<Option<String>> {
            validate_namespace(args.get(index).and_then(Value::as_str).map(str::to_string))
        };
        let id_arg = |index: usize| args.get(index).and_then(Value::as_int).unwrap_or(0);
        let reply = match method.name.as_str() {
            "cancel" => {
                let namespace = namespace_arg(0)?;
                self.lock().cancel(uid, namespace.as_deref(), id_arg(1));
                Vec::new()
            }
            // The client's `cancelAll()` goes through `cancelAllInNamespace`;
            // `cancelAll` itself (`cancelInAllNamespaces`) removes every
            // namespace.
            "cancelAll" => {
                self.lock().cancel_all(uid, None);
                Vec::new()
            }
            "cancelAllInNamespace" => {
                let namespace = namespace_arg(0)?;
                self.lock().cancel_all(uid, Some(namespace.as_deref()));
                Vec::new()
            }
            // `getPendingJobReason`: -2 for a job that does not exist. A pending
            // job answers UNDEFINED (0): Raydo never runs it, so there is no
            // constraint, quota or standby state to blame.
            "getPendingJobReason" => {
                let namespace = namespace_arg(0)?;
                let known = self.lock().get(uid, namespace.as_deref(), id_arg(1)).is_some();
                vec![Value::Int(if known {
                    PENDING_JOB_REASON_UNDEFINED
                } else {
                    PENDING_JOB_REASON_INVALID_JOB_ID
                })]
            }
            // Nothing is ever started, so nothing is running.
            "getStartedJobs" => vec![Value::List(Some(Vec::new()))],
            "getAllJobSnapshots" => vec![Value::TypedObject(
                crate::parcelable::parceled_list_of(Vec::new()),
            )],
            "canRunUserInitiatedJobs" | "hasRunUserInitiatedJobsPermission" => {
                vec![Value::Bool(false)]
            }
            "registerUserVisibleJobObserver"
            | "unregisterUserVisibleJobObserver"
            | "notePendingUserRequestedAppStop" => Vec::new(),
            // `schedule*`, `getPendingJob*` and `getAllPendingJobs*` are served
            // raw; reaching them here means the caller bypassed that path.
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pms::ServiceInfo;

    struct CallingUidGuard;

    impl CallingUidGuard {
        fn set(uid: u32) -> Self {
            raydo_parcel::registry::push_calling_identity(uid, 100);
            Self
        }
    }

    impl Drop for CallingUidGuard {
        fn drop(&mut self) {
            let _ = raydo_parcel::registry::pop_calling_identity();
        }
    }

    fn write_job_info_bytes(id: i32, package: &str, class: &str) -> Vec<u8> {
        let mut p = Parcel::new();
        p.write_int32(id);
        p.write_int32(-1);
        p.write_int32(-1);
        p.write_int32(0);
        p.write_string16("android.content.ComponentName").unwrap();
        p.write_string16(package).unwrap();
        p.write_string16(class).unwrap();
        p.write_int32(0);
        p.write_int32(0);
        p.write_int32(-1);
        p.write_int64(0);
        p.write_int64(0);
        p.write_int32(0);
        p.write_int64(-1);
        p.write_int64(-1);
        p.write_int64(-1);
        p.write_int64(0);
        p.write_int64(0);
        p.write_int32(0);
        p.write_int32(0);
        p.write_int64(0);
        p.write_int64(0);
        p.write_int64(30_000);
        p.write_int32(1);
        p.write_int32(0);
        p.write_int32(0);
        p.write_int32(0);
        p.write_int32(0);
        p.write_int32(0);
        p.marshall()
    }

    fn pms_with_two_apps() -> Arc<Mutex<PmsState>> {
        let mut pms = PmsState::new();
        let pkg_a = pms.packages[0].app.package_name.clone();
        pms.packages[0].app.uid = 10001;
        pms.packages[0].package.application.uid = 10001;
        pms.packages[0].manifest.uid = 10001;
        pms.packages[0].services = vec![
            ServiceInfo {
                name: format!("{pkg_a}.GoodJobService"),
                package_name: pkg_a.clone(),
                process_name: pkg_a.clone(),
                permission: PERMISSION_BIND_JOB_SERVICE.to_string(),
                exported: false,
                enabled: true,
                flags: 0,
                foreground_service_type: 0,
                meta_data: Vec::new(),
                attribution_tags: None,
            },
            ServiceInfo {
                name: format!("{pkg_a}.NoPermJobService"),
                package_name: pkg_a.clone(),
                process_name: pkg_a.clone(),
                permission: String::new(),
                exported: false,
                enabled: true,
                flags: 0,
                foreground_service_type: 0,
                meta_data: Vec::new(),
                attribution_tags: None,
            },
        ];
        pms.uid_packages = vec![(10001, pkg_a)];

        let mut other = pms.packages[0].clone();
        other.app.package_name = "dev.raydo.other".to_string();
        other.app.uid = 10002;
        other.package.package_name = "dev.raydo.other".to_string();
        other.package.application.package_name = "dev.raydo.other".to_string();
        other.package.application.uid = 10002;
        other.manifest.package = "dev.raydo.other".to_string();
        other.manifest.uid = 10002;
        other.services = vec![ServiceInfo {
            name: "dev.raydo.other.OtherJobService".to_string(),
            package_name: "dev.raydo.other".to_string(),
            process_name: "dev.raydo.other".to_string(),
            permission: PERMISSION_BIND_JOB_SERVICE.to_string(),
            exported: false,
            enabled: true,
            flags: 0,
            foreground_service_type: 0,
            meta_data: Vec::new(),
            attribution_tags: None,
        }];
        pms.packages.push(other);
        pms.uid_packages.push((10002, "dev.raydo.other".to_string()));
        Arc::new(Mutex::new(pms))
    }

    fn aidl_code(method: &str) -> u32 {
        raydo_aidl::lookup_by_name(DESCRIPTOR, method).unwrap().code
    }

    fn transact_schedule(
        svc: &mut JobSchedulerService,
        method: &str,
        namespace: Option<&str>,
        id: i32,
        package: &str,
        class: &str,
    ) -> Result<i32> {
        let mut data = Parcel::new();
        data.write_string16_opt(namespace).unwrap();
        data.write_int32(1);
        data.write_raw_bytes(&write_job_info_bytes(id, package, class));
        if method == "enqueue" {
            data.write_int32(1);
            data.write_int32(0);
        } else if method == "scheduleAsPackage" {
            data.write_string16(package).unwrap();
            data.write_int32(0);
            data.write_string16("tag").unwrap();
        }
        data.set_data_position(0);
        let mut reply = Parcel::new();
        let handled = svc.raw_transact(DESCRIPTOR, aidl_code(method), &mut data, &mut reply)?;
        assert!(handled);
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().unwrap(), 0);
        Ok(reply.read_int32().unwrap())
    }

    #[test]
    fn schedule_get_and_cancel_roundtrip_across_namespaces() {
        let state = Arc::new(Mutex::new(JobState::new()));
        let pms = pms_with_two_apps();
        let pkg_a = pms.lock().unwrap().packages[0].app.package_name.clone();
        let class_a = format!("{pkg_a}.GoodJobService");
        let mut svc = JobSchedulerService::with_pms(Arc::clone(&state), pms);
        let _uid = CallingUidGuard::set(10001);

        assert_eq!(
            transact_schedule(&mut svc, "schedule", None, 1, &pkg_a, &class_a).unwrap(),
            JOB_RESULT_SUCCESS
        );
        assert_eq!(
            transact_schedule(&mut svc, "schedule", Some("alpha"), 1, &pkg_a, &class_a).unwrap(),
            JOB_RESULT_SUCCESS
        );
        assert_eq!(
            transact_schedule(&mut svc, "schedule", Some("alpha"), 2, &pkg_a, &class_a).unwrap(),
            JOB_RESULT_SUCCESS
        );

        let mut data = Parcel::new();
        data.write_string16_opt(None).unwrap();
        data.write_int32(1);
        data.set_data_position(0);
        let mut reply = Parcel::new();
        assert!(svc
            .raw_transact(DESCRIPTOR, aidl_code("getPendingJob"), &mut data, &mut reply)
            .unwrap());
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 1);
        let decoded = read_job_info(&mut reply, true).unwrap();
        assert_eq!(decoded.facts.id, 1);

        let mut data = Parcel::new();
        data.write_string16_opt(Some("alpha")).unwrap();
        data.set_data_position(0);
        let mut reply = Parcel::new();
        assert!(svc
            .raw_transact(
                DESCRIPTOR,
                aidl_code("getAllPendingJobsInNamespace"),
                &mut data,
                &mut reply
            )
            .unwrap());
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 2);
        assert_eq!(reply.read_string16().unwrap().as_deref(), Some(JOB_INFO_CLASS));
        for expected_id in [1, 2] {
            assert_eq!(reply.read_int32().unwrap(), 1);
            let job = read_job_info(&mut reply, false).unwrap();
            assert_eq!(job.facts.id, expected_id);
        }

        let mut data = Parcel::new();
        data.set_data_position(0);
        let mut reply = Parcel::new();
        assert!(svc
            .raw_transact(
                DESCRIPTOR,
                aidl_code("getAllPendingJobs"),
                &mut data,
                &mut reply
            )
            .unwrap());
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 2);
        assert_eq!(reply.read_string16().unwrap(), None);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 1);
        let _ = reply.read_string16().unwrap();
        assert_eq!(reply.read_int32().unwrap(), 1);
        let _ = read_job_info(&mut reply, false).unwrap();
        assert_eq!(reply.read_string16().unwrap().as_deref(), Some("alpha"));
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 2);

        let reason_method = raydo_aidl::lookup_by_name(DESCRIPTOR, "getPendingJobReason").unwrap();
        let present = svc
            .call(DESCRIPTOR, reason_method, &[Value::Str(Some("alpha".into())), Value::Int(2)])
            .unwrap();
        assert_eq!(present.reply, vec![Value::Int(PENDING_JOB_REASON_UNDEFINED)]);
        let missing = svc
            .call(DESCRIPTOR, reason_method, &[Value::Str(None), Value::Int(999)])
            .unwrap();
        assert_eq!(
            missing.reply,
            vec![Value::Int(PENDING_JOB_REASON_INVALID_JOB_ID)]
        );

        let cancel_method = raydo_aidl::lookup_by_name(DESCRIPTOR, "cancel").unwrap();
        svc.call(DESCRIPTOR, cancel_method, &[Value::Str(Some("alpha".into())), Value::Int(1)])
            .unwrap();
        assert!(state.lock().unwrap().get(10001, Some("alpha"), 1).is_none());
        assert!(state.lock().unwrap().get(10001, None, 1).is_some());

        let cancel_ns_method =
            raydo_aidl::lookup_by_name(DESCRIPTOR, "cancelAllInNamespace").unwrap();
        svc.call(DESCRIPTOR, cancel_ns_method, &[Value::Str(Some("alpha".into()))])
            .unwrap();
        assert!(state.lock().unwrap().in_namespace(10001, Some("alpha")).is_empty());
        assert_eq!(state.lock().unwrap().in_namespace(10001, None).len(), 1);

        let cancel_all_method = raydo_aidl::lookup_by_name(DESCRIPTOR, "cancelAll").unwrap();
        svc.call(DESCRIPTOR, cancel_all_method, &[]).unwrap();
        assert_eq!(state.lock().unwrap().count_for_uid(10001), 0);
    }

    #[test]
    fn schedule_validates_service_uid_permission_namespace_and_cap() {
        let state = Arc::new(Mutex::new(JobState::new()));
        let pms = pms_with_two_apps();
        let pkg_a = pms.lock().unwrap().packages[0].app.package_name.clone();
        let good_class = format!("{pkg_a}.GoodJobService");
        let no_perm_class = format!("{pkg_a}.NoPermJobService");
        let mut svc = JobSchedulerService::with_pms(Arc::clone(&state), pms);
        let _uid = CallingUidGuard::set(10001);

        let missing_err = transact_schedule(
            &mut svc,
            "schedule",
            None,
            1,
            &pkg_a,
            &format!("{pkg_a}.MissingService"),
        )
        .unwrap_err();
        assert_eq!(missing_err.exception_code(), EX_ILLEGAL_ARGUMENT);

        let wrong_uid_err = transact_schedule(
            &mut svc,
            "schedule",
            None,
            2,
            "dev.raydo.other",
            "dev.raydo.other.OtherJobService",
        )
        .unwrap_err();
        assert_eq!(wrong_uid_err.exception_code(), EX_ILLEGAL_ARGUMENT);

        let no_perm_err =
            transact_schedule(&mut svc, "schedule", None, 3, &pkg_a, &no_perm_class).unwrap_err();
        assert_eq!(no_perm_err.exception_code(), EX_ILLEGAL_ARGUMENT);

        let empty_ns_err =
            transact_schedule(&mut svc, "schedule", Some(""), 4, &pkg_a, &good_class).unwrap_err();
        assert_eq!(empty_ns_err.exception_code(), EX_ILLEGAL_ARGUMENT);

        let long_ns = "x".repeat(1001);
        let long_ns_err =
            transact_schedule(&mut svc, "schedule", Some(&long_ns), 5, &pkg_a, &good_class)
                .unwrap_err();
        assert_eq!(long_ns_err.exception_code(), EX_ILLEGAL_ARGUMENT);

        let sec_err = transact_schedule(
            &mut svc,
            "scheduleAsPackage",
            None,
            6,
            &pkg_a,
            &good_class,
        )
        .unwrap_err();
        assert_eq!(sec_err.exception_code(), EX_SECURITY);

        assert_eq!(
            transact_schedule(&mut svc, "enqueue", None, 7, &pkg_a, &good_class).unwrap(),
            JOB_RESULT_SUCCESS
        );
        assert_eq!(
            state.lock().unwrap().get(10001, None, 7).unwrap().work_items,
            1
        );

        for id in 100..250 {
            assert_eq!(
                transact_schedule(&mut svc, "schedule", None, id, &pkg_a, &good_class).unwrap(),
                JOB_RESULT_SUCCESS
            );
        }
        let cap_err =
            transact_schedule(&mut svc, "schedule", None, 999, &pkg_a, &good_class).unwrap_err();
        assert_eq!(cap_err.exception_code(), EX_ILLEGAL_STATE);
    }

    #[test]
    fn disabled_job_service_is_rejected_and_signature_permission_is_not_auto_granted() {
        let state = Arc::new(Mutex::new(JobState::new()));
        let pms = pms_with_two_apps();
        let pkg_a = pms.lock().unwrap().packages[0].app.package_name.clone();
        let good_class = format!("{pkg_a}.GoodJobService");
        pms.lock()
            .unwrap()
            .packages[0]
            .granted_permissions
            .push("android.permission.UPDATE_DEVICE_STATS".to_string());
        let mut svc = JobSchedulerService::with_pms(Arc::clone(&state), Arc::clone(&pms));
        let _uid = CallingUidGuard::set(10001);

        let sec_err = transact_schedule(
            &mut svc,
            "scheduleAsPackage",
            None,
            10,
            &pkg_a,
            &good_class,
        )
        .unwrap_err();
        assert_eq!(sec_err.exception_code(), EX_SECURITY);

        assert!(pms
            .lock()
            .unwrap()
            .set_component_setting(&pkg_a, &good_class, PmsState::COMPONENT_ENABLED_STATE_DISABLED));
        let disabled_err =
            transact_schedule(&mut svc, "schedule", None, 11, &pkg_a, &good_class).unwrap_err();
        assert_eq!(disabled_err.exception_code(), EX_ILLEGAL_ARGUMENT);
        let disabled_enqueue =
            transact_schedule(&mut svc, "enqueue", None, 12, &pkg_a, &good_class).unwrap_err();
        assert_eq!(disabled_enqueue.exception_code(), EX_ILLEGAL_ARGUMENT);

        assert!(pms
            .lock()
            .unwrap()
            .set_component_setting(&pkg_a, &good_class, PmsState::COMPONENT_ENABLED_STATE_ENABLED));
        assert_eq!(
            transact_schedule(&mut svc, "schedule", None, 11, &pkg_a, &good_class).unwrap(),
            JOB_RESULT_SUCCESS
        );
    }

    #[test]
    fn backoff_formula_table_matches_aosp_get_reschedule_job_for_failure_locked() {
        assert_eq!(compute_backoff_delay_ms(10_000, BACKOFF_POLICY_LINEAR, 0), 0);
        assert_eq!(compute_backoff_delay_ms(10_000, BACKOFF_POLICY_LINEAR, 1), 10_000);
        assert_eq!(compute_backoff_delay_ms(10_000, BACKOFF_POLICY_LINEAR, 2), 20_000);
        assert_eq!(compute_backoff_delay_ms(10_000, BACKOFF_POLICY_LINEAR, 3), 30_000);

        assert_eq!(
            compute_backoff_delay_ms(DEFAULT_INITIAL_BACKOFF_MILLIS, BACKOFF_POLICY_EXPONENTIAL, 1),
            30_000
        );
        assert_eq!(
            compute_backoff_delay_ms(DEFAULT_INITIAL_BACKOFF_MILLIS, BACKOFF_POLICY_EXPONENTIAL, 2),
            60_000
        );
        assert_eq!(
            compute_backoff_delay_ms(DEFAULT_INITIAL_BACKOFF_MILLIS, BACKOFF_POLICY_EXPONENTIAL, 3),
            120_000
        );
        assert_eq!(
            compute_backoff_delay_ms(DEFAULT_INITIAL_BACKOFF_MILLIS, 99, 2),
            60_000
        );

        assert_eq!(compute_backoff_delay_ms(0, BACKOFF_POLICY_LINEAR, 1), MIN_BACKOFF_MILLIS);
        assert_eq!(compute_backoff_delay_ms(5_000, BACKOFF_POLICY_LINEAR, 1), MIN_BACKOFF_MILLIS);
        assert_eq!(compute_backoff_delay_ms(5_000, BACKOFF_POLICY_LINEAR, 2), 20_000);
        assert_eq!(compute_backoff_delay_ms(1_000, BACKOFF_POLICY_EXPONENTIAL, 1), MIN_BACKOFF_MILLIS);
        assert_eq!(compute_backoff_delay_ms(1_000, BACKOFF_POLICY_EXPONENTIAL, 2), 20_000);

        assert_eq!(
            compute_backoff_delay_ms(DEFAULT_INITIAL_BACKOFF_MILLIS, BACKOFF_POLICY_EXPONENTIAL, 10),
            15_360_000
        );
        assert_eq!(
            compute_backoff_delay_ms(DEFAULT_INITIAL_BACKOFF_MILLIS, BACKOFF_POLICY_EXPONENTIAL, 11),
            MAX_BACKOFF_DELAY_MILLIS
        );
        assert_eq!(
            compute_backoff_delay_ms(DEFAULT_INITIAL_BACKOFF_MILLIS, BACKOFF_POLICY_EXPONENTIAL, 100),
            MAX_BACKOFF_DELAY_MILLIS
        );
        assert_eq!(
            compute_backoff_delay_ms(20_000_000, BACKOFF_POLICY_LINEAR, 1),
            MAX_BACKOFF_DELAY_MILLIS
        );
        assert_eq!(
            compute_backoff_delay_ms(10_000_000, BACKOFF_POLICY_LINEAR, u32::MAX),
            MAX_BACKOFF_DELAY_MILLIS
        );
    }

    #[test]
    fn record_reschedule_and_periodic_rearm_respect_generation_seq() {
        let mut state = JobState::new();
        state.schedule(
            JobRecord {
                namespace: None,
                uid: 10001,
                package: "dev.raydo.app".into(),
                facts: JobInfoFacts {
                    id: 1,
                    service_package: "dev.raydo.app".into(),
                    service_class: "dev.raydo.app.Job".into(),
                    initial_backoff_ms: 10_000,
                    backoff_policy: BACKOFF_POLICY_LINEAR,
                    ..JobInfoFacts::default()
                },
                raw: Vec::new(),
                work_items: 0,
                scheduled_at_ms: 1_000,
                seq: 0,
                attempt: 0,
                reschedule_in_ms: None,
                eligible_at_ms: None,
            },
            false,
        );
        let seq1 = state.get(10001, None, 1).unwrap().seq;
        let first = state.record_reschedule(10001, None, 1, seq1, 50_000).unwrap();
        assert_eq!(first.attempt, 1);
        assert_eq!(first.reschedule_in_ms, 10_000);
        assert_eq!(first.eligible_at_ms, 60_000);

        let second = state.record_reschedule(10001, None, 1, seq1, 61_000).unwrap();
        assert_eq!(second.attempt, 2);
        assert_eq!(second.reschedule_in_ms, 20_000);
        assert_eq!(second.eligible_at_ms, 81_000);

        assert!(state.record_reschedule(10001, None, 1, seq1 + 1, 90_000).is_none());

        state.schedule(
            JobRecord {
                namespace: None,
                uid: 10001,
                package: "dev.raydo.app".into(),
                facts: JobInfoFacts {
                    id: 2,
                    service_package: "dev.raydo.app".into(),
                    service_class: "dev.raydo.app.Job".into(),
                    periodic: true,
                    interval_ms: 900_000,
                    flex_ms: 900_000,
                    initial_backoff_ms: 10_000,
                    backoff_policy: BACKOFF_POLICY_LINEAR,
                    ..JobInfoFacts::default()
                },
                raw: Vec::new(),
                work_items: 0,
                scheduled_at_ms: 1_000,
                seq: 0,
                attempt: 0,
                reschedule_in_ms: None,
                eligible_at_ms: None,
            },
            false,
        );
        let seq2 = state.get(10001, None, 2).unwrap().seq;
        let fail_periodic = state.record_reschedule(10001, None, 2, seq2, 10_000).unwrap();
        assert_eq!(fail_periodic.attempt, 1);
        assert_eq!(fail_periodic.reschedule_in_ms, 10_000);

        let rearm = state.rearm_periodic(10001, None, 2, seq2, 25_000).unwrap();
        assert_eq!(rearm.interval_ms, 900_000);
        assert_eq!(rearm.next_eligible_at_ms, 925_000);
        let stored = state.get(10001, None, 2).unwrap();
        assert_eq!(stored.attempt, 0);
        assert_eq!(stored.reschedule_in_ms, None);
        assert_eq!(stored.eligible_at_ms, Some(925_000));
    }
}
