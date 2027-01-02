use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use raydo_parcel::BinderId;
use serde_json::{json, Value};

use crate::alarm_manager::{
    build_do_alarm_delivery, next_alarm_clock_intent, AlarmCompleteListenerNode, AlarmCompletion,
    AlarmRecord, AlarmService, AlarmState, ALARM_COMPLETE_LISTENER_DESCRIPTOR, ELAPSED_REALTIME,
    RTC_WAKEUP,
};
use crate::connectivity::{
    ConnectivitySnapshot, ConnectivitySource, CAP_INTERNET, CAP_NOT_METERED, CAP_NOT_ROAMING,
    CAP_VALIDATED,
};
use crate::error::{Result, ServiceError};
use crate::host::{ServiceHost, ServiceObject};
use crate::job_bind::RunConstraintContext;
use crate::job_info::{
    CONSTRAINT_BATTERY_NOT_LOW, CONSTRAINT_CHARGING, CONSTRAINT_DEVICE_IDLE,
    CONSTRAINT_STORAGE_NOT_LOW,
};
use crate::job_scheduler::{
    JobRecord, JobSchedulerService, JobState, RearmOutcome, RescheduleOutcome,
};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::modules::battery::BatteryState;
use crate::pending_intent::TYPE_BROADCAST;

pub const MODULE_ID: &str = "system.jobs";
pub const JOB_SERVICE_NAME: &str = "jobscheduler";
pub const JOB_DESCRIPTOR: &str = "android.app.job.IJobScheduler";
pub const ALARM_SERVICE_NAME: &str = "alarm";
pub const ALARM_DESCRIPTOR: &str = "android.app.IAlarmManager";
pub const EXTRA_ALARM_COUNT: &str = "android.intent.extra.ALARM_COUNT";
pub const MAX_RETAINED_EVENTS: usize = 256;
pub const MAX_EVENT_STRING_BYTES: usize = 256;

pub const SERVICES: &[ServiceProvide] = &[
    ServiceProvide {
        name: JOB_SERVICE_NAME,
        descriptor: JOB_DESCRIPTOR,
    },
    ServiceProvide {
        name: ALARM_SERVICE_NAME,
        descriptor: ALARM_DESCRIPTOR,
    },
];

const CONTROL_OPS: [ControlOp; 8] = [
    ControlOp {
        name: "status",
        args: "none — profile, pending & running job counts, alarm counts, battery & connectivity sources, constraint readiness, exact-alarm policy, and auto_run=false",
    },
    ControlOp {
        name: "list",
        args: "{package?, kind?: all, jobs, or alarms (default all)} — pending jobs (with constraints, blocked_by, attempt, eligible_at_ms, reschedule_in_ms, work_spec_id) and alarms",
    },
    ControlOp {
        name: "run",
        args: "{job_id, namespace?, package?, force?: bool or [constraints], timeout_ms?} — evaluate constraints (CONSTRAINT_UNSATISFIED unless satisfied, deadline-overridden, or covered by force) and bind/run via IJobService.startJob",
    },
    ControlOp {
        name: "stop",
        args: "{job_id, namespace?, package?, reason?, timeout_ms?} — send IJobService.stopJob to a running job and record backoff if rescheduled",
    },
    ControlOp {
        name: "fire",
        args: "{alarm_id?, package?, tag?} — fire one PendingIntent, alarm-clock, or listener alarm (EXTRA_ALARM_COUNT=1 or IAlarmListener.doAlarm)",
    },
    ControlOp {
        name: "cancel_all",
        args: "{package?} — cancel matching pending jobs and alarms",
    },
    ControlOp {
        name: "events",
        args: "{limit?} — history of job runs, alarm fires, and bulk cancels",
    },
    ControlOp {
        name: "reset",
        args: "none — clear module event history without wiping scheduled jobs or alarms",
    },
];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "scripted JobScheduler and AlarmManager control surface: lists pending jobs/alarms, binds and runs/stops JobService jobs on demand via IJobService/IJobCallback, fires PendingIntent, alarm-clock, and listener alarms on demand with early_by_ms and repeating re-arm; never auto-runs or shifts the guest clock",
        services: SERVICES,
        replaces: &[JOB_SERVICE_NAME, ALARM_SERVICE_NAME],
        process_initializers: &[],
        features: &[],
        providers: &[],
        broadcasts: &[],
        windows: &[],
        system_apps: &[],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Scripted],
        budget: Budget {
            ram_mib: 2,
            startup_ms: 5,
        },
        attach: AttachMode::Hot,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

#[derive(Debug, Clone)]
enum JobEvent {
    AlarmFired {
        seq: u64,
        alarm_id: u64,
        package: String,
        alarm_type: &'static str,
        via: &'static str,
        early_by_ms: i64,
        due: bool,
        repeating: bool,
        delivered: bool,
        completion: Option<Arc<AlarmCompletion>>,
    },
    CancelledAll {
        seq: u64,
        package: Option<String>,
        jobs_cancelled: usize,
        alarms_cancelled: usize,
    },
    JobExecuted {
        seq: u64,
        job_id: i32,
        package: String,
        component: String,
        outcome: &'static str,
        wants_reschedule: bool,
        reschedule: Option<RescheduleOutcome>,
        rearm: Option<RearmOutcome>,
        constraints: RunConstraintContext,
    },
    JobStopped {
        seq: u64,
        job_id: i32,
        package: String,
        component: String,
        outcome: &'static str,
        wants_reschedule: bool,
        reschedule: Option<RescheduleOutcome>,
        rearm: Option<RearmOutcome>,
    },
}

fn constraints_report_json(ctx: &RunConstraintContext) -> Value {
    json!({
        "satisfied": ctx.satisfied,
        "unsatisfied": ctx.unsatisfied,
        "unknown": ctx.unknown,
        "forced": ctx.forced,
        "deadline_overridden": ctx.deadline_overridden,
    })
}

fn attach_reschedule_or_rearm_fields(
    obj: &mut Value,
    reschedule: Option<RescheduleOutcome>,
    rearm: Option<RearmOutcome>,
) {
    if let Some(r) = reschedule {
        obj["attempt"] = json!(r.attempt);
        obj["reschedule_in_ms"] = json!(r.reschedule_in_ms);
        obj["eligible_at_ms"] = json!(r.eligible_at_ms);
    } else if let Some(r) = rearm {
        obj["rearmed"] = json!(true);
        obj["attempt"] = json!(0);
        obj["next_eligible_at_ms"] = json!(r.next_eligible_at_ms);
        obj["eligible_at_ms"] = json!(r.next_eligible_at_ms);
    }
}

impl JobEvent {
    fn to_json(&self) -> Value {
        match self {
            Self::AlarmFired {
                seq,
                alarm_id,
                package,
                alarm_type,
                via,
                early_by_ms,
                due,
                repeating,
                delivered,
                completion,
            } => {
                let mut obj = json!({
                    "seq": seq,
                    "kind": "alarm_fired",
                    "alarm_id": alarm_id,
                    "package": package,
                    "type": alarm_type,
                    "via": via,
                    "early_by_ms": early_by_ms,
                    "due": due,
                    "repeating": repeating,
                    "delivered": delivered,
                });
                if let Some(comp) = completion {
                    let snapshot = comp.delivery_snapshot();
                    obj["queued"] = json!(true);
                    obj["delivered"] = json!(snapshot.delivered);
                    obj["dropped"] = json!(snapshot.dropped);
                    if let Some(reason) = snapshot.drop_reason {
                        obj["drop_reason"] = json!(bounded_event_string(&reason));
                    }
                    obj["completed"] = json!(snapshot.completed);
                }
                obj
            }
            Self::CancelledAll {
                seq,
                package,
                jobs_cancelled,
                alarms_cancelled,
            } => json!({
                "seq": seq,
                "kind": "cancelled_all",
                "package": package,
                "jobs_cancelled": jobs_cancelled,
                "alarms_cancelled": alarms_cancelled,
            }),
            Self::JobExecuted {
                seq,
                job_id,
                package,
                component,
                outcome,
                wants_reschedule,
                reschedule,
                rearm,
                constraints,
            } => {
                let mut obj = json!({
                    "seq": seq,
                    "kind": "job_executed",
                    "job_id": job_id,
                    "package": package,
                    "service": component,
                    "outcome": outcome,
                    "wants_reschedule": wants_reschedule,
                    "constraints": constraints_report_json(constraints),
                    "forced": constraints.forced,
                    "battery_source": constraints.battery_source,
                    "connectivity_source": constraints.connectivity_source,
                    "deadline_overridden": constraints.deadline_overridden,
                });
                attach_reschedule_or_rearm_fields(&mut obj, *reschedule, *rearm);
                obj
            }
            Self::JobStopped {
                seq,
                job_id,
                package,
                component,
                outcome,
                wants_reschedule,
                reschedule,
                rearm,
            } => {
                let mut obj = json!({
                    "seq": seq,
                    "kind": "job_stopped",
                    "job_id": job_id,
                    "package": package,
                    "service": component,
                    "outcome": outcome,
                    "wants_reschedule": wants_reschedule,
                });
                attach_reschedule_or_rearm_fields(&mut obj, *reschedule, *rearm);
                obj
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct JobHistory {
    events: VecDeque<JobEvent>,
    dropped_events: u64,
    next_event_seq: u64,
    pending_completions: Vec<(BinderId, Arc<AlarmCompletion>)>,
}

impl JobHistory {
    fn push(&mut self, event: JobEvent) {
        while self.events.len() >= MAX_RETAINED_EVENTS {
            self.events.pop_front();
            self.dropped_events += 1;
        }
        self.events.push_back(event);
    }

    fn next_seq(&mut self) -> u64 {
        self.next_event_seq += 1;
        self.next_event_seq
    }
}

struct JobsModuleState {
    jobs: Arc<Mutex<JobState>>,
    alarms: Arc<Mutex<AlarmState>>,
    bind: Arc<Mutex<crate::job_bind::JobBindState>>,
    history: Arc<Mutex<JobHistory>>,
    pending_completions: Vec<(raydo_parcel::BinderId, Arc<AlarmCompletion>)>,
}

pub struct JobsModule {
    profile: Profile,
    state: Option<JobsModuleState>,
}

impl JobsModule {
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
            state: None,
        }
    }

    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }
}

impl Default for JobsModule {
    fn default() -> Self {
        Self::new()
    }
}

fn bounded_event_string(value: &str) -> String {
    if value.len() <= MAX_EVENT_STRING_BYTES {
        return value.to_string();
    }
    let mut end = MAX_EVENT_STRING_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

fn rejected(detail: impl Into<String>) -> ServiceError {
    ServiceError::ModuleRejected {
        module: MODULE_ID,
        detail: detail.into(),
    }
}

fn validate_args_object(op: &str, args: &Value, allowed: &[&str]) -> Result<()> {
    match args {
        Value::Null => Ok(()),
        Value::Object(map) => {
            for key in map.keys() {
                if !allowed.contains(&key.as_str()) {
                    return Err(rejected(format!(
                        "{op:?} does not accept argument {key:?}; allowed: {}",
                        if allowed.is_empty() {
                            "none".to_string()
                        } else {
                            allowed.join(", ")
                        }
                    )));
                }
            }
            Ok(())
        }
        other => Err(rejected(format!(
            "{op:?} arguments must be a JSON object, got {other}"
        ))),
    }
}

fn optional_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(other) => Err(rejected(format!("`{key}` must be a string, got {other}"))),
    }
}

fn namespace_filter(args: &Value) -> Result<Option<Option<&str>>> {
    match args.get("namespace") {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(s)) => Ok(Some(Some(s.as_str()))),
        Some(other) => Err(rejected(format!(
            "`namespace` must be a string or null (the default namespace), got {other}"
        ))),
    }
}

fn optional_u64(args: &Value, key: &str) -> Result<Option<u64>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| rejected(format!("`{key}` must be an unsigned integer, got {value}"))),
    }
}

fn optional_usize(args: &Value, key: &str) -> Result<Option<usize>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| {
                rejected(format!(
                    "`{key}` must be a non-negative integer, got {value}"
                ))
            }),
    }
}

fn required_i32(args: &Value, key: &str) -> Result<i32> {
    match args.get(key) {
        Some(value) => value
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| rejected(format!("`{key}` must be a 32-bit integer, got {value}"))),
        None => Err(rejected(format!("missing required `{key}`"))),
    }
}

const VALID_CONSTRAINT_NAMES: &[&str] = &[
    "connectivity",
    "unmetered",
    "not_roaming",
    "charging",
    "battery_not_low",
    "device_idle",
    "storage_not_low",
    "min_latency",
    "deadline",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ForceSelection {
    None,
    All,
    Named(Vec<String>),
}

impl ForceSelection {
    fn covers(&self, name: &str) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Named(names) => names.iter().any(|n| n == name),
        }
    }
}

fn parse_force_arg(args: &Value) -> Result<ForceSelection> {
    match args.get("force") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(ForceSelection::None),
        Some(Value::Bool(true)) => Ok(ForceSelection::All),
        Some(Value::Array(items)) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                let s = item.as_str().ok_or_else(|| {
                    rejected(format!("`force` array entries must be strings, got {item}"))
                })?;
                if !VALID_CONSTRAINT_NAMES.contains(&s) {
                    return Err(rejected(format!(
                        "unknown constraint {s:?} in `force`; allowed: {}",
                        VALID_CONSTRAINT_NAMES.join(", ")
                    )));
                }
                if !names.iter().any(|existing| existing == s) {
                    names.push(s.to_string());
                }
            }
            Ok(ForceSelection::Named(names))
        }
        Some(other) => Err(rejected(format!(
            "`force` must be a boolean or array of constraint names, got {other}"
        ))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConstraintStatus {
    Satisfied,
    Unsatisfied,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EvaluatedJobConstraints {
    pub(crate) context: RunConstraintContext,
    blocked_by: Vec<String>,
    pub(crate) unforced_unsatisfied: Vec<String>,
    pub(crate) unforced_unknown: Vec<String>,
    pub(crate) earliest_at_ms: Option<u64>,
    deadline_at_ms: Option<u64>,
    pub(crate) min_latency_satisfied: bool,
}

pub(crate) fn read_battery_snapshot(host: &ServiceHost) -> Option<BatteryState> {
    host.battery_state()
        .map(|s| s.lock().unwrap_or_else(PoisonError::into_inner).clone())
}

fn evaluate_host_constraints(host: &ServiceHost) -> (&'static str, &'static str, ConnectivitySnapshot, Value) {
    let conn = host.connectivity_snapshot();
    let battery = read_battery_snapshot(host);
    let battery_source = if battery.is_some() {
        "system.battery"
    } else {
        "none"
    };
    let connectivity_source = conn.source.as_str();
    let mut satisfied = Vec::new();
    let mut unsatisfied = Vec::new();
    let mut unknown = Vec::new();

    let mut push = |name: &str, status: ConstraintStatus| match status {
        ConstraintStatus::Satisfied => satisfied.push(name.to_string()),
        ConstraintStatus::Unsatisfied => unsatisfied.push(name.to_string()),
        ConstraintStatus::Unknown => unknown.push(name.to_string()),
    };

    if conn.source == ConnectivitySource::None {
        push("connectivity", ConstraintStatus::Unknown);
        push("unmetered", ConstraintStatus::Unknown);
        push("not_roaming", ConstraintStatus::Unknown);
    } else {
        push(
            "connectivity",
            if conn.connected && conn.internet && conn.validated {
                ConstraintStatus::Satisfied
            } else {
                ConstraintStatus::Unsatisfied
            },
        );
        push(
            "unmetered",
            if conn.connected && conn.not_metered {
                ConstraintStatus::Satisfied
            } else {
                ConstraintStatus::Unsatisfied
            },
        );
        push(
            "not_roaming",
            if conn.connected && conn.not_roaming {
                ConstraintStatus::Satisfied
            } else {
                ConstraintStatus::Unsatisfied
            },
        );
    }

    match &battery {
        None => {
            push("charging", ConstraintStatus::Unknown);
            push("battery_not_low", ConstraintStatus::Unknown);
            push("device_idle", ConstraintStatus::Unknown);
            push("storage_not_low", ConstraintStatus::Unknown);
        }
        Some(b) => {
            push(
                "charging",
                if b.charging {
                    ConstraintStatus::Satisfied
                } else {
                    ConstraintStatus::Unsatisfied
                },
            );
            push(
                "battery_not_low",
                if !b.battery_low() {
                    ConstraintStatus::Satisfied
                } else {
                    ConstraintStatus::Unsatisfied
                },
            );
            push(
                "device_idle",
                if b.idle {
                    ConstraintStatus::Satisfied
                } else {
                    ConstraintStatus::Unsatisfied
                },
            );
            push(
                "storage_not_low",
                if !b.storage_low {
                    ConstraintStatus::Satisfied
                } else {
                    ConstraintStatus::Unsatisfied
                },
            );
        }
    }

    (
        battery_source,
        connectivity_source,
        conn,
        json!({
            "satisfied": satisfied,
            "unsatisfied": unsatisfied,
            "unknown": unknown,
            "forced": [],
        }),
    )
}

pub(crate) fn evaluate_job_constraints(
    conn: ConnectivitySnapshot,
    battery: Option<&BatteryState>,
    job: &JobRecord,
    now_ms: u64,
    force: &ForceSelection,
) -> EvaluatedJobConstraints {
    let f = &job.facts;
    let mut satisfied = Vec::new();
    let mut unsatisfied = Vec::new();
    let mut unknown = Vec::new();
    let mut connectivity_satisfied = !f.has_network_request;

    let mut record = |name: &str, status: ConstraintStatus| match status {
        ConstraintStatus::Satisfied => satisfied.push(name.to_string()),
        ConstraintStatus::Unsatisfied => unsatisfied.push(name.to_string()),
        ConstraintStatus::Unknown => unknown.push(name.to_string()),
    };

    if f.has_network_request {
        let req_caps = f.required_network_capabilities;
        let forb_caps = f.forbidden_network_capabilities;
        let req_transports = f.required_network_transports;
        let conn_status = if conn.source == ConnectivitySource::None || f.network_request_opaque {
            ConstraintStatus::Unknown
        } else {
            let needs_internet = req_caps == 0 || (req_caps & (1i64 << CAP_INTERNET)) != 0;
            let needs_validated = req_caps == 0 || (req_caps & (1i64 << CAP_VALIDATED)) != 0;
            let separately_reported = (1i64 << CAP_NOT_METERED) | (1i64 << CAP_NOT_ROAMING);
            let other_required = req_caps & !separately_reported;
            let other_caps_ok = (other_required & !conn.capabilities_bits) == 0;
            let transport_ok = req_transports == 0 || (req_transports & conn.transport_bits) != 0;
            let forbidden_hit = (forb_caps & conn.capabilities_bits) != 0;
            if conn.connected
                && (!needs_internet || conn.internet)
                && (!needs_validated || conn.validated)
                && other_caps_ok
                && transport_ok
                && !forbidden_hit
            {
                ConstraintStatus::Satisfied
            } else {
                ConstraintStatus::Unsatisfied
            }
        };
        connectivity_satisfied = conn_status == ConstraintStatus::Satisfied;
        record("connectivity", conn_status);

        if (req_caps & (1i64 << CAP_NOT_METERED)) != 0 {
            let status = if conn.source == ConnectivitySource::None {
                ConstraintStatus::Unknown
            } else if conn.connected && conn.not_metered {
                ConstraintStatus::Satisfied
            } else {
                ConstraintStatus::Unsatisfied
            };
            record("unmetered", status);
        }
        if (req_caps & (1i64 << CAP_NOT_ROAMING)) != 0 {
            let status = if conn.source == ConnectivitySource::None {
                ConstraintStatus::Unknown
            } else if conn.connected && conn.not_roaming {
                ConstraintStatus::Satisfied
            } else {
                ConstraintStatus::Unsatisfied
            };
            record("not_roaming", status);
        }
    }

    if (f.constraint_flags & CONSTRAINT_CHARGING) != 0 {
        let status = match battery {
            None => ConstraintStatus::Unknown,
            Some(b) if b.charging => ConstraintStatus::Satisfied,
            Some(_) => ConstraintStatus::Unsatisfied,
        };
        record("charging", status);
    }
    if (f.constraint_flags & CONSTRAINT_BATTERY_NOT_LOW) != 0 {
        let status = match battery {
            None => ConstraintStatus::Unknown,
            Some(b) if !b.battery_low() => ConstraintStatus::Satisfied,
            Some(_) => ConstraintStatus::Unsatisfied,
        };
        record("battery_not_low", status);
    }
    if (f.constraint_flags & CONSTRAINT_DEVICE_IDLE) != 0 {
        let status = match battery {
            None => ConstraintStatus::Unknown,
            Some(b) if b.idle => ConstraintStatus::Satisfied,
            Some(_) => ConstraintStatus::Unsatisfied,
        };
        record("device_idle", status);
    }
    if (f.constraint_flags & CONSTRAINT_STORAGE_NOT_LOW) != 0 {
        let status = match battery {
            None => ConstraintStatus::Unknown,
            Some(b) if !b.storage_low => ConstraintStatus::Satisfied,
            Some(_) => ConstraintStatus::Unsatisfied,
        };
        record("storage_not_low", status);
    }

    let earliest_at_ms = job.eligible_at_ms.or_else(|| {
        (f.min_latency_ms > 0 && !f.periodic)
            .then(|| job.scheduled_at_ms.saturating_add(u64::try_from(f.min_latency_ms).unwrap_or(0)))
    });
    let min_latency_satisfied = earliest_at_ms.is_none_or(|e| now_ms >= e);
    let deadline_at_ms = (f.has_late_constraint && f.max_execution_delay_ms >= 0 && !f.periodic)
        .then(|| {
            job.scheduled_at_ms
                .saturating_add(u64::try_from(f.max_execution_delay_ms).unwrap_or(0))
        });
    let deadline_overridden = deadline_at_ms.is_some_and(|d| now_ms >= d);

    let mut forced = Vec::new();
    let mut blocked_by = Vec::new();
    let mut unforced_unsatisfied = Vec::new();
    let mut unforced_unknown = Vec::new();

    if !deadline_overridden {
        for name in &unsatisfied {
            blocked_by.push(name.clone());
            if force.covers(name) {
                forced.push(name.clone());
            } else {
                unforced_unsatisfied.push(name.clone());
            }
        }
        for name in &unknown {
            blocked_by.push(name.clone());
            if force.covers(name) {
                forced.push(name.clone());
            } else {
                unforced_unknown.push(name.clone());
            }
        }
    }

    let provide_network =
        f.has_network_request && connectivity_satisfied && !forced.iter().any(|c| c == "connectivity");

    EvaluatedJobConstraints {
        context: RunConstraintContext {
            satisfied,
            unsatisfied,
            unknown,
            forced,
            deadline_overridden,
            battery_source: if battery.is_some() {
                "system.battery".to_string()
            } else {
                "none".to_string()
            },
            connectivity_source: conn.source.as_str().to_string(),
            provide_network,
        },
        blocked_by,
        unforced_unsatisfied,
        unforced_unknown,
        earliest_at_ms,
        deadline_at_ms,
        min_latency_satisfied,
    }
}

fn drain_async_completions(
    jobs: &Arc<Mutex<JobState>>,
    bind: &Arc<Mutex<crate::job_bind::JobBindState>>,
    history: &Arc<Mutex<JobHistory>>,
) {
    let completions = {
        let mut guard = bind
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.drain_async_completions()
    };
    if completions.is_empty() {
        return;
    }
    let _ = jobs;
    let mut hist_guard = history.lock().unwrap_or_else(PoisonError::into_inner);
    for c in completions {
        let seq = hist_guard.next_seq();
        if c.stopped {
            hist_guard.push(JobEvent::JobStopped {
                seq,
                job_id: c.job_id,
                package: bounded_event_string(&c.package),
                component: bounded_event_string(&c.component),
                outcome: "stopped",
                wants_reschedule: c.wants_reschedule,
                reschedule: c.reschedule,
                rearm: c.rearm,
            });
            continue;
        }
        let outcome = if c.wants_reschedule {
            "rescheduled"
        } else {
            "finished"
        };
        hist_guard.push(JobEvent::JobExecuted {
            seq,
            job_id: c.job_id,
            package: bounded_event_string(&c.package),
            component: bounded_event_string(&c.component),
            outcome,
            wants_reschedule: c.wants_reschedule,
            reschedule: c.reschedule,
            rearm: c.rearm,
            constraints: c.constraints,
        });
    }
}

pub fn finalize_exec(
    host: &mut ServiceHost,
    exec_id: u64,
    ctl_op: &str,
    timed_out: bool,
    guest_exited: bool,
) -> Result<Value> {
    let jobs = host
        .job_state()
        .ok_or_else(|| rejected("system.jobs is not attached"))?;
    let bind = host
        .job_bind_state()
        .ok_or_else(|| rejected("system.jobs is not attached"))?;
    let history = host
        .job_history()
        .ok_or_else(|| rejected("system.jobs is not attached"))?;

    drain_async_completions(&jobs, &bind, &history);

    let finalized = crate::job_bind::finalize_exec(
        host,
        &jobs,
        &bind,
        exec_id,
        ctl_op,
        timed_out,
        guest_exited,
    )?;

    match finalized {
        crate::job_bind::FinalizedRun::Finished {
            job_id,
            package,
            component,
            wants_reschedule,
            reschedule,
            rearm,
            constraints,
            ..
        } => {
            let outcome = if wants_reschedule {
                "rescheduled"
            } else {
                "finished"
            };
            {
                let mut h = history.lock().unwrap_or_else(PoisonError::into_inner);
                let seq = h.next_seq();
                h.push(JobEvent::JobExecuted {
                    seq,
                    job_id,
                    package: bounded_event_string(&package),
                    component: bounded_event_string(&component),
                    outcome,
                    wants_reschedule,
                    reschedule,
                    rearm,
                    constraints: constraints.clone(),
                });
            }
            let mut out = json!({
                "ran": true,
                "job_id": job_id,
                "package": package,
                "service": component,
                "outcome": outcome,
                "ongoing": false,
                "wants_reschedule": wants_reschedule,
                "constraints": constraints_report_json(&constraints),
                "forced": constraints.forced,
                "battery_source": constraints.battery_source,
                "connectivity_source": constraints.connectivity_source,
                "deadline_overridden": constraints.deadline_overridden,
            });
            attach_reschedule_or_rearm_fields(&mut out, reschedule, rearm);
            Ok(out)
        }
        crate::job_bind::FinalizedRun::Running {
            job_id,
            package,
            component,
            constraints,
            ..
        } => {
            {
                let mut h = history.lock().unwrap_or_else(PoisonError::into_inner);
                let seq = h.next_seq();
                h.push(JobEvent::JobExecuted {
                    seq,
                    job_id,
                    package: bounded_event_string(&package),
                    component: bounded_event_string(&component),
                    outcome: "running",
                    wants_reschedule: false,
                    reschedule: None,
                    rearm: None,
                    constraints: constraints.clone(),
                });
            }
            Ok(json!({
                "ran": true,
                "job_id": job_id,
                "package": package,
                "service": component,
                "outcome": "running",
                "ongoing": true,
                "wants_reschedule": false,
                "constraints": constraints_report_json(&constraints),
                "forced": constraints.forced,
                "battery_source": constraints.battery_source,
                "connectivity_source": constraints.connectivity_source,
                "deadline_overridden": constraints.deadline_overridden,
            }))
        }
        crate::job_bind::FinalizedRun::Stopped {
            job_id,
            package,
            component,
            wants_reschedule,
            reschedule,
            rearm,
            ..
        } => {
            {
                let mut h = history.lock().unwrap_or_else(PoisonError::into_inner);
                let seq = h.next_seq();
                h.push(JobEvent::JobStopped {
                    seq,
                    job_id,
                    package: bounded_event_string(&package),
                    component: bounded_event_string(&component),
                    outcome: "stopped",
                    wants_reschedule,
                    reschedule,
                    rearm,
                });
            }
            let mut out = json!({
                "stopped": true,
                "job_id": job_id,
                "package": package,
                "service": component,
                "outcome": "stopped",
                "wants_reschedule": wants_reschedule,
            });
            attach_reschedule_or_rearm_fields(&mut out, reschedule, rearm);
            Ok(out)
        }
        crate::job_bind::FinalizedRun::TimedOut {
            job_id,
            component,
            is_stop,
            constraints,
        } => {
            let pkg = component.split('/').next().unwrap_or("").to_string();
            {
                let mut h = history.lock().unwrap_or_else(PoisonError::into_inner);
                let seq = h.next_seq();
                if is_stop {
                    h.push(JobEvent::JobStopped {
                        seq,
                        job_id,
                        package: bounded_event_string(&pkg),
                        component: bounded_event_string(&component),
                        outcome: "timeout",
                        wants_reschedule: false,
                        reschedule: None,
                        rearm: None,
                    });
                } else {
                    h.push(JobEvent::JobExecuted {
                        seq,
                        job_id,
                        package: bounded_event_string(&pkg),
                        component: bounded_event_string(&component),
                        outcome: "timeout",
                        wants_reschedule: false,
                        reschedule: None,
                        rearm: None,
                        constraints,
                    });
                }
            }
            if is_stop {
                Err(ServiceError::JobStopTimeout {
                    detail: format!("job {job_id} ({component}) did not acknowledge stopJob within timeout"),
                })
            } else {
                Err(ServiceError::JobStartTimeout {
                    detail: format!("job {job_id} ({component}) did not acknowledge startJob within timeout"),
                })
            }
        }
        crate::job_bind::FinalizedRun::Aborted {
            job_id,
            component,
            guest_exited,
        } => Err(ServiceError::IllegalState {
            component: MODULE_ID,
            detail: format!("job {job_id} ({component}) aborted (guest_exited={guest_exited})"),
        }),
    }
}

fn alarm_type_name(kind: i32) -> &'static str {
    match kind {
        RTC_WAKEUP => "RTC_WAKEUP",
        1 => "RTC",
        2 => "ELAPSED_REALTIME_WAKEUP",
        ELAPSED_REALTIME => "ELAPSED_REALTIME",
        _ => "UNKNOWN",
    }
}

/// The app's clock for `alarm_kind`: RTC alarms follow the guest wall clock
/// (`system.time` offset included), elapsed alarms the monotonic one.
fn clock_now_ms(alarm_kind: i32, guest_clock_offset_ms: i64) -> i64 {
    if alarm_kind == RTC_WAKEUP || alarm_kind == 1 {
        i64::try_from(crate::intents::now_ms())
            .unwrap_or(i64::MAX)
            .saturating_add(guest_clock_offset_ms)
    } else {
        crate::sensors::now_ns() / 1_000_000
    }
}

fn job_to_json(
    job: &JobRecord,
    running: bool,
    conn: ConnectivitySnapshot,
    battery: Option<&BatteryState>,
    now_ms: u64,
) -> Value {
    let f = &job.facts;
    let eval = evaluate_job_constraints(conn, battery, job, now_ms, &ForceSelection::None);
    let work_spec_id = f
        .extras_strings
        .iter()
        .find(|(k, _)| k == "EXTRA_WORK_SPEC_ID")
        .map(|(_, v)| v.as_str());
    json!({
        "id": f.id,
        "namespace": job.namespace,
        "package": job.package,
        "uid": job.uid,
        "service": format!("{}/{}", f.service_package, f.service_class),
        "work_spec_id": work_spec_id,
        "constraints": {
            "charging": (f.constraint_flags & CONSTRAINT_CHARGING) != 0,
            "battery_not_low": (f.constraint_flags & CONSTRAINT_BATTERY_NOT_LOW) != 0,
            "device_idle": (f.constraint_flags & CONSTRAINT_DEVICE_IDLE) != 0,
            "storage_not_low": (f.constraint_flags & CONSTRAINT_STORAGE_NOT_LOW) != 0,
            "network_required": f.has_network_request,
            "trigger_uri_count": f.trigger_uri_count,
            "constraint_flags": f.constraint_flags,
            "preferred_constraint_flags": f.preferred_constraint_flags,
            "satisfied": eval.context.satisfied,
            "unsatisfied": eval.context.unsatisfied,
            "unknown": eval.context.unknown,
            "forced": eval.context.forced,
            "deadline_overridden": eval.context.deadline_overridden,
        },
        "blocked_by": eval.blocked_by,
        "battery_source": eval.context.battery_source,
        "connectivity_source": eval.context.connectivity_source,
        "earliest_at_ms": eval.earliest_at_ms,
        "deadline_at_ms": eval.deadline_at_ms,
        "min_latency_satisfied": eval.min_latency_satisfied,
        "min_latency_ms": f.min_latency_ms,
        "max_execution_delay_ms": f.max_execution_delay_ms,
        "has_early_constraint": f.has_early_constraint,
        "has_late_constraint": f.has_late_constraint,
        "periodic": f.periodic,
        "interval_ms": f.interval_ms,
        "flex_ms": f.flex_ms,
        "persisted": f.persisted,
        "initial_backoff_ms": f.initial_backoff_ms,
        "backoff_policy": if f.backoff_policy == 0 { "linear" } else { "exponential" },
        "scheduled_at_ms": job.scheduled_at_ms,
        "attempt": job.attempt,
        "reschedule_in_ms": job.reschedule_in_ms,
        "eligible_at_ms": job.eligible_at_ms,
        "work_items": job.work_items,
        "running": running,
        "seq": job.seq,
    })
}

fn alarm_to_json(alarm: &AlarmRecord, guest_clock_offset_ms: i64) -> Value {
    let now_ms = clock_now_ms(alarm.kind, guest_clock_offset_ms);
    json!({
        "alarm_id": alarm.seq,
        "package": alarm.package,
        "uid": alarm.uid,
        "type": alarm_type_name(alarm.kind),
        "type_code": alarm.kind,
        "trigger_at_ms": alarm.trigger_at_ms,
        "due": now_ms >= alarm.trigger_at_ms,
        "window_ms": alarm.window_ms,
        "interval_ms": alarm.interval_ms,
        "tag": alarm.listener_tag,
        "kind": if alarm.sender.is_some() { "pending_intent" } else { "listener" },
        "is_alarm_clock": alarm.alarm_clock.is_some(),
        "flags": alarm.flags,
        "set_at_ms": alarm.set_at_ms,
    })
}

fn next_repeating_trigger_ms(trigger_at_ms: i64, interval_ms: i64, now_ms: i64) -> Option<i64> {
    if interval_ms <= 0 {
        return None;
    }
    if trigger_at_ms > now_ms {
        trigger_at_ms.checked_add(interval_ms)
    } else {
        let missed = now_ms.checked_sub(trigger_at_ms)? / interval_ms + 1;
        trigger_at_ms.checked_add(missed.checked_mul(interval_ms)?)
    }
}

impl Module for JobsModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        _config: &ModuleConfig,
    ) -> Result<()> {
        if profile != Profile::Scripted {
            return Err(rejected(format!(
                "profile {profile} is not implemented; this module supports `off` and `scripted`"
            )));
        }
        let jobs = match host.job_state() {
            Some(jobs) => jobs,
            None => {
                let jobs = Arc::new(Mutex::new(JobState::new()));
                host.set_job_state(Arc::clone(&jobs));
                jobs
            }
        };
        let alarms = match host.alarm_state() {
            Some(alarms) => alarms,
            None => {
                let alarms = Arc::new(Mutex::new(AlarmState::new()));
                host.set_alarm_state(Arc::clone(&alarms));
                alarms
            }
        };
        let pms = host.pms_state();
        let reg_jobs = Arc::clone(&jobs);
        let reg_jobs_pms = pms.clone();
        host.register(
            JOB_SERVICE_NAME,
            JOB_DESCRIPTOR,
            move |_wiring| match &reg_jobs_pms {
                Some(pms) => Box::new(JobSchedulerService::with_pms(
                    Arc::clone(&reg_jobs),
                    Arc::clone(pms),
                )) as Box<dyn ServiceObject>,
                None => Box::new(JobSchedulerService::new(Arc::clone(&reg_jobs)))
                    as Box<dyn ServiceObject>,
            },
        );
        let reg_alarms = Arc::clone(&alarms);
        let reg_alarms_pms = pms;
        host.register(
            ALARM_SERVICE_NAME,
            ALARM_DESCRIPTOR,
            move |wiring| match &reg_alarms_pms {
                Some(pms) => Box::new(
                    AlarmService::with_pms_and_nodes(
                        Arc::clone(&reg_alarms),
                        Arc::clone(pms),
                        wiring.nodes,
                    )
                    .with_time_control(
                        wiring.guest_commands,
                        wiring.guest_clock_offset_ms,
                    )
                    .scoped_over_core(),
                ) as Box<dyn ServiceObject>,
                None => Box::new(AlarmService::new(Arc::clone(&reg_alarms)).scoped_over_core())
                    as Box<dyn ServiceObject>,
            },
        );
        let bind = Arc::new(Mutex::new(crate::job_bind::JobBindState::new()));
        let history = Arc::new(Mutex::new(JobHistory::default()));
        host.set_job_bind_state(Some(Arc::clone(&bind)));
        host.set_job_history(Some(Arc::clone(&history)));
        self.state = Some(JobsModuleState {
            jobs,
            alarms,
            bind,
            history,
            pending_completions: Vec::new(),
        });
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, host: &mut ServiceHost) -> Result<()> {
        if let Some(mut state) = self.state.take() {
            crate::job_bind::cleanup_all(host, &state.bind);
            for (binder, completion) in state.pending_completions.drain(..) {
                completion.mark_detached();
                host.drop_dynamic_node(binder);
            }
        }
        host.set_job_bind_state(None);
        host.set_job_history(None);
        host.set_pending_alarm_completion(None);
        host.clear_alarm_delivery_watch();
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, host: &mut ServiceHost, op: &str, args: &Value) -> Result<Value> {
        let Some(state) = self.state.as_mut() else {
            return Err(rejected(format!(
                "module is off, so {op:?} was not applied"
            )));
        };
        drain_async_completions(&state.jobs, &state.bind, &state.history);
        match op {
            "status" => {
                validate_args_object(op, args, &[])?;
                let pending_jobs = state
                    .jobs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .jobs
                    .len();
                let running_jobs = state
                    .bind
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .running_count();
                let pending_alarms = state
                    .alarms
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .alarms
                    .len();
                let events = state
                    .history
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .events
                    .len();
                let (battery_source, connectivity_source, conn, constraints) =
                    evaluate_host_constraints(host);
                Ok(json!({
                    "module": MODULE_ID,
                    "profile": self.profile.as_str(),
                    "attached": true,
                    "pending_jobs": pending_jobs,
                    "running_jobs": running_jobs,
                    "pending_alarms": pending_alarms,
                    "events": events,
                    "can_schedule_exact_alarms": true,
                    "auto_run": false,
                    "battery_source": battery_source,
                    "connectivity_source": connectivity_source,
                    "connectivity": {
                        "source": connectivity_source,
                        "connected": conn.connected,
                        "offline": conn.offline,
                        "internet": conn.internet,
                        "validated": conn.validated,
                        "not_metered": conn.not_metered,
                        "not_roaming": conn.not_roaming,
                    },
                    "constraints": constraints,
                }))
            }
            "list" => {
                validate_args_object(op, args, &["package", "kind"])?;
                let package = optional_str(args, "package")?;
                let kind = optional_str(args, "kind")?.unwrap_or("all");
                if !matches!(kind, "all" | "jobs" | "alarms") {
                    return Err(rejected(format!(
                        "`kind` must be one of \"all\", \"jobs\", \"alarms\", got {kind:?}"
                    )));
                }
                let conn = host.connectivity_snapshot();
                let battery = read_battery_snapshot(host);
                let now_ms = crate::intents::now_ms();
                let jobs = if matches!(kind, "all" | "jobs") {
                    let guard = state.jobs.lock().unwrap_or_else(PoisonError::into_inner);
                    let bind_guard = state.bind.lock().unwrap_or_else(PoisonError::into_inner);
                    guard
                        .jobs
                        .iter()
                        .filter(|j| package.is_none_or(|p| j.package == p))
                        .map(|j| {
                            let running = bind_guard.is_job_running(
                                j.uid,
                                j.namespace.as_deref(),
                                j.id(),
                            );
                            job_to_json(j, running, conn, battery.as_ref(), now_ms)
                        })
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                let alarms = if matches!(kind, "all" | "alarms") {
                    let clock_offset = host.guest_clock_offset_ms().load(Ordering::Relaxed);
                    let guard = state.alarms.lock().unwrap_or_else(PoisonError::into_inner);
                    guard
                        .alarms
                        .iter()
                        .filter(|a| package.is_none_or(|p| a.package == p))
                        .map(|a| alarm_to_json(a, clock_offset))
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                Ok(json!({
                    "package": package,
                    "kind": kind,
                    "jobs": jobs,
                    "alarms": alarms,
                }))
            }
            "run" => {
                validate_args_object(
                    op,
                    args,
                    &["job_id", "namespace", "package", "timeout_ms", "force"],
                )?;
                let job_id = required_i32(args, "job_id")?;
                let namespace = namespace_filter(args)?;
                let package = optional_str(args, "package")?;
                let force = parse_force_arg(args)?;
                let timeout_ms = optional_u64(args, "timeout_ms")?
                    .unwrap_or(crate::job_bind::DEFAULT_START_TIMEOUT_MS)
                    .clamp(1, crate::job_bind::MAX_EXEC_TIMEOUT_MS);
                let record = {
                    let guard = state.jobs.lock().unwrap_or_else(PoisonError::into_inner);
                    let matches: Vec<&JobRecord> = guard
                        .jobs
                        .iter()
                        .filter(|j| j.id() == job_id)
                        .filter(|j| namespace.is_none_or(|ns| j.namespace.as_deref() == ns))
                        .filter(|j| package.is_none_or(|p| j.package == p))
                        .collect();
                    match matches.len() {
                        0 => return Err(rejected(format!("no pending job matches job_id={job_id}"))),
                        1 => matches[0].clone(),
                        _ => {
                            return Err(rejected(format!(
                                "job_id={job_id} is ambiguous across packages or namespaces; pass `package` or `namespace`"
                            )));
                        }
                    }
                };
                let conn = host.connectivity_snapshot();
                let battery = read_battery_snapshot(host);
                let now_ms = crate::intents::now_ms();
                let eval = evaluate_job_constraints(
                    conn,
                    battery.as_ref(),
                    &record,
                    now_ms,
                    &force,
                );
                if !eval.unforced_unsatisfied.is_empty() || !eval.unforced_unknown.is_empty() {
                    let mut parts = Vec::new();
                    if !eval.unforced_unsatisfied.is_empty() {
                        parts.push(format!("unsatisfied={:?}", eval.unforced_unsatisfied));
                    }
                    if !eval.unforced_unknown.is_empty() {
                        parts.push(format!("unknown={:?}", eval.unforced_unknown));
                    }
                    return Err(ServiceError::ConstraintUnsatisfied {
                        detail: format!(
                            "job {} ({}/{}) has unmet constraints: {}",
                            job_id,
                            record.facts.service_package,
                            record.facts.service_class,
                            parts.join(", ")
                        ),
                        unsatisfied: eval.unforced_unsatisfied,
                        unknown: eval.unforced_unknown,
                    });
                }
                let (exec_id, _waiter) = crate::job_bind::plan_run_with_constraints(
                    host,
                    &state.bind,
                    &record,
                    eval.context,
                )?;
                Ok(json!({
                    "_pending_exec_id": exec_id,
                    "_kind": "run",
                    "_wait_timeout_ms": timeout_ms,
                }))
            }
            "stop" => {
                validate_args_object(
                    op,
                    args,
                    &["job_id", "namespace", "package", "reason", "timeout_ms"],
                )?;
                let job_id = required_i32(args, "job_id")?;
                let namespace = namespace_filter(args)?;
                let package = optional_str(args, "package")?;
                let reason = optional_str(args, "reason")?;
                let timeout_ms = optional_u64(args, "timeout_ms")?
                    .unwrap_or(crate::job_bind::DEFAULT_STOP_TIMEOUT_MS)
                    .clamp(1, crate::job_bind::MAX_EXEC_TIMEOUT_MS);
                let (exec_id, _waiter) = crate::job_bind::plan_stop(
                    host,
                    &state.bind,
                    job_id,
                    namespace,
                    package,
                    reason,
                )?;
                Ok(json!({
                    "_pending_exec_id": exec_id,
                    "_kind": "stop",
                    "_wait_timeout_ms": timeout_ms,
                }))
            }
            "fire" => {
                validate_args_object(op, args, &["alarm_id", "package", "tag"])?;
                let alarm_id = optional_u64(args, "alarm_id")?;
                let package = optional_str(args, "package")?;
                let tag = optional_str(args, "tag")?;
                let target = {
                    let guard = state.alarms.lock().unwrap_or_else(PoisonError::into_inner);
                    let matches: Vec<&AlarmRecord> = guard
                        .alarms
                        .iter()
                        .filter(|a| alarm_id.is_none_or(|id| a.seq == id))
                        .filter(|a| package.is_none_or(|p| a.package == p))
                        .filter(|a| tag.is_none_or(|t| a.listener_tag.as_deref() == Some(t)))
                        .collect();
                    match matches.len() {
                        0 => {
                            return Err(rejected(
                                "no pending alarm matches fire filter; check `list`",
                            ))
                        }
                        1 => matches[0].clone(),
                        n => {
                            return Err(rejected(format!(
                                "{n} pending alarms match fire filter; specify `alarm_id`"
                            )))
                        }
                    }
                };
                let now_ms = clock_now_ms(
                    target.kind,
                    host.guest_clock_offset_ms().load(Ordering::Relaxed),
                );
                let early_by_ms = target.trigger_at_ms.saturating_sub(now_ms).max(0);
                let due = now_ms >= target.trigger_at_ms;
                let early = early_by_ms > 0;
                let repeating = target.interval_ms > 0;
                let next_trigger_at_ms = if repeating {
                    Some(
                        next_repeating_trigger_ms(target.trigger_at_ms, target.interval_ms, now_ms)
                            .ok_or_else(|| {
                                rejected(format!(
                                    "repeating alarm {} cannot re-arm: trigger_at_ms {} plus interval_ms {} is not representable, so it was not fired",
                                    target.seq, target.trigger_at_ms, target.interval_ms
                                ))
                            })?,
                    )
                } else {
                    None
                };
                let alarm_type = alarm_type_name(target.kind);
                if let Some(sender) = target.sender {
                    let atms = host.atms().ok_or_else(|| {
                        rejected("no PendingIntent sender delivery is published on this host")
                    })?;
                    let mut system_extras = std::collections::BTreeMap::new();
                    system_extras.insert(EXTRA_ALARM_COUNT.to_string(), crate::ams::Extra::Int(1));
                    let (sender_kind, evidence) = {
                        let mut guard = atms.lock().unwrap_or_else(PoisonError::into_inner);
                        let sender_kind = guard
                            .ams
                            .intent_senders
                            .record(sender.0)
                            .map(|record| record.kind);
                        let evidence = guard.ams.send_pending_intent_with_system_extras(
                            sender.0,
                            0,
                            crate::pending_intent::FillIn::None,
                            &system_extras,
                        )?;
                        (sender_kind, evidence)
                    };
                    let matched_receivers = match (sender_kind, &evidence.outcome) {
                        (Some(TYPE_BROADCAST), Ok(count)) => Some(*count),
                        _ => None,
                    };
                    let delivered = match matched_receivers {
                        Some(count) => count > 0,
                        None => evidence.outcome.is_ok(),
                    };
                    let via = if target.alarm_clock.is_some() {
                        "alarm_clock"
                    } else {
                        "pending_intent"
                    };
                    let clock_changed = {
                        let mut guard = state.alarms.lock().unwrap_or_else(PoisonError::into_inner);
                        if let Some(next_trigger) = next_trigger_at_ms {
                            if let Some(entry) =
                                guard.alarms.iter_mut().find(|a| a.seq == target.seq)
                            {
                                entry.trigger_at_ms = next_trigger;
                                if let Some(clock) = &mut entry.alarm_clock {
                                    clock.trigger_at_ms = next_trigger;
                                }
                            }
                        } else {
                            guard.remove_by_seq(target.seq);
                        }
                        guard.take_clock_change()
                    };
                    if clock_changed {
                        let _ = host.broadcast_intent(&next_alarm_clock_intent());
                    }
                    {
                        let mut hist = state.history.lock().unwrap_or_else(PoisonError::into_inner);
                        let seq = hist.next_seq();
                        hist.push(JobEvent::AlarmFired {
                            seq,
                            alarm_id: target.seq,
                            package: bounded_event_string(&target.package),
                            alarm_type,
                            via,
                            early_by_ms,
                            due,
                            repeating,
                            delivered,
                            completion: None,
                        });
                    }
                    let mut out = json!({
                        "delivered": delivered,
                        "matched_receivers": matched_receivers,
                        "via": via,
                        "alarm_id": target.seq,
                        "package": target.package,
                        "type": alarm_type,
                        "trigger_at_ms": target.trigger_at_ms,
                        "early_by_ms": early_by_ms,
                        "due": due,
                        "early": early,
                        "repeating": repeating,
                        "next_trigger_at_ms": next_trigger_at_ms,
                        "fill_in_ignored": evidence.fill_in_ignored,
                        "intent": {
                            "action": evidence.intent.action,
                            "component": evidence.intent.component.as_ref().map(|(p, c)| format!("{p}/{c}")),
                        },
                    });
                    if let Err(err) = &evidence.outcome {
                        if let Some(map) = out.as_object_mut() {
                            map.insert("delivery_error".into(), json!(err));
                        }
                    }
                    Ok(out)
                } else if let Some(listener) = target.listener {
                    state
                        .pending_completions
                        .retain(|(_, comp)| !comp.is_completed() && !comp.is_detached());
                    let completion = Arc::new(AlarmCompletion::new(target.seq, listener));
                    let node = if host.retain_binder(listener) > 0 {
                        AlarmCompleteListenerNode::with_retained_listener(
                            Arc::clone(&completion),
                            listener,
                        )
                    } else {
                        AlarmCompleteListenerNode::new(Arc::clone(&completion))
                    };
                    let complete_binder = host.register_dynamic(
                        ALARM_COMPLETE_LISTENER_DESCRIPTOR,
                        Box::new(node),
                    );
                    let delivery = match build_do_alarm_delivery(listener, complete_binder) {
                        Ok(delivery) => delivery,
                        Err(err) => {
                            host.drop_dynamic_node(complete_binder);
                            return Err(err);
                        }
                    };
                    let clock_changed = {
                        let mut guard = state.alarms.lock().unwrap_or_else(PoisonError::into_inner);
                        if let Some(next_trigger) = next_trigger_at_ms {
                            if let Some(entry) =
                                guard.alarms.iter_mut().find(|a| a.seq == target.seq)
                            {
                                entry.trigger_at_ms = next_trigger;
                                if let Some(clock) = &mut entry.alarm_clock {
                                    clock.trigger_at_ms = next_trigger;
                                }
                            }
                        } else {
                            guard.remove_by_seq(target.seq);
                        }
                        guard.take_clock_change()
                    };
                    host.watch_alarm_delivery(complete_binder, Arc::clone(&completion));
                    host.queue_delivery(delivery);
                    host.drain_alarm_released_refs();
                    if clock_changed {
                        let _ = host.broadcast_intent(&next_alarm_clock_intent());
                    }
                    state
                        .pending_completions
                        .push((complete_binder, Arc::clone(&completion)));
                    host.set_pending_alarm_completion(Some(Arc::clone(&completion)));
                    {
                        let mut hist = state.history.lock().unwrap_or_else(PoisonError::into_inner);
                        let seq = hist.next_seq();
                        hist.push(JobEvent::AlarmFired {
                            seq,
                            alarm_id: target.seq,
                            package: bounded_event_string(&target.package),
                            alarm_type,
                            via: "listener",
                            early_by_ms,
                            due,
                            repeating,
                            delivered: false,
                            completion: Some(Arc::clone(&completion)),
                        });
                    }
                    let snapshot = completion.delivery_snapshot();
                    Ok(json!({
                        "queued": true,
                        "delivered": snapshot.delivered,
                        "dropped": snapshot.dropped,
                        "via": "listener",
                        "completed": snapshot.completed,
                        "alarm_id": target.seq,
                        "package": target.package,
                        "type": alarm_type,
                        "tag": target.listener_tag,
                        "trigger_at_ms": target.trigger_at_ms,
                        "early_by_ms": early_by_ms,
                        "due": due,
                        "early": early,
                        "repeating": repeating,
                        "next_trigger_at_ms": next_trigger_at_ms,
                    }))
                } else {
                    Err(rejected(
                        "alarm has neither PendingIntent sender nor listener binder",
                    ))
                }
            }
            "cancel_all" => {
                validate_args_object(op, args, &["package"])?;
                let package = optional_str(args, "package")?.map(str::to_string);
                let jobs_cancelled = state
                    .jobs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .cancel_matching_package(package.as_deref());
                let (alarms_cancelled, clock_changed) = {
                    let mut guard = state.alarms.lock().unwrap_or_else(PoisonError::into_inner);
                    let removed = guard.remove_matching_package(package.as_deref());
                    let clock_changed = removed > 0 && guard.take_clock_change();
                    (removed, clock_changed)
                };
                host.drain_alarm_released_refs();
                if clock_changed {
                    let _ = host.broadcast_intent(&next_alarm_clock_intent());
                }
                {
                    let mut hist = state.history.lock().unwrap_or_else(PoisonError::into_inner);
                    let seq = hist.next_seq();
                    hist.push(JobEvent::CancelledAll {
                        seq,
                        package: package.as_deref().map(bounded_event_string),
                        jobs_cancelled,
                        alarms_cancelled,
                    });
                }
                Ok(json!({
                    "package": package,
                    "jobs_cancelled": jobs_cancelled,
                    "alarms_cancelled": alarms_cancelled,
                }))
            }
            "events" => {
                validate_args_object(op, args, &["limit"])?;
                let limit = optional_usize(args, "limit")?;
                let hist = state.history.lock().unwrap_or_else(PoisonError::into_inner);
                let total = hist.events.len();
                let start = limit.map_or(0, |n| total.saturating_sub(n));
                let events: Vec<Value> = hist
                    .events
                    .iter()
                    .skip(start)
                    .map(JobEvent::to_json)
                    .collect();
                Ok(json!({
                    "total": total,
                    "dropped": hist.dropped_events,
                    "max_retained": MAX_RETAINED_EVENTS,
                    "events": events,
                }))
            }
            "reset" => {
                validate_args_object(op, args, &[])?;
                let mut hist = state.history.lock().unwrap_or_else(PoisonError::into_inner);
                let cleared_events = hist.events.len();
                hist.events.clear();
                hist.dropped_events = 0;
                Ok(json!({
                    "reset": true,
                    "cleared_events": cleared_events,
                }))
            }
            other => Err(rejected(format!(
                "unknown control op {other:?}; supported: {}",
                CONTROL_OPS
                    .iter()
                    .map(|c| c.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile.is_attached() {
            if let Some(state) = &self.state {
                let pending_jobs = state
                    .jobs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .jobs
                    .len();
                let pending_alarms = state
                    .alarms
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .alarms
                    .len();
                let events = state
                    .history
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .events
                    .len();
                let running_jobs = state
                    .bind
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .running_count();
                report.reason = Some(format!(
                    "scripted jobscheduler/alarm controls (auto_run=false, can_schedule_exact_alarms=true): {pending_jobs} pending job(s), {running_jobs} running job(s), {pending_alarms} pending alarm(s), {events} event(s)"
                ));
                report.details = Some(json!({
                    "pending_jobs": pending_jobs,
                    "running_jobs": running_jobs,
                    "pending_alarms": pending_alarms,
                    "events": events,
                    "can_schedule_exact_alarms": true,
                    "auto_run": false,
                }));
            }
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alarm_manager::{ACTION_NEXT_ALARM_CLOCK_CHANGED, MIN_INTERVAL_MS};
    use crate::ams::IntentFacts;
    use crate::connectivity::{CAP_NOT_CONGESTED, TRANSPORT_WIFI};
    use crate::job_info::JobInfoFacts;
    use crate::module::ModuleRegistry;
    use crate::pending_intent::{FLAG_IMMUTABLE, FLAG_MUTABLE};
    use crate::value::Parcelable;
    use raydo_parcel::{BinderId, Parcel};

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

    fn installed_host_and_registry() -> (ServiceHost, ModuleRegistry, String, i32) {
        let mut host = ServiceHost::new();
        let mut registry = ModuleRegistry::standard();
        registry
            .attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
            .expect("core attaches");
        let pms = host.pms_state().expect("pms state");
        let (pkg, uid) = {
            let guard = pms.lock().unwrap();
            (
                guard.primary().package.package_name.clone(),
                guard.primary().app.uid,
            )
        };
        (host, registry, pkg, uid)
    }

    fn make_broadcast_sender(
        host: &mut ServiceHost,
        pkg: &str,
        code: i32,
        flags: i32,
        action: &str,
    ) -> BinderId {
        let am_binder = host.check_service("activity").unwrap().unwrap();
        let get_method =
            raydo_aidl::lookup_by_name("android.app.IActivityManager", "getIntentSender").unwrap();
        let intent = IntentFacts {
            package: Some(pkg.to_string()),
            ..IntentFacts::action(action)
        }
        .to_parcelable();
        let args = vec![
            crate::value::Value::Int(TYPE_BROADCAST),
            crate::value::Value::Str(Some(pkg.to_string())),
            crate::value::Value::Binder(None),
            crate::value::Value::Str(None),
            crate::value::Value::Int(code),
            crate::value::Value::List(Some(vec![crate::value::Value::Parcelable(intent)])),
            crate::value::Value::StringArray(None),
            crate::value::Value::Int(flags),
            crate::value::Value::Bundle(None),
            crate::value::Value::Int(0),
        ];
        let mut data =
            crate::codec::build_request("android.app.IActivityManager", get_method, &args).unwrap();
        data.set_data_position(0);
        let mut reply = Parcel::new();
        host.transact(am_binder, get_method.code, &mut data, &mut reply, 0)
            .unwrap();
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().unwrap(), 0);
        reply.read_strong_binder().unwrap().unwrap()
    }

    fn transact_set_alarm(
        host: &mut ServiceHost,
        pkg: &str,
        kind: i32,
        trigger: i64,
        interval: i64,
        sender: Option<BinderId>,
        listener: Option<BinderId>,
        tag: Option<&str>,
        clock_trigger: Option<i64>,
    ) {
        let alarm_binder = host.check_service("alarm").unwrap().unwrap();
        let set_method = raydo_aidl::lookup_by_name("android.app.IAlarmManager", "set").unwrap();
        let sender_val = match sender {
            Some(id) => crate::value::Value::TypedObject(Parcelable::ordered(
                "android.app.PendingIntent",
                vec![crate::value::Value::Binder(Some(id))],
            )),
            None => crate::value::Value::TypedObject(Parcelable::Null),
        };
        let clock_val = match clock_trigger {
            Some(t) => crate::value::Value::TypedObject(Parcelable::ordered(
                crate::alarm_manager::ALARM_CLOCK_INFO_CLASS,
                vec![
                    crate::value::Value::Long(t),
                    crate::value::Value::NamedParcelable(Parcelable::Null),
                ],
            )),
            None => crate::value::Value::TypedObject(Parcelable::Null),
        };
        let args = vec![
            crate::value::Value::Str(Some(pkg.to_string())),
            crate::value::Value::Int(kind),
            crate::value::Value::Long(trigger),
            crate::value::Value::Long(0),
            crate::value::Value::Long(interval),
            crate::value::Value::Int(0),
            sender_val,
            crate::value::Value::Binder(listener),
            crate::value::Value::Str(tag.map(str::to_string)),
            crate::value::Value::TypedObject(Parcelable::Null),
            clock_val,
        ];
        let mut data =
            crate::codec::build_request("android.app.IAlarmManager", set_method, &args).unwrap();
        data.set_data_position(0);
        let mut reply = Parcel::new();
        host.transact(alarm_binder, set_method.code, &mut data, &mut reply, 0)
            .unwrap();
    }

    fn register_dynamic_receiver(
        host: &mut ServiceHost,
        pkg: &str,
        action: &str,
        tag: u64,
    ) -> BinderId {
        let receiver = BinderId(crate::host::GUEST_BINDER_TAG | tag);
        host.ensure("android.app.IActivityManager")
            .unwrap()
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<crate::atms::AtmsService>())
            .unwrap()
            .register_receiver(receiver.0, pkg, vec![action.to_string()], Vec::new(), 0);
        receiver
    }

    #[test]
    fn manifest_is_valid_and_declares_takeover() {
        manifest_ref().validate().expect("valid manifest");
        assert_eq!(manifest_ref().id, "system.jobs");
        assert_eq!(manifest_ref().replaces, &["jobscheduler", "alarm"]);
        assert_eq!(manifest_ref().attach, AttachMode::Hot);
        assert_eq!(manifest_ref().profiles, &[Profile::Scripted]);
    }

    #[test]
    fn off_rejects_control_ops_and_preserves_core_behaviour() {
        let (mut host, mut registry, _pkg, _uid) = installed_host_and_registry();
        assert_eq!(registry.profile(MODULE_ID), Some(Profile::Off));
        for op in ["status", "list", "fire", "cancel_all", "events", "reset"] {
            let err = registry
                .control(&mut host, MODULE_ID, op, &json!({}))
                .expect_err("off module must reject control ops");
            assert!(
                matches!(
                    err,
                    ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        ..
                    }
                ),
                "unexpected error for {op}: {err:?}"
            );
        }
    }

    #[test]
    fn hot_attach_shares_core_state_and_detach_cleans_history_while_keeping_core_functional() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);

        host.job_state().unwrap().lock().unwrap().schedule(
            JobRecord {
                namespace: None,
                uid,
                package: pkg.clone(),
                facts: JobInfoFacts {
                    id: 41,
                    service_package: pkg.clone(),
                    service_class: format!("{pkg}.ProbeJobService"),
                    constraint_flags: CONSTRAINT_CHARGING,
                    has_network_request: true,
                    min_latency_ms: 60_000,
                    initial_backoff_ms: 10_000,
                    backoff_policy: 0,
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
        let sender = make_broadcast_sender(&mut host, &pkg, 1, FLAG_IMMUTABLE, "dev.raydo.PRE");
        transact_set_alarm(
            &mut host,
            &pkg,
            RTC_WAKEUP,
            i64::try_from(crate::intents::now_ms()).unwrap() + 100_000,
            0,
            Some(sender),
            None,
            None,
            None,
        );

        registry
            .attach_live(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("hot attach succeeds");

        let status = registry
            .control(&mut host, MODULE_ID, "status", &json!({}))
            .expect("status");
        assert_eq!(status["profile"], "scripted");
        assert_eq!(status["pending_jobs"], 1);
        assert_eq!(status["pending_alarms"], 1);
        assert_eq!(status["can_schedule_exact_alarms"], true);
        assert_eq!(status["auto_run"], false);

        let listed = registry
            .control(&mut host, MODULE_ID, "list", &json!({}))
            .expect("list");
        assert_eq!(listed["jobs"].as_array().unwrap().len(), 1);
        assert_eq!(listed["jobs"][0]["id"], 41);
        assert_eq!(listed["jobs"][0]["constraints"]["charging"], true);
        assert_eq!(listed["jobs"][0]["constraints"]["network_required"], true);
        assert_eq!(listed["jobs"][0]["backoff_policy"], "linear");
        assert_eq!(listed["alarms"].as_array().unwrap().len(), 1);
        assert_eq!(listed["alarms"][0]["kind"], "pending_intent");
        assert_eq!(listed["alarms"][0]["type"], "RTC_WAKEUP");

        registry
            .control(&mut host, MODULE_ID, "fire", &json!({ "package": pkg }))
            .expect("fire pre-attach alarm");
        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .expect("events");
        assert_eq!(events["total"], 1);

        registry
            .detach_live(&mut host, MODULE_ID)
            .expect("hot detach succeeds");
        assert_eq!(registry.profile(MODULE_ID), Some(Profile::Off));
        assert_eq!(host.job_state().unwrap().lock().unwrap().jobs.len(), 1);
        assert!(host
            .alarm_state()
            .unwrap()
            .lock()
            .unwrap()
            .alarms
            .is_empty());

        let js_binder = host.check_service("jobscheduler").unwrap().unwrap();
        let reason_method =
            raydo_aidl::lookup_by_name(JOB_DESCRIPTOR, "getPendingJobReason").unwrap();
        let mut data = crate::codec::build_request(
            JOB_DESCRIPTOR,
            reason_method,
            &[crate::value::Value::Str(None), crate::value::Value::Int(41)],
        )
        .unwrap();
        data.set_data_position(0);
        let mut reply = Parcel::new();
        host.transact(js_binder, reason_method.code, &mut data, &mut reply, 0)
            .expect("core jobscheduler remains functional after detach");
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 0);

        registry
            .attach_live(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("re-attach succeeds");
        let events_after = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .expect("events after re-attach");
        assert_eq!(events_after["total"], 0);
    }

    #[test]
    fn fire_oneshot_repeating_and_alarm_clock_with_early_by_ms_and_extra_alarm_count() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");

        let recv_alarm = register_dynamic_receiver(&mut host, &pkg, "dev.raydo.ALARM_FIRE", 0x88);
        let _recv_clock =
            register_dynamic_receiver(&mut host, &pkg, ACTION_NEXT_ALARM_CLOCK_CHANGED, 0x89);

        let mutable_sender =
            make_broadcast_sender(&mut host, &pkg, 10, FLAG_MUTABLE, "dev.raydo.ALARM_FIRE");
        let clock_sender =
            make_broadcast_sender(&mut host, &pkg, 11, FLAG_IMMUTABLE, "dev.raydo.ALARM_FIRE");
        let now = i64::try_from(crate::intents::now_ms()).unwrap();
        let trigger_repeat = now + 300_000;
        let trigger_clock = now + 600_000;

        transact_set_alarm(
            &mut host,
            &pkg,
            RTC_WAKEUP,
            trigger_repeat,
            MIN_INTERVAL_MS,
            Some(mutable_sender),
            None,
            None,
            None,
        );
        transact_set_alarm(
            &mut host,
            &pkg,
            RTC_WAKEUP,
            trigger_clock,
            0,
            Some(clock_sender),
            None,
            None,
            Some(trigger_clock),
        );
        let _ = host.take_deliveries();

        let listed = registry
            .control(&mut host, MODULE_ID, "list", &json!({ "kind": "alarms" }))
            .expect("list alarms");
        let alarms = listed["alarms"].as_array().unwrap();
        assert_eq!(alarms.len(), 2);
        let repeat_id = alarms[0]["alarm_id"].as_u64().unwrap();
        let clock_id = alarms[1]["alarm_id"].as_u64().unwrap();
        assert_eq!(alarms[0]["is_alarm_clock"], false);
        assert_eq!(alarms[1]["is_alarm_clock"], true);

        let fired_repeat = registry
            .control(
                &mut host,
                MODULE_ID,
                "fire",
                &json!({ "alarm_id": repeat_id }),
            )
            .expect("fire repeating");
        assert_eq!(fired_repeat["delivered"], true);
        assert_eq!(fired_repeat["via"], "pending_intent");
        assert_eq!(fired_repeat["repeating"], true);
        assert_eq!(fired_repeat["early"], true);
        assert!(fired_repeat["early_by_ms"].as_i64().unwrap() > 0);
        assert_eq!(
            fired_repeat["next_trigger_at_ms"].as_i64().unwrap(),
            trigger_repeat + MIN_INTERVAL_MS
        );
        assert_eq!(fired_repeat["fill_in_ignored"], false);

        let atms = host.atms().unwrap();
        {
            let guard = atms.lock().unwrap();
            let rec = guard
                .ams
                .intent_senders
                .record_cloned(mutable_sender.0)
                .unwrap();
            let send = rec.sends.last().unwrap();
            assert_eq!(
                send.intent.extras.get(EXTRA_ALARM_COUNT),
                Some(&crate::ams::Extra::Int(1))
            );
        }
        let deliveries = host.take_deliveries();
        assert!(deliveries.iter().any(|d| d.target == recv_alarm));

        let fired_clock = registry
            .control(
                &mut host,
                MODULE_ID,
                "fire",
                &json!({ "alarm_id": clock_id }),
            )
            .expect("fire alarm clock");
        assert_eq!(fired_clock["delivered"], true);
        assert_eq!(fired_clock["via"], "alarm_clock");
        assert_eq!(fired_clock["repeating"], false);
        assert!(fired_clock["next_trigger_at_ms"].is_null());
        assert_eq!(fired_clock["fill_in_ignored"], false);
        {
            let guard = atms.lock().unwrap();
            let rec = guard
                .ams
                .intent_senders
                .record_cloned(clock_sender.0)
                .unwrap();
            let send = rec.sends.last().unwrap();
            assert_eq!(
                send.intent.extras.get(EXTRA_ALARM_COUNT),
                Some(&crate::ams::Extra::Int(1))
            );
        }
        assert!(host
            .alarm_state()
            .unwrap()
            .lock()
            .unwrap()
            .next_alarm_clock()
            .is_none());
        let clock_deliveries = host.take_deliveries();
        assert!(
            clock_deliveries.len() >= 2,
            "expected alarm broadcast and ACTION_NEXT_ALARM_CLOCK_CHANGED, got {}",
            clock_deliveries.len()
        );

        let elapsed_now = clock_now_ms(ELAPSED_REALTIME, 0);
        let past_sender =
            make_broadcast_sender(&mut host, &pkg, 12, FLAG_IMMUTABLE, "dev.raydo.ALARM_FIRE");
        transact_set_alarm(
            &mut host,
            &pkg,
            ELAPSED_REALTIME,
            (elapsed_now - 5_000).max(0),
            0,
            Some(past_sender),
            None,
            None,
            None,
        );
        let alarms_now = registry
            .control(&mut host, MODULE_ID, "list", &json!({ "kind": "alarms" }))
            .unwrap();
        let past_id = alarms_now["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["type"] == "ELAPSED_REALTIME")
            .unwrap()["alarm_id"]
            .as_u64()
            .unwrap();
        let fired_past = registry
            .control(
                &mut host,
                MODULE_ID,
                "fire",
                &json!({ "alarm_id": past_id }),
            )
            .unwrap();
        assert_eq!(fired_past["early_by_ms"], 0);
        assert_eq!(fired_past["due"], true);
        assert_eq!(fired_past["early"], false);
    }

    #[test]
    fn fire_rejects_missing_and_ambiguous_filters() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");

        let missing = registry
            .control(&mut host, MODULE_ID, "fire", &json!({ "alarm_id": 999 }))
            .expect_err("missing alarm must fail");
        assert!(matches!(missing, ServiceError::ModuleRejected { .. }));

        let s1 = make_broadcast_sender(&mut host, &pkg, 21, FLAG_IMMUTABLE, "dev.raydo.A1");
        let s2 = make_broadcast_sender(&mut host, &pkg, 22, FLAG_IMMUTABLE, "dev.raydo.A2");
        let now = i64::try_from(crate::intents::now_ms()).unwrap();
        transact_set_alarm(
            &mut host,
            &pkg,
            RTC_WAKEUP,
            now + 10_000,
            0,
            Some(s1),
            None,
            None,
            None,
        );
        transact_set_alarm(
            &mut host,
            &pkg,
            RTC_WAKEUP,
            now + 20_000,
            0,
            Some(s2),
            None,
            None,
            None,
        );

        let ambiguous = registry
            .control(&mut host, MODULE_ID, "fire", &json!({ "package": pkg }))
            .expect_err("ambiguous alarm must fail");
        assert!(matches!(ambiguous, ServiceError::ModuleRejected { .. }));
    }

    /// `system.time` moves the app's wall clock: an RTC alarm is due by that
    /// clock, an elapsed-realtime alarm is not affected.
    #[test]
    fn rtc_alarms_are_due_by_the_shifted_guest_clock() {
        const HOUR: i64 = 3_600_000;
        let (mut host, mut registry, pkg, _uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(_uid as u32);
        registry
            .attach_live(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");
        let trigger = i64::try_from(crate::intents::now_ms()).unwrap() + HOUR;
        let rtc = make_broadcast_sender(&mut host, &pkg, 21, FLAG_IMMUTABLE, "dev.raydo.RTC");
        transact_set_alarm(
            &mut host, &pkg, RTC_WAKEUP, trigger, HOUR, Some(rtc), None, None, None,
        );
        let elapsed = make_broadcast_sender(&mut host, &pkg, 22, FLAG_IMMUTABLE, "dev.raydo.EL");
        let elapsed_trigger = clock_now_ms(ELAPSED_REALTIME, 0) + HOUR;
        transact_set_alarm(
            &mut host, &pkg, ELAPSED_REALTIME, elapsed_trigger, 0, Some(elapsed), None, None, None,
        );
        let mut due = |host: &mut ServiceHost| {
            let list = registry
                .control(host, MODULE_ID, "list", &json!({ "kind": "alarms" }))
                .unwrap();
            let due = |kind: &str| {
                let alarms = list["alarms"].as_array().unwrap();
                let alarm = alarms.iter().find(|a| a["type"] == kind).unwrap();
                (alarm["due"].as_bool().unwrap(), alarm["alarm_id"].clone())
            };
            (due("RTC_WAKEUP"), due("ELAPSED_REALTIME"))
        };
        let ((rtc_due, rtc_id), (elapsed_due, _)) = due(&mut host);
        assert!(!rtc_due && !elapsed_due);

        host.guest_clock_offset_ms()
            .store(2 * HOUR + HOUR / 2, Ordering::Relaxed);
        let ((rtc_due, _), (elapsed_due, _)) = due(&mut host);
        assert!(rtc_due, "due by the app's clock");
        assert!(!elapsed_due, "monotonic clocks are not shifted");

        let fired = registry
            .control(&mut host, MODULE_ID, "fire", &json!({ "alarm_id": rtc_id }))
            .expect("fire");
        assert_eq!(fired["due"], true);
        assert_eq!(fired["early_by_ms"], 0);
        assert_eq!(
            fired["next_trigger_at_ms"],
            trigger + 2 * HOUR,
            "the repeating alarm re-arms after the app's now, not the Host's"
        );
    }

    #[test]
    fn fire_listener_alarm_dispatches_do_alarm_handles_completion_and_cleans_up_node() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach_live(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");

        let listener = BinderId(crate::host::GUEST_BINDER_TAG | 0x99);
        let trigger = clock_now_ms(ELAPSED_REALTIME, 0) + 60_000;
        transact_set_alarm(
            &mut host,
            &pkg,
            ELAPSED_REALTIME,
            trigger,
            0,
            None,
            Some(listener),
            Some("listener-e"),
            None,
        );
        assert_eq!(host.held_refs(listener), 1);
        let dynamic_before = host.dynamic_objects();

        let fired = registry
            .control(
                &mut host,
                MODULE_ID,
                "fire",
                &json!({ "tag": "listener-e" }),
            )
            .expect("fire listener alarm");
        assert_eq!(fired["queued"], true);
        assert_eq!(fired["delivered"], false);
        assert_eq!(fired["dropped"], false);
        assert_eq!(fired["via"], "listener");
        assert_eq!(fired["completed"], false);
        assert_eq!(fired["tag"], "listener-e");
        assert_eq!(fired["type"], "ELAPSED_REALTIME");
        assert_eq!(fired["early"], true);
        assert!(fired["early_by_ms"].as_i64().unwrap() > 0);
        assert_eq!(fired["repeating"], false);
        assert!(fired["next_trigger_at_ms"].is_null());

        assert!(host.alarm_state().unwrap().lock().unwrap().alarms.is_empty());
        assert_eq!(host.held_refs(listener), 1);
        assert!(!host.take_released_binders().contains(&listener));
        assert_eq!(host.dynamic_objects(), dynamic_before + 1);

        let deliveries = host.take_deliveries();
        let do_alarm = deliveries
            .iter()
            .find(|d| d.target == listener)
            .expect("doAlarm delivery targeting listener");
        assert_eq!(
            do_alarm.interface,
            crate::alarm_manager::ALARM_LISTENER_DESCRIPTOR
        );
        assert_eq!(do_alarm.code, crate::alarm_manager::ALARM_LISTENER_DO_ALARM);
        assert_eq!(do_alarm.method, "doAlarm");

        let mut parcel = do_alarm.data.clone();
        parcel.set_data_position(0);
        parcel
            .enforce_interface(crate::alarm_manager::ALARM_LISTENER_DESCRIPTOR)
            .expect("interface token");
        let complete_binder = parcel
            .read_strong_binder()
            .expect("read strong binder")
            .expect("non-null IAlarmCompleteListener");
        assert_eq!(parcel.data_avail(), 0);
        assert_eq!(
            host.descriptor_of(complete_binder),
            Some(crate::alarm_manager::ALARM_COMPLETE_LISTENER_DESCRIPTOR)
        );

        let completion = host
            .take_pending_alarm_completion()
            .expect("pending completion handle");
        assert!(!completion.is_completed());
        assert!(!completion.is_delivered());

        let queued = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .expect("events");
        assert_eq!(queued["events"][0]["queued"], true);
        assert_eq!(queued["events"][0]["delivered"], false);

        host.report_delivery_outcome(do_alarm, Ok(()));
        assert!(completion.is_delivered());
        assert!(!completion.is_dropped());
        let written = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .expect("events");
        assert_eq!(written["events"][0]["delivered"], true);
        assert_eq!(written["events"][0]["dropped"], false);
        assert_eq!(written["events"][0]["completed"], false);

        let mut stranger_req = Parcel::new();
        stranger_req
            .write_interface_token(crate::alarm_manager::ALARM_COMPLETE_LISTENER_DESCRIPTOR)
            .unwrap();
        stranger_req.write_strong_binder(BinderId(crate::host::GUEST_BINDER_TAG | 0x42));
        stranger_req.set_data_position(0);
        let mut stranger_reply = Parcel::new();
        host.transact(
            complete_binder,
            crate::alarm_manager::ALARM_COMPLETE_LISTENER_ALARM_COMPLETE,
            &mut stranger_req,
            &mut stranger_reply,
            0,
        )
        .expect("mismatched who returns cleanly");
        assert!(!completion.is_completed());
        assert_eq!(host.dynamic_objects(), dynamic_before + 1);

        let mut complete_req = Parcel::new();
        complete_req
            .write_interface_token(crate::alarm_manager::ALARM_COMPLETE_LISTENER_DESCRIPTOR)
            .unwrap();
        complete_req.write_strong_binder(listener);
        complete_req.set_data_position(0);
        let mut complete_reply = Parcel::new();
        host.transact(
            complete_binder,
            crate::alarm_manager::ALARM_COMPLETE_LISTENER_ALARM_COMPLETE,
            &mut complete_req,
            &mut complete_reply,
            0,
        )
        .expect("alarmComplete succeeds");
        complete_reply.set_data_position(0);
        assert_eq!(complete_reply.read_int32().unwrap(), 0);
        assert!(completion.is_completed());
        assert_eq!(completion.who(), Some(listener));
        assert_eq!(host.held_refs(listener), 0);
        assert!(host.take_released_binders().contains(&listener));
        assert_eq!(host.dynamic_objects(), dynamic_before);
        assert!(host.descriptor_of(complete_binder).is_none());

        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .expect("events");
        assert_eq!(events["total"], 1);
        assert_eq!(events["events"][0]["via"], "listener");
        assert_eq!(events["events"][0]["completed"], true);

        let mut retry_req = Parcel::new();
        retry_req
            .write_interface_token(crate::alarm_manager::ALARM_COMPLETE_LISTENER_DESCRIPTOR)
            .unwrap();
        retry_req.write_strong_binder(listener);
        retry_req.set_data_position(0);
        let mut retry_reply = Parcel::new();
        let err = host
            .transact(
                complete_binder,
                crate::alarm_manager::ALARM_COMPLETE_LISTENER_ALARM_COMPLETE,
                &mut retry_req,
                &mut retry_reply,
                0,
            )
            .expect_err("completed node must be dropped");
        assert!(matches!(err, ServiceError::UnknownBinder { .. }));
    }

    #[test]
    fn fire_listener_alarm_null_who_stays_incomplete_and_detach_cleans_up_node() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach_live(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");

        let listener = BinderId(crate::host::GUEST_BINDER_TAG | 0x9a);
        transact_set_alarm(
            &mut host,
            &pkg,
            ELAPSED_REALTIME,
            clock_now_ms(ELAPSED_REALTIME, 0) + 30_000,
            0,
            None,
            Some(listener),
            Some("detach-listener"),
            None,
        );
        let dynamic_before = host.dynamic_objects();

        registry
            .control(
                &mut host,
                MODULE_ID,
                "fire",
                &json!({ "tag": "detach-listener" }),
            )
            .expect("fire");
        let deliveries = host.take_deliveries();
        let do_alarm = deliveries.iter().find(|d| d.target == listener).unwrap();
        let mut parcel = do_alarm.data.clone();
        parcel.set_data_position(0);
        parcel
            .enforce_interface(crate::alarm_manager::ALARM_LISTENER_DESCRIPTOR)
            .unwrap();
        let complete_binder = parcel.read_strong_binder().unwrap().unwrap();
        let completion = host.take_pending_alarm_completion().unwrap();

        let mut null_req = Parcel::new();
        null_req
            .write_interface_token(crate::alarm_manager::ALARM_COMPLETE_LISTENER_DESCRIPTOR)
            .unwrap();
        null_req.write_strong_binder_opt(None);
        null_req.set_data_position(0);
        let mut null_reply = Parcel::new();
        host.transact(
            complete_binder,
            crate::alarm_manager::ALARM_COMPLETE_LISTENER_ALARM_COMPLETE,
            &mut null_req,
            &mut null_reply,
            0,
        )
        .expect("null who returns cleanly without completing");
        assert!(!completion.is_completed());
        assert_eq!(host.held_refs(listener), 1);
        assert_eq!(host.dynamic_objects(), dynamic_before + 1);

        registry
            .detach_live(&mut host, MODULE_ID)
            .expect("detach cleans up completion nodes");
        assert!(completion.is_detached());
        assert!(!completion.is_completed());
        assert_eq!(host.held_refs(listener), 0);
        assert!(host.take_released_binders().contains(&listener));
        assert_eq!(host.dynamic_objects(), dynamic_before);
        assert!(host.descriptor_of(complete_binder).is_none());
        assert!(host.take_pending_alarm_completion().is_none());
    }

    #[test]
    fn fire_listener_alarm_peer_drop_keeps_undelivered_and_wakes_completion() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach_live(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");

        let listener = BinderId(crate::host::GUEST_BINDER_TAG | 0x9c);
        transact_set_alarm(
            &mut host,
            &pkg,
            ELAPSED_REALTIME,
            clock_now_ms(ELAPSED_REALTIME, 0) + 30_000,
            0,
            None,
            Some(listener),
            Some("dropped-listener"),
            None,
        );
        let fired = registry
            .control(
                &mut host,
                MODULE_ID,
                "fire",
                &json!({ "tag": "dropped-listener" }),
            )
            .expect("fire");
        assert_eq!(fired["queued"], true);
        assert_eq!(fired["delivered"], false);
        let completion = host.take_pending_alarm_completion().unwrap();
        let deliveries = host.take_deliveries();
        let do_alarm = deliveries.iter().find(|d| d.target == listener).unwrap();

        host.report_delivery_outcome(do_alarm, Err("process 1 has no connection"));
        assert!(completion.is_dropped());
        assert_eq!(host.held_refs(listener), 0);
        assert!(host.take_released_binders().contains(&listener));
        assert!(!completion.is_delivered());
        assert!(!completion.is_completed());
        assert_eq!(
            completion.drop_reason().as_deref(),
            Some("process 1 has no connection")
        );
        let start = std::time::Instant::now();
        assert!(!completion.wait_bounded(std::time::Duration::from_secs(5)));
        assert!(start.elapsed() < std::time::Duration::from_secs(1));

        host.report_delivery_outcome(do_alarm, Ok(()));
        assert!(!completion.is_delivered());

        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .expect("events");
        let event = &events["events"][0];
        assert_eq!(event["via"], "listener");
        assert_eq!(event["queued"], true);
        assert_eq!(event["delivered"], false);
        assert_eq!(event["dropped"], true);
        assert_eq!(event["drop_reason"], "process 1 has no connection");
        assert_eq!(event["completed"], false);
    }

    #[test]
    fn teardown_marks_pending_alarm_completion_detached_without_leaks() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach_live(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");

        let listener = BinderId(crate::host::GUEST_BINDER_TAG | 0x9b);
        transact_set_alarm(
            &mut host,
            &pkg,
            ELAPSED_REALTIME,
            clock_now_ms(ELAPSED_REALTIME, 0) + 30_000,
            0,
            None,
            Some(listener),
            Some("teardown-complete"),
            None,
        );
        registry
            .control(
                &mut host,
                MODULE_ID,
                "fire",
                &json!({ "tag": "teardown-complete" }),
            )
            .expect("fire");
        let completion = host.take_pending_alarm_completion().unwrap();
        assert_eq!(host.held_refs(listener), 1);
        let released = host.release_all_refs();
        assert!(released.contains(&listener));
        assert_eq!(host.held_refs(listener), 0);
        drop(host);
        assert!(completion.is_detached());
        assert!(!completion.is_completed());
    }

    #[test]
    fn fire_listener_alarm_process_death_drops_completion_node_and_releases_ref() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach_live(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");

        let listener = BinderId(crate::host::GUEST_BINDER_TAG | (2u64 << 34) | 0x9d);
        host.set_binder_owner(listener, 2);
        transact_set_alarm(
            &mut host,
            &pkg,
            ELAPSED_REALTIME,
            clock_now_ms(ELAPSED_REALTIME, 0) + 30_000,
            0,
            None,
            Some(listener),
            Some("proc-death-listener"),
            None,
        );
        let dynamic_before = host.dynamic_objects();
        registry
            .control(
                &mut host,
                MODULE_ID,
                "fire",
                &json!({ "tag": "proc-death-listener" }),
            )
            .expect("fire");
        let completion = host.take_pending_alarm_completion().unwrap();
        assert_eq!(host.held_refs(listener), 1);
        assert_eq!(host.dynamic_objects(), dynamic_before + 1);

        host.service_process_died(2);
        assert!(completion.is_detached());
        assert!(!completion.is_completed());
        assert_eq!(host.held_refs(listener), 0);
        assert!(host.take_released_binders().contains(&listener));
        assert_eq!(host.dynamic_objects(), dynamic_before);
    }

    #[test]
    fn cancel_all_events_reset_and_unknown_arg_rejection() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");

        host.job_state().unwrap().lock().unwrap().schedule(
            JobRecord {
                namespace: None,
                uid,
                package: pkg.clone(),
                facts: JobInfoFacts {
                    id: 7,
                    service_package: pkg.clone(),
                    service_class: format!("{pkg}.ProbeJobService"),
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
        let sender = make_broadcast_sender(&mut host, &pkg, 31, FLAG_IMMUTABLE, "dev.raydo.C");
        let now = i64::try_from(crate::intents::now_ms()).unwrap();
        transact_set_alarm(
            &mut host,
            &pkg,
            RTC_WAKEUP,
            now + 60_000,
            0,
            Some(sender),
            None,
            None,
            Some(now + 60_000),
        );

        for (op, bad_args) in [
            ("status", json!({ "extra": 1 })),
            ("list", json!({ "unknown": true })),
            ("fire", json!({ "force": true })),
            ("cancel_all", json!({ "tag": "x" })),
            ("events", json!({ "package": pkg })),
            ("reset", json!({ "all": true })),
            ("list", json!({ "kind": "invalid" })),
            ("status", json!("not-an-object")),
        ] {
            let err = registry
                .control(&mut host, MODULE_ID, op, &bad_args)
                .expect_err("unknown arg must be rejected");
            assert!(
                matches!(
                    err,
                    ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        ..
                    }
                ),
                "expected ModuleRejected for {op} {bad_args}, got {err:?}"
            );
        }

        let cancelled = registry
            .control(
                &mut host,
                MODULE_ID,
                "cancel_all",
                &json!({ "package": pkg }),
            )
            .expect("cancel_all");
        assert_eq!(cancelled["jobs_cancelled"], 1);
        assert_eq!(cancelled["alarms_cancelled"], 1);
        assert!(host
            .alarm_state()
            .unwrap()
            .lock()
            .unwrap()
            .next_alarm_clock()
            .is_none());

        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({ "limit": 5 }))
            .expect("events");
        assert_eq!(events["total"], 1);
        assert_eq!(events["events"][0]["kind"], "cancelled_all");

        host.job_state().unwrap().lock().unwrap().schedule(
            JobRecord {
                namespace: None,
                uid,
                package: pkg.clone(),
                facts: JobInfoFacts {
                    id: 8,
                    service_package: pkg.clone(),
                    service_class: format!("{pkg}.ProbeJobService"),
                    ..JobInfoFacts::default()
                },
                raw: Vec::new(),
                work_items: 0,
                scheduled_at_ms: 2_000,
                seq: 0,
                attempt: 0,
                reschedule_in_ms: None,
                eligible_at_ms: None,
            },
            false,
        );
        let reset = registry
            .control(&mut host, MODULE_ID, "reset", &json!({}))
            .expect("reset");
        assert_eq!(reset["reset"], true);
        assert_eq!(reset["cleared_events"], 1);
        assert_eq!(
            registry
                .control(&mut host, MODULE_ID, "events", &json!({}))
                .unwrap()["total"],
            0
        );
        assert_eq!(
            host.job_state().unwrap().lock().unwrap().jobs.len(),
            1,
            "reset must not wipe scheduled jobs"
        );
    }

    #[test]
    fn next_repeating_trigger_uses_checked_arithmetic() {
        assert_eq!(next_repeating_trigger_ms(1_000, 500, 0), Some(1_500));
        assert_eq!(next_repeating_trigger_ms(1_000, 500, 2_200), Some(2_500));
        assert_eq!(next_repeating_trigger_ms(i64::MAX, 1_000, 0), None);
        assert_eq!(
            next_repeating_trigger_ms(i64::MAX - 10, 1_000, i64::MAX),
            None
        );
        assert_eq!(next_repeating_trigger_ms(1_000, 0, 0), None);
    }

    #[test]
    fn fire_rejects_unrepresentable_repeat_before_sending() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");
        let _recv = register_dynamic_receiver(&mut host, &pkg, "dev.raydo.OVERFLOW", 0x90);
        let sender =
            make_broadcast_sender(&mut host, &pkg, 41, FLAG_IMMUTABLE, "dev.raydo.OVERFLOW");
        transact_set_alarm(
            &mut host,
            &pkg,
            RTC_WAKEUP,
            i64::MAX,
            MIN_INTERVAL_MS,
            Some(sender),
            None,
            None,
            None,
        );
        let _ = host.take_deliveries();
        let listed = registry
            .control(&mut host, MODULE_ID, "list", &json!({ "kind": "alarms" }))
            .expect("list");
        let alarm_id = listed["alarms"][0]["alarm_id"].as_u64().unwrap();
        let trigger = listed["alarms"][0]["trigger_at_ms"].as_i64().unwrap();
        assert_eq!(trigger, i64::MAX);

        let err = registry
            .control(
                &mut host,
                MODULE_ID,
                "fire",
                &json!({ "alarm_id": alarm_id }),
            )
            .expect_err("overflowing repeat must be rejected");
        assert!(matches!(
            err,
            ServiceError::ModuleRejected {
                module: MODULE_ID,
                ..
            }
        ));

        let atms = host.atms().unwrap();
        let sends = atms
            .lock()
            .unwrap()
            .ams
            .intent_senders
            .record_cloned(sender.0)
            .unwrap()
            .sends
            .len();
        assert_eq!(sends, 0, "the PendingIntent must not be sent");
        assert!(host.take_deliveries().is_empty());
        let after = registry
            .control(&mut host, MODULE_ID, "list", &json!({ "kind": "alarms" }))
            .expect("list after");
        assert_eq!(
            after["alarms"][0]["trigger_at_ms"].as_i64().unwrap(),
            i64::MAX
        );
        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .expect("events");
        assert_eq!(events["total"], 0);
    }

    #[test]
    fn broadcast_fire_reports_delivery_only_when_a_receiver_matched() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");

        let lonely = make_broadcast_sender(&mut host, &pkg, 51, FLAG_IMMUTABLE, "dev.raydo.NOBODY");
        let heard = make_broadcast_sender(&mut host, &pkg, 52, FLAG_IMMUTABLE, "dev.raydo.HEARD");
        let receiver = register_dynamic_receiver(&mut host, &pkg, "dev.raydo.HEARD", 0x91);
        let now = i64::try_from(crate::intents::now_ms()).unwrap();
        transact_set_alarm(
            &mut host,
            &pkg,
            RTC_WAKEUP,
            now + 10_000,
            0,
            Some(lonely),
            None,
            None,
            None,
        );
        transact_set_alarm(
            &mut host,
            &pkg,
            RTC_WAKEUP,
            now + 20_000,
            0,
            Some(heard),
            None,
            None,
            None,
        );
        let _ = host.take_deliveries();
        let listed = registry
            .control(&mut host, MODULE_ID, "list", &json!({ "kind": "alarms" }))
            .expect("list");
        let lonely_id = listed["alarms"][0]["alarm_id"].as_u64().unwrap();
        let heard_id = listed["alarms"][1]["alarm_id"].as_u64().unwrap();

        let missed = registry
            .control(
                &mut host,
                MODULE_ID,
                "fire",
                &json!({ "alarm_id": lonely_id }),
            )
            .expect("fire with no receiver");
        assert_eq!(missed["delivered"], false);
        assert_eq!(missed["matched_receivers"], 0);
        assert!(host.take_deliveries().is_empty());

        let reached = registry
            .control(
                &mut host,
                MODULE_ID,
                "fire",
                &json!({ "alarm_id": heard_id }),
            )
            .expect("fire with receiver");
        assert_eq!(reached["delivered"], true);
        assert_eq!(reached["matched_receivers"], 1);
        assert!(host.take_deliveries().iter().any(|d| d.target == receiver));

        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .expect("events");
        assert_eq!(events["events"][0]["delivered"], false);
        assert_eq!(events["events"][1]["delivered"], true);
    }

    #[test]
    fn event_history_is_bounded_and_keeps_latest_in_order() {
        let (mut host, mut registry, _pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");
        let long_package = "p".repeat(4 * MAX_EVENT_STRING_BYTES);
        let extra = 44;
        for _ in 0..MAX_RETAINED_EVENTS + extra {
            registry
                .control(
                    &mut host,
                    MODULE_ID,
                    "cancel_all",
                    &json!({ "package": long_package }),
                )
                .expect("cancel_all");
        }
        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .expect("events");
        assert_eq!(events["total"], MAX_RETAINED_EVENTS);
        assert_eq!(events["dropped"], extra);
        let list = events["events"].as_array().unwrap();
        assert_eq!(list.len(), MAX_RETAINED_EVENTS);
        assert_eq!(list[0]["seq"], extra + 1);
        assert_eq!(
            list[MAX_RETAINED_EVENTS - 1]["seq"],
            MAX_RETAINED_EVENTS + extra
        );
        assert!(list
            .windows(2)
            .all(|w| w[0]["seq"].as_u64() < w[1]["seq"].as_u64()));
        assert!(list
            .iter()
            .all(|e| e["package"].as_str().unwrap().len() == MAX_EVENT_STRING_BYTES));
        let limited = registry
            .control(&mut host, MODULE_ID, "events", &json!({ "limit": 3 }))
            .expect("events limit");
        assert_eq!(limited["events"][2]["seq"], MAX_RETAINED_EVENTS + extra);
        assert_eq!(
            bounded_event_string(&"é".repeat(MAX_EVENT_STRING_BYTES)).len(),
            MAX_EVENT_STRING_BYTES
        );
        assert_eq!(
            bounded_event_string(&format!("a{}", "é".repeat(MAX_EVENT_STRING_BYTES))).len(),
            MAX_EVENT_STRING_BYTES - 1
        );
    }

    #[test]
    fn immutable_alarm_sender_receives_alarm_count_system_extra() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach");
        let recv = register_dynamic_receiver(&mut host, &pkg, "dev.raydo.IMMUTABLE_ALARM", 0x8a);
        let sender = make_broadcast_sender(
            &mut host,
            &pkg,
            61,
            FLAG_IMMUTABLE,
            "dev.raydo.IMMUTABLE_ALARM",
        );
        let now = i64::try_from(crate::intents::now_ms()).unwrap();
        transact_set_alarm(
            &mut host,
            &pkg,
            RTC_WAKEUP,
            now + 120_000,
            0,
            Some(sender),
            None,
            None,
            None,
        );
        let _ = host.take_deliveries();
        let atms = host.atms().unwrap();
        atms.lock().unwrap().ams.pending_receivers.clear();

        let fired = registry
            .control(&mut host, MODULE_ID, "fire", &json!({ "package": pkg }))
            .expect("fire immutable alarm");
        assert_eq!(fired["delivered"], true);
        assert_eq!(fired["fill_in_ignored"], false);

        {
            let guard = atms.lock().unwrap();
            let delivered = guard
                .ams
                .pending_receivers
                .iter()
                .find(|r| r.receiver == recv.0)
                .expect("immutable alarm broadcast reaches the receiver");
            assert_eq!(
                delivered.intent.extras.get(EXTRA_ALARM_COUNT),
                Some(&crate::ams::Extra::Int(1))
            );
            assert_eq!(
                delivered.intent.action.as_deref(),
                Some("dev.raydo.IMMUTABLE_ALARM")
            );
            let rec = guard.ams.intent_senders.record_cloned(sender.0).unwrap();
            let send = rec.sends.last().unwrap();
            assert!(!send.fill_in_ignored);
            assert_eq!(
                send.intent.extras.get(EXTRA_ALARM_COUNT),
                Some(&crate::ams::Extra::Int(1))
            );
        }
        let deliveries = host.take_deliveries();
        assert!(deliveries.iter().any(|d| d.target == recv));
    }

    #[test]
    fn detach_then_teardown_releases_surviving_listener_ref_once() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach_live(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("hot attach");
        let listener = BinderId(crate::host::GUEST_BINDER_TAG | 0x93);
        transact_set_alarm(
            &mut host,
            &pkg,
            ELAPSED_REALTIME,
            90_000,
            0,
            None,
            Some(listener),
            Some("teardown-listener"),
            None,
        );
        assert_eq!(host.held_refs(listener), 1);
        registry
            .detach_live(&mut host, MODULE_ID)
            .expect("hot detach");
        assert_eq!(host.held_refs(listener), 1);
        let _ = host.take_released_binders();

        let released = host.release_all_refs();
        assert_eq!(released.iter().filter(|id| **id == listener).count(), 1);
        assert_eq!(host.held_refs(listener), 0);
        let freed = host.take_released_binders();
        assert_eq!(freed.iter().filter(|id| **id == listener).count(), 1);
        let alarms = host.alarm_state().unwrap();
        {
            let mut guard = alarms.lock().unwrap();
            assert!(!guard.refs.holds(listener));
            assert!(guard.refs.drain_released().is_empty());
        }

        assert!(host.release_all_refs().is_empty());
        host.drain_alarm_released_refs();
        assert!(host.take_released_binders().is_empty());
    }

    #[test]
    fn detach_keeps_listener_refs_owned_by_core_alarm_state() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _uid = CallingUidGuard::set(uid as u32);
        registry
            .attach_live(
                &mut host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("hot attach");
        let listener = BinderId(crate::host::GUEST_BINDER_TAG | 0x92);
        transact_set_alarm(
            &mut host,
            &pkg,
            ELAPSED_REALTIME,
            90_000,
            0,
            None,
            Some(listener),
            Some("kept-listener"),
            None,
        );
        assert!(host
            .alarm_state()
            .unwrap()
            .lock()
            .unwrap()
            .refs
            .holds(listener));
        assert_eq!(host.held_refs(listener), 1);

        registry
            .detach_live(&mut host, MODULE_ID)
            .expect("hot detach");

        let alarms = host.alarm_state().unwrap();
        {
            let guard = alarms.lock().unwrap();
            assert_eq!(guard.alarms.len(), 1);
            assert_eq!(guard.alarms[0].listener, Some(listener));
            assert!(
                guard.refs.holds(listener),
                "core must still own the listener ref"
            );
        }
        assert_eq!(host.held_refs(listener), 1);

        let alarm_binder = host.check_service("alarm").unwrap().unwrap();
        let remove_method =
            raydo_aidl::lookup_by_name("android.app.IAlarmManager", "remove").unwrap();
        let mut data = crate::codec::build_request(
            "android.app.IAlarmManager",
            remove_method,
            &[
                crate::value::Value::TypedObject(Parcelable::Null),
                crate::value::Value::Binder(Some(listener)),
            ],
        )
        .unwrap();
        data.set_data_position(0);
        let mut reply = Parcel::new();
        host.transact(alarm_binder, remove_method.code, &mut data, &mut reply, 0)
            .expect("core removes the listener alarm");
        assert!(alarms.lock().unwrap().alarms.is_empty());
        assert!(!alarms.lock().unwrap().refs.holds(listener));
        assert_eq!(host.held_refs(listener), 0);
    }

    fn setup_job_exec_fixture(
        host: &mut ServiceHost,
        registry: &mut ModuleRegistry,
        pkg: &str,
        uid: i32,
        job_id: i32,
    ) -> BinderId {
        let service_class = format!("{pkg}.ProbeJobService");
        if let Some(pms) = host.pms_state() {
            let mut guard = pms.lock().unwrap();
            if let Some(inst) = guard
                .packages
                .iter_mut()
                .find(|p| p.package.package_name == pkg)
            {
                inst.services.push(crate::pms::ServiceInfo {
                    name: service_class.clone(),
                    package_name: pkg.to_string(),
                    process_name: pkg.to_string(),
                    permission: crate::job_scheduler::PERMISSION_BIND_JOB_SERVICE.to_string(),
                    exported: false,
                    enabled: true,
                    flags: 0,
                    foreground_service_type: 0,
                    meta_data: Vec::new(),
                    attribution_tags: None,
                });
            }
        }
        let _ = host.check_service("activity_task");
        let _ = host.check_service("activity");
        let app_thread = BinderId(crate::host::GUEST_BINDER_TAG | 0x44);
        if let Some(atms) = host.atms() {
            let mut guard = atms.lock().unwrap();
            guard.attach_application(app_thread.0, 1, pkg);
            let _ = guard.finish_attach_application(1);
        }
        registry
            .attach_live(
                host,
                MODULE_ID,
                Profile::Scripted,
                &ModuleConfig::default(),
            )
            .expect("attach scripted jobs");

        let mut raw_parcel = Parcel::new();
        raw_parcel.write_int32(job_id);
        let mut extras = crate::value::Bundle::new();
        extras.put("extra_key", crate::value::Value::Str(Some("hello".into())));
        crate::parcelable::write_bundle(&mut raw_parcel, Some(&extras)).unwrap();
        crate::parcelable::write_bundle(&mut raw_parcel, Some(&crate::value::Bundle::new()))
            .unwrap();
        raw_parcel.write_int32(0);
        raw_parcel.write_string16("android.content.ComponentName").unwrap();
        raw_parcel.write_string16(pkg).unwrap();
        raw_parcel.write_string16(&service_class).unwrap();
        raw_parcel.write_int32(0);
        raw_parcel.write_int32(0);
        raw_parcel.write_int32(-1);
        raw_parcel.write_int64(0);
        raw_parcel.write_int64(0);
        raw_parcel.write_int32(0);
        raw_parcel.write_int64(-1);
        raw_parcel.write_int64(-1);
        raw_parcel.write_int64(-1);
        raw_parcel.write_int64(3_600_000);
        raw_parcel.write_int64(-1);
        raw_parcel.write_int32(0);
        raw_parcel.write_int32(0);
        raw_parcel.write_int64(0);
        raw_parcel.write_int64(0);
        raw_parcel.write_int64(30_000);
        raw_parcel.write_int32(1);
        raw_parcel.write_int32(1);
        raw_parcel.write_int32(0);
        raw_parcel.write_int32(0);
        raw_parcel.write_int32(0);
        raw_parcel.write_int32(0);
        let raw = raw_parcel.marshall();

        let jobs = host.job_state().unwrap();
        jobs.lock().unwrap().schedule(
            JobRecord {
                namespace: None,
                uid,
                package: pkg.to_string(),
                facts: JobInfoFacts {
                    id: job_id,
                    service_package: pkg.to_string(),
                    service_class,
                    min_latency_ms: 3_600_000,
                    has_early_constraint: true,
                    ..JobInfoFacts::default()
                },
                raw,
                work_items: 0,
                scheduled_at_ms: 1_000,
                seq: 0,
                attempt: 0,
                reschedule_in_ms: None,
                eligible_at_ms: None,
            },
            false,
        );
        app_thread
    }

    fn publish_job_service(host: &mut ServiceHost, token: BinderId, job_service: BinderId) {
        let am = host.check_service("activity").unwrap().unwrap();
        let method = raydo_aidl::lookup_by_name("android.app.IActivityManager", "publishService")
            .unwrap();
        let mut data = crate::codec::build_request(
            "android.app.IActivityManager",
            method,
            &[
                crate::value::Value::Binder(Some(token)),
                crate::value::Value::Parcelable(Parcelable::Null),
                crate::value::Value::Binder(Some(job_service)),
            ],
        )
        .unwrap();
        data.set_data_position(0);
        let mut reply = Parcel::new();
        host.transact(am, method.code, &mut data, &mut reply, 0)
            .expect("publishService succeeds");
    }

    fn call_job_callback_bool(
        host: &mut ServiceHost,
        cb: BinderId,
        code: u32,
        job_id: i32,
        flag: bool,
    ) {
        let mut data = Parcel::new();
        data.write_interface_token(crate::job_bind::JOB_CALLBACK_DESCRIPTOR)
            .unwrap();
        data.write_int32(job_id);
        data.write_bool(flag);
        data.set_data_position(0);
        let mut reply = Parcel::new();
        host.transact(cb, code, &mut data, &mut reply, 0)
            .expect("IJobCallback call succeeds");
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().unwrap(), crate::exception::NO_EXCEPTION);
    }

    fn read_start_or_stop_params(delivery: &crate::host::PendingDelivery) -> Parcelable {
        let mut parcel = delivery.data.clone();
        parcel.set_data_position(0);
        parcel
            .enforce_interface(crate::job_bind::JOB_SERVICE_DESCRIPTOR)
            .unwrap();
        assert_eq!(parcel.read_int32().unwrap(), 1);
        crate::parcelable::read_payload("android.app.job.JobParameters", &mut parcel).unwrap()
    }

    #[test]
    fn run_binds_starts_and_finishes_on_ack_start_false() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let app_thread = setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 1);

        let plan = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 1}))
            .expect("plan run");
        let exec_id = plan["_pending_exec_id"].as_u64().unwrap();
        assert_eq!(plan["_kind"], "run");

        let deliveries = host.take_deliveries();
        assert_eq!(deliveries.len(), 2);
        assert_eq!(deliveries[0].target, app_thread);
        assert_eq!(deliveries[0].method, "scheduleCreateService");
        assert_eq!(deliveries[1].target, app_thread);
        assert_eq!(deliveries[1].method, "scheduleBindService");

        let mut bind_parcel = deliveries[1].data.clone();
        bind_parcel.set_data_position(0);
        bind_parcel
            .enforce_interface(crate::service_bind::APP_THREAD)
            .unwrap();
        let token = bind_parcel.read_strong_binder().unwrap().unwrap();

        let job_service_binder = BinderId(crate::host::GUEST_BINDER_TAG | 0x55);
        publish_job_service(&mut host, token, job_service_binder);
        assert_eq!(host.held_refs(job_service_binder), 1);

        let start_deliveries = host.take_deliveries();
        assert_eq!(start_deliveries.len(), 1);
        assert_eq!(start_deliveries[0].target, job_service_binder);
        assert_eq!(start_deliveries[0].method, "startJob");
        let params = read_start_or_stop_params(&start_deliveries[0]);
        assert_eq!(params.field(0), Some(&crate::value::Value::Int(1)));
        let cb = params.field(5).and_then(crate::value::Value::as_binder).unwrap();
        let Some(crate::value::Value::Bundle(Some(extras))) = params.field(2) else {
            panic!("expected extras bundle");
        };
        assert_eq!(
            extras.entries.iter().find(|(k, _)| k == "extra_key").map(|(_, v)| v.as_str()),
            Some(Some("hello"))
        );

        let waiter = host.job_exec_wait(exec_id).unwrap();
        assert!(!waiter.status().settled);
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_ACK_START, 1, false);
        assert!(waiter.status().settled);

        let out = finalize_exec(&mut host, exec_id, "run", false, false).expect("finalize");
        assert_eq!(out["ran"], true);
        assert_eq!(out["outcome"], "finished");
        assert_eq!(out["wants_reschedule"], false);
        assert_eq!(out["ongoing"], false);

        let unbind = host.take_deliveries();
        assert_eq!(unbind.len(), 2);
        assert_eq!(unbind[0].method, "scheduleUnbindService");
        assert_eq!(unbind[1].method, "scheduleStopService");
        assert_eq!(host.held_refs(job_service_binder), 0);

        let list = registry
            .control(&mut host, MODULE_ID, "list", &json!({}))
            .unwrap();
        assert!(list["jobs"].as_array().unwrap().is_empty());
        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .unwrap();
        assert_eq!(events["total"], 1);
        assert_eq!(events["events"][0]["kind"], "job_executed");
        assert_eq!(events["events"][0]["outcome"], "finished");
    }

    #[test]
    fn ongoing_job_stays_running_reuses_bind_and_handles_stop_and_async_finish() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _app_thread = setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 10);
        let jobs = host.job_state().unwrap();
        let job2 = jobs.lock().unwrap().jobs[0].clone();
        let mut job2_rec = job2.clone();
        job2_rec.facts.id = 11;
        jobs.lock().unwrap().schedule(job2_rec, false);

        let plan1 = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 10}))
            .unwrap();
        let exec1 = plan1["_pending_exec_id"].as_u64().unwrap();
        let d1 = host.take_deliveries();
        let mut p1 = d1[1].data.clone();
        p1.set_data_position(0);
        p1.enforce_interface(crate::service_bind::APP_THREAD).unwrap();
        let token = p1.read_strong_binder().unwrap().unwrap();
        let job_service = BinderId(crate::host::GUEST_BINDER_TAG | 0x66);
        publish_job_service(&mut host, token, job_service);
        let s1 = host.take_deliveries();
        let cb1 = read_start_or_stop_params(&s1[0])
            .field(5)
            .and_then(crate::value::Value::as_binder)
            .unwrap();
        call_job_callback_bool(&mut host, cb1, crate::job_bind::CODE_CB_ACK_START, 10, true);
        let res1 = finalize_exec(&mut host, exec1, "run", false, false).unwrap();
        assert_eq!(res1["outcome"], "running");
        assert_eq!(res1["ongoing"], true);

        let plan2 = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 11}))
            .unwrap();
        let exec2 = plan2["_pending_exec_id"].as_u64().unwrap();
        let s2 = host.take_deliveries();
        assert_eq!(s2.len(), 1);
        assert_eq!(s2[0].method, "startJob");
        let cb2 = read_start_or_stop_params(&s2[0])
            .field(5)
            .and_then(crate::value::Value::as_binder)
            .unwrap();
        call_job_callback_bool(&mut host, cb2, crate::job_bind::CODE_CB_ACK_START, 11, true);
        let res2 = finalize_exec(&mut host, exec2, "run", false, false).unwrap();
        assert_eq!(res2["outcome"], "running");

        let status = registry
            .control(&mut host, MODULE_ID, "status", &json!({}))
            .unwrap();
        assert_eq!(status["running_jobs"], 2);

        call_job_callback_bool(&mut host, cb2, crate::job_bind::CODE_CB_JOB_FINISHED, 11, false);
        assert!(host.take_deliveries().is_empty());
        assert_eq!(host.held_refs(job_service), 1);

        let stop_plan = registry
            .control(&mut host, MODULE_ID, "stop", &json!({"job_id": 10, "reason": "user"}))
            .unwrap();
        let stop_exec = stop_plan["_pending_exec_id"].as_u64().unwrap();
        let stop_d = host.take_deliveries();
        assert_eq!(stop_d.len(), 1);
        assert_eq!(stop_d[0].method, "stopJob");
        let stop_params = read_start_or_stop_params(&stop_d[0]);
        assert_eq!(
            stop_params.field(12),
            Some(&crate::value::Value::Int(crate::job_bind::STOP_REASON_USER))
        );
        call_job_callback_bool(&mut host, cb1, crate::job_bind::CODE_CB_ACK_STOP, 10, true);
        let stop_res = finalize_exec(&mut host, stop_exec, "stop", false, false).unwrap();
        assert_eq!(stop_res["stopped"], true);
        assert_eq!(stop_res["outcome"], "stopped");
        assert_eq!(stop_res["wants_reschedule"], true);
        assert_eq!(host.held_refs(job_service), 0);

        let list = registry
            .control(&mut host, MODULE_ID, "list", &json!({}))
            .unwrap();
        assert_eq!(list["jobs"].as_array().unwrap().len(), 1);
        assert_eq!(list["jobs"][0]["id"], 10);
        assert_eq!(list["jobs"][0]["running"], false);
    }

    #[test]
    fn stop_after_ack_start_before_run_finalizes_is_rejected_then_succeeds() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _app_thread = setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 21);

        let plan = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 21}))
            .unwrap();
        let exec_id = plan["_pending_exec_id"].as_u64().unwrap();
        let d = host.take_deliveries();
        let mut bind_parcel = d[1].data.clone();
        bind_parcel.set_data_position(0);
        bind_parcel
            .enforce_interface(crate::service_bind::APP_THREAD)
            .unwrap();
        let token = bind_parcel.read_strong_binder().unwrap().unwrap();
        let job_service = BinderId(crate::host::GUEST_BINDER_TAG | 0x78);
        publish_job_service(&mut host, token, job_service);
        let start = host.take_deliveries();
        assert_eq!(start.len(), 1);
        let cb = read_start_or_stop_params(&start[0])
            .field(5)
            .and_then(crate::value::Value::as_binder)
            .unwrap();

        let run_waiter = host.job_exec_wait(exec_id).unwrap();
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_ACK_START, 21, true);
        assert!(run_waiter.status().settled);
        {
            let bind = host.job_bind_state().unwrap();
            let guard = bind.lock().unwrap();
            assert_eq!(
                guard.execs[&exec_id].phase,
                crate::job_bind::ExecPhase::Running
            );
        }

        let err = registry
            .control(&mut host, MODULE_ID, "stop", &json!({"job_id": 21}))
            .expect_err("stop before run finalizes must be rejected");
        match err {
            ServiceError::ModuleRejected { module, detail } => {
                assert_eq!(module, "system.jobs");
                assert!(detail.contains("has not finalized"), "{detail}");
            }
            other => panic!("unexpected error {other:?}"),
        }
        assert!(host.take_deliveries().is_empty());
        {
            let bind = host.job_bind_state().unwrap();
            let guard = bind.lock().unwrap();
            let exec = &guard.execs[&exec_id];
            assert_eq!(exec.phase, crate::job_bind::ExecPhase::Running);
            assert!(!exec.async_running);
        }
        assert_eq!(host.held_refs(job_service), 1);

        let out = finalize_exec(&mut host, exec_id, "run", false, false).unwrap();
        assert_eq!(out["ran"], true);
        assert_eq!(out["outcome"], "running");
        assert_eq!(out["ongoing"], true);
        assert!(host.take_deliveries().is_empty());

        let stop_plan = registry
            .control(&mut host, MODULE_ID, "stop", &json!({"job_id": 21, "reason": "user"}))
            .unwrap();
        let stop_exec = stop_plan["_pending_exec_id"].as_u64().unwrap();
        assert_eq!(stop_exec, exec_id);
        let stop_d = host.take_deliveries();
        assert_eq!(stop_d.len(), 1);
        assert_eq!(stop_d[0].method, "stopJob");
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_ACK_STOP, 21, false);
        let stop_res = finalize_exec(&mut host, stop_exec, "stop", false, false).unwrap();
        assert_eq!(stop_res["stopped"], true);
        assert_eq!(stop_res["outcome"], "stopped");
        assert_eq!(host.held_refs(job_service), 0);
    }

    #[test]
    fn stop_while_starting_is_rejected_and_run_still_settles() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _app_thread = setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 20);

        let plan = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 20}))
            .unwrap();
        let exec_id = plan["_pending_exec_id"].as_u64().unwrap();
        let d = host.take_deliveries();
        let mut bind_parcel = d[1].data.clone();
        bind_parcel.set_data_position(0);
        bind_parcel
            .enforce_interface(crate::service_bind::APP_THREAD)
            .unwrap();
        let token = bind_parcel.read_strong_binder().unwrap().unwrap();
        let job_service = BinderId(crate::host::GUEST_BINDER_TAG | 0x77);
        publish_job_service(&mut host, token, job_service);
        let start = host.take_deliveries();
        assert_eq!(start.len(), 1);
        assert_eq!(start[0].method, "startJob");
        let cb = read_start_or_stop_params(&start[0])
            .field(5)
            .and_then(crate::value::Value::as_binder)
            .unwrap();

        let run_waiter = host.job_exec_wait(exec_id).unwrap();
        assert!(!run_waiter.status().settled);

        let err = registry
            .control(&mut host, MODULE_ID, "stop", &json!({"job_id": 20}))
            .expect_err("stop while starting must be rejected");
        match err {
            ServiceError::ModuleRejected { module, detail } => {
                assert_eq!(module, "system.jobs");
                assert!(detail.contains("still starting"), "{detail}");
            }
            other => panic!("unexpected error {other:?}"),
        }
        assert!(host.take_deliveries().is_empty());
        {
            let bind = host.job_bind_state().unwrap();
            let guard = bind.lock().unwrap();
            assert_eq!(
                guard.execs[&exec_id].phase,
                crate::job_bind::ExecPhase::Starting
            );
        }
        let waiter_after = host.job_exec_wait(exec_id).unwrap();
        assert!(!waiter_after.status().settled);

        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_ACK_START, 20, false);
        assert!(run_waiter.status().settled);
        let out = finalize_exec(&mut host, exec_id, "run", false, false).unwrap();
        assert_eq!(out["ran"], true);
        assert_eq!(out["outcome"], "finished");
    }

    #[test]
    fn timeout_unsupported_callback_unknown_args_and_detach_cleanup() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let _app_thread = setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 20);

        let unknown_run = registry
            .control(
                &mut host,
                MODULE_ID,
                "run",
                &json!({"job_id": 20, "bogus": true}),
            )
            .unwrap_err();
        assert!(matches!(unknown_run, ServiceError::ModuleRejected { .. }));

        let plan = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 20}))
            .unwrap();
        let exec_id = plan["_pending_exec_id"].as_u64().unwrap();
        let d = host.take_deliveries();
        let mut p = d[1].data.clone();
        p.set_data_position(0);
        p.enforce_interface(crate::service_bind::APP_THREAD).unwrap();
        let token = p.read_strong_binder().unwrap().unwrap();
        let job_service = BinderId(crate::host::GUEST_BINDER_TAG | 0x77);
        publish_job_service(&mut host, token, job_service);
        let s = host.take_deliveries();
        let cb = read_start_or_stop_params(&s[0])
            .field(5)
            .and_then(crate::value::Value::as_binder)
            .unwrap();

        let mut bad_cb = Parcel::new();
        bad_cb
            .write_interface_token(crate::job_bind::JOB_CALLBACK_DESCRIPTOR)
            .unwrap();
        bad_cb.write_int32(20);
        bad_cb.set_data_position(0);
        let mut reply = Parcel::new();
        let err = host.transact(cb, 5, &mut bad_cb, &mut reply, 0).unwrap_err();
        assert!(
            matches!(err, ServiceError::UnsupportedAndroidApi { ref method, .. } if method == "dequeueWork")
        );

        let timeout_err = finalize_exec(&mut host, exec_id, "run", true, false).unwrap_err();
        assert_eq!(timeout_err.code(), crate::error::codes::JOB_START_TIMEOUT);
        assert_eq!(host.held_refs(job_service), 0);
        let _ = host.take_deliveries();

        let plan2 = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 20}))
            .unwrap();
        let _exec2 = plan2["_pending_exec_id"].as_u64().unwrap();
        let d2 = host.take_deliveries();
        let mut p2 = d2[1].data.clone();
        p2.set_data_position(0);
        p2.enforce_interface(crate::service_bind::APP_THREAD).unwrap();
        let token2 = p2.read_strong_binder().unwrap().unwrap();
        let job_service2 = BinderId(crate::host::GUEST_BINDER_TAG | 0x78);
        publish_job_service(&mut host, token2, job_service2);
        assert_eq!(host.held_refs(job_service2), 1);

        registry.detach_live(&mut host, MODULE_ID).expect("detach");
        assert_eq!(host.held_refs(job_service2), 0);
        assert!(host.job_bind_state().is_none());
        assert_eq!(
            host.take_released_binders()
                .iter()
                .filter(|b| **b == job_service2)
                .count(),
            1
        );
    }

    fn plan_and_bind(
        host: &mut ServiceHost,
        registry: &mut ModuleRegistry,
        args: Value,
        job_service_low: u64,
    ) -> (u64, BinderId, BinderId, BinderId) {
        let plan = registry
            .control(host, MODULE_ID, "run", &args)
            .expect("plan run");
        let exec_id = plan["_pending_exec_id"].as_u64().unwrap();
        let d = host.take_deliveries();
        assert_eq!(d[1].method, "scheduleBindService");
        let mut p = d[1].data.clone();
        p.set_data_position(0);
        p.enforce_interface(crate::service_bind::APP_THREAD).unwrap();
        let token = p.read_strong_binder().unwrap().unwrap();
        let job_service = BinderId(crate::host::GUEST_BINDER_TAG | job_service_low);
        publish_job_service(host, token, job_service);
        let s = host.take_deliveries();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].method, "startJob");
        let cb = read_start_or_stop_params(&s[0])
            .field(5)
            .and_then(crate::value::Value::as_binder)
            .unwrap();
        (exec_id, token, job_service, cb)
    }

    fn reschedule_copy(host: &ServiceHost, job_id: i32, new_id: i32, namespace: Option<&str>) {
        let jobs = host.job_state().unwrap();
        let mut guard = jobs.lock().unwrap();
        let mut record = guard.jobs.iter().find(|j| j.id() == job_id).unwrap().clone();
        record.facts.id = new_id;
        record.namespace = namespace.map(str::to_string);
        guard.schedule(record, false);
    }

    #[test]
    fn release_all_refs_releases_each_live_job_service_binding() {
        let mut host = ServiceHost::new();
        let bind = Arc::new(Mutex::new(crate::job_bind::JobBindState::new()));
        let shared = BinderId(crate::host::GUEST_BINDER_TAG | 0x91);
        {
            let mut guard = bind.lock().unwrap();
            for (index, class) in ["a.JobA", "a.JobB"].iter().enumerate() {
                guard.bindings.insert(
                    ("a".to_string(), (*class).to_string()),
                    crate::job_bind::ServiceBinding {
                        package: "a".into(),
                        class: (*class).to_string(),
                        owner_tag: 0,
                        app_thread: crate::host::GUEST_BINDER_TAG | 0x44,
                        token: 0x1000 + index as u64,
                        service_binder: Some(shared.0),
                        queued_job_execs: Vec::new(),
                        active_execs: Vec::new(),
                    },
                );
            }
        }
        host.set_job_bind_state(Some(Arc::clone(&bind)));
        host.retain_binder(shared);
        host.retain_binder(shared);
        assert_eq!(host.held_refs(shared), 2);
        let released = host.release_all_refs();
        assert_eq!(released.iter().filter(|b| **b == shared).count(), 2);
        assert_eq!(host.held_refs(shared), 0);
    }

    #[test]
    fn duplicate_publish_service_does_not_leak_and_replacement_releases_old_binder() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 30);
        let (_exec, token, job_service, _cb) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 30}), 0x81);
        assert_eq!(host.held_refs(job_service), 1);

        publish_job_service(&mut host, token, job_service);
        assert_eq!(host.held_refs(job_service), 1);
        assert!(host.take_deliveries().is_empty());

        let replacement = BinderId(crate::host::GUEST_BINDER_TAG | 0x82);
        publish_job_service(&mut host, token, replacement);
        assert_eq!(host.held_refs(job_service), 0);
        assert_eq!(host.held_refs(replacement), 1);

        registry.detach_live(&mut host, MODULE_ID).expect("detach");
        assert_eq!(host.held_refs(replacement), 0);
    }

    #[test]
    fn run_rejects_clip_data_and_undecodable_extras_before_binding() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 40);
        let _ = host.take_deliveries();
        let jobs = host.job_state().unwrap();
        {
            let mut guard = jobs.lock().unwrap();
            let mut clip = guard.jobs[0].clone();
            clip.facts.id = 41;
            clip.facts.has_clip = true;
            let mut raw = Parcel::new();
            raw.write_int32(41);
            raw.write_int32(-1);
            raw.write_int32(-1);
            clip.raw = raw.marshall();
            guard.schedule(clip, false);

            let mut opaque = guard.jobs[0].clone();
            opaque.facts.id = 42;
            let mut raw = Parcel::new();
            raw.write_int32(42);
            let len_at = raw.data_size();
            raw.write_int32(0);
            raw.write_int32(crate::parcelable::BUNDLE_MAGIC as i32);
            let payload_start = raw.data_size();
            raw.write_int32(1);
            raw.write_string16("nested").unwrap();
            raw.write_int32(10);
            raw.write_int32(0);
            raw.write_int32(crate::parcelable::BUNDLE_MAGIC as i32);
            let payload_end = raw.data_size();
            raw.set_data_position(len_at);
            raw.write_int32(i32::try_from(payload_end - payload_start).unwrap());
            raw.set_data_position(payload_end);
            raw.write_int32(-1);
            opaque.raw = raw.marshall();
            guard.schedule(opaque, false);
        }

        let clip_err = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 41}))
            .unwrap_err();
        assert!(
            matches!(clip_err, ServiceError::UnsupportedAndroidApi { ref method, .. } if method.contains("ClipData"))
        );
        assert_eq!(clip_err.code(), crate::error::codes::UNSUPPORTED_ANDROID_API);
        assert!(host.take_deliveries().is_empty());

        let extras_err = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 42}))
            .unwrap_err();
        assert!(
            matches!(extras_err, ServiceError::UnsupportedAndroidApi { ref method, .. } if method.starts_with("getExtras"))
        );
        assert!(host.take_deliveries().is_empty());
        assert_eq!(host.job_bind_state().unwrap().lock().unwrap().execs.len(), 0);
        assert_eq!(jobs.lock().unwrap().jobs.len(), 3);
    }

    #[test]
    fn guest_exit_during_run_keeps_an_honest_aborted_result_for_finalize() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        let app_thread = setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 50);
        let (exec_id, _token, job_service, _cb) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 50}), 0x83);
        let waiter = host.job_exec_wait(exec_id).unwrap();

        host.service_process_died(crate::atms::process_tag_of(app_thread.0));
        let status = waiter.status();
        assert!(status.aborted && status.guest_exited);
        assert_eq!(host.held_refs(job_service), 0);
        assert!(host.job_exec_wait(exec_id).unwrap().status().guest_exited);

        let err = finalize_exec(&mut host, exec_id, "run", false, true).unwrap_err();
        assert!(matches!(err, ServiceError::IllegalState { ref detail, .. } if detail.contains("guest_exited=true")));
        let again = finalize_exec(&mut host, exec_id, "run", false, true).unwrap_err();
        assert!(matches!(again, ServiceError::BadRequest { .. }));
        assert_eq!(host.job_state().unwrap().lock().unwrap().jobs.len(), 1);
    }

    #[test]
    fn shared_service_start_timeout_stops_only_the_timed_out_job_and_blocks_redispatch() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 60);
        reschedule_copy(&host, 60, 61, None);
        let (exec_a, _token, job_service, cb_a) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 60}), 0x84);
        call_job_callback_bool(&mut host, cb_a, crate::job_bind::CODE_CB_ACK_START, 60, true);
        assert_eq!(
            finalize_exec(&mut host, exec_a, "run", false, false).unwrap()["outcome"],
            "running"
        );

        let plan_b = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 61}))
            .unwrap();
        let exec_b = plan_b["_pending_exec_id"].as_u64().unwrap();
        let start_b = host.take_deliveries();
        assert_eq!(start_b.len(), 1);
        let cb_b = read_start_or_stop_params(&start_b[0])
            .field(5)
            .and_then(crate::value::Value::as_binder)
            .unwrap();

        let err = finalize_exec(&mut host, exec_b, "run", true, false).unwrap_err();
        assert_eq!(err.code(), crate::error::codes::JOB_START_TIMEOUT);
        let stop = host.take_deliveries();
        assert_eq!(stop.len(), 1);
        assert_eq!(stop[0].method, "stopJob");
        assert_eq!(stop[0].target, job_service);
        let stop_params = read_start_or_stop_params(&stop[0]);
        assert_eq!(stop_params.field(0), Some(&crate::value::Value::Int(61)));
        assert_eq!(
            stop_params.field(12),
            Some(&crate::value::Value::Int(crate::job_bind::STOP_REASON_TIMEOUT))
        );
        assert_eq!(host.held_refs(job_service), 1);

        let retry = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 61}))
            .unwrap_err();
        assert!(matches!(retry, ServiceError::ModuleRejected { ref detail, .. } if detail.contains("already running")));
        assert!(host.take_deliveries().is_empty());
        let status = registry
            .control(&mut host, MODULE_ID, "status", &json!({}))
            .unwrap();
        assert_eq!(status["running_jobs"], 2);

        call_job_callback_bool(&mut host, cb_b, crate::job_bind::CODE_CB_ACK_STOP, 61, false);
        assert!(host.take_deliveries().is_empty());
        let status = registry
            .control(&mut host, MODULE_ID, "status", &json!({}))
            .unwrap();
        assert_eq!(status["running_jobs"], 1);
        assert_eq!(host.held_refs(job_service), 1);

        let plan_b2 = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 61}))
            .unwrap();
        assert!(plan_b2["_pending_exec_id"].as_u64().is_some());
        let restart = host.take_deliveries();
        assert_eq!(restart.len(), 1);
        assert_eq!(restart[0].method, "startJob");
    }

    #[test]
    fn late_start_timeout_stop_ack_with_reschedule_records_backoff_once() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 62);
        reschedule_copy(&host, 62, 63, None);
        let jobs = host.job_state().unwrap();
        {
            let mut guard = jobs.lock().unwrap();
            let job = guard.jobs.iter_mut().find(|j| j.id() == 63).unwrap();
            job.facts.initial_backoff_ms = 10_000;
            job.facts.backoff_policy = crate::job_scheduler::BACKOFF_POLICY_LINEAR;
        }
        let (exec_a, _token, _job_service, cb_a) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 62}), 0x95);
        call_job_callback_bool(&mut host, cb_a, crate::job_bind::CODE_CB_ACK_START, 62, true);
        assert_eq!(
            finalize_exec(&mut host, exec_a, "run", false, false).unwrap()["outcome"],
            "running"
        );

        let plan_b = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 63}))
            .unwrap();
        let exec_b = plan_b["_pending_exec_id"].as_u64().unwrap();
        let start_b = host.take_deliveries();
        let cb_b = read_start_or_stop_params(&start_b[0])
            .field(5)
            .and_then(crate::value::Value::as_binder)
            .unwrap();
        let err = finalize_exec(&mut host, exec_b, "run", true, false).unwrap_err();
        assert_eq!(err.code(), crate::error::codes::JOB_START_TIMEOUT);
        let _ = host.take_deliveries();
        {
            let guard = jobs.lock().unwrap();
            let pending = guard.get(uid, None, 63).unwrap();
            assert_eq!(pending.attempt, 0);
            assert_eq!(pending.reschedule_in_ms, None);
        }

        let before = crate::intents::now_ms();
        call_job_callback_bool(&mut host, cb_b, crate::job_bind::CODE_CB_ACK_STOP, 63, true);
        {
            let guard = jobs.lock().unwrap();
            let pending = guard.get(uid, None, 63).unwrap();
            assert_eq!(pending.attempt, 1);
            assert_eq!(pending.reschedule_in_ms, Some(10_000));
            assert!(pending.eligible_at_ms.unwrap() >= before + 10_000);
        }

        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .unwrap();
        let for_63: Vec<_> = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["job_id"] == 63)
            .collect();
        assert_eq!(for_63.len(), 1);
        assert_eq!(for_63[0]["outcome"], "timeout");
    }

    #[test]
    fn forced_run_that_times_out_keeps_its_constraint_context() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 210);
        {
            let jobs = host.job_state().unwrap();
            let mut guard = jobs.lock().unwrap();
            let job = guard.jobs.iter_mut().find(|j| j.id() == 210).unwrap();
            job.facts.has_network_request = true;
            job.facts.required_network_capabilities =
                (1i64 << CAP_INTERNET) | (1i64 << CAP_VALIDATED);
        }
        let (exec_id, _token, _js, _cb) = plan_and_bind(
            &mut host,
            &mut registry,
            json!({"job_id": 210, "force": ["connectivity"]}),
            0x96,
        );
        let err = finalize_exec(&mut host, exec_id, "run", true, false).unwrap_err();
        assert_eq!(err.code(), crate::error::codes::JOB_START_TIMEOUT);

        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .unwrap();
        let timeout = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["job_id"] == 210 && e["outcome"] == "timeout")
            .unwrap();
        assert_eq!(timeout["forced"], json!(["connectivity"]));
        assert_eq!(timeout["constraints"]["forced"], json!(["connectivity"]));
        assert_eq!(timeout["constraints"]["unsatisfied"], json!(["connectivity"]));
        assert_eq!(timeout["battery_source"], "none");
        assert_eq!(timeout["connectivity_source"], "core");
    }

    #[test]
    fn completion_only_removes_the_schedule_generation_that_ran() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 70);
        let jobs = host.job_state().unwrap();

        let (exec_id, _token, _svc, cb) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 70}), 0x85);
        reschedule_copy(&host, 70, 70, None);
        let replacement_seq = jobs.lock().unwrap().get(uid, None, 70).unwrap().seq;
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_ACK_START, 70, false);
        let out = finalize_exec(&mut host, exec_id, "run", false, false).unwrap();
        assert_eq!(out["outcome"], "finished");
        assert_eq!(
            jobs.lock().unwrap().get(uid, None, 70).map(|j| j.seq),
            Some(replacement_seq)
        );
        let _ = host.take_deliveries();

        let (exec_id, _token, _svc, cb) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 70}), 0x86);
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_ACK_START, 70, false);
        finalize_exec(&mut host, exec_id, "run", false, false).unwrap();
        assert!(jobs.lock().unwrap().get(uid, None, 70).is_none());
    }

    #[test]
    fn async_job_finished_updates_the_store_before_replying() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 80);
        reschedule_copy(&host, 80, 81, None);
        let jobs = host.job_state().unwrap();

        let (exec_id, _token, job_service, cb) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 80}), 0x87);
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_ACK_START, 80, true);
        assert_eq!(
            finalize_exec(&mut host, exec_id, "run", false, false).unwrap()["outcome"],
            "running"
        );
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_JOB_FINISHED, 80, false);
        assert!(jobs.lock().unwrap().get(uid, None, 80).is_none());
        assert_eq!(host.held_refs(job_service), 0);
        let unbind = host.take_deliveries();
        assert_eq!(unbind.len(), 2);
        assert_eq!(unbind[0].method, "scheduleUnbindService");

        let plan = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 81}))
            .unwrap();
        let exec2 = plan["_pending_exec_id"].as_u64().unwrap();
        let d = host.take_deliveries();
        let mut p = d[1].data.clone();
        p.set_data_position(0);
        p.enforce_interface(crate::service_bind::APP_THREAD).unwrap();
        let token = p.read_strong_binder().unwrap().unwrap();
        publish_job_service(&mut host, token, BinderId(crate::host::GUEST_BINDER_TAG | 0x88));
        let s = host.take_deliveries();
        let cb2 = read_start_or_stop_params(&s[0])
            .field(5)
            .and_then(crate::value::Value::as_binder)
            .unwrap();
        call_job_callback_bool(&mut host, cb2, crate::job_bind::CODE_CB_ACK_START, 81, true);
        finalize_exec(&mut host, exec2, "run", false, false).unwrap();
        reschedule_copy(&host, 81, 81, None);
        call_job_callback_bool(&mut host, cb2, crate::job_bind::CODE_CB_JOB_FINISHED, 81, false);
        assert!(jobs.lock().unwrap().get(uid, None, 81).is_some());

        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .unwrap();
        let finished = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["outcome"] == "finished")
            .count();
        assert_eq!(finished, 2);
    }

    #[test]
    fn stop_ack_after_job_finished_keeps_the_finished_result() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 90);
        let (exec_id, _token, _svc, cb) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 90}), 0x89);
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_ACK_START, 90, true);
        finalize_exec(&mut host, exec_id, "run", false, false).unwrap();

        let stop_plan = registry
            .control(&mut host, MODULE_ID, "stop", &json!({"job_id": 90}))
            .unwrap();
        let stop_exec = stop_plan["_pending_exec_id"].as_u64().unwrap();
        let _ = host.take_deliveries();
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_JOB_FINISHED, 90, false);
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_ACK_STOP, 90, true);
        let out = finalize_exec(&mut host, stop_exec, "stop", false, false).unwrap();
        assert_eq!(out["outcome"], "finished");
        assert_eq!(out["wants_reschedule"], false);
        assert!(host.job_state().unwrap().lock().unwrap().get(uid, None, 90).is_none());
    }

    #[test]
    fn explicit_null_namespace_selects_the_default_namespace() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 7);
        reschedule_copy(&host, 7, 7, Some("sync"));
        assert_eq!(host.job_state().unwrap().lock().unwrap().jobs.len(), 2);

        let ambiguous = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 7}))
            .unwrap_err();
        assert!(matches!(ambiguous, ServiceError::ModuleRejected { ref detail, .. } if detail.contains("ambiguous")));
        let bad = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 7, "namespace": 3}))
            .unwrap_err();
        assert!(matches!(bad, ServiceError::ModuleRejected { ref detail, .. } if detail.contains("`namespace`")));
        let bad_stop = registry
            .control(&mut host, MODULE_ID, "stop", &json!({"job_id": 7, "namespace": true}))
            .unwrap_err();
        assert!(matches!(bad_stop, ServiceError::ModuleRejected { ref detail, .. } if detail.contains("`namespace`")));

        let (exec_id, _token, _svc, cb) = plan_and_bind(
            &mut host,
            &mut registry,
            json!({"job_id": 7, "namespace": null}),
            0x8a,
        );
        {
            let bind = host.job_bind_state().unwrap();
            let guard = bind.lock().unwrap();
            assert_eq!(guard.execs[&exec_id].job_key.namespace, None);
        }
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_ACK_START, 7, true);
        finalize_exec(&mut host, exec_id, "run", false, false).unwrap();

        let not_running = registry
            .control(&mut host, MODULE_ID, "stop", &json!({"job_id": 7, "namespace": "sync"}))
            .unwrap_err();
        assert!(matches!(not_running, ServiceError::ModuleRejected { ref detail, .. } if detail.contains("not currently running")));
        let stop = registry
            .control(&mut host, MODULE_ID, "stop", &json!({"job_id": 7, "namespace": null}))
            .unwrap();
        assert_eq!(stop["_pending_exec_id"].as_u64(), Some(exec_id));
    }

    fn publish_null_job_service(host: &mut ServiceHost, token: BinderId) -> ServiceError {
        let am = host.check_service("activity").unwrap().unwrap();
        let method = raydo_aidl::lookup_by_name("android.app.IActivityManager", "publishService")
            .unwrap();
        let mut data = crate::codec::build_request(
            "android.app.IActivityManager",
            method,
            &[
                crate::value::Value::Binder(Some(token)),
                crate::value::Value::Parcelable(Parcelable::Null),
                crate::value::Value::Binder(None),
            ],
        )
        .unwrap();
        data.set_data_position(0);
        let mut reply = Parcel::new();
        host.transact(am, method.code, &mut data, &mut reply, 0)
            .expect_err("null publishService is rejected")
    }

    fn start_on_shared_binding(
        host: &mut ServiceHost,
        registry: &mut ModuleRegistry,
        job_id: i32,
    ) -> (u64, BinderId) {
        let plan = registry
            .control(host, MODULE_ID, "run", &json!({"job_id": job_id}))
            .unwrap();
        let exec_id = plan["_pending_exec_id"].as_u64().unwrap();
        let start = host.take_deliveries();
        assert_eq!(start.len(), 1);
        assert_eq!(start[0].method, "startJob");
        let cb = read_start_or_stop_params(&start[0])
            .field(5)
            .and_then(crate::value::Value::as_binder)
            .unwrap();
        (exec_id, cb)
    }

    fn bind_token(host: &mut ServiceHost) -> BinderId {
        let d = host.take_deliveries();
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].method, "scheduleCreateService");
        assert_eq!(d[1].method, "scheduleBindService");
        let mut p = d[1].data.clone();
        p.set_data_position(0);
        p.enforce_interface(crate::service_bind::APP_THREAD).unwrap();
        p.read_strong_binder().unwrap().unwrap()
    }

    #[test]
    fn null_publication_retires_running_exec_and_fails_a_waiting_run() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 100);
        let (exec_id, token, job_service, cb) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 100}), 0x8b);
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_ACK_START, 100, true);
        assert_eq!(
            finalize_exec(&mut host, exec_id, "run", false, false).unwrap()["outcome"],
            "running"
        );

        let err = publish_null_job_service(&mut host, token);
        assert!(matches!(err, ServiceError::BadRequest { ref detail, .. } if detail.contains("null JobService")));
        assert_eq!(host.held_refs(job_service), 0);
        {
            let bind = host.job_bind_state().unwrap();
            let guard = bind.lock().unwrap();
            assert!(guard.execs.is_empty());
            assert!(guard.bindings.is_empty());
            assert!(guard.exited.is_empty());
            assert!(guard.stale_tokens.is_empty());
        }
        let status = registry
            .control(&mut host, MODULE_ID, "status", &json!({}))
            .unwrap();
        assert_eq!(status["running_jobs"], 0);

        let plan = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 100}))
            .unwrap();
        let exec2 = plan["_pending_exec_id"].as_u64().unwrap();
        let token2 = bind_token(&mut host);
        let waiter = host.job_exec_wait(exec2).unwrap();
        assert!(!waiter.status().settled);

        publish_null_job_service(&mut host, token2);
        let status = waiter.status();
        assert!(status.aborted && !status.guest_exited);
        assert!(host.job_exec_wait(exec2).unwrap().status().aborted);
        let err = finalize_exec(&mut host, exec2, "run", false, false).unwrap_err();
        assert!(matches!(err, ServiceError::IllegalState { ref detail, .. } if detail.contains("guest_exited=false")));
        assert!(host.job_exec_wait(exec2).is_none());
        assert!(host.job_bind_state().unwrap().lock().unwrap().execs.is_empty());
        assert_eq!(host.job_state().unwrap().lock().unwrap().jobs.len(), 1);
    }

    #[test]
    fn timed_out_stop_on_shared_binding_releases_when_the_last_live_sibling_retires() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 110);
        reschedule_copy(&host, 110, 111, None);
        let (exec_a, _token, job_service, cb_a) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 110}), 0x8c);
        call_job_callback_bool(&mut host, cb_a, crate::job_bind::CODE_CB_ACK_START, 110, true);
        finalize_exec(&mut host, exec_a, "run", false, false).unwrap();
        let (exec_b, cb_b) = start_on_shared_binding(&mut host, &mut registry, 111);
        call_job_callback_bool(&mut host, cb_b, crate::job_bind::CODE_CB_ACK_START, 111, true);
        finalize_exec(&mut host, exec_b, "run", false, false).unwrap();

        let stop = registry
            .control(&mut host, MODULE_ID, "stop", &json!({"job_id": 111}))
            .unwrap();
        let stop_exec = stop["_pending_exec_id"].as_u64().unwrap();
        assert_eq!(host.take_deliveries()[0].method, "stopJob");
        let err = finalize_exec(&mut host, stop_exec, "stop", true, false).unwrap_err();
        assert_eq!(err.code(), crate::error::codes::JOB_STOP_TIMEOUT);
        assert!(host.take_deliveries().is_empty());
        assert_eq!(host.held_refs(job_service), 1);

        let rerun = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 111}))
            .unwrap_err();
        assert!(matches!(rerun, ServiceError::ModuleRejected { ref detail, .. } if detail.contains("already running")));
        let restop = registry
            .control(&mut host, MODULE_ID, "stop", &json!({"job_id": 111}))
            .unwrap_err();
        assert!(matches!(restop, ServiceError::ModuleRejected { ref detail, .. } if detail.contains("not currently running")));
        assert!(host.take_deliveries().is_empty());
        let status = registry
            .control(&mut host, MODULE_ID, "status", &json!({}))
            .unwrap();
        assert_eq!(status["running_jobs"], 2);

        call_job_callback_bool(&mut host, cb_a, crate::job_bind::CODE_CB_JOB_FINISHED, 110, false);
        let unbind = host.take_deliveries();
        assert_eq!(unbind.len(), 2);
        assert_eq!(unbind[0].method, "scheduleUnbindService");
        assert_eq!(unbind[1].method, "scheduleStopService");
        assert_eq!(host.held_refs(job_service), 0);
        {
            let bind = host.job_bind_state().unwrap();
            let guard = bind.lock().unwrap();
            assert!(guard.execs.is_empty());
            assert!(guard.bindings.is_empty());
        }
        let status = registry
            .control(&mut host, MODULE_ID, "status", &json!({}))
            .unwrap();
        assert_eq!(status["running_jobs"], 0);

        registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 111}))
            .unwrap();
        bind_token(&mut host);
    }

    #[test]
    fn late_explicit_stop_ack_applies_its_result_but_start_timeout_ack_keeps_the_job() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 120);
        reschedule_copy(&host, 120, 121, None);
        reschedule_copy(&host, 120, 122, None);
        let jobs = host.job_state().unwrap();
        let (exec_a, _token, job_service, cb_a) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 120}), 0x8d);
        call_job_callback_bool(&mut host, cb_a, crate::job_bind::CODE_CB_ACK_START, 120, true);
        finalize_exec(&mut host, exec_a, "run", false, false).unwrap();
        let (exec_b, cb_b) = start_on_shared_binding(&mut host, &mut registry, 121);
        call_job_callback_bool(&mut host, cb_b, crate::job_bind::CODE_CB_ACK_START, 121, true);
        finalize_exec(&mut host, exec_b, "run", false, false).unwrap();

        registry
            .control(&mut host, MODULE_ID, "stop", &json!({"job_id": 121}))
            .unwrap();
        let _ = host.take_deliveries();
        let err = finalize_exec(&mut host, exec_b, "stop", true, false).unwrap_err();
        assert_eq!(err.code(), crate::error::codes::JOB_STOP_TIMEOUT);
        assert!(jobs.lock().unwrap().get(uid, None, 121).is_some());

        call_job_callback_bool(&mut host, cb_b, crate::job_bind::CODE_CB_ACK_STOP, 121, false);
        assert!(jobs.lock().unwrap().get(uid, None, 121).is_none());
        assert!(host.take_deliveries().is_empty());
        assert_eq!(host.held_refs(job_service), 1);
        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .unwrap();
        let stopped: Vec<&Value> = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "job_stopped" && e["job_id"] == 121)
            .collect();
        assert_eq!(stopped.len(), 2);
        assert_eq!(stopped[0]["outcome"], "timeout");
        assert_eq!(stopped[1]["outcome"], "stopped");
        assert_eq!(stopped[1]["wants_reschedule"], false);
        let status = registry
            .control(&mut host, MODULE_ID, "status", &json!({}))
            .unwrap();
        assert_eq!(status["running_jobs"], 1);

        let (exec_c, cb_c) = start_on_shared_binding(&mut host, &mut registry, 122);
        let err = finalize_exec(&mut host, exec_c, "run", true, false).unwrap_err();
        assert_eq!(err.code(), crate::error::codes::JOB_START_TIMEOUT);
        assert_eq!(host.take_deliveries()[0].method, "stopJob");
        call_job_callback_bool(&mut host, cb_c, crate::job_bind::CODE_CB_ACK_STOP, 122, false);
        assert!(jobs.lock().unwrap().get(uid, None, 122).is_some());
        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .unwrap();
        assert!(!events["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["job_id"] == 122 && e["outcome"] == "stopped"));
        let status = registry
            .control(&mut host, MODULE_ID, "status", &json!({}))
            .unwrap();
        assert_eq!(status["running_jobs"], 1);
    }

    fn make_record(pkg: &str, uid: i32, id: i32, facts: JobInfoFacts) -> JobRecord {
        JobRecord {
            namespace: None,
            uid,
            package: pkg.to_string(),
            facts,
            raw: Vec::new(),
            work_items: 0,
            scheduled_at_ms: 1_000,
            seq: 1,
            attempt: 0,
            reschedule_in_ms: None,
            eligible_at_ms: None,
        }
    }

    #[test]
    fn constraint_evaluator_truth_table_covers_connectivity_battery_deadline_and_force() {
        let core_up = ConnectivitySnapshot {
            source: ConnectivitySource::CoreDefault,
            connected: true,
            offline: false,
            capabilities_bits: crate::connectivity::capabilities_bits_for(false),
            transport_bits: 1i64 << TRANSPORT_WIFI,
            internet: true,
            validated: false,
            not_metered: true,
            not_roaming: true,
        };
        let net_online = ConnectivitySnapshot {
            source: ConnectivitySource::NetworkModule,
            connected: true,
            offline: false,
            capabilities_bits: crate::connectivity::capabilities_bits_for(true),
            transport_bits: 1i64 << TRANSPORT_WIFI,
            internet: true,
            validated: true,
            not_metered: true,
            not_roaming: true,
        };
        let net_offline = ConnectivitySnapshot {
            source: ConnectivitySource::NetworkModule,
            connected: false,
            offline: true,
            capabilities_bits: 0,
            transport_bits: 0,
            internet: false,
            validated: false,
            not_metered: false,
            not_roaming: false,
        };

        let net_job = make_record(
            "dev.raydo.app",
            10001,
            1,
            JobInfoFacts {
                id: 1,
                service_package: "dev.raydo.app".into(),
                service_class: "dev.raydo.app.Job".into(),
                has_network_request: true,
                required_network_capabilities: (1i64 << CAP_INTERNET)
                    | (1i64 << CAP_VALIDATED)
                    | (1i64 << CAP_NOT_METERED)
                    | (1i64 << CAP_NOT_ROAMING),
                ..JobInfoFacts::default()
            },
        );

        let e_core = evaluate_job_constraints(core_up, None, &net_job, 2_000, &ForceSelection::None);
        assert_eq!(e_core.context.unsatisfied, vec!["connectivity"]);
        assert_eq!(e_core.context.satisfied, vec!["unmetered", "not_roaming"]);
        assert_eq!(e_core.unforced_unsatisfied, vec!["connectivity"]);
        assert!(!e_core.context.provide_network);

        let e_offline =
            evaluate_job_constraints(net_offline, None, &net_job, 2_000, &ForceSelection::None);
        assert_eq!(
            e_offline.context.unsatisfied,
            vec!["connectivity", "unmetered", "not_roaming"]
        );
        assert!(!e_offline.context.provide_network);

        let e_online =
            evaluate_job_constraints(net_online, None, &net_job, 2_000, &ForceSelection::None);
        assert!(e_online.context.unsatisfied.is_empty());
        assert_eq!(
            e_online.context.satisfied,
            vec!["connectivity", "unmetered", "not_roaming"]
        );
        assert!(e_online.context.provide_network);

        let e_forced_named = evaluate_job_constraints(
            core_up,
            None,
            &net_job,
            2_000,
            &ForceSelection::Named(vec!["connectivity".into()]),
        );
        assert!(e_forced_named.unforced_unsatisfied.is_empty());
        assert_eq!(e_forced_named.context.forced, vec!["connectivity"]);
        assert!(!e_forced_named.context.provide_network);

        let bat_job = make_record(
            "dev.raydo.app",
            10001,
            2,
            JobInfoFacts {
                id: 2,
                service_package: "dev.raydo.app".into(),
                service_class: "dev.raydo.app.Job".into(),
                constraint_flags: CONSTRAINT_CHARGING
                    | CONSTRAINT_BATTERY_NOT_LOW
                    | CONSTRAINT_DEVICE_IDLE
                    | CONSTRAINT_STORAGE_NOT_LOW,
                ..JobInfoFacts::default()
            },
        );

        let e_bat_off =
            evaluate_job_constraints(core_up, None, &bat_job, 2_000, &ForceSelection::None);
        assert_eq!(
            e_bat_off.context.unknown,
            vec!["charging", "battery_not_low", "device_idle", "storage_not_low"]
        );
        assert_eq!(e_bat_off.unforced_unknown.len(), 4);
        assert_eq!(e_bat_off.context.battery_source, "none");

        let e_bat_forced =
            evaluate_job_constraints(core_up, None, &bat_job, 2_000, &ForceSelection::All);
        assert!(e_bat_forced.unforced_unknown.is_empty());
        assert_eq!(
            e_bat_forced.context.forced,
            vec!["charging", "battery_not_low", "device_idle", "storage_not_low"]
        );

        let bat_bad = BatteryState {
            charging: false,
            level: 10,
            idle: false,
            storage_low: true,
            low: true,
            ..BatteryState::default()
        };
        let e_bat_unsat = evaluate_job_constraints(
            core_up,
            Some(&bat_bad),
            &bat_job,
            2_000,
            &ForceSelection::None,
        );
        assert_eq!(
            e_bat_unsat.context.unsatisfied,
            vec!["charging", "battery_not_low", "device_idle", "storage_not_low"]
        );
        assert!(e_bat_unsat.context.unknown.is_empty());
        assert_eq!(e_bat_unsat.context.battery_source, "system.battery");

        let bat_good = BatteryState {
            charging: true,
            level: 90,
            idle: true,
            storage_low: false,
            ..BatteryState::default()
        };
        let e_bat_sat = evaluate_job_constraints(
            core_up,
            Some(&bat_good),
            &bat_job,
            2_000,
            &ForceSelection::None,
        );
        assert_eq!(
            e_bat_sat.context.satisfied,
            vec!["charging", "battery_not_low", "device_idle", "storage_not_low"]
        );
        assert!(e_bat_sat.blocked_by.is_empty());

        let deadline_job = make_record(
            "dev.raydo.app",
            10001,
            3,
            JobInfoFacts {
                id: 3,
                service_package: "dev.raydo.app".into(),
                service_class: "dev.raydo.app.Job".into(),
                has_network_request: true,
                required_network_capabilities: (1i64 << CAP_INTERNET) | (1i64 << CAP_VALIDATED),
                constraint_flags: CONSTRAINT_CHARGING,
                has_late_constraint: true,
                max_execution_delay_ms: 500,
                ..JobInfoFacts::default()
            },
        );
        let e_before_deadline =
            evaluate_job_constraints(core_up, None, &deadline_job, 1_200, &ForceSelection::None);
        assert!(!e_before_deadline.context.deadline_overridden);
        assert_eq!(e_before_deadline.blocked_by, vec!["connectivity", "charging"]);

        let e_after_deadline =
            evaluate_job_constraints(core_up, None, &deadline_job, 1_600, &ForceSelection::None);
        assert!(e_after_deadline.context.deadline_overridden);
        assert!(e_after_deadline.blocked_by.is_empty());
        assert!(e_after_deadline.unforced_unsatisfied.is_empty());
        assert!(e_after_deadline.unforced_unknown.is_empty());
    }

    fn online_snapshot() -> ConnectivitySnapshot {
        ConnectivitySnapshot {
            source: ConnectivitySource::NetworkModule,
            connected: true,
            offline: false,
            capabilities_bits: crate::connectivity::capabilities_bits_for(true),
            transport_bits: 1i64 << TRANSPORT_WIFI,
            internet: true,
            validated: true,
            not_metered: true,
            not_roaming: true,
        }
    }

    fn network_job(id: i32, required: i64, forbidden: i64, transports: i64) -> JobRecord {
        make_record(
            "dev.raydo.app",
            10001,
            id,
            JobInfoFacts {
                id,
                service_package: "dev.raydo.app".into(),
                service_class: "dev.raydo.app.Job".into(),
                has_network_request: true,
                required_network_capabilities: required,
                forbidden_network_capabilities: forbidden,
                required_network_transports: transports,
                ..JobInfoFacts::default()
            },
        )
    }

    #[test]
    fn connectivity_checks_every_required_forbidden_and_transport_bit() {
        let online = online_snapshot();
        let base = (1i64 << CAP_INTERNET) | (1i64 << CAP_VALIDATED);

        let congested = ConnectivitySnapshot {
            capabilities_bits: online.capabilities_bits & !(1i64 << CAP_NOT_CONGESTED),
            ..online
        };
        let wants_uncongested = network_job(1, base | (1i64 << CAP_NOT_CONGESTED), 0, 0);
        let e = evaluate_job_constraints(online, None, &wants_uncongested, 2_000, &ForceSelection::None);
        assert_eq!(e.context.satisfied, vec!["connectivity"]);
        assert!(e.context.provide_network);
        let e = evaluate_job_constraints(congested, None, &wants_uncongested, 2_000, &ForceSelection::None);
        assert_eq!(e.context.unsatisfied, vec!["connectivity"]);
        assert_eq!(e.unforced_unsatisfied, vec!["connectivity"]);
        assert!(!e.context.provide_network);

        let wants_mms = network_job(2, base | 1i64, 0, 0);
        let e = evaluate_job_constraints(online, None, &wants_mms, 2_000, &ForceSelection::None);
        assert_eq!(e.context.unsatisfied, vec!["connectivity"]);

        let forbids_not_vpn = network_job(3, base, 1i64 << crate::connectivity::CAP_NOT_VPN, 0);
        let e = evaluate_job_constraints(online, None, &forbids_not_vpn, 2_000, &ForceSelection::None);
        assert_eq!(e.context.unsatisfied, vec!["connectivity"]);

        let cellular_only = network_job(4, base, 0, 1i64);
        let e = evaluate_job_constraints(online, None, &cellular_only, 2_000, &ForceSelection::None);
        assert_eq!(e.context.unsatisfied, vec!["connectivity"]);
        assert!(!e.context.provide_network);

        let cellular_or_wifi = network_job(5, base, 0, 1i64 | (1i64 << TRANSPORT_WIFI));
        let e = evaluate_job_constraints(online, None, &cellular_or_wifi, 2_000, &ForceSelection::None);
        assert_eq!(e.context.satisfied, vec!["connectivity"]);
    }

    #[test]
    fn opaque_network_request_is_unknown_and_needs_force() {
        let online = online_snapshot();
        let mut job = network_job(1, 0, 0, 0);
        job.facts.network_request_opaque = true;
        let e = evaluate_job_constraints(online, None, &job, 2_000, &ForceSelection::None);
        assert_eq!(e.context.unknown, vec!["connectivity"]);
        assert!(e.context.satisfied.is_empty());
        assert_eq!(e.unforced_unknown, vec!["connectivity"]);
        assert!(!e.context.provide_network);

        let forced = evaluate_job_constraints(
            online,
            None,
            &job,
            2_000,
            &ForceSelection::Named(vec!["connectivity".into()]),
        );
        assert!(forced.unforced_unknown.is_empty());
        assert_eq!(forced.context.forced, vec!["connectivity"]);
        assert!(!forced.context.provide_network);
    }

    #[test]
    fn zero_override_deadline_overrides_blockers() {
        let online = online_snapshot();
        let job = make_record(
            "dev.raydo.app",
            10001,
            1,
            JobInfoFacts {
                id: 1,
                service_package: "dev.raydo.app".into(),
                service_class: "dev.raydo.app.Job".into(),
                constraint_flags: CONSTRAINT_CHARGING,
                has_late_constraint: true,
                max_execution_delay_ms: 0,
                ..JobInfoFacts::default()
            },
        );
        let unplugged = BatteryState {
            charging: false,
            level: 90,
            ..BatteryState::default()
        };
        let e = evaluate_job_constraints(online, Some(&unplugged), &job, 1_000, &ForceSelection::None);
        assert_eq!(e.deadline_at_ms, Some(1_000));
        assert!(e.context.deadline_overridden);
        assert_eq!(e.context.unsatisfied, vec!["charging"]);
        assert!(e.blocked_by.is_empty());
        assert!(e.unforced_unsatisfied.is_empty());
        assert!(e.context.forced.is_empty());
    }

    #[test]
    fn failure_retry_drops_the_original_deadline_override() {
        let online = online_snapshot();
        let unplugged = BatteryState {
            charging: false,
            level: 90,
            ..BatteryState::default()
        };
        let mut state = JobState::new();
        state.schedule(
            make_record(
                "dev.raydo.app",
                10001,
                1,
                JobInfoFacts {
                    id: 1,
                    service_package: "dev.raydo.app".into(),
                    service_class: "dev.raydo.app.Job".into(),
                    constraint_flags: CONSTRAINT_CHARGING,
                    has_late_constraint: true,
                    max_execution_delay_ms: 500,
                    initial_backoff_ms: 10_000,
                    ..JobInfoFacts::default()
                },
            ),
            false,
        );
        let first = state.get(10001, None, 1).unwrap().clone();
        assert_eq!(first.attempt, 0);
        let e = evaluate_job_constraints(online, Some(&unplugged), &first, 2_000, &ForceSelection::None);
        assert!(e.context.deadline_overridden);
        assert!(e.unforced_unsatisfied.is_empty());

        let outcome = state
            .record_reschedule(10001, None, 1, first.seq, 2_000)
            .unwrap();
        assert_eq!(outcome.attempt, 1);
        let retry = state.get(10001, None, 1).unwrap().clone();
        let later = outcome.eligible_at_ms + 1;
        let e = evaluate_job_constraints(online, Some(&unplugged), &retry, later, &ForceSelection::None);
        assert!(!e.context.deadline_overridden);
        assert_eq!(e.deadline_at_ms, None);
        assert_eq!(e.blocked_by, vec!["charging"]);
        assert_eq!(e.unforced_unsatisfied, vec!["charging"]);
    }

    #[test]
    fn run_rejects_unsatisfied_without_binding_and_honors_force_labels_and_unknown_force_rejection() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 200);
        {
            let jobs = host.job_state().unwrap();
            let mut guard = jobs.lock().unwrap();
            let job = guard.jobs.iter_mut().find(|j| j.id() == 200).unwrap();
            job.facts.has_network_request = true;
            job.facts.required_network_capabilities =
                (1i64 << CAP_INTERNET) | (1i64 << CAP_VALIDATED);
            job.facts.extras_strings.push((
                "EXTRA_WORK_SPEC_ID".to_string(),
                "wm-spec-abc".to_string(),
            ));
        }

        let status = registry
            .control(&mut host, MODULE_ID, "status", &json!({}))
            .unwrap();
        assert_eq!(status["battery_source"], "none");
        assert_eq!(status["connectivity_source"], "core");

        let listed = registry
            .control(&mut host, MODULE_ID, "list", &json!({"kind": "jobs"}))
            .unwrap();
        assert_eq!(listed["jobs"][0]["blocked_by"], json!(["connectivity"]));
        assert_eq!(
            listed["jobs"][0]["constraints"]["unsatisfied"],
            json!(["connectivity"])
        );
        assert_eq!(listed["jobs"][0]["work_spec_id"], "wm-spec-abc");
        assert_eq!(listed["jobs"][0]["battery_source"], "none");
        assert_eq!(listed["jobs"][0]["connectivity_source"], "core");

        let bad_force = registry
            .control(
                &mut host,
                MODULE_ID,
                "run",
                &json!({"job_id": 200, "force": ["bogus_constraint"]}),
            )
            .unwrap_err();
        assert!(matches!(bad_force, ServiceError::ModuleRejected { .. }));

        let unsat_err = registry
            .control(&mut host, MODULE_ID, "run", &json!({"job_id": 200}))
            .unwrap_err();
        assert_eq!(unsat_err.code(), crate::error::codes::CONSTRAINT_UNSATISFIED);
        assert!(host.take_deliveries().is_empty());

        let (exec_id, _token, _js, cb) = plan_and_bind(
            &mut host,
            &mut registry,
            json!({"job_id": 200, "force": ["connectivity"]}),
            0x91,
        );
        call_job_callback_bool(&mut host, cb, crate::job_bind::CODE_CB_ACK_START, 200, false);
        let reply = finalize_exec(&mut host, exec_id, "run", false, false).unwrap();
        assert_eq!(reply["ran"], true);
        assert_eq!(reply["forced"], json!(["connectivity"]));
        assert_eq!(reply["constraints"]["forced"], json!(["connectivity"]));
        assert_eq!(reply["constraints"]["unsatisfied"], json!(["connectivity"]));
        assert_eq!(reply["battery_source"], "none");
        assert_eq!(reply["connectivity_source"], "core");

        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .unwrap();
        assert_eq!(events["events"][0]["forced"], json!(["connectivity"]));
    }

    #[test]
    fn backoff_reschedule_and_periodic_rearm_end_to_end() {
        let (mut host, mut registry, pkg, uid) = installed_host_and_registry();
        setup_job_exec_fixture(&mut host, &mut registry, &pkg, uid, 300);
        {
            let jobs = host.job_state().unwrap();
            let mut guard = jobs.lock().unwrap();
            let job = guard.jobs.iter_mut().find(|j| j.id() == 300).unwrap();
            job.facts.initial_backoff_ms = 10_000;
            job.facts.backoff_policy = crate::job_scheduler::BACKOFF_POLICY_LINEAR;
            job.facts.min_latency_ms = 0;
            job.facts.has_early_constraint = false;
        }

        let (exec1, _token, _js, cb1) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 300}), 0x92);
        call_job_callback_bool(&mut host, cb1, crate::job_bind::CODE_CB_ACK_START, 300, true);
        call_job_callback_bool(&mut host, cb1, crate::job_bind::CODE_CB_JOB_FINISHED, 300, true);
        let run1 = finalize_exec(&mut host, exec1, "run", false, false).unwrap();
        assert_eq!(run1["outcome"], "rescheduled");
        assert_eq!(run1["attempt"], 1);
        assert_eq!(run1["reschedule_in_ms"], 10_000);
        assert!(run1["eligible_at_ms"].as_u64().is_some());

        let list1 = registry
            .control(&mut host, MODULE_ID, "list", &json!({"kind": "jobs"}))
            .unwrap();
        assert_eq!(list1["jobs"][0]["attempt"], 1);
        assert_eq!(list1["jobs"][0]["reschedule_in_ms"], 10_000);

        let (exec2, cb2) = start_on_shared_binding_or_new(&mut host, &mut registry, 300, 0x93);
        call_job_callback_bool(&mut host, cb2, crate::job_bind::CODE_CB_ACK_START, 300, true);
        let run2_ongoing = finalize_exec(&mut host, exec2, "run", false, false).unwrap();
        assert_eq!(run2_ongoing["outcome"], "running");
        call_job_callback_bool(&mut host, cb2, crate::job_bind::CODE_CB_JOB_FINISHED, 300, true);
        let _ = host.take_deliveries();

        let list2 = registry
            .control(&mut host, MODULE_ID, "list", &json!({"kind": "jobs"}))
            .unwrap();
        assert_eq!(list2["jobs"][0]["attempt"], 2);
        assert_eq!(list2["jobs"][0]["reschedule_in_ms"], 20_000);

        let events = registry
            .control(&mut host, MODULE_ID, "events", &json!({}))
            .unwrap();
        let last_event = events["events"].as_array().unwrap().last().unwrap();
        assert_eq!(last_event["outcome"], "rescheduled");
        assert_eq!(last_event["attempt"], 2);
        assert_eq!(last_event["reschedule_in_ms"], 20_000);

        reschedule_copy(&host, 300, 301, None);
        {
            let jobs = host.job_state().unwrap();
            let mut guard = jobs.lock().unwrap();
            let periodic = guard.jobs.iter_mut().find(|j| j.id() == 301).unwrap();
            periodic.facts.periodic = true;
            periodic.facts.interval_ms = 900_000;
            periodic.facts.flex_ms = 900_000;
            periodic.attempt = 2;
        }
        let (exec_p, _tok_p, _js_p, cb_p) =
            plan_and_bind(&mut host, &mut registry, json!({"job_id": 301}), 0x94);
        call_job_callback_bool(&mut host, cb_p, crate::job_bind::CODE_CB_ACK_START, 301, false);
        let run_p = finalize_exec(&mut host, exec_p, "run", false, false).unwrap();
        assert_eq!(run_p["outcome"], "finished");
        assert_eq!(run_p["rearmed"], true);
        assert_eq!(run_p["attempt"], 0);
        assert!(run_p["next_eligible_at_ms"].as_u64().is_some());

        let list_p = registry
            .control(&mut host, MODULE_ID, "list", &json!({"kind": "jobs"}))
            .unwrap();
        let p_entry = list_p["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == 301)
            .unwrap();
        assert_eq!(p_entry["attempt"], 0);
        assert!(p_entry["eligible_at_ms"].as_u64().is_some());
    }

    fn start_on_shared_binding_or_new(
        host: &mut ServiceHost,
        registry: &mut ModuleRegistry,
        job_id: i32,
        binder_tag: u64,
    ) -> (u64, BinderId) {
        let _ = host.take_deliveries();
        let res = registry
            .control(host, MODULE_ID, "run", &json!({"job_id": job_id}))
            .unwrap();
        let exec_id = res["_pending_exec_id"].as_u64().unwrap();
        let deliveries = host.take_deliveries();
        if let Some(bind_delivery) = deliveries.iter().find(|d| d.method == "scheduleBindService") {
            let mut p = bind_delivery.data.clone();
            p.set_data_position(0);
            p.enforce_interface(crate::service_bind::APP_THREAD).unwrap();
            let token = p.read_strong_binder().unwrap().unwrap();
            let job_service = BinderId(crate::host::GUEST_BINDER_TAG | binder_tag);
            publish_job_service(host, token, job_service);
            let _ = host.take_deliveries();
        }
        let cb = BinderId(
            host.job_bind_state()
                .unwrap()
                .lock()
                .unwrap()
                .execs
                .get(&exec_id)
                .unwrap()
                .callback_binder,
        );
        (exec_id, cb)
    }
}
