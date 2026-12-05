use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use acos_parcel::{BinderId, Parcel};

use crate::a11y_bind::default_compat_info;
use crate::error::{Result, ServiceError};
use crate::host::{CallResult, PendingDelivery, ServiceHost, ServiceObject};
use crate::job_info::extract_bundles;
use crate::job_scheduler::{JobRecord, JobState, PERMISSION_BIND_JOB_SERVICE};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecPhase {
    Binding,
    Starting,
    Running,
    Stopping,
    Finished { wants_reschedule: bool },
    Stopped { wants_reschedule: bool },
}

#[derive(Debug, Clone, Default)]
pub struct JobExecStatus {
    pub settled: bool,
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

    pub fn mark_aborted(&self, guest_exited: bool) {
        let (lock, cv) = &*self.inner;
        let mut status = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        status.aborted = true;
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
    pub flags: i32,
    pub periodic: bool,
    pub phase: ExecPhase,
    pub job_finished_reschedule: Option<bool>,
    pub async_running: bool,
    pub waiter: JobExecWait,
    pub stop_reason: i32,
    pub internal_stop_reason: i32,
    pub debug_stop_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsyncCompletion {
    pub uid: i32,
    pub namespace: Option<String>,
    pub job_id: i32,
    pub package: String,
    pub component: String,
    pub wants_reschedule: bool,
    pub periodic: bool,
}

#[derive(Debug, Default)]
pub struct JobBindState {
    pub next_exec_id: u64,
    pub next_bind_seq: i64,
    pub bindings: HashMap<(String, String), ServiceBinding>,
    pub execs: HashMap<u64, JobExecution>,
    pub stale_tokens: Vec<BinderId>,
    pub async_completions: Vec<AsyncCompletion>,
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
                    ExecPhase::Binding | ExecPhase::Starting | ExecPhase::Running | ExecPhase::Stopping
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
                    ExecPhase::Binding | ExecPhase::Starting | ExecPhase::Running | ExecPhase::Stopping
                )
            })
            .count()
    }

    #[must_use]
    pub fn active_exec_for(
        &self,
        job_id: i32,
        namespace: Option<&str>,
        package: Option<&str>,
    ) -> Option<u64> {
        let mut matches = self.execs.values().filter(|exec| {
            exec.job_key.job_id == job_id
                && namespace.is_none_or(|ns| exec.job_key.namespace.as_deref() == Some(ns))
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
        package: String,
        component: String,
        wants_reschedule: bool,
        periodic: bool,
    },
    Running {
        uid: i32,
        namespace: Option<String>,
        job_id: i32,
        package: String,
        component: String,
    },
    Stopped {
        uid: i32,
        namespace: Option<String>,
        job_id: i32,
        package: String,
        component: String,
        wants_reschedule: bool,
        periodic: bool,
    },
    TimedOut {
        job_id: i32,
        component: String,
        is_stop: bool,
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

#[must_use]
pub fn build_job_parameters(exec: &JobExecution) -> Parcelable {
    let (extras, transient_extras) = extract_bundles(&exec.raw_job);
    let is_expedited = (exec.flags & FLAG_EXPEDITED) != 0;
    let is_user_initiated = (exec.flags & FLAG_USER_INITIATED) != 0;
    Parcelable::ordered(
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
            Value::Int(0),
            Value::Bool(is_expedited),
            Value::Bool(is_user_initiated),
            Value::List(None),
            Value::StringArray(None),
            Value::Cond {
                present: false,
                values: vec![],
            },
            Value::Int(exec.stop_reason),
            Value::Int(exec.internal_stop_reason),
            Value::Str(exec.debug_stop_reason.clone()),
        ],
    )
}

fn app_thread_request(code: u32, args: Vec<Value>) -> Result<Parcel> {
    let method = acos_aidl::lookup(APP_THREAD, code).ok_or_else(|| {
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

pub fn plan_run(
    host: &mut ServiceHost,
    bind: &Arc<Mutex<JobBindState>>,
    record: &JobRecord,
) -> Result<(u64, JobExecWait)> {
    let package = record.facts.service_package.clone();
    let class = record.facts.service_class.clone();
    let (service_info, app_info) = resolve_service_and_app(host, &package, &class)?;
    let app_thread = app_thread_for_package(host, &package)?;
    let owner_tag = crate::atms::process_tag_of(app_thread);

    {
        let guard = bind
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
        Box::new(JobCallbackNode::new(Arc::clone(bind), exec_id)),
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
        flags: record.facts.flags,
        periodic: record.facts.periodic,
        phase: ExecPhase::Binding,
        job_finished_reschedule: None,
        async_running: false,
        waiter: waiter.clone(),
        stop_reason: STOP_REASON_UNDEFINED,
        internal_stop_reason: INTERNAL_STOP_REASON_UNKNOWN,
        debug_stop_reason: None,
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
                let params = build_job_parameters(exec_ref);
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

pub fn on_publish_service(
    state: &mut JobBindState,
    args: &[Value],
) -> Result<Vec<PendingDelivery>> {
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
            for exec_id in binding.queued_job_execs {
                if let Some(exec) = state.execs.get(&exec_id) {
                    exec.waiter.mark_aborted(false);
                }
            }
        }
        return Err(ServiceError::BadRequest {
            interface: "IActivityManager".into(),
            method: "publishService".into(),
            detail: format!("app published a null JobService binder for {}/{}", key.0, key.1),
        });
    };

    let queued = {
        let binding = state
            .bindings
            .get_mut(&key)
            .ok_or_else(|| ServiceError::Internal("job binding vanished".into()))?;
        binding.service_binder = Some(service_binder);
        let queued = std::mem::take(&mut binding.queued_job_execs);
        binding.active_execs.extend(queued.iter().copied());
        queued
    };

    let mut deliveries = Vec::with_capacity(queued.len());
    for exec_id in queued {
        let Some(exec) = state.execs.get_mut(&exec_id) else {
            continue;
        };
        exec.phase = ExecPhase::Starting;
        let params = build_job_parameters(exec);
        deliveries.push(build_job_service_call(
            CODE_START_JOB,
            "startJob",
            service_binder,
            &params,
        )?);
    }
    Ok(deliveries)
}

pub fn plan_stop(
    host: &mut ServiceHost,
    bind: &Arc<Mutex<JobBindState>>,
    job_id: i32,
    namespace: Option<&str>,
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
        let (key, params) = {
            let exec = guard
                .execs
                .get_mut(&exec_id)
                .ok_or_else(|| ServiceError::Internal("job execution vanished".into()))?;
            exec.phase = ExecPhase::Stopping;
            exec.async_running = false;
            exec.stop_reason = stop_reason;
            exec.internal_stop_reason = internal_stop_reason;
            exec.debug_stop_reason = Some(debug_reason.to_string());
            exec.waiter = JobExecWait::new();
            let params = build_job_parameters(exec);
            ((exec.package.clone(), exec.class.clone()), params)
        };
        let service_binder = guard
            .bindings
            .get(&key)
            .and_then(|b| b.service_binder)
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: "system.jobs",
                detail: format!("job {job_id} is still binding and has no IJobService binder yet"),
            })?;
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
    let Some(exec) = guard.execs.remove(&exec_id) else {
        let stale_tokens = guard.drain_stale_tokens();
        drop(guard);
        for token in stale_tokens {
            host.drop_dynamic_node(token);
        }
        return;
    };
    let callback_binder = BinderId(exec.callback_binder);
    let key = (exec.package, exec.class);
    let mut drop_token: Option<BinderId> = None;
    let mut release_service: Option<BinderId> = None;
    let mut deliveries = Vec::new();
    let should_remove_binding = if let Some(binding) = guard.bindings.get_mut(&key) {
        binding.queued_job_execs.retain(|id| *id != exec_id);
        binding.active_execs.retain(|id| *id != exec_id);
        binding.queued_job_execs.is_empty() && binding.active_execs.is_empty()
    } else {
        false
    };
    if should_remove_binding {
        if let Some(binding) = guard.bindings.remove(&key) {
            if emit_unbind {
                deliveries = unbind_deliveries(&binding);
            }
            if let Some(sb) = binding.service_binder.filter(|id| *id != 0) {
                release_service = Some(BinderId(sb));
            }
            drop_token = Some(BinderId(binding.token));
        }
    }
    let stale_tokens = guard.drain_stale_tokens();
    drop(guard);

    for d in deliveries {
        host.queue_delivery(d);
    }
    host.drop_dynamic_node(callback_binder);
    if let Some(token) = drop_token {
        host.drop_dynamic_node(token);
    }
    for token in stale_tokens {
        host.drop_dynamic_node(token);
    }
    if let Some(sb) = release_service {
        host.release_binder(sb);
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
    let stale_tokens = {
        let mut guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.drain_stale_tokens()
    };
    for token in stale_tokens {
        host.drop_dynamic_node(token);
    }

    enum Action {
        KeepRunning {
            uid: i32,
            namespace: Option<String>,
            job_id: i32,
            package: String,
            component: String,
        },
        Retire(FinalizedRun, bool),
    }

    let action = {
        let mut guard = bind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let exec = guard
            .execs
            .get_mut(&exec_id)
            .ok_or_else(|| ServiceError::BadRequest {
                interface: "system.jobs".into(),
                method: "finalize_exec".into(),
                detail: format!("unknown job execution {exec_id}"),
            })?;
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
                ExecPhase::Stopping => true,
                ExecPhase::Running | ExecPhase::Finished { .. } | ExecPhase::Stopped { .. } => {
                    false
                }
            };
            if still_waiting {
                Action::Retire(
                    FinalizedRun::TimedOut {
                        job_id: exec.job_key.job_id,
                        component,
                        is_stop: ctl_op == "stop",
                    },
                    true,
                )
            } else {
                match exec.phase {
                    ExecPhase::Finished { wants_reschedule } => Action::Retire(
                        FinalizedRun::Finished {
                            uid: exec.job_key.uid,
                            namespace: exec.job_key.namespace.clone(),
                            job_id: exec.job_key.job_id,
                            package: exec.package.clone(),
                            component,
                            wants_reschedule,
                            periodic: exec.periodic,
                        },
                        true,
                    ),
                    ExecPhase::Stopped { wants_reschedule } => Action::Retire(
                        FinalizedRun::Stopped {
                            uid: exec.job_key.uid,
                            namespace: exec.job_key.namespace.clone(),
                            job_id: exec.job_key.job_id,
                            package: exec.package.clone(),
                            component,
                            wants_reschedule,
                            periodic: exec.periodic,
                        },
                        true,
                    ),
                    ExecPhase::Running => {
                        exec.async_running = true;
                        Action::KeepRunning {
                            uid: exec.job_key.uid,
                            namespace: exec.job_key.namespace.clone(),
                            job_id: exec.job_key.job_id,
                            package: exec.package.clone(),
                            component,
                        }
                    }
                    ExecPhase::Binding | ExecPhase::Starting | ExecPhase::Stopping => {
                        unreachable!()
                    }
                }
            }
        } else {
            match exec.phase {
                ExecPhase::Finished { wants_reschedule } => Action::Retire(
                    FinalizedRun::Finished {
                        uid: exec.job_key.uid,
                        namespace: exec.job_key.namespace.clone(),
                        job_id: exec.job_key.job_id,
                        package: exec.package.clone(),
                        component,
                        wants_reschedule,
                        periodic: exec.periodic,
                    },
                    true,
                ),
                ExecPhase::Stopped { wants_reschedule } => Action::Retire(
                    FinalizedRun::Stopped {
                        uid: exec.job_key.uid,
                        namespace: exec.job_key.namespace.clone(),
                        job_id: exec.job_key.job_id,
                        package: exec.package.clone(),
                        component,
                        wants_reschedule,
                        periodic: exec.periodic,
                    },
                    true,
                ),
                ExecPhase::Running => {
                    exec.async_running = true;
                    Action::KeepRunning {
                        uid: exec.job_key.uid,
                        namespace: exec.job_key.namespace.clone(),
                        job_id: exec.job_key.job_id,
                        package: exec.package.clone(),
                        component,
                    }
                }
                ExecPhase::Binding | ExecPhase::Starting | ExecPhase::Stopping => {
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
        }
    };

    match action {
        Action::KeepRunning {
            uid,
            namespace,
            job_id,
            package,
            component,
        } => Ok(FinalizedRun::Running {
            uid,
            namespace,
            job_id,
            package,
            component,
        }),
        Action::Retire(result, emit_unbind) => {
            retire_exec_by_id(host, bind, exec_id, emit_unbind);

            match &result {
                FinalizedRun::Finished {
                    uid,
                    namespace,
                    job_id,
                    wants_reschedule,
                    periodic,
                    ..
                }
                | FinalizedRun::Stopped {
                    uid,
                    namespace,
                    job_id,
                    wants_reschedule,
                    periodic,
                    ..
                } => {
                    if !*wants_reschedule && !*periodic {
                        let mut state = jobs
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.cancel(*uid, namespace.as_deref(), *job_id);
                    }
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
        guard.async_completions.clear();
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
    let mut release_binders = Vec::new();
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
    exec_id: u64,
    pending_deliveries: Vec<PendingDelivery>,
    released: Vec<BinderId>,
    finished: bool,
}

impl JobCallbackNode {
    #[must_use]
    pub fn new(bind: Arc<Mutex<JobBindState>>, exec_id: u64) -> Self {
        Self {
            bind,
            exec_id,
            pending_deliveries: Vec::new(),
            released: Vec::new(),
            finished: false,
        }
    }

    fn handle_ack_start(&mut self, job_id: i32, ongoing: bool) -> Result<()> {
        let mut guard = self
            .bind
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
        if let Some(reschedule) = exec.job_finished_reschedule {
            exec.phase = ExecPhase::Finished {
                wants_reschedule: reschedule,
            };
        } else if !ongoing {
            exec.phase = ExecPhase::Finished {
                wants_reschedule: false,
            };
        } else {
            exec.phase = ExecPhase::Running;
        }
        exec.waiter.mark_settled();
        Ok(())
    }

    fn handle_ack_stop(&mut self, job_id: i32, reschedule: bool) -> Result<()> {
        let mut guard = self
            .bind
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
        exec.phase = ExecPhase::Stopped {
            wants_reschedule: reschedule,
        };
        exec.waiter.mark_settled();
        Ok(())
    }

    fn handle_job_finished(&mut self, job_id: i32, reschedule: bool) -> Result<()> {
        let mut guard = self
            .bind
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
            let async_running = exec.async_running;
            if matches!(
                exec.phase,
                ExecPhase::Running | ExecPhase::Stopping | ExecPhase::Finished { .. }
            ) {
                exec.phase = ExecPhase::Finished {
                    wants_reschedule: reschedule,
                };
                exec.waiter.mark_settled();
            }
            async_running
        };
        if async_running {
            if let Some(exec) = guard.execs.remove(&self.exec_id) {
                let key = (exec.package.clone(), exec.class.clone());
                let should_remove_binding = if let Some(binding) = guard.bindings.get_mut(&key) {
                    binding.queued_job_execs.retain(|id| *id != self.exec_id);
                    binding.active_execs.retain(|id| *id != self.exec_id);
                    binding.queued_job_execs.is_empty() && binding.active_execs.is_empty()
                } else {
                    false
                };
                if should_remove_binding {
                    if let Some(binding) = guard.bindings.remove(&key) {
                        self.pending_deliveries.extend(unbind_deliveries(&binding));
                        if let Some(sb) = binding.service_binder.filter(|id| *id != 0) {
                            self.released.push(BinderId(sb));
                        }
                        guard.stale_tokens.push(BinderId(binding.token));
                    }
                }
                guard.async_completions.push(AsyncCompletion {
                    uid: exec.job_key.uid,
                    namespace: exec.job_key.namespace,
                    job_id: exec.job_key.job_id,
                    package: exec.package,
                    component: format!("{}/{}" , key.0, key.1),
                    wants_reschedule: reschedule,
                    periodic: exec.periodic,
                });
                self.finished = true;
            }
        }
        Ok(())
    }
}

impl ServiceObject for JobCallbackNode {
    fn call(
        &mut self,
        interface: &str,
        method: &acos_aidl::MethodInfo,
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
