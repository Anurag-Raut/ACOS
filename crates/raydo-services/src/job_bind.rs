use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use raydo_parcel::{BinderId, Parcel};

use crate::a11y_bind::default_compat_info;
use crate::error::{Result, ServiceError};
use crate::host::{CallResult, PendingDelivery, ServiceHost, ServiceObject};
use crate::job_info::extract_bundles;
use crate::job_scheduler::{
    JobRecord, JobState, RearmOutcome, RescheduleOutcome, PERMISSION_BIND_JOB_SERVICE,
};
use crate::parcelable;
use crate::pms::{AppInfo, ServiceInfo};
use crate::service_bind::{
    ServiceToken, APP_THREAD, SCHEDULE_BIND_SERVICE, SCHEDULE_CREATE_SERVICE,
    SCHEDULE_STOP_SERVICE, SCHEDULE_UNBIND_SERVICE,
};
use crate::value::{Parcelable, Value};

const PROCESS_STATE_TOP: i32 = 2;

pub const JOB_CALLBACK_DESCRIPTOR: &str = "android.app.job.IJobCallback";
pub const JOB_SERVICE_DESCRIPTOR: &str = "android.app.job.IJobService";

pub const CODE_START_JOB: u32 = 1;
pub const CODE_STOP_JOB: u32 = 2;

const CODE_CB_ACK_DOWNLOAD: u32 = 1;
const CODE_CB_ACK_UPLOAD: u32 = 2;
pub const CODE_CB_ACK_START: u32 = 3;
pub const CODE_CB_ACK_STOP: u32 = 4;
const CODE_CB_DEQUEUE_WORK: u32 = 5;
const CODE_CB_COMPLETE_WORK: u32 = 6;
pub const CODE_CB_JOB_FINISHED: u32 = 7;
const CODE_CB_UPDATE_ESTIMATED: u32 = 8;
const CODE_CB_UPDATE_TRANSFERRED: u32 = 9;
const CODE_CB_SET_NOTIFICATION: u32 = 10;

pub const INTENT_FLAG_FROM_BACKGROUND: i32 = 0x0000_0004;

pub const DEFAULT_START_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_STOP_TIMEOUT_MS: u64 = 5_000;
pub const MAX_EXEC_TIMEOUT_MS: u64 = 60_000;

pub const STOP_REASON_UNDEFINED: i32 = 0;
pub const STOP_REASON_CANCELLED_BY_APP: i32 = 1;
pub const STOP_REASON_PREEMPT: i32 = 2;
pub const STOP_REASON_TIMEOUT: i32 = 3;
pub const STOP_REASON_USER: i32 = 13;

pub const INTERNAL_STOP_REASON_UNKNOWN: i32 = -1;
pub const INTERNAL_STOP_REASON_CANCELED: i32 = 0;
pub const INTERNAL_STOP_REASON_PREEMPT: i32 = 2;
pub const INTERNAL_STOP_REASON_TIMEOUT: i32 = 3;
pub const INTERNAL_STOP_REASON_USER_UI_STOP: i32 = 11;

const FLAG_EXPEDITED: i32 = 1 << 4;
const FLAG_USER_INITIATED: i32 = 1 << 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobKey {
    pub uid: i32,
    pub namespace: Option<String>,
    pub job_id: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOrigin {
    ExplicitStop,
    StartTimeout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecPhase {
    Binding,
    Starting,
    Running,
    Stopping { origin: StopOrigin },
    Finished { wants_reschedule: bool },
    Stopped { wants_reschedule: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunConstraintContext {
    pub satisfied: Vec<String>,
    pub unsatisfied: Vec<String>,
    pub unknown: Vec<String>,
    pub forced: Vec<String>,
    pub deadline_overridden: bool,
    pub battery_source: String,
    pub connectivity_source: String,
    pub provide_network: bool,
}

#[derive(Debug, Clone, Default)]
pub struct JobExecStatus {
    pub settled: bool,
    pub terminal: bool,
    pub aborted: bool,
    pub guest_exited: bool,
}

#[derive(Debug, Clone)]
pub struct JobExecWait {
    inner: Arc<(Mutex<JobExecStatus>, Condvar)>,
}

impl JobExecWait {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(JobExecStatus::default()), Condvar::new())),
        }
    }

    pub fn mark_settled(&self) {
        let (lock, cv) = &*self.inner;
        let mut status = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        status.settled = true;
        cv.notify_all();
    }

    pub fn mark_terminal(&self) {
        let (lock, cv) = &*self.inner;
        let mut status = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        status.settled = true;
        status.terminal = true;
        cv.notify_all();
    }

    pub fn mark_aborted(&self, guest_exited: bool) {
        let (lock, cv) = &*self.inner;
        let mut status = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        status.aborted = true;
        status.terminal = true;
        status.guest_exited |= guest_exited;
        status.settled = true;
        cv.notify_all();
    }

    #[must_use]
    pub fn status(&self) -> JobExecStatus {
        let (lock, _) = &*self.inner;
        lock.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    #[must_use]
    pub fn wait_timeout(&self, timeout: Duration) -> JobExecStatus {
        let (lock, cv) = &*self.inner;
        let guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.settled {
            return guard.clone();
        }
        let (guard, _) = cv
            .wait_timeout_while(guard, timeout, |s| !s.settled)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clone()
    }

    #[must_use]
    pub fn wait_terminal_timeout(&self, timeout: Duration) -> JobExecStatus {
        let (lock, cv) = &*self.inner;
        let guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.terminal {
            return guard.clone();
        }
        let (guard, _) = cv
            .wait_timeout_while(guard, timeout, |s| !s.terminal)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clone()
    }
}

impl Default for JobExecWait {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
pub struct ServiceBinding {
    pub package: String,
    pub class: String,
    pub owner_tag: u32,
    pub app_thread: u64,
    pub token: u64,
    pub service_binder: Option<u64>,
    pub queued_job_execs: Vec<u64>,
    pub active_execs: Vec<u64>,
}

#[derive(Debug, Clone)]
pub struct JobExecution {
    pub id: u64,
    pub job_key: JobKey,
    pub package: String,
    pub class: String,
    pub callback_binder: u64,
    pub raw_job: Vec<u8>,
    pub seq: u64,
    pub flags: i32,
    pub periodic: bool,
    pub phase: ExecPhase,
    pub job_finished_reschedule: Option<bool>,
    pub async_running: bool,
    pub waiter: JobExecWait,
    pub stop_reason: i32,
    pub internal_stop_reason: i32,
    pub debug_stop_reason: Option<String>,
    pub constraints: RunConstraintContext,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsyncCompletion {
    pub uid: i32,
    pub namespace: Option<String>,
    pub job_id: i32,
    pub seq: u64,
    pub package: String,
    pub component: String,
    pub wants_reschedule: bool,
    pub periodic: bool,
    pub stopped: bool,
    pub reschedule: Option<RescheduleOutcome>,
    pub rearm: Option<RearmOutcome>,
    pub constraints: RunConstraintContext,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitedExec {
    pub job_id: i32,
    pub component: String,
    pub guest_exited: bool,
}

fn is_detached_stopping(exec: &JobExecution) -> bool {
    exec.async_running && matches!(exec.phase, ExecPhase::Stopping { .. })
}

type ReleasedBinding = (ServiceBinding, Vec<JobExecution>);

#[derive(Debug, Default)]
pub struct JobBindState {
    pub next_exec_id: u64,
    pub next_bind_seq: i64,
    pub bindings: HashMap<(String, String), ServiceBinding>,
    pub execs: HashMap<u64, JobExecution>,
    pub stale_tokens: Vec<BinderId>,
    pub stale_service_binders: Vec<BinderId>,
    pub async_completions: Vec<AsyncCompletion>,
    pub exited: HashMap<u64, ExitedExec>,
}

impl JobBindState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_bind_seq: 1,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn owns_token(&self, token: u64) -> bool {
        token != 0 && self.bindings.values().any(|b| b.token == token)
    }

    #[must_use]
    pub fn is_job_running(&self, uid: i32, namespace: Option<&str>, job_id: i32) -> bool {
        self.execs.values().any(|exec| {
            exec.job_key.uid == uid
                && exec.job_key.namespace.as_deref() == namespace
                && exec.job_key.job_id == job_id
                && matches!(
                    exec.phase,
                    ExecPhase::Binding
                        | ExecPhase::Starting
                        | ExecPhase::Running
                        | ExecPhase::Stopping { .. }
                )
        })
    }

    #[must_use]
    pub fn running_count(&self) -> usize {
        self.execs
            .values()
            .filter(|exec| {
                matches!(
                    exec.phase,
                    ExecPhase::Binding
                        | ExecPhase::Starting
                        | ExecPhase::Running
                        | ExecPhase::Stopping { .. }
                )
            })
            .count()
    }

    #[must_use]
    pub fn active_exec_for(
        &self,
        job_id: i32,
        namespace: Option<Option<&str>>,
        package: Option<&str>,
    ) -> Option<u64> {
        let mut matches = self.execs.values().filter(|exec| {
            exec.job_key.job_id == job_id
                && namespace.is_none_or(|ns| exec.job_key.namespace.as_deref() == ns)
                && package.is_none_or(|pkg| exec.package == pkg)
                && matches!(exec.phase, ExecPhase::Starting | ExecPhase::Running)
        });
        let first = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(first.id)
    }

    #[must_use]
    pub fn exec_waiter(&self, exec_id: u64) -> Option<JobExecWait> {
        self.execs.get(&exec_id).map(|exec| exec.waiter.clone())
    }

    pub fn exec_waiter_or_exited(&self, exec_id: u64) -> Option<JobExecWait> {
        self.exec_waiter(exec_id).or_else(|| {
            self.exited.get(&exec_id).map(|exited| {
                let waiter = JobExecWait::new();
                waiter.mark_aborted(exited.guest_exited);
                waiter
            })
        })
    }

    #[must_use]
    pub fn has_live_sibling(&self, key: &(String, String), exec_id: u64) -> bool {
        self.bindings.get(key).is_some_and(|binding| {
            binding
                .queued_job_execs
                .iter()
                .chain(binding.active_execs.iter())
                .any(|id| {
                    *id != exec_id
                        && self
                            .execs
                            .get(id)
                            .is_some_and(|exec| !is_detached_stopping(exec))
                })
        })
    }

    fn release_binding_if_idle(&mut self, key: &(String, String)) -> Option<ReleasedBinding> {
        let binding = self.bindings.get(key)?;
        let idle = binding
            .queued_job_execs
            .iter()
            .chain(binding.active_execs.iter())
            .all(|id| self.execs.get(id).is_none_or(is_detached_stopping));
        if !idle {
            return None;
        }
        let binding = self.bindings.remove(key)?;
        let swept = binding
            .queued_job_execs
            .iter()
            .chain(binding.active_execs.iter())
            .filter_map(|id| self.execs.remove(id))
            .collect();
        Some((binding, swept))
    }

    fn remove_exec(&mut self, exec_id: u64) -> Option<(JobExecution, Option<ReleasedBinding>)> {
        let exec = self.execs.remove(&exec_id)?;
        let key = (exec.package.clone(), exec.class.clone());
        if let Some(binding) = self.bindings.get_mut(&key) {
            binding.queued_job_execs.retain(|id| *id != exec_id);
            binding.active_execs.retain(|id| *id != exec_id);
        }
        let released = self.release_binding_if_idle(&key);
        Some((exec, released))
    }

    #[must_use]
    pub fn held_service_binders(&self) -> Vec<BinderId> {
        self.bindings
            .values()
            .filter_map(|b| b.service_binder.filter(|id| *id != 0).map(BinderId))
            .collect()
    }

    pub fn drain_stale_tokens(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.stale_tokens)
    }

    pub fn drain_stale_service_binders(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.stale_service_binders)
    }

    pub fn drain_async_completions(&mut self) -> Vec<AsyncCompletion> {
        std::mem::take(&mut self.async_completions)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalizedRun {
    Finished {
        uid: i32,
        namespace: Option<String>,
        job_id: i32,
        seq: u64,
        package: String,
        component: String,
        wants_reschedule: bool,
        periodic: bool,
        reschedule: Option<RescheduleOutcome>,
        rearm: Option<RearmOutcome>,
        constraints: RunConstraintContext,
    },
    Running {
        uid: i32,
        namespace: Option<String>,
        job_id: i32,
        package: String,
        component: String,
        constraints: RunConstraintContext,
    },
    Stopped {
        uid: i32,
        namespace: Option<String>,
        job_id: i32,
        seq: u64,
        package: String,
        component: String,
        wants_reschedule: bool,
        periodic: bool,
        reschedule: Option<RescheduleOutcome>,
        rearm: Option<RearmOutcome>,
        constraints: RunConstraintContext,
    },
    TimedOut {
        job_id: i32,
        component: String,
        is_stop: bool,
        constraints: RunConstraintContext,
    },
    Aborted {
        job_id: i32,
        component: String,
        guest_exited: bool,
    },
}

pub fn stop_reasons_for(name: Option<&str>) -> Result<(i32, i32, &'static str)> {
    match name {
        None | Some("user") => Ok((STOP_REASON_USER, INTERNAL_STOP_REASON_USER_UI_STOP, "user")),
        Some("timeout") => Ok((STOP_REASON_TIMEOUT, INTERNAL_STOP_REASON_TIMEOUT, "timeout")),
        Some("preempt") => Ok((STOP_REASON_PREEMPT, INTERNAL_STOP_REASON_PREEMPT, "preempt")),
        Some("cancelled" | "canceled") => Ok((
            STOP_REASON_CANCELLED_BY_APP,
            INTERNAL_STOP_REASON_CANCELED,
            "cancelled",
        )),
        Some(other) => Err(ServiceError::ModuleRejected {
            module: "system.jobs",
            detail: format!(
                "unknown stop reason {other:?}; expected user, timeout, preempt, or cancelled"
            ),
        }),
    }
}

#[must_use]
pub fn bind_intent(package: &str, class: &str) -> Parcelable {
    Parcelable::ordered(
        crate::parcelable::INTENT_CLASS,
        vec![
            Value::Str(None),
            Value::Str(None),
            Value::Str(None),
            Value::Str(None),
            Value::Int(INTENT_FLAG_FROM_BACKGROUND),
            Value::Str(None),
            Value::Parcelable(Parcelable::ordered(
                "android.content.ComponentName",
                vec![
                    Value::Str(Some(package.to_string())),
                    Value::Str(Some(class.to_string())),
                ],
            )),
            Value::Parcelable(Parcelable::Null),
            Value::StringList(None),
            Value::Parcelable(Parcelable::Null),
            Value::Parcelable(Parcelable::Null),
            Value::Int(0),
            Value::Bundle(None),
            Value::Parcelable(Parcelable::Null),
        ],
    )
}

pub fn build_job_parameters(exec: &JobExecution) -> Result<Parcelable> {
    let (extras, transient_extras) = extract_bundles(&exec.raw_job)?;
    let is_expedited = (exec.flags & FLAG_EXPEDITED) != 0;
    let is_user_initiated = (exec.flags & FLAG_USER_INITIATED) != 0;
    let network_field = if exec.constraints.provide_network {
        Value::Cond {
            present: true,
            values: vec![Value::Parcelable(crate::connectivity::network_parcelable())],
        }
    } else {
        Value::Cond {
            present: false,
            values: vec![],
        }
    };
    Ok(Parcelable::ordered(
        "android.app.job.JobParameters",
        vec![
            Value::Int(exec.job_key.job_id),
            Value::Str(exec.job_key.namespace.clone()),
            Value::Bundle(Some(extras)),
            Value::Bundle(Some(transient_extras)),
            Value::Cond {
                present: false,
                values: vec![],
            },
            Value::Binder(Some(BinderId(exec.callback_binder))),
            Value::Int(i32::from(exec.constraints.deadline_overridden)),
            Value::Bool(is_expedited),
            Value::Bool(is_user_initiated),
            Value::List(None),
            Value::StringArray(None),
            network_field,
            Value::Int(exec.stop_reason),
            Value::Int(exec.internal_stop_reason),
            Value::Str(exec.debug_stop_reason.clone()),
        ],
    ))
}

pub fn check_dispatchable(record: &JobRecord) -> Result<()> {
    if record.facts.has_clip {
        return Err(ServiceError::UnsupportedAndroidApi {
            interface: "android.app.job.JobParameters".into(),
            code: 0,
            method: "getClipData (a job scheduled with ClipData is not dispatched; ClipData grants are not modelled)".into(),
        });
    }
    extract_bundles(&record.raw).map(|_| ())
}

fn app_thread_request(code: u32, args: Vec<Value>) -> Result<Parcel> {
    let method = raydo_aidl::lookup(APP_THREAD, code).ok_or_else(|| {
        ServiceError::UnsupportedAndroidApi {
            interface: APP_THREAD.to_string(),
            code,
            method: format!("code {code}"),
        }
    })?;
    crate::codec::build_request(APP_THREAD, method, &args)
}

pub fn build_job_service_call(
    code: u32,
    method_name: &str,
    job_service_binder: u64,
    params: &Parcelable,
) -> Result<PendingDelivery> {
    let mut data = Parcel::new();
    data.write_interface_token(JOB_SERVICE_DESCRIPTOR)?;
    data.write_int32(1);
    parcelable::write_payload(&mut data, params)?;
    Ok(PendingDelivery {
        target: BinderId(job_service_binder),
        interface: JOB_SERVICE_DESCRIPTOR.to_string(),
        code,
        method: method_name.to_string(),
        data,
    })
}

fn resolve_service_and_app(
    host: &mut ServiceHost,
    package: &str,
    class: &str,
) -> Result<(ServiceInfo, AppInfo)> {
    let pms = host.pms_state().ok_or_else(|| ServiceError::ModuleRejected {
        module: "system.jobs",
        detail: "IPackageManager is not installed on this session".into(),
    })?;
    let pms = pms
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (service, app) = pms
        .packages
        .iter()
        .find_map(|installed| {
            installed
                .services
                .iter()
                .find(|s| s.name == class && s.package_name == package)
                .cloned()
                .map(|service| (service, installed.app.clone()))
        })
        .ok_or_else(|| ServiceError::ModuleRejected {
            module: "system.jobs",
            detail: format!("no installed package declares the JobService {package}/{class}"),
        })?;
    if service.permission != PERMISSION_BIND_JOB_SERVICE {
        return Err(ServiceError::ModuleRejected {
            module: "system.jobs",
            detail: format!(
                "service {package}/{class} is not guarded by {PERMISSION_BIND_JOB_SERVICE}"
            ),
        });
    }
    Ok((service, app))
}

fn app_thread_for_package(host: &ServiceHost, package: &str) -> Result<u64> {
    let atms = host.atms().ok_or_else(|| ServiceError::ModuleRejected {
        module: "system.jobs",
        detail: "activity task manager state is unavailable".into(),
    })?;
    let state = atms
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state
        .attached_thread_for_package(package)
        .filter(|id| *id != 0)
        .ok_or_else(|| ServiceError::ModuleRejected {
            module: "system.jobs",
            detail: format!("no running guest process is attached for package {package}"),
        })
}

fn unbind_deliveries(binding: &ServiceBinding) -> Vec<PendingDelivery> {
    let mut out = Vec::new();
    if let Ok(data) = app_thread_request(
        SCHEDULE_UNBIND_SERVICE,
        vec![
            Value::Binder(Some(BinderId(binding.token))),
            Value::Parcelable(bind_intent(&binding.package, &binding.class)),
        ],
    ) {
        out.push(PendingDelivery {
            target: BinderId(binding.app_thread),
            interface: APP_THREAD.to_string(),
            code: SCHEDULE_UNBIND_SERVICE,
            method: "scheduleUnbindService".into(),
            data,
        });
    }
    if let Ok(data) = app_thread_request(
        SCHEDULE_STOP_SERVICE,
        vec![Value::Binder(Some(BinderId(binding.token)))],
    ) {
        out.push(PendingDelivery {
            target: BinderId(binding.app_thread),
            interface: APP_THREAD.to_string(),
            code: SCHEDULE_STOP_SERVICE,
            method: "scheduleStopService".into(),
            data,
        });
    }
    out
}

/// Runs a job nobody waits for: its result is applied when the app reports it.
pub fn start_unattended(
    host: &mut ServiceHost,
    bind: &Arc<Mutex<JobBindState>>,
    record: &JobRecord,
    constraints: RunConstraintContext,
) -> Result<()> {
    let (exec_id, _) = plan_run_with_constraints(host, bind, record, constraints)?;
    let mut guard = bind
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(exec) = guard.execs.get_mut(&exec_id) {
        exec.async_running = true;
    }
    Ok(())
}

pub fn plan_run(
    host: &mut ServiceHost,
    bind: &Arc<Mutex<JobBindState>>,
    record: &JobRecord,
) -> Result<(u64, JobExecWait)> {
    plan_run_with_constraints(host, bind, record, RunConstraintContext::default())
}

pub fn plan_run_with_constraints(
    host: &mut ServiceHost,
    bind: &Arc<Mutex<JobBindState>>,
    record: &JobRecord,
    constraints: RunConstraintContext,
) -> Result<(u64, JobExecWait)> {
    let package = record.facts.service_package.clone();
    let class = record.facts.service_class.clone();
    check_dispatchable(record)?;
    let (service_info, app_info) = resolve_service_and_app(host, &package, &class)?;
    let app_thread = app_thread_for_package(host, &package)?;
    let owner_tag = crate::atms::process_tag_of(app_thread);

    for state in host.job_binds().iter().chain([bind]) {
        let guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_job_running(record.uid, record.namespace.as_deref(), record.id()) {
            return Err(ServiceError::ModuleRejected {
                module: "system.jobs",
                detail: format!("job {} ({package}/{class}) is already running", record.id()),
            });
        }
    }

    let exec_id = {
        let mut guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.next_exec_id += 1;
        guard.next_exec_id
    };

    let callback_binder = host.register_dynamic(
        JOB_CALLBACK_DESCRIPTOR,
        Box::new(JobCallbackNode::with_jobs(Arc::clone(bind), host.job_state(), exec_id)),
    );

    let key = (package.clone(), class.clone());
    let need_new_bind = {
        let guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.bindings.get(&key) {
            Some(existing) if existing.owner_tag == owner_tag => None,
            _ => Some(()),
        }
    };

    let stale_old_binding = if need_new_bind.is_some() {
        let mut guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.bindings.remove(&key)
    } else {
        None
    };
    if let Some(old) = stale_old_binding {
        if let Some(sb) = old.service_binder {
            host.release_binder(BinderId(sb));
        }
        host.drop_dynamic_node(BinderId(old.token));
    }

    let token_if_needed = if need_new_bind.is_some() {
        Some(host.register_dynamic("android.app.ServiceToken", Box::new(ServiceToken)))
    } else {
        None
    };

    let waiter = JobExecWait::new();
    let exec = JobExecution {
        id: exec_id,
        job_key: JobKey {
            uid: record.uid,
            namespace: record.namespace.clone(),
            job_id: record.id(),
        },
        package: package.clone(),
        class: class.clone(),
        callback_binder: callback_binder.0,
        raw_job: record.raw.clone(),
        seq: record.seq,
        flags: record.facts.flags,
        periodic: record.facts.periodic,
        phase: ExecPhase::Binding,
        job_finished_reschedule: None,
        async_running: false,
        waiter: waiter.clone(),
        stop_reason: STOP_REASON_UNDEFINED,
        internal_stop_reason: INTERNAL_STOP_REASON_UNKNOWN,
        debug_stop_reason: None,
        constraints,
    };

    let plan_result: Result<Vec<PendingDelivery>> = (|| {
        let mut guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.execs.insert(exec_id, exec);

        if let Some(token) = token_if_needed {
            let create = app_thread_request(
                SCHEDULE_CREATE_SERVICE,
                vec![
                    Value::Binder(Some(token)),
                    Value::Parcelable(service_info.to_parcelable(&app_info)),
                    Value::Parcelable(default_compat_info()),
                    Value::Int(PROCESS_STATE_TOP),
                ],
            )?;
            let bind_seq = guard.next_bind_seq;
            guard.next_bind_seq += 1;
            let bind_req = app_thread_request(
                SCHEDULE_BIND_SERVICE,
                vec![
                    Value::Binder(Some(token)),
                    Value::Parcelable(bind_intent(&package, &class)),
                    Value::Bool(false),
                    Value::Int(PROCESS_STATE_TOP),
                    Value::Long(bind_seq),
                ],
            )?;
            guard.bindings.insert(
                key.clone(),
                ServiceBinding {
                    package: package.clone(),
                    class: class.clone(),
                    owner_tag,
                    app_thread,
                    token: token.0,
                    service_binder: None,
                    queued_job_execs: vec![exec_id],
                    active_execs: Vec::new(),
                },
            );
            Ok(vec![
                PendingDelivery {
                    target: BinderId(app_thread),
                    interface: APP_THREAD.to_string(),
                    code: SCHEDULE_CREATE_SERVICE,
                    method: "scheduleCreateService".into(),
                    data: create,
                },
                PendingDelivery {
                    target: BinderId(app_thread),
                    interface: APP_THREAD.to_string(),
                    code: SCHEDULE_BIND_SERVICE,
                    method: "scheduleBindService".into(),
                    data: bind_req,
                },
            ])
        } else {
            let existing = guard
                .bindings
                .get_mut(&key)
                .ok_or_else(|| ServiceError::Internal("job service binding vanished".into()))?;
            if let Some(service_binder) = existing.service_binder {
                existing.active_execs.push(exec_id);
                let exec_ref = guard
                    .execs
                    .get_mut(&exec_id)
                    .ok_or_else(|| ServiceError::Internal("job execution vanished".into()))?;
                exec_ref.phase = ExecPhase::Starting;
                let params = build_job_parameters(exec_ref)?;
                Ok(vec![build_job_service_call(
                    CODE_START_JOB,
                    "startJob",
                    service_binder,
                    &params,
                )?])
            } else {
                existing.queued_job_execs.push(exec_id);
                Ok(Vec::new())
            }
        }
    })();

    match plan_result {
        Ok(deliveries) => {
            for delivery in deliveries {
                host.queue_delivery(delivery);
            }
            Ok((exec_id, waiter))
        }
        Err(err) => {
            {
                let mut guard = bind
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.execs.remove(&exec_id);
                if let Some(binding) = guard.bindings.get_mut(&key) {
                    binding.queued_job_execs.retain(|id| *id != exec_id);
                    binding.active_execs.retain(|id| *id != exec_id);
                }
            }
            host.drop_dynamic_node(callback_binder);
            if let Some(token) = token_if_needed {
                host.drop_dynamic_node(token);
            }
            Err(err)
        }
    }
}

#[derive(Debug, Default)]
pub struct PublishOutcome {
    pub deliveries: Vec<PendingDelivery>,
    pub retain: Option<BinderId>,
    pub release: Option<BinderId>,
}

pub fn on_publish_service(state: &mut JobBindState, args: &[Value]) -> Result<PublishOutcome> {
    let token = args
        .first()
        .and_then(Value::as_binder)
        .map(|b| b.0)
        .ok_or_else(|| ServiceError::BadRequest {
            interface: "IActivityManager".into(),
            method: "publishService".into(),
            detail: "publishService without a binder token".into(),
        })?;
    let key = state
        .bindings
        .iter()
        .find(|(_, b)| b.token == token)
        .map(|(k, _)| k.clone())
        .ok_or_else(|| ServiceError::BadRequest {
            interface: "IActivityManager".into(),
            method: "publishService".into(),
            detail: format!("publishService token {token:#x} does not match any pending job bind"),
        })?;

    let service_binder = args
        .get(2)
        .and_then(Value::as_binder)
        .map(|b| b.0)
        .filter(|v| *v != 0);

    let Some(service_binder) = service_binder else {
        if let Some(binding) = state.bindings.remove(&key) {
            state.stale_tokens.push(BinderId(binding.token));
            if let Some(old) = binding.service_binder.filter(|id| *id != 0) {
                state.stale_service_binders.push(BinderId(old));
            }
            for exec_id in binding.queued_job_execs.iter().chain(binding.active_execs.iter()) {
                let Some(exec) = state.execs.remove(exec_id) else {
                    continue;
                };
                state.stale_tokens.push(BinderId(exec.callback_binder));
                if !exec.async_running {
                    state.exited.insert(
                        *exec_id,
                        ExitedExec {
                            job_id: exec.job_key.job_id,
                            component: format!("{}/{}", exec.package, exec.class),
                            guest_exited: false,
                        },
                    );
                }
                exec.waiter.mark_aborted(false);
            }
        }
        return Err(ServiceError::BadRequest {
            interface: "IActivityManager".into(),
            method: "publishService".into(),
            detail: format!("app published a null JobService binder for {}/{}", key.0, key.1),
        });
    };

    let (queued, previous) = {
        let binding = state
            .bindings
            .get_mut(&key)
            .ok_or_else(|| ServiceError::Internal("job binding vanished".into()))?;
        let previous = binding.service_binder.replace(service_binder);
        let queued = std::mem::take(&mut binding.queued_job_execs);
        binding.active_execs.extend(queued.iter().copied());
        (queued, previous)
    };

    let mut outcome = PublishOutcome::default();
    match previous {
        Some(old) if old == service_binder => {}
        Some(old) => {
            outcome.retain = Some(BinderId(service_binder));
            outcome.release = Some(BinderId(old)).filter(|id| id.0 != 0);
        }
        None => outcome.retain = Some(BinderId(service_binder)),
    }

    for exec_id in queued {
        let Some(exec) = state.execs.get_mut(&exec_id) else {
            continue;
        };
        let call = build_job_parameters(exec).and_then(|params| {
            build_job_service_call(CODE_START_JOB, "startJob", service_binder, &params)
        });
        match call {
            Ok(delivery) => {
                exec.phase = ExecPhase::Starting;
                outcome.deliveries.push(delivery);
            }
            Err(_) => exec.waiter.mark_aborted(false),
        }
    }
    Ok(outcome)
}

pub fn plan_stop(
    host: &mut ServiceHost,
    bind: &Arc<Mutex<JobBindState>>,
    job_id: i32,
    namespace: Option<Option<&str>>,
    package: Option<&str>,
    reason_name: Option<&str>,
) -> Result<(u64, JobExecWait)> {
    let (stop_reason, internal_stop_reason, debug_reason) = stop_reasons_for(reason_name)?;
    let (exec_id, delivery, waiter) = {
        let mut guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let exec_id = guard
            .active_exec_for(job_id, namespace, package)
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: "system.jobs",
                detail: format!("job {job_id} is not currently running"),
            })?;
        let key = {
            let exec = guard
                .execs
                .get(&exec_id)
                .ok_or_else(|| ServiceError::Internal("job execution vanished".into()))?;
            if exec.phase != ExecPhase::Running {
                return Err(ServiceError::ModuleRejected {
                    module: "system.jobs",
                    detail: format!(
                        "job {job_id} is still starting; wait for its `run` to settle before calling `stop`"
                    ),
                });
            }
            if !exec.async_running {
                return Err(ServiceError::ModuleRejected {
                    module: "system.jobs",
                    detail: format!(
                        "job {job_id} has acknowledged its start but its `run` has not finalized yet; wait for `run` to return before calling `stop`"
                    ),
                });
            }
            (exec.package.clone(), exec.class.clone())
        };
        let service_binder = guard
            .bindings
            .get(&key)
            .and_then(|b| b.service_binder)
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: "system.jobs",
                detail: format!("job {job_id} is still binding and has no IJobService binder yet"),
            })?;
        let params = {
            let exec = guard
                .execs
                .get_mut(&exec_id)
                .ok_or_else(|| ServiceError::Internal("job execution vanished".into()))?;
            let previous = (
                exec.stop_reason,
                exec.internal_stop_reason,
                exec.debug_stop_reason.take(),
            );
            exec.stop_reason = stop_reason;
            exec.internal_stop_reason = internal_stop_reason;
            exec.debug_stop_reason = Some(debug_reason.to_string());
            let params = match build_job_parameters(exec) {
                Ok(params) => params,
                Err(err) => {
                    exec.stop_reason = previous.0;
                    exec.internal_stop_reason = previous.1;
                    exec.debug_stop_reason = previous.2;
                    return Err(err);
                }
            };
            exec.phase = ExecPhase::Stopping {
                origin: StopOrigin::ExplicitStop,
            };
            exec.async_running = false;
            exec.waiter = JobExecWait::new();
            params
        };
        let waiter = guard
            .execs
            .get(&exec_id)
            .map(|e| e.waiter.clone())
            .ok_or_else(|| ServiceError::Internal("job execution vanished".into()))?;
        let delivery = build_job_service_call(CODE_STOP_JOB, "stopJob", service_binder, &params)?;
        (exec_id, delivery, waiter)
    };
    host.queue_delivery(delivery);
    Ok((exec_id, waiter))
}

fn retire_exec_by_id(
    host: &mut ServiceHost,
    bind: &Arc<Mutex<JobBindState>>,
    exec_id: u64,
    emit_unbind: bool,
) {
    let mut guard = bind
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut drop_nodes = Vec::new();
    let mut release_service: Option<BinderId> = None;
    let mut deliveries = Vec::new();
    if let Some((exec, released)) = guard.remove_exec(exec_id) {
        drop_nodes.push(BinderId(exec.callback_binder));
        if let Some((binding, swept)) = released {
            if emit_unbind {
                deliveries = unbind_deliveries(&binding);
            }
            release_service = binding.service_binder.filter(|id| *id != 0).map(BinderId);
            drop_nodes.push(BinderId(binding.token));
            for other in swept {
                other.waiter.mark_aborted(false);
                drop_nodes.push(BinderId(other.callback_binder));
            }
        }
    }
    drop_nodes.extend(guard.drain_stale_tokens());
    let stale_binders = guard.drain_stale_service_binders();
    drop(guard);

    for binder in stale_binders {
        host.release_binder(binder);
    }
    for d in deliveries {
        host.queue_delivery(d);
    }
    for node in drop_nodes {
        host.drop_dynamic_node(node);
    }
    if let Some(sb) = release_service {
        host.release_binder(sb);
    }
}

fn apply_generation_outcome(
    jobs: &Arc<Mutex<JobState>>,
    uid: i32,
    namespace: Option<&str>,
    job_id: i32,
    seq: u64,
    wants_reschedule: bool,
    periodic: bool,
    now_ms: u64,
) -> (Option<RescheduleOutcome>, Option<RearmOutcome>) {
    let mut guard = jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if wants_reschedule {
        (
            guard.record_reschedule(uid, namespace, job_id, seq, now_ms),
            None,
        )
    } else if periodic {
        (
            None,
            guard.rearm_periodic(uid, namespace, job_id, seq, now_ms),
        )
    } else {
        guard.cancel_if_seq(uid, namespace, job_id, seq);
        (None, None)
    }
}

fn terminal_run(exec: &JobExecution, component: String) -> Option<FinalizedRun> {
    match exec.phase {
        ExecPhase::Finished { wants_reschedule } => Some(FinalizedRun::Finished {
            uid: exec.job_key.uid,
            namespace: exec.job_key.namespace.clone(),
            job_id: exec.job_key.job_id,
            seq: exec.seq,
            package: exec.package.clone(),
            component,
            wants_reschedule,
            periodic: exec.periodic,
            reschedule: None,
            rearm: None,
            constraints: exec.constraints.clone(),
        }),
        ExecPhase::Stopped { wants_reschedule } => Some(FinalizedRun::Stopped {
            uid: exec.job_key.uid,
            namespace: exec.job_key.namespace.clone(),
            job_id: exec.job_key.job_id,
            seq: exec.seq,
            package: exec.package.clone(),
            component,
            wants_reschedule,
            periodic: exec.periodic,
            reschedule: None,
            rearm: None,
            constraints: exec.constraints.clone(),
        }),
        ExecPhase::Binding
        | ExecPhase::Starting
        | ExecPhase::Running
        | ExecPhase::Stopping { .. } => None,
    }
}

fn keep_running(exec: &mut JobExecution, component: String) -> FinalizedRun {
    exec.async_running = true;
    FinalizedRun::Running {
        uid: exec.job_key.uid,
        namespace: exec.job_key.namespace.clone(),
        job_id: exec.job_key.job_id,
        package: exec.package.clone(),
        component,
        constraints: exec.constraints.clone(),
    }
}

pub fn finalize_exec(
    host: &mut ServiceHost,
    jobs: &Arc<Mutex<JobState>>,
    bind: &Arc<Mutex<JobBindState>>,
    exec_id: u64,
    ctl_op: &str,
    timed_out: bool,
    guest_exited: bool,
) -> Result<FinalizedRun> {
    let (stale_tokens, stale_binders) = {
        let mut guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.drain_stale_tokens(), guard.drain_stale_service_binders())
    };
    for token in stale_tokens {
        host.drop_dynamic_node(token);
    }
    for binder in stale_binders {
        host.release_binder(binder);
    }

    enum Action {
        Done(FinalizedRun),
        Retire(FinalizedRun, bool),
        Deliver(FinalizedRun, PendingDelivery),
    }

    let action = {
        let mut guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(exited) = guard.exited.remove(&exec_id) {
            Action::Done(FinalizedRun::Aborted {
                job_id: exited.job_id,
                component: exited.component,
                guest_exited: exited.guest_exited,
            })
        } else {
            let key = guard
                .execs
                .get(&exec_id)
                .map(|exec| (exec.package.clone(), exec.class.clone()))
                .ok_or_else(|| ServiceError::BadRequest {
                    interface: "system.jobs".into(),
                    method: "finalize_exec".into(),
                    detail: format!("unknown job execution {exec_id}"),
                })?;
            let shared = guard.has_live_sibling(&key, exec_id);
            let service_binder = guard
                .bindings
                .get(&key)
                .and_then(|b| b.service_binder.filter(|id| *id != 0));
            let exec = guard
                .execs
                .get_mut(&exec_id)
                .ok_or_else(|| ServiceError::Internal("job execution vanished".into()))?;
            let component = format!("{}/{}", exec.package, exec.class);
            if guest_exited {
                Action::Retire(
                    FinalizedRun::Aborted {
                        job_id: exec.job_key.job_id,
                        component,
                        guest_exited: true,
                    },
                    false,
                )
            } else if timed_out {
                let still_waiting = match exec.phase {
                    ExecPhase::Binding | ExecPhase::Starting => exec.job_finished_reschedule.is_none(),
                    ExecPhase::Stopping { .. } => true,
                    ExecPhase::Running | ExecPhase::Finished { .. } | ExecPhase::Stopped { .. } => {
                        false
                    }
                };
                if still_waiting {
                    let run = FinalizedRun::TimedOut {
                        job_id: exec.job_key.job_id,
                        component: component.clone(),
                        is_stop: ctl_op == "stop",
                        constraints: exec.constraints.clone(),
                    };
                    match (&exec.phase, shared, service_binder) {
                        (ExecPhase::Starting, true, Some(service_binder)) => {
                            exec.phase = ExecPhase::Stopping {
                                origin: StopOrigin::StartTimeout,
                            };
                            exec.async_running = true;
                            exec.stop_reason = STOP_REASON_TIMEOUT;
                            exec.internal_stop_reason = INTERNAL_STOP_REASON_TIMEOUT;
                            exec.debug_stop_reason = Some("timeout".to_string());
                            let stop = build_job_parameters(exec).and_then(|params| {
                                build_job_service_call(
                                    CODE_STOP_JOB,
                                    "stopJob",
                                    service_binder,
                                    &params,
                                )
                            });
                            match stop {
                                Ok(delivery) => Action::Deliver(run, delivery),
                                Err(_) => Action::Retire(run, true),
                            }
                        }
                        (ExecPhase::Stopping { .. }, true, Some(_)) => {
                            exec.async_running = true;
                            Action::Done(run)
                        }
                        _ => Action::Retire(run, true),
                    }
                } else if let Some(run) = terminal_run(exec, component.clone()) {
                    Action::Retire(run, true)
                } else {
                    Action::Done(keep_running(exec, component))
                }
            } else if let Some(run) = terminal_run(exec, component.clone()) {
                Action::Retire(run, true)
            } else if exec.phase == ExecPhase::Running {
                Action::Done(keep_running(exec, component))
            } else {
                Action::Retire(
                    FinalizedRun::Aborted {
                        job_id: exec.job_key.job_id,
                        component,
                        guest_exited: false,
                    },
                    true,
                )
            }
        }
    };

    match action {
        Action::Done(result) => Ok(result),
        Action::Deliver(result, delivery) => {
            host.queue_delivery(delivery);
            Ok(result)
        }
        Action::Retire(mut result, emit_unbind) => {
            retire_exec_by_id(host, bind, exec_id, emit_unbind);
            let now_ms = crate::intents::now_ms();
            match &mut result {
                FinalizedRun::Finished {
                    uid,
                    namespace,
                    job_id,
                    seq,
                    wants_reschedule,
                    periodic,
                    reschedule,
                    rearm,
                    ..
                }
                | FinalizedRun::Stopped {
                    uid,
                    namespace,
                    job_id,
                    seq,
                    wants_reschedule,
                    periodic,
                    reschedule,
                    rearm,
                    ..
                } => {
                    let (resched, rearmed) = apply_generation_outcome(
                        jobs,
                        *uid,
                        namespace.as_deref(),
                        *job_id,
                        *seq,
                        *wants_reschedule,
                        *periodic,
                        now_ms,
                    );
                    *reschedule = resched;
                    *rearm = rearmed;
                }
                FinalizedRun::Running { .. }
                | FinalizedRun::TimedOut { .. }
                | FinalizedRun::Aborted { .. } => {}
            }
            Ok(result)
        }
    }
}

pub fn cleanup_all(host: &mut ServiceHost, bind: &Arc<Mutex<JobBindState>>) {
    let (nodes, service_binders, deliveries) = {
        let mut guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut nodes = guard.drain_stale_tokens();
        let mut service_binders = Vec::new();
        let mut deliveries = Vec::new();
        for (_, exec) in guard.execs.drain() {
            exec.waiter.mark_aborted(false);
            nodes.push(BinderId(exec.callback_binder));
        }
        for (_, binding) in guard.bindings.drain() {
            deliveries.extend(unbind_deliveries(&binding));
            if let Some(sb) = binding.service_binder.filter(|id| *id != 0) {
                service_binders.push(BinderId(sb));
            }
            nodes.push(BinderId(binding.token));
        }
        service_binders.extend(guard.drain_stale_service_binders());
        guard.async_completions.clear();
        guard.exited.clear();
        (nodes, service_binders, deliveries)
    };
    for d in deliveries {
        host.queue_delivery(d);
    }
    for node in nodes {
        host.drop_dynamic_node(node);
    }
    for sb in service_binders {
        host.release_binder(sb);
    }
}

pub fn cleanup_process(bind: &Arc<Mutex<JobBindState>>, tag: u32) -> (Vec<BinderId>, Vec<BinderId>) {
    let mut guard = bind
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut drop_nodes = guard.drain_stale_tokens();
    let mut release_binders = guard.drain_stale_service_binders();
    let dead_keys: Vec<(String, String)> = guard
        .bindings
        .iter()
        .filter(|(_, b)| b.owner_tag == tag)
        .map(|(k, _)| k.clone())
        .collect();
    let mut dead_execs = Vec::new();
    for key in dead_keys {
        if let Some(binding) = guard.bindings.remove(&key) {
            dead_execs.extend(binding.queued_job_execs);
            dead_execs.extend(binding.active_execs);
            if let Some(sb) = binding.service_binder.filter(|id| *id != 0) {
                release_binders.push(BinderId(sb));
            }
            drop_nodes.push(BinderId(binding.token));
        }
    }
    for exec_id in dead_execs {
        if let Some(exec) = guard.execs.remove(&exec_id) {
            exec.waiter.mark_aborted(true);
            drop_nodes.push(BinderId(exec.callback_binder));
            if !exec.async_running {
                guard.exited.insert(
                    exec_id,
                    ExitedExec {
                        job_id: exec.job_key.job_id,
                        component: format!("{}/{}", exec.package, exec.class),
                        guest_exited: true,
                    },
                );
            }
        }
    }
    (drop_nodes, release_binders)
}

pub fn cleanup_exec_for_retire(
    host: &mut ServiceHost,
    bind: &Arc<Mutex<JobBindState>>,
    exec_id: u64,
    emit_unbind: bool,
) {
    retire_exec_by_id(host, bind, exec_id, emit_unbind);
}

fn unsupported_callback_method(code: u32) -> &'static str {
    match code {
        CODE_CB_ACK_DOWNLOAD => "acknowledgeGetTransferredDownloadBytesMessage",
        CODE_CB_ACK_UPLOAD => "acknowledgeGetTransferredUploadBytesMessage",
        CODE_CB_DEQUEUE_WORK => "dequeueWork",
        CODE_CB_COMPLETE_WORK => "completeWork",
        CODE_CB_UPDATE_ESTIMATED => "updateEstimatedNetworkBytes",
        CODE_CB_UPDATE_TRANSFERRED => "updateTransferredNetworkBytes",
        CODE_CB_SET_NOTIFICATION => "setNotification",
        _ => "unknown",
    }
}

pub struct JobCallbackNode {
    bind: Arc<Mutex<JobBindState>>,
    jobs: Option<Arc<Mutex<JobState>>>,
    exec_id: u64,
    pending_deliveries: Vec<PendingDelivery>,
    released: Vec<BinderId>,
    finished: bool,
}

impl JobCallbackNode {
    #[must_use]
    pub fn new(bind: Arc<Mutex<JobBindState>>, exec_id: u64) -> Self {
        Self::with_jobs(bind, None, exec_id)
    }

    #[must_use]
    pub fn with_jobs(
        bind: Arc<Mutex<JobBindState>>,
        jobs: Option<Arc<Mutex<JobState>>>,
        exec_id: u64,
    ) -> Self {
        Self {
            bind,
            jobs,
            exec_id,
            pending_deliveries: Vec::new(),
            released: Vec::new(),
            finished: false,
        }
    }

    fn detach_exec(&mut self, guard: &mut JobBindState) -> Option<JobExecution> {
        let (exec, released) = guard.remove_exec(self.exec_id)?;
        if let Some((binding, swept)) = released {
            self.pending_deliveries.extend(unbind_deliveries(&binding));
            if let Some(sb) = binding.service_binder.filter(|id| *id != 0) {
                self.released.push(BinderId(sb));
            }
            guard.stale_tokens.push(BinderId(binding.token));
            for other in swept {
                other.waiter.mark_aborted(false);
                guard.stale_tokens.push(BinderId(other.callback_binder));
            }
        }
        self.finished = true;
        Some(exec)
    }

    fn apply_exec_outcome(
        &self,
        exec: &JobExecution,
        wants_reschedule: bool,
    ) -> (Option<RescheduleOutcome>, Option<RearmOutcome>) {
        match &self.jobs {
            Some(jobs) => apply_generation_outcome(
                jobs,
                exec.job_key.uid,
                exec.job_key.namespace.as_deref(),
                exec.job_key.job_id,
                exec.seq,
                wants_reschedule,
                exec.periodic,
                crate::intents::now_ms(),
            ),
            None => (None, None),
        }
    }

    fn record_async_completion(
        &self,
        exec: JobExecution,
        wants_reschedule: bool,
        stopped: bool,
    ) {
        let (reschedule, rearm) = self.apply_exec_outcome(&exec, wants_reschedule);
        let completion = AsyncCompletion {
            uid: exec.job_key.uid,
            namespace: exec.job_key.namespace,
            job_id: exec.job_key.job_id,
            seq: exec.seq,
            component: format!("{}/{}", exec.package, exec.class),
            package: exec.package,
            wants_reschedule,
            periodic: exec.periodic,
            stopped,
            reschedule,
            rearm,
            constraints: exec.constraints,
        };
        let mut guard = self
            .bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.async_completions.push(completion);
    }

    fn handle_ack_start(&mut self, job_id: i32, ongoing: bool) -> Result<()> {
        let bind = Arc::clone(&self.bind);
        let mut guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let exec = guard
            .execs
            .get_mut(&self.exec_id)
            .ok_or_else(|| ServiceError::BadRequest {
                interface: JOB_CALLBACK_DESCRIPTOR.into(),
                method: "acknowledgeStartMessage".into(),
                detail: format!("acknowledgeStartMessage for retired execution {}", self.exec_id),
            })?;
        if exec.job_key.job_id != job_id {
            return Err(ServiceError::BadRequest {
                interface: JOB_CALLBACK_DESCRIPTOR.into(),
                method: "acknowledgeStartMessage".into(),
                detail: format!(
                    "acknowledgeStartMessage jobId {job_id} does not match expected {}",
                    exec.job_key.job_id
                ),
            });
        }
        if matches!(exec.phase, ExecPhase::Stopping { .. }) {
            return Ok(());
        }
        if let Some(reschedule) = exec.job_finished_reschedule {
            exec.phase = ExecPhase::Finished {
                wants_reschedule: reschedule,
            };
            exec.waiter.mark_terminal();
        } else if !ongoing {
            exec.phase = ExecPhase::Finished {
                wants_reschedule: false,
            };
            exec.waiter.mark_terminal();
        } else {
            exec.phase = ExecPhase::Running;
            exec.waiter.mark_settled();
        }
        let ExecPhase::Finished { wants_reschedule } = exec.phase else {
            return Ok(());
        };
        if !exec.async_running {
            return Ok(());
        }
        let Some(exec) = self.detach_exec(&mut guard) else {
            return Ok(());
        };
        drop(guard);
        self.record_async_completion(exec, wants_reschedule, false);
        Ok(())
    }

    fn handle_ack_stop(&mut self, job_id: i32, reschedule: bool) -> Result<()> {
        let bind = Arc::clone(&self.bind);
        let mut guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let exec = guard
            .execs
            .get_mut(&self.exec_id)
            .ok_or_else(|| ServiceError::BadRequest {
                interface: JOB_CALLBACK_DESCRIPTOR.into(),
                method: "acknowledgeStopMessage".into(),
                detail: format!("acknowledgeStopMessage for retired execution {}", self.exec_id),
            })?;
        if exec.job_key.job_id != job_id {
            return Err(ServiceError::BadRequest {
                interface: JOB_CALLBACK_DESCRIPTOR.into(),
                method: "acknowledgeStopMessage".into(),
                detail: format!(
                    "acknowledgeStopMessage jobId {job_id} does not match expected {}",
                    exec.job_key.job_id
                ),
            });
        }
        let explicit = exec.phase
            == ExecPhase::Stopping {
                origin: StopOrigin::ExplicitStop,
            };
        let start_timeout = exec.phase
            == ExecPhase::Stopping {
                origin: StopOrigin::StartTimeout,
            };
        if !matches!(exec.phase, ExecPhase::Finished { .. }) {
            exec.phase = ExecPhase::Stopped {
                wants_reschedule: reschedule,
            };
        }
        exec.waiter.mark_terminal();
        if !exec.async_running {
            return Ok(());
        }
        let Some(exec) = self.detach_exec(&mut guard) else {
            return Ok(());
        };
        drop(guard);
        if explicit {
            self.record_async_completion(exec, reschedule, true);
        } else if start_timeout && reschedule {
            self.apply_exec_outcome(&exec, true);
        }
        Ok(())
    }

    fn handle_job_finished(&mut self, job_id: i32, reschedule: bool) -> Result<()> {
        let bind = Arc::clone(&self.bind);
        let mut guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let async_running = {
            let exec = guard
                .execs
                .get_mut(&self.exec_id)
                .ok_or_else(|| ServiceError::BadRequest {
                    interface: JOB_CALLBACK_DESCRIPTOR.into(),
                    method: "jobFinished".into(),
                    detail: format!("jobFinished for retired execution {}", self.exec_id),
                })?;
            if exec.job_key.job_id != job_id {
                return Err(ServiceError::BadRequest {
                    interface: JOB_CALLBACK_DESCRIPTOR.into(),
                    method: "jobFinished".into(),
                    detail: format!(
                        "jobFinished jobId {job_id} does not match expected {}",
                        exec.job_key.job_id
                    ),
                });
            }
            exec.job_finished_reschedule = Some(reschedule);
            let async_running = exec.async_running && exec.phase != ExecPhase::Starting;
            if matches!(
                exec.phase,
                ExecPhase::Running | ExecPhase::Stopping { .. } | ExecPhase::Finished { .. }
            ) {
                exec.phase = ExecPhase::Finished {
                    wants_reschedule: reschedule,
                };
                exec.waiter.mark_terminal();
            }
            async_running
        };
        if !async_running {
            return Ok(());
        }
        let Some(exec) = self.detach_exec(&mut guard) else {
            return Ok(());
        };
        drop(guard);
        self.record_async_completion(exec, reschedule, false);
        Ok(())
    }
}

impl ServiceObject for JobCallbackNode {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != JOB_CALLBACK_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            CODE_CB_ACK_START => {
                let job_id = data.read_int32()?;
                let ongoing = data.read_bool()?;
                self.handle_ack_start(job_id, ongoing)?;
                reply.reset();
                reply.write_int32(crate::exception::NO_EXCEPTION);
                Ok(true)
            }
            CODE_CB_ACK_STOP => {
                let job_id = data.read_int32()?;
                let reschedule = data.read_bool()?;
                self.handle_ack_stop(job_id, reschedule)?;
                reply.reset();
                reply.write_int32(crate::exception::NO_EXCEPTION);
                Ok(true)
            }
            CODE_CB_JOB_FINISHED => {
                let job_id = data.read_int32()?;
                let reschedule = data.read_bool()?;
                self.handle_job_finished(job_id, reschedule)?;
                reply.reset();
                reply.write_int32(crate::exception::NO_EXCEPTION);
                Ok(true)
            }
            CODE_CB_ACK_DOWNLOAD
            | CODE_CB_ACK_UPLOAD
            | CODE_CB_DEQUEUE_WORK
            | CODE_CB_COMPLETE_WORK
            | CODE_CB_UPDATE_ESTIMATED
            | CODE_CB_UPDATE_TRANSFERRED
            | CODE_CB_SET_NOTIFICATION => Err(ServiceError::UnsupportedAndroidApi {
                interface: JOB_CALLBACK_DESCRIPTOR.to_string(),
                code,
                method: unsupported_callback_method(code).to_string(),
            }),
            _ => Ok(false),
        }
    }

    fn finished(&self) -> bool {
        self.finished
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.pending_deliveries)
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.released)
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.released)
    }
}
