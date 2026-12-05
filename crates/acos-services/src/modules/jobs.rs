use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use acos_parcel::BinderId;
use serde_json::{json, Value};

use crate::alarm_manager::{
    build_do_alarm_delivery, next_alarm_clock_intent, AlarmCompleteListenerNode, AlarmCompletion,
    AlarmRecord, AlarmService, AlarmState, ALARM_COMPLETE_LISTENER_DESCRIPTOR, ELAPSED_REALTIME,
    RTC_WAKEUP,
};
use crate::error::{Result, ServiceError};
use crate::host::{ServiceHost, ServiceObject};
use crate::job_info::{
    CONSTRAINT_BATTERY_NOT_LOW, CONSTRAINT_CHARGING, CONSTRAINT_DEVICE_IDLE,
    CONSTRAINT_STORAGE_NOT_LOW,
};
use crate::job_scheduler::{JobRecord, JobSchedulerService, JobState};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::pending_intent::TYPE_BROADCAST;

pub const MODULE_ID: &str = "system.jobs";
pub const JOB_SERVICE_NAME: &str = "jobscheduler";
pub const JOB_DESCRIPTOR: &str = "android.app.job.IJobScheduler";
pub const ALARM_SERVICE_NAME: &str = "alarm";
pub const ALARM_DESCRIPTOR: &str = "android.app.IAlarmManager";
pub const EXTRA_ALARM_COUNT: &str = "android.intent.extra.ALARM_COUNT";
pub const MAX_RETAINED_EVENTS: usize = 256;
pub const MAX_EVENT_STRING_BYTES: usize = 256;
pub const MAX_PENDING_COMPLETIONS: usize = 256;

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

const CONTROL_OPS: [ControlOp; 6] = [
    ControlOp {
        name: "status",
        args: "none — profile, pending job & alarm counts, exact-alarm policy, and auto_run=false",
    },
    ControlOp {
        name: "list",
        args: "{package?, kind?: all, jobs, or alarms (default all)} — pending jobs and alarms",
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
        args: "{limit?} — history of alarm fires and bulk cancels",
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
        summary: "scripted JobScheduler and AlarmManager control surface: lists pending jobs/alarms, fires PendingIntent, alarm-clock, and listener alarms on demand with early_by_ms and repeating re-arm; never auto-runs or shifts the guest clock",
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
        }
    }
}

struct JobsModuleState {
    jobs: Arc<Mutex<JobState>>,
    alarms: Arc<Mutex<AlarmState>>,
    events: VecDeque<JobEvent>,
    dropped_events: u64,
    next_event_seq: u64,
    pending_completions: Vec<(BinderId, Arc<AlarmCompletion>)>,
}

impl JobsModuleState {
    fn push_event(&mut self, event: JobEvent) {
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

fn alarm_type_name(kind: i32) -> &'static str {
    match kind {
        RTC_WAKEUP => "RTC_WAKEUP",
        1 => "RTC",
        2 => "ELAPSED_REALTIME_WAKEUP",
        ELAPSED_REALTIME => "ELAPSED_REALTIME",
        _ => "UNKNOWN",
    }
}

fn clock_now_ms(alarm_kind: i32) -> i64 {
    if alarm_kind == RTC_WAKEUP || alarm_kind == 1 {
        i64::try_from(crate::intents::now_ms()).unwrap_or(i64::MAX)
    } else {
        crate::sensors::now_ns() / 1_000_000
    }
}

fn job_to_json(job: &JobRecord) -> Value {
    let f = &job.facts;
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
        },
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
        "work_items": job.work_items,
        "seq": job.seq,
    })
}

fn alarm_to_json(alarm: &AlarmRecord) -> Value {
    let now_ms = clock_now_ms(alarm.kind);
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
                    .scoped_over_core(),
                ) as Box<dyn ServiceObject>,
                None => Box::new(AlarmService::new(Arc::clone(&reg_alarms)).scoped_over_core())
                    as Box<dyn ServiceObject>,
            },
        );
        self.state = Some(JobsModuleState {
            jobs,
            alarms,
            events: VecDeque::new(),
            dropped_events: 0,
            next_event_seq: 0,
            pending_completions: Vec::new(),
        });
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, host: &mut ServiceHost) -> Result<()> {
        if let Some(mut state) = self.state.take() {
            for (binder, completion) in state.pending_completions.drain(..) {
                completion.mark_detached();
                host.drop_dynamic_node(binder);
            }
        }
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
        match op {
            "status" => {
                validate_args_object(op, args, &[])?;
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
                Ok(json!({
                    "module": MODULE_ID,
                    "profile": self.profile.as_str(),
                    "attached": true,
                    "pending_jobs": pending_jobs,
                    "pending_alarms": pending_alarms,
                    "events": state.events.len(),
                    "can_schedule_exact_alarms": true,
                    "auto_run": false,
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
                let jobs = if matches!(kind, "all" | "jobs") {
                    let guard = state.jobs.lock().unwrap_or_else(PoisonError::into_inner);
                    guard
                        .jobs
                        .iter()
                        .filter(|j| package.is_none_or(|p| j.package == p))
                        .map(job_to_json)
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                let alarms = if matches!(kind, "all" | "alarms") {
                    let guard = state.alarms.lock().unwrap_or_else(PoisonError::into_inner);
                    guard
                        .alarms
                        .iter()
                        .filter(|a| package.is_none_or(|p| a.package == p))
                        .map(alarm_to_json)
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
                let now_ms = clock_now_ms(target.kind);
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
                    let seq = state.next_seq();
                    state.push_event(JobEvent::AlarmFired {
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
                    while state.pending_completions.len() >= MAX_PENDING_COMPLETIONS {
                        let (old_binder, old_comp) = state.pending_completions.remove(0);
                        old_comp.mark_detached();
                        host.drop_dynamic_node(old_binder);
                    }
                    let completion = Arc::new(AlarmCompletion::new(target.seq, listener));
                    let complete_binder = host.register_dynamic(
                        ALARM_COMPLETE_LISTENER_DESCRIPTOR,
                        Box::new(AlarmCompleteListenerNode::new(Arc::clone(&completion))),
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
                    let seq = state.next_seq();
                    state.push_event(JobEvent::AlarmFired {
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
                let seq = state.next_seq();
                state.push_event(JobEvent::CancelledAll {
                    seq,
                    package: package.as_deref().map(bounded_event_string),
                    jobs_cancelled,
                    alarms_cancelled,
                });
                Ok(json!({
                    "package": package,
                    "jobs_cancelled": jobs_cancelled,
                    "alarms_cancelled": alarms_cancelled,
                }))
            }
            "events" => {
                validate_args_object(op, args, &["limit"])?;
                let limit = optional_usize(args, "limit")?;
                let total = state.events.len();
                let start = limit.map_or(0, |n| total.saturating_sub(n));
                let events: Vec<Value> = state
                    .events
                    .iter()
                    .skip(start)
                    .map(JobEvent::to_json)
                    .collect();
                Ok(json!({
                    "total": total,
                    "dropped": state.dropped_events,
                    "max_retained": MAX_RETAINED_EVENTS,
                    "events": events,
                }))
            }
            "reset" => {
                validate_args_object(op, args, &[])?;
                let cleared_events = state.events.len();
                state.events.clear();
                state.dropped_events = 0;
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
                let events = state.events.len();
                report.reason = Some(format!(
                    "scripted jobscheduler/alarm controls (auto_run=false, can_schedule_exact_alarms=true): {pending_jobs} pending job(s), {pending_alarms} pending alarm(s), {events} event(s)"
                ));
                report.details = Some(json!({
                    "pending_jobs": pending_jobs,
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
    use crate::job_info::JobInfoFacts;
    use crate::module::ModuleRegistry;
    use crate::pending_intent::{FLAG_IMMUTABLE, FLAG_MUTABLE};
    use crate::value::Parcelable;
    use acos_parcel::{BinderId, Parcel};

    struct CallingUidGuard;

    impl CallingUidGuard {
        fn set(uid: u32) -> Self {
            acos_parcel::registry::push_calling_identity(uid, 100);
            Self
        }
    }

    impl Drop for CallingUidGuard {
        fn drop(&mut self) {
            let _ = acos_parcel::registry::pop_calling_identity();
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
            acos_aidl::lookup_by_name("android.app.IActivityManager", "getIntentSender").unwrap();
        let intent = IntentFacts::action(action).to_parcelable();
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
        let set_method = acos_aidl::lookup_by_name("android.app.IAlarmManager", "set").unwrap();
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
            },
            false,
        );
        let sender = make_broadcast_sender(&mut host, &pkg, 1, FLAG_IMMUTABLE, "dev.acos.PRE");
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
            acos_aidl::lookup_by_name(JOB_DESCRIPTOR, "getPendingJobReason").unwrap();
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

        let recv_alarm = register_dynamic_receiver(&mut host, &pkg, "dev.acos.ALARM_FIRE", 0x88);
        let _recv_clock =
            register_dynamic_receiver(&mut host, &pkg, ACTION_NEXT_ALARM_CLOCK_CHANGED, 0x89);

        let mutable_sender =
            make_broadcast_sender(&mut host, &pkg, 10, FLAG_MUTABLE, "dev.acos.ALARM_FIRE");
        let clock_sender =
            make_broadcast_sender(&mut host, &pkg, 11, FLAG_IMMUTABLE, "dev.acos.ALARM_FIRE");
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

        let elapsed_now = clock_now_ms(ELAPSED_REALTIME);
        let past_sender =
            make_broadcast_sender(&mut host, &pkg, 12, FLAG_IMMUTABLE, "dev.acos.ALARM_FIRE");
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

        let s1 = make_broadcast_sender(&mut host, &pkg, 21, FLAG_IMMUTABLE, "dev.acos.A1");
        let s2 = make_broadcast_sender(&mut host, &pkg, 22, FLAG_IMMUTABLE, "dev.acos.A2");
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
        let trigger = clock_now_ms(ELAPSED_REALTIME) + 60_000;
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
        assert_eq!(host.held_refs(listener), 0);
        assert!(host.take_released_binders().contains(&listener));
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
            clock_now_ms(ELAPSED_REALTIME) + 30_000,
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
        assert_eq!(host.dynamic_objects(), dynamic_before + 1);

        registry
            .detach_live(&mut host, MODULE_ID)
            .expect("detach cleans up completion nodes");
        assert!(completion.is_detached());
        assert!(!completion.is_completed());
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
            clock_now_ms(ELAPSED_REALTIME) + 30_000,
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
            clock_now_ms(ELAPSED_REALTIME) + 30_000,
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
        assert_eq!(host.held_refs(listener), 0);
        drop(host);
        assert!(completion.is_detached());
        assert!(!completion.is_completed());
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
            },
            false,
        );
        let sender = make_broadcast_sender(&mut host, &pkg, 31, FLAG_IMMUTABLE, "dev.acos.C");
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
        let _recv = register_dynamic_receiver(&mut host, &pkg, "dev.acos.OVERFLOW", 0x90);
        let sender =
            make_broadcast_sender(&mut host, &pkg, 41, FLAG_IMMUTABLE, "dev.acos.OVERFLOW");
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

        let lonely = make_broadcast_sender(&mut host, &pkg, 51, FLAG_IMMUTABLE, "dev.acos.NOBODY");
        let heard = make_broadcast_sender(&mut host, &pkg, 52, FLAG_IMMUTABLE, "dev.acos.HEARD");
        let receiver = register_dynamic_receiver(&mut host, &pkg, "dev.acos.HEARD", 0x91);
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
        let recv = register_dynamic_receiver(&mut host, &pkg, "dev.acos.IMMUTABLE_ALARM", 0x8a);
        let sender = make_broadcast_sender(
            &mut host,
            &pkg,
            61,
            FLAG_IMMUTABLE,
            "dev.acos.IMMUTABLE_ALARM",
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
                Some("dev.acos.IMMUTABLE_ALARM")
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
            acos_aidl::lookup_by_name("android.app.IAlarmManager", "remove").unwrap();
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
}
