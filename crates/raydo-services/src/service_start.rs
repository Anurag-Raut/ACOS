use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use raydo_parcel::{BinderId, Parcel};
use serde_json::{json, Value as Json};

use crate::ams::IntentFacts;
use crate::error::{Result, ServiceError};
use crate::host::PendingDelivery;
use crate::pms::{AppInfo, ServiceInfo};
use crate::service_bind::{
    default_compat_info, ensure_running, request, BoundService, HostServices,
    APP_THREAD, PROCESS_STATE_TOP, SCHEDULE_CREATE_SERVICE,
};
use crate::value::{Parcelable, Value};

pub const SCHEDULE_SERVICE_ARGS: u32 = 8;
pub const SERVICE_START_ARGS_CLASS: &str = "android.app.ServiceStartArgs";

pub const SERVICE_DONE_EXECUTING_ANON: i32 = 0;
pub const SERVICE_DONE_EXECUTING_START: i32 = 1;
pub const SERVICE_DONE_EXECUTING_STOP: i32 = 2;

pub const START_STICKY_COMPATIBILITY: i32 = 0;
pub const START_STICKY: i32 = 1;
pub const START_NOT_STICKY: i32 = 2;
pub const START_REDELIVER_INTENT: i32 = 3;
pub const START_TASK_REMOVED_COMPLETE: i32 = 1000;
pub const STOP_FOREGROUND_REMOVE: i32 = 1;
pub const STOP_FOREGROUND_DETACH: i32 = 2;
pub const FLAG_FOREGROUND_SERVICE: i32 = 0x40;
pub const FLAG_ONGOING_EVENT: i32 = 0x2;
const NOTIFICATION_FLAGS_FIELD: usize = 13;
const START_FLAG_REDELIVERY: i32 = 0x1;
const START_FLAG_RETRY: i32 = 0x2;

pub const FOREGROUND_START_TIMEOUT: Duration = Duration::from_millis(30_000);

const MAX_EVENTS: usize = 64;

#[derive(Debug, Clone)]
pub struct StartItem {
    pub id: i32,
    pub intent: IntentFacts,
    pub delivery_count: i32,
    pub done_executing_count: i32,
}

#[derive(Debug, Clone, Default)]
pub struct ForegroundState {
    pub active: bool,
    pub required: bool,
    pub deadline: Option<Instant>,
    pub id: i32,
    pub service_type: i32,
    pub set_ongoing: bool,
}

#[derive(Debug, Clone)]
pub struct StartRecord {
    pub package: String,
    pub class: String,
    pub process_name: String,
    pub start_requested: bool,
    pub call_start: bool,
    pub last_start_id: i32,
    pub pending_starts: Vec<StartItem>,
    pub delivered_starts: Vec<StartItem>,
    pub stop_if_killed: bool,
    pub start_command_result: Option<i32>,
    pub total_starts: u64,
    pub started_by: Option<u32>,
    pub owner_tag: Option<u32>,
    pub foreground: ForegroundState,
    pub manifest_service_type: Option<i32>,
    pub target_sdk: Option<i32>,
    stop_check: bool,
}

const FOREGROUND_SERVICE_TYPE_MANIFEST: i32 = -1;

fn foreground_type_error(
    target_sdk: i32,
    manifest_type: i32,
    requested_type: i32,
    resolved_type: i32,
) -> Option<ServiceError> {
    if resolved_type & manifest_type != resolved_type {
        return Some(ServiceError::Android {
            code: crate::exception::EX_ILLEGAL_ARGUMENT,
            message: format!(
                "foregroundServiceType 0x{resolved_type:08X} is not a subset of foregroundServiceType attribute 0x{manifest_type:08X} in service element of manifest file"
            ),
        });
    }
    if resolved_type == 0 && target_sdk >= 34 {
        let message = if requested_type == FOREGROUND_SERVICE_TYPE_MANIFEST {
            "MissingForegroundServiceTypeException: Starting FGS without a type"
        } else {
            "InvalidForegroundServiceTypeException: Starting FGS with type none has been prohibited"
        };
        return Some(ServiceError::Android {
            code: crate::exception::EX_ILLEGAL_STATE,
            message: message.into(),
        });
    }
    None
}

impl StartRecord {
    fn new(package: &str, class: &str) -> Self {
        Self {
            package: package.to_string(),
            class: class.to_string(),
            process_name: package.to_string(),
            start_requested: false,
            call_start: false,
            last_start_id: 0,
            pending_starts: Vec::new(),
            delivered_starts: Vec::new(),
            stop_if_killed: false,
            start_command_result: None,
            total_starts: 0,
            started_by: None,
            owner_tag: None,
            foreground: ForegroundState::default(),
            manifest_service_type: None,
            target_sdk: None,
            stop_check: false,
        }
    }

    fn key(&self) -> String {
        format!("{}/{}", self.package, self.class)
    }

    fn make_next_start_id(&mut self) -> i32 {
        self.last_start_id = self.last_start_id.wrapping_add(1);
        if self.last_start_id < 1 {
            self.last_start_id = 1;
        }
        self.last_start_id
    }

    fn find_delivered_start(&mut self, id: i32, remove: bool) -> Option<usize> {
        let index = self.delivered_starts.iter().position(|s| s.id == id)?;
        if remove {
            self.delivered_starts.remove(index);
        }
        Some(index)
    }

    fn stop_start_request(&mut self) {
        self.start_requested = false;
        self.call_start = false;
        self.pending_starts.clear();
        self.stop_check = true;
    }
}

#[derive(Debug, Clone)]
pub enum ForegroundEffect {
    Post {
        package: String,
        id: i32,
        notification: Parcelable,
    },
    Release {
        package: String,
        id: i32,
        remove: bool,
        clear_ongoing: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceEvent {
    pub component: String,
    pub kind: &'static str,
    pub detail: String,
}

#[derive(Debug, Default, Clone)]
pub struct StartTable {
    records: Vec<StartRecord>,
    effects: Vec<ForegroundEffect>,
    events: Vec<ServiceEvent>,
    stopped: Vec<(String, String)>,
    manifest_facts: BTreeMap<String, (i32, i32)>,
}

#[derive(Debug, Clone)]
pub struct ProcessHandle {
    pub tag: u32,
    pub package: String,
    pub process_name: String,
    pub thread: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartWork {
    pub package: String,
    pub class: String,
    pub needs_token: bool,
}

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_ARGS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl StartTable {
    #[must_use]
    pub fn is_started(&self, package: &str, class: &str) -> bool {
        self.find(package, class).is_some_and(|r| r.start_requested)
    }

    fn find(&self, package: &str, class: &str) -> Option<&StartRecord> {
        self.records
            .iter()
            .find(|r| r.package == package && r.class == class)
    }

    fn find_mut(&mut self, package: &str, class: &str) -> Option<&mut StartRecord> {
        self.records
            .iter_mut()
            .find(|r| r.package == package && r.class == class)
    }

    fn entry(&mut self, package: &str, class: &str) -> &mut StartRecord {
        if let Some(index) = self
            .records
            .iter()
            .position(|r| r.package == package && r.class == class)
        {
            return &mut self.records[index];
        }
        self.records.push(StartRecord::new(package, class));
        let last = self.records.len() - 1;
        &mut self.records[last]
    }

    pub fn note_manifest_facts(
        &mut self,
        package: &str,
        class: &str,
        service_type: i32,
        target_sdk: i32,
    ) {
        self.manifest_facts
            .insert(format!("{package}/{class}"), (service_type, target_sdk));
    }

    fn note(&mut self, component: String, kind: &'static str, detail: String) {
        eprintln!("raydo-services: service {component}: {kind}: {detail}");
        if self.events.len() >= MAX_EVENTS {
            self.events.remove(0);
        }
        self.events.push(ServiceEvent {
            component,
            kind,
            detail,
        });
    }

    #[must_use]
    pub fn events(&self) -> &[ServiceEvent] {
        &self.events
    }

    #[must_use]
    pub fn record(&self, package: &str, class: &str) -> Option<&StartRecord> {
        self.find(package, class)
    }

    #[must_use]
    pub fn records(&self) -> &[StartRecord] {
        &self.records
    }

    pub fn forget(&mut self, package: &str, class: &str) {
        let Some(index) = self
            .records
            .iter()
            .position(|r| r.package == package && r.class == class)
        else {
            return;
        };
        let record = self.records.remove(index);
        if record.foreground.required && record.owner_tag.is_some() {
            self.note(
                record.key(),
                "foreground_contract_violated",
                "the service was brought down while startForeground() was still owed; AOSP crashes the app with ForegroundServiceDidNotStartInTimeException, Raydo records this event (the process is not crashed)".to_string(),
            );
        }
        if record.foreground.id != 0 {
            self.effects.push(ForegroundEffect::Release {
                package: record.package.clone(),
                id: record.foreground.id,
                remove: true,
                clear_ongoing: false,
            });
        }
        self.mark_stopped(&record.package, &record.class);
    }

    fn mark_stopped(&mut self, package: &str, class: &str) {
        if !self
            .stopped
            .iter()
            .any(|(p, c)| p == package && c == class)
        {
            self.stopped.push((package.to_string(), class.to_string()));
        }
    }

    pub fn take_effects(&mut self) -> Vec<ForegroundEffect> {
        std::mem::take(&mut self.effects)
    }

    pub fn take_stopped(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.stopped)
    }

    /// Remove every record and queued effect of `package` (force-stop).
    pub fn forget_package(&mut self, package: &str) {
        let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.records)
            .into_iter()
            .partition(|record| record.package == package);
        self.records = kept;
        for record in removed {
            if record.foreground.id != 0 {
                self.effects.push(ForegroundEffect::Release {
                    package: record.package.clone(),
                    id: record.foreground.id,
                    remove: true,
                    clear_ongoing: false,
                });
            }
            self.mark_stopped(&record.package, &record.class);
        }
        self.effects.retain(|effect| match effect {
            ForegroundEffect::Post { package: effect_package, .. }
            | ForegroundEffect::Release { package: effect_package, .. } => {
                effect_package != package
            }
        });
    }

    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.records.is_empty() && self.effects.is_empty() && self.stopped.is_empty()
    }
}

impl HostServices {
    pub fn record_start(
        &mut self,
        package: &str,
        class: &str,
        intent: &IntentFacts,
        fg_required: bool,
        caller_tag: Option<u32>,
    ) {
        self.record_start_in_process(package, class, package, intent, fg_required, caller_tag);
    }

    pub fn record_start_in_process(
        &mut self,
        package: &str,
        class: &str,
        process_name: &str,
        intent: &IntentFacts,
        fg_required: bool,
        caller_tag: Option<u32>,
    ) {
        if !self.enabled {
            return;
        }
        let record = self.starts.entry(package, class);
        record.process_name = process_name.to_string();
        record.start_requested = true;
        record.stop_check = false;
        record.foreground.required = fg_required;
        if !fg_required {
            record.foreground.deadline = None;
        }
        let id = record.make_next_start_id();
        record.pending_starts.push(StartItem {
            id,
            intent: intent.clone(),
            delivery_count: 0,
            done_executing_count: 0,
        });
        record.total_starts += 1;
        record.started_by = caller_tag;
    }

    pub fn record_stop(&mut self, package: &str, class: &str) {
        if !self.enabled {
            return;
        }
        if let Some(record) = self.starts.find_mut(package, class) {
            record.stop_start_request();
        }
    }

    pub fn stop_service_token(&mut self, token: u64, start_id: i32) -> Option<bool> {
        let (package, class) = {
            let service = self.by_token(token)?;
            (service.package.clone(), service.class.clone())
        };
        let Some(record) = self.starts.find_mut(&package, &class) else {
            return Some(start_id <= 0);
        };
        if start_id >= 0 {
            if let Some(index) = record.find_delivered_start(start_id, false) {
                record.delivered_starts.drain(..=index);
            }
            if record.last_start_id != start_id {
                return Some(false);
            }
        }
        record.stop_start_request();
        Some(true)
    }

    pub fn service_done_executing(&mut self, token: u64, kind: i32, start_id: i32, result: i32) {
        if !self.enabled {
            return;
        }
        if kind == SERVICE_DONE_EXECUTING_STOP {
            self.retire_stopped_token(token);
        }
        let Some((package, class)) = self
            .by_token(token)
            .map(|s| (s.package.clone(), s.class.clone()))
        else {
            return;
        };
        if kind != SERVICE_DONE_EXECUTING_START {
            return;
        }
        let Some(record) = self.starts.find_mut(&package, &class) else {
            return;
        };
        record.call_start = true;
        if result != START_TASK_REMOVED_COMPLETE {
            record.start_command_result = Some(result);
        }
        match result {
            START_STICKY_COMPATIBILITY | START_STICKY => {
                record.find_delivered_start(start_id, true);
                record.stop_if_killed = false;
            }
            START_NOT_STICKY => {
                record.find_delivered_start(start_id, true);
                if record.last_start_id == start_id {
                    record.stop_if_killed = true;
                }
            }
            START_REDELIVER_INTENT => {
                if let Some(index) = record.find_delivered_start(start_id, false) {
                    record.delivered_starts[index].delivery_count = 0;
                    record.delivered_starts[index].done_executing_count += 1;
                    record.stop_if_killed = true;
                }
            }
            START_TASK_REMOVED_COMPLETE => {
                record.find_delivered_start(start_id, true);
            }
            other => {
                let component = record.key();
                self.starts.note(
                    component,
                    "unknown_start_result",
                    format!(
                        "onStartCommand returned {other}; AOSP throws IllegalArgumentException(\"Unknown service start result\") in system_server"
                    ),
                );
            }
        }
        if result == START_STICKY_COMPATIBILITY {
            if let Some(record) = self.starts.find_mut(&package, &class) {
                record.call_start = false;
            }
        }
    }

    pub fn set_service_foreground(
        &mut self,
        token: u64,
        id: i32,
        notification: Option<Parcelable>,
        flags: i32,
        service_type: i32,
    ) -> Result<()> {
        let Some((package, class, owner)) = self
            .by_token(token)
            .map(|s| (s.package.clone(), s.class.clone(), s.owner_tag))
        else {
            return Ok(());
        };
        if id != 0 {
            let Some(mut notification) = notification.filter(|n| !matches!(n, Parcelable::Null))
            else {
                return Err(ServiceError::Android {
                    code: crate::exception::EX_ILLEGAL_ARGUMENT,
                    message: "null notification".into(),
                });
            };
            let mut set_ongoing = false;
            if let Parcelable::Ordered { values, .. } = &mut notification {
                if let Some(Value::Int(notification_flags)) = values.get_mut(NOTIFICATION_FLAGS_FIELD)
                {
                    set_ongoing = *notification_flags & FLAG_ONGOING_EVENT == 0;
                    *notification_flags |= FLAG_FOREGROUND_SERVICE | FLAG_ONGOING_EVENT;
                }
            }
            if let Some(&(manifest_type, target_sdk)) = self
                .starts
                .manifest_facts
                .get(&format!("{package}/{class}"))
            {
                let record = self.starts.entry(&package, &class);
                record.manifest_service_type = Some(manifest_type);
                record.target_sdk = Some(target_sdk);
            }
            let record = self.starts.entry(&package, &class);
            let facts = record.manifest_service_type.zip(record.target_sdk);
            let stored_type = match facts {
                Some((manifest_type, _)) if service_type == FOREGROUND_SERVICE_TYPE_MANIFEST => {
                    manifest_type
                }
                None if service_type == FOREGROUND_SERVICE_TYPE_MANIFEST => 0,
                _ => service_type,
            };
            if let Some((manifest_type, target_sdk)) = facts {
                if let Some(error) =
                    foreground_type_error(target_sdk, manifest_type, service_type, stored_type)
                {
                    return Err(error);
                }
            } else {
                self.starts.note(
                    format!("{package}/{class}"),
                    "foreground-type-unchecked",
                    "manifest foreground type and targetSdk are unavailable; startForeground type validation skipped".into(),
                );
            }
            let record = self.starts.entry(&package, &class);
            record.owner_tag = owner.or(record.owner_tag);
            let previous = record.foreground.id;
            record.foreground.required = false;
            record.foreground.deadline = None;
            record.foreground.active = true;
            record.foreground.id = id;
            record.foreground.service_type = stored_type;
            record.foreground.set_ongoing = set_ongoing;
            if previous != 0 && previous != id {
                self.starts.effects.push(ForegroundEffect::Release {
                    package: package.clone(),
                    id: previous,
                    remove: true,
                    clear_ongoing: false,
                });
            }
            self.starts.effects.push(ForegroundEffect::Post {
                package,
                id,
                notification,
            });
            return Ok(());
        }
        let Some(record) = self.starts.find_mut(&package, &class) else {
            return Ok(());
        };
        if !record.foreground.active {
            return Ok(());
        }
        let previous = record.foreground.id;
        let clear_ongoing = record.foreground.set_ongoing;
        record.foreground.active = false;
        record.foreground.service_type = 0;
        record.foreground.deadline = None;
        let remove = flags & STOP_FOREGROUND_REMOVE != 0;
        if remove || flags & STOP_FOREGROUND_DETACH != 0 {
            record.foreground.id = 0;
        }
        self.starts.effects.push(ForegroundEffect::Release {
            package,
            id: previous,
            remove,
            clear_ongoing: !remove && clear_ongoing,
        });
        Ok(())
    }

    #[must_use]
    pub fn foreground_service_type(&self, token: u64) -> i32 {
        self.by_token(token)
            .and_then(|s| self.starts.find(&s.package, &s.class))
            .map_or(0, |r| r.foreground.service_type)
    }

    pub fn starts_process_died(&mut self, tag: u32) {
        if !self.enabled {
            return;
        }
        let mut index = 0;
        while index < self.starts.records.len() {
            if self.starts.records[index].owner_tag != Some(tag) {
                index += 1;
                continue;
            }
            let record = self.starts.records.remove(index);
            if record.foreground.id != 0 {
                self.starts.effects.push(ForegroundEffect::Release {
                    package: record.package.clone(),
                    id: record.foreground.id,
                    remove: true,
                    clear_ongoing: false,
                });
            }
            if record.start_requested {
                let restartable = !record.stop_if_killed
                    || !record.delivered_starts.is_empty()
                    || !record.pending_starts.is_empty();
                self.starts.note(
                    record.key(),
                    if restartable {
                        "restart_not_implemented"
                    } else {
                        "stopped_with_process"
                    },
                    if restartable {
                        format!(
                            "the process died while the service was started (last onStartCommand result {:?}); AOSP would restart it, Raydo does not",
                            record.start_command_result
                        )
                    } else {
                        "the process died and the service had asked not to be restarted (stopIfKilled)".to_string()
                    },
                );
            }
            self.starts.mark_stopped(&record.package, &record.class);
        }
    }

    #[must_use]
    pub fn package_has_service_work(&self, package: &str) -> bool {
        self.starts
            .records
            .iter()
            .any(|r| r.package == package && r.start_requested)
            || self
                .services
                .iter()
                .any(|s| s.package == package && s.connections.iter().any(|c| c.auto_create))
    }

    #[must_use]
    pub fn service_is_live(&self, package: &str, class: &str) -> bool {
        self.starts.is_started(package, class)
            || self
                .services
                .iter()
                .any(|s| s.package == package && s.class == class && s.created)
    }

    #[must_use]
    pub fn plan_starts(&self, processes: &[ProcessHandle], now: Instant) -> Vec<StartWork> {
        if !self.enabled {
            return Vec::new();
        }
        let mut out = Vec::new();
        for record in &self.starts.records {
            let timed_out = record.foreground.required
                && !record.foreground.active
                && record.foreground.deadline.is_some_and(|d| now >= d);
            let wants_delivery = record.start_requested && !record.pending_starts.is_empty();
            if !(wants_delivery || record.stop_check || timed_out) {
                continue;
            }
            let has_process = processes
                .iter()
                .any(|p| p.package == record.package && p.process_name == record.process_name);
            let instance = self
                .services
                .iter()
                .find(|s| s.package == record.package && s.class == record.class);
            let needs_token = wants_delivery && has_process && instance.is_none();
            out.push(StartWork {
                package: record.package.clone(),
                class: record.class.clone(),
                needs_token,
            });
        }
        out
    }

    pub fn apply_starts(
        &mut self,
        processes: &[ProcessHandle],
        services: &BTreeMap<String, (ServiceInfo, AppInfo)>,
        tokens: &BTreeMap<String, BinderId>,
        now: Instant,
    ) -> Vec<PendingDelivery> {
        let mut out = Vec::new();
        if !self.enabled {
            return out;
        }
        let keys: Vec<(String, String)> = self
            .starts
            .records
            .iter()
            .map(|r| (r.package.clone(), r.class.clone()))
            .collect();
        for (package, class) in keys {
            self.apply_foreground_timeout(&package, &class, now);
            out.extend(self.deliver_starts(&package, &class, processes, services, tokens, now));
            out.extend(self.bring_down_if_unneeded(&package, &class));
        }
        out
    }

    fn apply_foreground_timeout(&mut self, package: &str, class: &str, now: Instant) {
        let Some(record) = self.starts.find_mut(package, class) else {
            return;
        };
        let expired = record.foreground.required
            && !record.foreground.active
            && record.foreground.deadline.is_some_and(|d| now >= d);
        if !expired {
            return;
        }
        record.foreground.required = false;
        record.foreground.deadline = None;
        record.stop_start_request();
        let component = record.key();
        self.starts.mark_stopped(package, class);
        self.starts.note(
            component,
            "foreground_start_timeout",
            format!(
                "startForegroundService() was not followed by startForeground() within {} ms; AOSP stops the service and raises an ANR (ServiceForegroundTimeout), Raydo stops the service and records this event (no ANR is raised)",
                FOREGROUND_START_TIMEOUT.as_millis()
            ),
        );
    }

    fn deliver_starts(
        &mut self,
        package: &str,
        class: &str,
        processes: &[ProcessHandle],
        services: &BTreeMap<String, (ServiceInfo, AppInfo)>,
        tokens: &BTreeMap<String, BinderId>,
        now: Instant,
    ) -> Vec<PendingDelivery> {
        let key = format!("{package}/{class}");
        let Some(record) = self.starts.find(package, class) else {
            return Vec::new();
        };
        if !record.start_requested || record.pending_starts.is_empty() {
            return Vec::new();
        }
        let process_name = record.process_name.clone();
        let Some(process) = processes
            .iter()
            .find(|p| p.package == package && p.process_name == process_name)
        else {
            return Vec::new();
        };
        let existing = self.services.iter().position(|s| s.key() == key);
        if let Some(info) = services.get(&key) {
            let record = self.starts.entry(package, class);
            record.manifest_service_type = Some(info.0.foreground_service_type);
            record.target_sdk = Some(info.1.target_sdk);
        }
        let mut staged = match existing {
            Some(index) => self.services[index].clone(),
            None => {
                let token = tokens.get(&key).copied().unwrap_or(BinderId(0));
                BoundService {
                    package: package.to_string(),
                    class: class.to_string(),
                    process_name,
                    token: token.0,
                    connections: Vec::new(),
                    created: false,
                    bindings: Vec::new(),
                    owner_tag: None,
                    app_thread: 0,
                    host_owned: false,
                }
            }
        };
        let token = BinderId(staged.token);
        let ran = staged.created;
        let mut bind_seq = self.next_bind_seq;
        let mut out = Vec::new();
        let built = (|| -> Result<()> {
            if existing.is_none() && !tokens.contains_key(&key) {
                return Err(ServiceError::Internal(
                    "the package manager has no record of the service".into(),
                ));
            }
            if staged.created {
                if staged.app_thread == 0 {
                    return Err(ServiceError::Internal(
                        "the service has no application thread".into(),
                    ));
                }
            } else {
                let (info, app) = services.get(&key).ok_or_else(|| {
                    ServiceError::Internal("the package manager has no record of the service".into())
                })?;
                if staged.connections.is_empty() {
                    out.push(schedule_create(token, process.thread, info, app)?);
                    staged.created = true;
                    staged.owner_tag = Some(process.tag);
                    staged.app_thread = process.thread;
                } else {
                    out.extend(ensure_running(
                        &mut staged,
                        token,
                        process.tag,
                        process.thread,
                        info,
                        app,
                        &mut bind_seq,
                    )?);
                }
            }
            Ok(())
        })();
        let Some(record) = self.starts.find_mut(package, class) else {
            return Vec::new();
        };
        let mut items = record.pending_starts.clone();
        let mut args = Vec::with_capacity(items.len());
        for item in &mut items {
            item.delivery_count += 1;
            let mut flags = 0;
            if item.delivery_count > 1 {
                flags |= START_FLAG_RETRY;
            }
            if item.done_executing_count > 0 {
                flags |= START_FLAG_REDELIVERY;
            }
            args.push((item.id, flags, item.intent.clone()));
        }
        let thread = staged.app_thread;
        let delivery = built.and_then(|()| service_args_delivery(token, thread, &args));
        let args_delivery = match delivery {
            Ok(delivery) => delivery,
            Err(error) => {
                record.pending_starts.clear();
                if !ran {
                    record.start_requested = false;
                    record.foreground.required = false;
                }
                let component = record.key();
                self.starts.note(
                    component,
                    "delivery_failed",
                    format!("the start could not be delivered to the service's process: {error}"),
                );
                if !ran {
                    self.starts.forget(package, class);
                }
                return Vec::new();
            }
        };
        record.owner_tag = Some(staged.owner_tag.unwrap_or(process.tag));
        record.pending_starts.clear();
        record.delivered_starts.extend(items);
        if record.foreground.required && !record.foreground.active {
            if record.foreground.deadline.is_none() {
                record.foreground.deadline = Some(now + FOREGROUND_START_TIMEOUT);
            }
        } else {
            record.foreground.required = false;
        }
        match existing {
            Some(index) => self.services[index] = staged,
            None => self.services.push(staged),
        }
        self.next_bind_seq = bind_seq;
        out.push(args_delivery);
        out
    }

    fn bring_down_if_unneeded(&mut self, package: &str, class: &str) -> Vec<PendingDelivery> {
        let key = format!("{package}/{class}");
        let Some(record) = self.starts.find_mut(package, class) else {
            return Vec::new();
        };
        if !record.stop_check {
            return Vec::new();
        }
        record.stop_check = false;
        if record.start_requested {
            return Vec::new();
        }
        let instance = self.services.iter().position(|s| s.key() == key);
        match instance {
            Some(index) => {
                if self.services[index]
                    .connections
                    .iter()
                    .any(|c| c.auto_create)
                {
                    return Vec::new();
                }
                self.bring_down(index, &|_| true).0
            }
            None => {
                self.starts.forget(package, class);
                Vec::new()
            }
        }
    }

    #[must_use]
    pub fn started_services_json(&self, now: Instant) -> Json {
        let components: Vec<Json> = self
            .starts
            .records
            .iter()
            .map(|r| {
                let instance = self
                    .services
                    .iter()
                    .find(|s| s.package == r.package && s.class == r.class);
                let remaining = r
                    .foreground
                    .deadline
                    .map(|d| d.saturating_duration_since(now).as_millis());
                json!({
                    "component": r.key(),
                    "started": r.start_requested,
                    "created": instance.is_some_and(|s| s.created),
                    "bound_connections": instance.map_or(0, |s| s.connections.len()),
                    "process_tag": instance.and_then(|s| s.owner_tag).or(r.owner_tag),
                    "last_start_id": r.last_start_id,
                    "pending_starts": r.pending_starts.len(),
                    "delivered_starts": r.delivered_starts.len(),
                    "total_starts": r.total_starts,
                    "start_command_result": r.start_command_result.map(start_result_name),
                    "stop_if_killed": r.stop_if_killed,
                    "foreground": {
                        "active": r.foreground.active,
                        "required": r.foreground.required,
                        "notification_id": (r.foreground.id != 0).then_some(r.foreground.id),
                        "service_type": r.foreground.service_type,
                        "deadline_ms_left": remaining,
                    },
                })
            })
            .collect();
        let events: Vec<Json> = self
            .starts
            .events
            .iter()
            .map(|e| json!({"component": e.component, "kind": e.kind, "detail": e.detail}))
            .collect();
        json!({
            "components": components,
            "events": events,
            "background_start_check": "not enforced: every start from a guest process is allowed (AOSP's IllegalStateException for a background app is not modelled)",
        })
    }
}

fn start_result_name(result: i32) -> Json {
    match result {
        START_STICKY_COMPATIBILITY => json!("START_STICKY_COMPATIBILITY"),
        START_STICKY => json!("START_STICKY"),
        START_NOT_STICKY => json!("START_NOT_STICKY"),
        START_REDELIVER_INTENT => json!("START_REDELIVER_INTENT"),
        other => json!(other),
    }
}

fn schedule_create(
    token: BinderId,
    thread: u64,
    info: &ServiceInfo,
    app: &AppInfo,
) -> Result<PendingDelivery> {
    let data = request(
        SCHEDULE_CREATE_SERVICE,
        vec![
            Value::Binder(Some(token)),
            Value::Parcelable(info.to_parcelable(app)),
            Value::Parcelable(default_compat_info()),
            Value::Int(PROCESS_STATE_TOP),
        ],
    )?;
    Ok(PendingDelivery {
        target: BinderId(thread),
        interface: APP_THREAD.to_string(),
        code: SCHEDULE_CREATE_SERVICE,
        method: "scheduleCreateService".into(),
        data,
    })
}

fn service_args_delivery(
    token: BinderId,
    thread: u64,
    items: &[(i32, i32, IntentFacts)],
) -> Result<PendingDelivery> {
    #[cfg(test)]
    if FAIL_NEXT_ARGS.with(|f| f.replace(false)) {
        return Err(ServiceError::Internal("injected encode failure".into()));
    }
    let mut data = Parcel::new();
    data.write_interface_token(APP_THREAD)
        .map_err(ServiceError::Parcel)?;
    data.write_strong_binder(BinderId(token.0));
    data.write_int32(1);
    data.write_int32(i32::try_from(items.len()).map_err(|_| {
        ServiceError::Internal("too many start items for one scheduleServiceArgs".into())
    })?);
    data.write_string16(SERVICE_START_ARGS_CLASS)
        .map_err(ServiceError::Parcel)?;
    for (start_id, flags, intent) in items {
        data.write_int32(1);
        data.write_int32(0);
        data.write_int32(*start_id);
        data.write_int32(*flags);
        data.write_int32(1);
        crate::parcelable::write_intent(&mut data, &intent.to_parcelable())?;
    }
    Ok(PendingDelivery {
        target: BinderId(thread),
        interface: APP_THREAD.to_string(),
        code: SCHEDULE_SERVICE_ARGS,
        method: "scheduleServiceArgs".into(),
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ams::DeclaredComponent;

    const PKG: &str = "dev.acos.fixtures.procb";
    const CLASS: &str = "dev.acos.fixtures.procb.StartedService";
    const THREAD: u64 = 0x0000_0001_0000_0002;
    const TOKEN: u64 = 0x0000_0200_0000_0001;
    const CONN_A: u64 = 0x0000_0001_0000_0007;
    const CONN_B: u64 = 0x0000_0001_0000_0009;

    fn table() -> HostServices {
        let mut services = HostServices::new();
        services.enabled = true;
        services
    }

    fn intent() -> IntentFacts {
        let mut facts = IntentFacts::default();
        facts.component = Some((PKG.into(), CLASS.into()));
        facts
    }

    fn process() -> Vec<ProcessHandle> {
        vec![ProcessHandle {
            tag: 1,
            package: PKG.into(),
            process_name: PKG.into(),
            thread: THREAD,
        }]
    }

    fn infos() -> (ServiceInfo, AppInfo) {
        (
            ServiceInfo {
                name: CLASS.into(),
                package_name: PKG.into(),
                process_name: PKG.into(),
                permission: String::new(),
                exported: true,
                enabled: true,
                flags: 0,
                foreground_service_type: 8,
                meta_data: Vec::new(),
                attribution_tags: None,
            },
            AppInfo::hello_views_fallback(std::path::Path::new("/data/app/proc-b.apk")),
        )
    }

    fn info() -> BTreeMap<String, (ServiceInfo, AppInfo)> {
        let mut map = BTreeMap::new();
        map.insert(format!("{PKG}/{CLASS}"), infos());
        map
    }

    fn tokens() -> BTreeMap<String, BinderId> {
        let mut map = BTreeMap::new();
        map.insert(format!("{PKG}/{CLASS}"), BinderId(TOKEN));
        map
    }

    fn apply(services: &mut HostServices) -> Vec<PendingDelivery> {
        services.apply_starts(&process(), &info(), &tokens(), Instant::now())
    }

    fn methods(out: &[PendingDelivery]) -> Vec<&str> {
        out.iter().map(|d| d.method.as_str()).collect()
    }

    fn resolved() -> DeclaredComponent {
        DeclaredComponent {
            package: PKG.into(),
            class: CLASS.into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
            permission: None,
        }
    }

    fn bind(
        services: &mut HostServices,
        connection: u64,
        auto_create: bool,
        facts: &IntentFacts,
    ) -> Vec<PendingDelivery> {
        let (service_info, app_info) = infos();
        services
            .bind(
                &resolved(),
                BinderId(TOKEN),
                connection,
                facts,
                &service_info,
                &app_info,
                Some((1, THREAD)),
                auto_create,
            )
            .expect("bind")
    }

    fn notification() -> Parcelable {
        let mut values = vec![Value::Int(0); 40];
        values[NOTIFICATION_FLAGS_FIELD] = Value::Int(0);
        Parcelable::ordered("android.app.Notification", values)
    }

    fn is_dead_notice(delivery: &PendingDelivery) -> bool {
        delivery.method == "connected"
    }

    #[test]
    fn a_start_waits_for_its_process_and_then_creates_then_sends_args() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, Some(0));
        let out = services.apply_starts(&[], &info(), &tokens(), Instant::now());
        assert!(out.is_empty());
        assert!(services.services.is_empty());

        let out = apply(&mut services);
        assert_eq!(methods(&out), ["scheduleCreateService", "scheduleServiceArgs"]);
        assert_eq!(out[0].code, SCHEDULE_CREATE_SERVICE);
        assert_eq!(out[1].code, SCHEDULE_SERVICE_ARGS);
        assert!(out.iter().all(|d| d.target.0 == THREAD));
        let service = services.by_token(TOKEN).expect("instance record");
        assert!(service.created && service.bindings.is_empty() && service.connections.is_empty());
        let record = services.starts.record(PKG, CLASS).expect("start record");
        assert_eq!(record.last_start_id, 1);
        assert_eq!(record.delivered_starts.len(), 1);
        assert!(record.pending_starts.is_empty());
    }

    #[test]
    fn a_failed_encode_changes_no_state_and_keeps_other_components() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        FAIL_NEXT_ARGS.with(|f| f.set(true));
        let out = apply(&mut services);
        assert!(out.is_empty());
        assert!(services.services.is_empty(), "no instance was created");
        assert!(services.starts.record(PKG, CLASS).is_none());
        assert!(!services.service_is_live(PKG, CLASS));
        let kinds: Vec<&str> = services.starts.events().iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ["delivery_failed"]);

        services.record_start(PKG, CLASS, &intent(), false, None);
        let out = apply(&mut services);
        assert_eq!(methods(&out), ["scheduleCreateService", "scheduleServiceArgs"]);
    }

    #[test]
    fn a_failed_encode_for_one_component_leaves_the_next_one_delivered() {
        let other = "dev.acos.fixtures.procb.OtherService";
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        services.record_start(PKG, other, &intent(), false, None);
        let mut map = info();
        let (mut other_info, app) = infos();
        other_info.name = other.into();
        map.insert(format!("{PKG}/{other}"), (other_info, app));
        let mut tokens = tokens();
        tokens.insert(format!("{PKG}/{other}"), BinderId(TOKEN + 8));
        FAIL_NEXT_ARGS.with(|f| f.set(true));
        let out = services.apply_starts(&process(), &map, &tokens, Instant::now());
        assert_eq!(methods(&out), ["scheduleCreateService", "scheduleServiceArgs"]);
        assert_eq!(services.services.len(), 1);
        assert_eq!(services.services[0].class, other);
    }

    #[test]
    fn a_second_start_reuses_the_instance_and_gets_the_next_start_id() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.record_start(PKG, CLASS, &intent(), false, None);
        services.record_start(PKG, CLASS, &intent(), false, None);
        let out = apply(&mut services);
        assert_eq!(methods(&out), ["scheduleServiceArgs"]);
        let record = services.starts.record(PKG, CLASS).expect("record");
        assert_eq!(record.last_start_id, 3);
        assert_eq!(
            record.delivered_starts.iter().map(|s| s.id).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    #[test]
    fn stop_service_destroys_an_unbound_service_and_resets_start_ids() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.record_stop(PKG, CLASS);
        let out = apply(&mut services);
        assert_eq!(methods(&out), ["scheduleStopService"]);
        assert!(services.services.is_empty());
        assert!(services.starts.record(PKG, CLASS).is_none());

        services.record_start(PKG, CLASS, &intent(), false, None);
        let out = apply(&mut services);
        assert_eq!(methods(&out), ["scheduleCreateService", "scheduleServiceArgs"]);
        assert_eq!(
            services.starts.record(PKG, CLASS).map(|r| r.last_start_id),
            Some(1)
        );
    }

    #[test]
    fn a_stop_drops_the_starts_still_waiting_for_the_process() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        services.record_start(PKG, CLASS, &intent(), false, None);
        services.record_stop(PKG, CLASS);
        assert!(services
            .starts
            .record(PKG, CLASS)
            .expect("record")
            .pending_starts
            .is_empty());
        assert!(apply(&mut services).is_empty());
        assert!(services.starts.record(PKG, CLASS).is_none());
    }

    #[test]
    fn a_bound_service_survives_stop_service_until_the_last_connection_leaves() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        let bound = bind(&mut services, CONN_A, true, &intent());
        assert_eq!(methods(&bound), ["scheduleBindService"]);

        services.record_stop(PKG, CLASS);
        assert!(apply(&mut services).is_empty());
        assert_eq!(services.services.len(), 1);

        let (out, gone) = services.unbind(CONN_A);
        assert_eq!(methods(&out), ["scheduleUnbindService", "scheduleStopService"]);
        assert_eq!(gone.len(), 1);
    }

    #[test]
    fn a_started_service_survives_the_last_unbind() {
        let mut services = table();
        bind(&mut services, CONN_A, true, &intent());
        services.record_start(PKG, CLASS, &intent(), false, None);
        let out = apply(&mut services);
        assert_eq!(methods(&out), ["scheduleServiceArgs"]);

        let (out, gone) = services.unbind(CONN_A);
        assert_eq!(methods(&out), ["scheduleUnbindService"]);
        assert!(gone.is_empty());
        assert_eq!(services.services.len(), 1);

        services.record_stop(PKG, CLASS);
        let out = apply(&mut services);
        assert_eq!(methods(&out), ["scheduleStopService"]);
        assert!(services.services.is_empty());
    }

    #[test]
    fn stopping_with_only_plain_connections_left_brings_the_service_down_and_kills_them() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        bind(&mut services, CONN_A, false, &intent());
        assert!(bind(&mut services, CONN_B, true, &intent()).is_empty());
        let (out, _) = services.unbind(CONN_B);
        assert!(out.is_empty(), "started: nothing comes down");
        services.record_stop(PKG, CLASS);
        let out = apply(&mut services);
        assert_eq!(
            methods(&out),
            ["connected", "scheduleUnbindService", "scheduleStopService"]
        );
        assert!(is_dead_notice(&out[0]));
        assert!(services.holds_connection(CONN_A), "kept as dead until its own unbind");
        assert!(services.services.is_empty());
        let (out, _) = services.unbind(CONN_A);
        assert!(out.is_empty());
        assert!(!services.holds_connection(CONN_A));
    }

    #[test]
    fn a_plain_connection_alone_does_not_keep_a_stopped_service_up() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        bind(&mut services, CONN_A, false, &intent());
        services.record_stop(PKG, CLASS);
        let out = apply(&mut services);
        assert_eq!(
            methods(&out),
            ["connected", "scheduleUnbindService", "scheduleStopService"]
        );
        assert!(services.services.is_empty());
    }

    #[test]
    fn a_plain_bind_then_start_binds_the_service_it_creates() {
        let mut services = table();
        assert!(bind(&mut services, CONN_A, false, &intent()).is_empty());
        services.record_start(PKG, CLASS, &intent(), false, None);
        let out = apply(&mut services);
        assert_eq!(
            methods(&out),
            [
                "scheduleCreateService",
                "scheduleBindService",
                "scheduleServiceArgs"
            ]
        );
        assert!(services.by_token(TOKEN).expect("instance").bindings[0].requested);
    }

    #[test]
    fn a_start_then_plain_bind_binds_the_already_created_service() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        let out = bind(&mut services, CONN_A, false, &intent());
        assert_eq!(methods(&out), ["scheduleBindService"]);
    }

    #[test]
    fn a_start_then_bind_with_an_action_carries_the_bind_intent() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        let mut facts = intent();
        facts.action = Some("dev.raydo.BIND".into());
        bind(&mut services, CONN_A, true, &facts);
        assert_eq!(
            services.by_token(TOKEN).expect("instance").bindings[0].intent.action.as_deref(),
            Some("dev.raydo.BIND")
        );
    }

    #[test]
    fn stop_self_with_a_stale_start_id_does_not_stop() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        assert_eq!(services.stop_service_token(TOKEN, 1), Some(false));
        assert!(apply(&mut services).is_empty());
        assert_eq!(services.stop_service_token(TOKEN, 2), Some(true));
        assert_eq!(methods(&apply(&mut services)), ["scheduleStopService"]);
        assert_eq!(services.stop_service_token(TOKEN, 2), None);
    }

    #[test]
    fn stop_self_without_a_start_id_always_stops() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        assert_eq!(services.stop_service_token(TOKEN, -1), Some(true));
        assert_eq!(methods(&apply(&mut services)), ["scheduleStopService"]);
    }

    #[test]
    fn stop_self_of_a_bound_only_service_creates_no_start_record() {
        let mut services = table();
        bind(&mut services, CONN_A, true, &intent());
        assert_eq!(services.stop_service_token(TOKEN, 5), Some(false));
        assert_eq!(services.stop_service_token(TOKEN, -1), Some(true));
        assert!(services.starts.record(PKG, CLASS).is_none());
        assert!(services.starts.is_idle());
    }

    #[test]
    fn on_start_command_results_are_recorded() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.service_done_executing(TOKEN, SERVICE_DONE_EXECUTING_START, 1, START_STICKY);
        let record = services.starts.record(PKG, CLASS).expect("record");
        assert_eq!(record.start_command_result, Some(START_STICKY));
        assert!(!record.stop_if_killed);
        assert!(record.delivered_starts.is_empty());

        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.service_done_executing(TOKEN, SERVICE_DONE_EXECUTING_START, 2, START_NOT_STICKY);
        let record = services.starts.record(PKG, CLASS).expect("record");
        assert_eq!(record.start_command_result, Some(START_NOT_STICKY));
        assert!(record.stop_if_killed);

        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.service_done_executing(
            TOKEN,
            SERVICE_DONE_EXECUTING_START,
            3,
            START_REDELIVER_INTENT,
        );
        let record = services.starts.record(PKG, CLASS).expect("record");
        assert_eq!(record.start_command_result, Some(START_REDELIVER_INTENT));
        assert_eq!(record.delivered_starts.len(), 1);
        assert_eq!(record.delivered_starts[0].done_executing_count, 1);
        assert!(record.stop_if_killed);
    }

    #[test]
    fn lifecycle_acks_other_than_start_change_nothing() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.service_done_executing(TOKEN, SERVICE_DONE_EXECUTING_ANON, 0, 0);
        services.service_done_executing(TOKEN, SERVICE_DONE_EXECUTING_STOP, 0, 0);
        assert_eq!(
            services.starts.record(PKG, CLASS).and_then(|r| r.start_command_result),
            None
        );
    }

    #[test]
    fn the_token_of_a_stopped_service_is_retired_when_the_app_acks_the_destroy() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.record_stop(PKG, CLASS);
        apply(&mut services);
        assert!(services.take_retired_tokens().is_empty(), "the app has not answered yet");
        services.service_done_executing(TOKEN, SERVICE_DONE_EXECUTING_STOP, 0, 0);
        assert_eq!(services.take_retired_tokens(), [TOKEN]);
        assert!(services.take_retired_tokens().is_empty());
    }

    #[test]
    fn the_token_of_a_service_in_a_dead_process_is_retired_at_once() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.record_stop(PKG, CLASS);
        apply(&mut services);
        let _ = services.process_died(1);
        assert_eq!(services.take_retired_tokens(), [TOKEN]);
    }

    #[test]
    fn start_foreground_clears_the_contract_and_queues_the_notification() {
        let mut services = table();
        let before = Instant::now();
        services.record_start(PKG, CLASS, &intent(), true, None);
        services.apply_starts(&process(), &info(), &tokens(), before);
        let record = services.starts.record(PKG, CLASS).expect("record");
        assert!(record.foreground.required);
        assert_eq!(
            record.foreground.deadline,
            Some(before + FOREGROUND_START_TIMEOUT)
        );

        services
            .set_service_foreground(TOKEN, 7, Some(notification()), 0, -1)
            .expect("startForeground");
        let record = services.starts.record(PKG, CLASS).expect("record");
        assert!(record.foreground.active && !record.foreground.required);
        let effects = services.starts.take_effects();
        assert_eq!(effects.len(), 1);
        match &effects[0] {
            ForegroundEffect::Post {
                package,
                id,
                notification,
            } => {
                assert_eq!((package.as_str(), *id), (PKG, 7));
                assert_eq!(
                    notification.field(NOTIFICATION_FLAGS_FIELD),
                    Some(&Value::Int(FLAG_FOREGROUND_SERVICE | FLAG_ONGOING_EVENT))
                );
            }
            other => panic!("expected a post, got {other:?}"),
        }
        assert_eq!(services.foreground_service_type(TOKEN), 8);
    }

    #[test]
    fn start_foreground_without_a_notification_is_an_illegal_argument() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        let error = services
            .set_service_foreground(TOKEN, 7, None, 0, -1)
            .expect_err("null notification");
        assert!(error.to_string().contains("null notification"));
    }

    fn started_with(manifest: i32, target_sdk: i32) -> HostServices {
        let mut services = table();
        let mut service_info = info();
        let entry = service_info.get_mut(&format!("{PKG}/{CLASS}")).expect("service info");
        entry.0.foreground_service_type = manifest;
        entry.1.target_sdk = target_sdk;
        services.record_start(PKG, CLASS, &intent(), false, None);
        services.apply_starts(&process(), &service_info, &tokens(), Instant::now());
        services
    }

    fn start_foreground(services: &mut HostServices, service_type: i32) -> Result<()> {
        services.set_service_foreground(TOKEN, 7, Some(notification()), 0, service_type)
    }

    fn code_of(result: Result<()>) -> i32 {
        match result.expect_err("expected an exception") {
            ServiceError::Android { code, .. } => code,
            other => panic!("unexpected {other:?}"),
        }
    }

    fn bound_only(manifest: i32, target_sdk: i32) -> HostServices {
        let mut services = table();
        let (mut service_info, mut app_info) = infos();
        service_info.foreground_service_type = manifest;
        app_info.target_sdk = target_sdk;
        services
            .bind(
                &resolved(),
                BinderId(TOKEN),
                0x0000_0001_0000_0007,
                &intent(),
                &service_info,
                &app_info,
                Some((1, THREAD)),
                true,
            )
            .expect("bind");
        services
    }

    #[test]
    fn bound_only_service_uses_the_manifest_type() {
        let mut services = bound_only(1, 34);
        start_foreground(&mut services, -1).expect("manifest dataSync type");
        assert_eq!(services.foreground_service_type(TOKEN), 1);
    }

    #[test]
    fn bound_only_service_without_a_manifest_type_fails_missing_for_target_34() {
        let mut services = bound_only(0, 34);
        let error = start_foreground(&mut services, -1).expect_err("missing type");
        match error {
            ServiceError::Android { code, message } => {
                assert_eq!(code, crate::exception::EX_ILLEGAL_STATE);
                assert!(message.contains("Missing"), "{message}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn bound_only_service_without_a_manifest_type_is_allowed_for_target_33() {
        let mut services = bound_only(0, 33);
        start_foreground(&mut services, -1).expect("legacy untyped foreground service");
    }

    #[test]
    fn bound_only_service_rejects_a_type_outside_the_manifest_type() {
        let mut services = bound_only(1, 34);
        assert_eq!(
            code_of(start_foreground(&mut services, 2)),
            crate::exception::EX_ILLEGAL_ARGUMENT
        );
    }

    #[test]
    fn manifest_without_a_type_fails_for_target_34_when_start_foreground_uses_manifest_type() {
        let mut services = started_with(0, 34);
        assert_eq!(
            code_of(start_foreground(&mut services, -1)),
            crate::exception::EX_ILLEGAL_STATE
        );
        assert!(!services.starts.record(PKG, CLASS).expect("record").foreground.active);
    }

    #[test]
    fn manifest_without_a_type_is_allowed_below_target_34() {
        let mut services = started_with(0, 33);
        start_foreground(&mut services, -1).expect("legacy untyped foreground service");
    }

    #[test]
    fn manifest_without_a_type_rejects_a_non_zero_type() {
        let mut services = started_with(0, 33);
        assert_eq!(
            code_of(start_foreground(&mut services, 8)),
            crate::exception::EX_ILLEGAL_ARGUMENT
        );
    }

    #[test]
    fn a_type_outside_the_manifest_subset_is_an_illegal_argument() {
        let mut services = started_with(8, 34);
        assert_eq!(
            code_of(start_foreground(&mut services, 8 | 2)),
            crate::exception::EX_ILLEGAL_ARGUMENT
        );
        start_foreground(&mut services, 8).expect("exact subset");
    }

    #[test]
    fn only_minus_one_means_the_manifest_type() {
        let mut services = started_with(8, 34);
        start_foreground(&mut services, -1).expect("manifest type");
        assert_eq!(services.foreground_service_type(TOKEN), 8);
        assert_eq!(
            code_of(start_foreground(&mut services, -2)),
            crate::exception::EX_ILLEGAL_ARGUMENT
        );
    }

    #[test]
    fn an_explicit_zero_type_is_prohibited_for_target_34_even_with_a_manifest_type() {
        let mut services = started_with(8, 34);
        assert_eq!(
            code_of(start_foreground(&mut services, 0)),
            crate::exception::EX_ILLEGAL_STATE
        );
        let mut legacy = started_with(8, 33);
        start_foreground(&mut legacy, 0).expect("explicit none below target 34");
    }

    #[test]
    fn foreground_type_must_be_declared_by_the_service() {
        let mut services = table();
        let mut service_info = info();
        service_info
            .get_mut(&format!("{PKG}/{CLASS}"))
            .expect("service info")
            .0
            .foreground_service_type = 1;
        services.record_start(PKG, CLASS, &intent(), false, None);
        services.apply_starts(&process(), &service_info, &tokens(), Instant::now());
        let error = services
            .set_service_foreground(TOKEN, 7, Some(notification()), 0, 2)
            .expect_err("undeclared foreground service type");
        assert!(error.to_string().contains("not a subset"));
    }

    #[test]
    fn a_changed_notification_id_cancels_the_old_notification() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services
            .set_service_foreground(TOKEN, 7, Some(notification()), 0, 8)
            .expect("first");
        services.starts.take_effects();
        services
            .set_service_foreground(TOKEN, 9, Some(notification()), 0, 8)
            .expect("second");
        let effects = services.starts.take_effects();
        assert!(matches!(
            effects.as_slice(),
            [
                ForegroundEffect::Release { id: 7, remove: true, .. },
                ForegroundEffect::Post { id: 9, .. }
            ]
        ));
        assert_eq!(services.foreground_service_type(TOKEN), 8);
    }

    #[test]
    fn stop_foreground_resets_the_type_and_keeps_the_id_unless_removed_or_detached() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services
            .set_service_foreground(TOKEN, 7, Some(notification()), 0, 8)
            .expect("start");
        services.starts.take_effects();

        services
            .set_service_foreground(TOKEN, 0, None, 0, 0)
            .expect("legacy stop");
        let record = services.starts.record(PKG, CLASS).expect("record");
        assert!(!record.foreground.active);
        assert_eq!(record.foreground.service_type, 0);
        assert_eq!(record.foreground.id, 7);
        assert!(matches!(
            services.starts.take_effects().as_slice(),
            [ForegroundEffect::Release { id: 7, remove: false, clear_ongoing: true, .. }]
        ));

        services
            .set_service_foreground(TOKEN, 7, Some(notification()), 0, 8)
            .expect("restart");
        services.starts.take_effects();
        services
            .set_service_foreground(TOKEN, 0, None, STOP_FOREGROUND_DETACH, 0)
            .expect("detach");
        assert_eq!(services.starts.record(PKG, CLASS).expect("record").foreground.id, 0);

        services
            .set_service_foreground(TOKEN, 7, Some(notification()), 0, 8)
            .expect("restart");
        services.starts.take_effects();
        services
            .set_service_foreground(TOKEN, 0, None, STOP_FOREGROUND_REMOVE, 0)
            .expect("remove");
        assert_eq!(services.starts.record(PKG, CLASS).expect("record").foreground.id, 0);
        assert!(matches!(
            services.starts.take_effects().as_slice(),
            [ForegroundEffect::Release { id: 7, remove: true, .. }]
        ));
    }

    #[test]
    fn a_legacy_stopped_foreground_notification_is_cancelled_when_the_service_goes() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services
            .set_service_foreground(TOKEN, 7, Some(notification()), 0, -1)
            .expect("start");
        services
            .set_service_foreground(TOKEN, 0, None, 0, 0)
            .expect("legacy stop");
        services.starts.take_effects();
        services.record_stop(PKG, CLASS);
        apply(&mut services);
        assert!(matches!(
            services.starts.take_effects().as_slice(),
            [ForegroundEffect::Release { id: 7, remove: true, .. }]
        ));
    }

    #[test]
    fn a_missing_start_foreground_times_out_and_is_reported() {
        let mut services = table();
        let before = Instant::now();
        services.record_start(PKG, CLASS, &intent(), true, None);
        services.apply_starts(&process(), &info(), &tokens(), before);
        assert!(services
            .apply_starts(&process(), &info(), &tokens(), before + Duration::from_secs(29))
            .is_empty());
        let out = services.apply_starts(
            &process(),
            &info(),
            &tokens(),
            before + FOREGROUND_START_TIMEOUT + Duration::from_millis(1),
        );
        assert_eq!(methods(&out), ["scheduleStopService"]);
        let kinds: Vec<&str> = services.starts.events().iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ["foreground_start_timeout"]);
        assert!(services.services.is_empty());
        assert_eq!(
            services.starts.take_stopped(),
            [(PKG.to_string(), CLASS.to_string())]
        );
    }

    #[test]
    fn stopping_while_start_foreground_is_owed_is_a_contract_violation() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), true, None);
        apply(&mut services);
        services.record_stop(PKG, CLASS);
        apply(&mut services);
        let kinds: Vec<&str> = services.starts.events().iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ["foreground_contract_violated"]);
    }

    #[test]
    fn forgetting_a_service_that_owes_start_foreground_records_the_violation() {
        let mut table = StartTable::default();
        let record = table.entry(PKG, CLASS);
        record.foreground.required = true;
        record.owner_tag = Some(1);
        table.forget(PKG, CLASS);
        let kinds: Vec<&str> = table.events().iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ["foreground_contract_violated"]);
    }

    #[test]
    fn forgetting_a_service_that_never_ran_records_no_violation() {
        let mut table = StartTable::default();
        table.entry(PKG, CLASS).foreground.required = true;
        table.forget(PKG, CLASS);
        assert!(table.events().is_empty());
    }

    #[test]
    fn a_dead_process_drops_the_start_state_and_says_a_sticky_service_is_not_restarted() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.service_done_executing(TOKEN, SERVICE_DONE_EXECUTING_START, 1, START_STICKY);
        services.starts_process_died(1);
        assert!(services.starts.record(PKG, CLASS).is_none());
        let kinds: Vec<&str> = services.starts.events().iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ["restart_not_implemented"]);
        assert_eq!(
            services.starts.take_stopped(),
            [(PKG.to_string(), CLASS.to_string())]
        );
    }

    #[test]
    fn a_dead_process_with_a_not_sticky_service_stops_with_it() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.service_done_executing(TOKEN, SERVICE_DONE_EXECUTING_START, 1, START_NOT_STICKY);
        services.starts_process_died(1);
        let kinds: Vec<&str> = services.starts.events().iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ["stopped_with_process"]);
    }

    #[test]
    fn a_dead_process_with_an_undelivered_redelivery_start_is_restartable() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.service_done_executing(
            TOKEN,
            SERVICE_DONE_EXECUTING_START,
            1,
            START_REDELIVER_INTENT,
        );
        services.starts_process_died(1);
        let kinds: Vec<&str> = services.starts.events().iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ["restart_not_implemented"]);
    }

    #[test]
    fn a_dead_foreground_service_releases_its_notification() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services
            .set_service_foreground(TOKEN, 7, Some(notification()), 0, -1)
            .expect("start");
        services.starts.take_effects();
        services.starts_process_died(1);
        assert!(matches!(
            services.starts.take_effects().as_slice(),
            [ForegroundEffect::Release { id: 7, remove: true, .. }]
        ));
    }

    #[test]
    fn nothing_is_recorded_while_the_table_is_disabled() {
        let mut services = HostServices::new();
        services.record_start(PKG, CLASS, &intent(), false, None);
        assert!(services.starts.is_idle());
        assert!(services.plan_starts(&process(), Instant::now()).is_empty());
    }

    #[test]
    fn plan_asks_for_a_token_only_when_the_process_is_there_and_no_instance_exists() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        let work = services.plan_starts(&[], Instant::now());
        assert_eq!(work.len(), 1);
        assert!(!work[0].needs_token);
        let work = services.plan_starts(&process(), Instant::now());
        assert!(work[0].needs_token);
        apply(&mut services);
        services.record_start(PKG, CLASS, &intent(), false, None);
        let work = services.plan_starts(&process(), Instant::now());
        assert!(!work[0].needs_token);
    }

    #[test]
    fn the_args_parcel_is_a_one_element_parceled_list_slice() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        let out = apply(&mut services);
        let args = out.iter().find(|d| d.method == "scheduleServiceArgs").unwrap();
        let mut data = args.data.clone();
        data.set_data_position(0);
        data.enforce_interface(APP_THREAD).expect("interface token");
        let binder = data.read_strong_binder().expect("token");
        assert_eq!(binder.map(|b| b.0), Some(TOKEN));
        assert_eq!(data.read_int32().unwrap(), 1);
        assert_eq!(data.read_int32().unwrap(), 1);
        assert_eq!(
            data.read_string16().unwrap().as_deref(),
            Some(SERVICE_START_ARGS_CLASS)
        );
        assert_eq!(data.read_int32().unwrap(), 1);
        assert_eq!(data.read_int32().unwrap(), 0);
        assert_eq!(data.read_int32().unwrap(), 1);
        assert_eq!(data.read_int32().unwrap(), 0);
        assert_eq!(data.read_int32().unwrap(), 1);
    }

    #[test]
    fn the_ams_view_stops_counting_a_service_the_table_stopped() {
        use crate::ams::{AmsState, ServiceRecord};
        let key = format!("{PKG}/{CLASS}");
        let record = |bind_count| ServiceRecord {
            package: PKG.into(),
            class: CLASS.into(),
            started: true,
            bind_count,
        };
        let mut ams = AmsState::new();
        ams.host_services.enabled = true;
        ams.services.insert(key.clone(), record(0));
        ams.host_services.record_start(PKG, CLASS, &intent(), false, None);
        ams.host_services.starts.forget(PKG, CLASS);
        ams.drop_stopped_started_services();
        assert!(!ams.services.contains_key(&key));

        ams.services.insert(key.clone(), record(1));
        ams.host_services.record_start(PKG, CLASS, &intent(), false, None);
        ams.host_services.starts.forget(PKG, CLASS);
        ams.drop_stopped_started_services();
        assert!(!ams.services[&key].started);
    }

    #[test]
    fn a_plain_never_started_bind_retires_its_token_on_unbind() {
        let mut services = table();
        assert!(bind(&mut services, CONN_A, false, &intent()).is_empty());
        let (out, gone) = services.unbind(CONN_A);
        assert!(out.is_empty());
        assert_eq!(gone.len(), 1);
        assert_eq!(services.take_retired_tokens(), [TOKEN]);
    }

    #[test]
    fn a_null_on_bind_keeps_the_service_until_unbind_stops_it_once() {
        let mut services = table();
        bind(&mut services, CONN_A, true, &intent());
        let connected = services.publish_service(TOKEN, &intent(), 0).expect("publish").expect("owned");
        assert_eq!(methods(&connected), ["connected"]);
        assert!(services.by_token(TOKEN).is_some(), "the binding stays registered");

        let second = bind(&mut services, CONN_B, true, &intent());
        assert_eq!(methods(&second), ["connected"]);

        services.unbind(CONN_B);
        let (out, gone) = services.unbind(CONN_A);
        assert_eq!(methods(&out), ["scheduleUnbindService", "scheduleStopService"]);
        assert_eq!(gone.len(), 1);
        assert!(services.take_retired_tokens().is_empty());
        services.service_done_executing(TOKEN, SERVICE_DONE_EXECUTING_STOP, 0, 0);
        assert_eq!(services.take_retired_tokens(), [TOKEN]);
    }

    #[test]
    fn a_missing_package_record_is_a_delivery_failure_and_not_retried() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        let empty_info = BTreeMap::new();
        let empty_tokens = BTreeMap::new();
        let out = services.apply_starts(&process(), &empty_info, &empty_tokens, Instant::now());
        assert!(out.is_empty());
        assert!(services.starts.record(PKG, CLASS).is_none());
        assert!(!services.service_is_live(PKG, CLASS));
        assert!(!services.package_has_service_work(PKG));
        assert_eq!(
            services.starts.take_stopped(),
            [(PKG.to_string(), CLASS.to_string())]
        );
        let kinds: Vec<&str> = services.starts.events().iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ["delivery_failed"]);
        services.apply_starts(&process(), &empty_info, &empty_tokens, Instant::now());
        assert_eq!(services.starts.events().len(), 1);
    }

    #[test]
    fn a_foreground_timeout_of_a_bound_service_still_marks_it_not_started_in_ams() {
        use crate::ams::{AmsState, ServiceRecord};
        let key = format!("{PKG}/{CLASS}");
        let mut ams = AmsState::new();
        ams.host_services.enabled = true;
        ams.services.insert(
            key.clone(),
            ServiceRecord {
                package: PKG.into(),
                class: CLASS.into(),
                started: true,
                bind_count: 1,
            },
        );
        let before = Instant::now();
        ams.host_services.record_start(PKG, CLASS, &intent(), true, None);
        ams.host_services
            .apply_starts(&process(), &info(), &tokens(), before);
        bind(&mut ams.host_services, CONN_A, true, &intent());
        let out = ams.host_services.apply_starts(
            &process(),
            &info(),
            &tokens(),
            before + FOREGROUND_START_TIMEOUT + Duration::from_millis(1),
        );
        assert!(out.is_empty(), "the binding keeps the service alive");
        ams.drop_stopped_started_services();
        assert!(!ams.services[&key].started);
        assert!(ams.host_services.service_is_live(PKG, CLASS));
        assert!(ams.service_work_for_package(PKG));
    }

    #[test]
    fn a_dead_owner_leaves_no_service_work_or_live_service_in_ams() {
        use crate::ams::AmsState;
        let mut ams = AmsState::new();
        ams.host_services.enabled = true;
        ams.host_services.record_start(PKG, CLASS, &intent(), false, None);
        ams.host_services
            .apply_starts(&process(), &info(), &tokens(), Instant::now());
        bind(&mut ams.host_services, CONN_A, true, &intent());
        assert!(ams.service_work_for_package(PKG));
        ams.host_services.starts_process_died(1);
        let _ = ams.host_services.process_died(1);
        ams.drop_stopped_started_services();
        assert!(!ams.service_work_for_package(PKG));
        assert!(!ams.host_services.service_is_live(PKG, CLASS));
    }

    #[test]
    fn a_dead_client_drops_its_pending_binds_and_bind_count() {
        use crate::ams::{AmsState, PendingBind, ServiceRecord};
        let client = (1u64 << 32) | (2 << 34) | 9;
        let key = format!("{PKG}/{CLASS}");
        let mut ams = AmsState::new();
        ams.host_services.enabled = true;
        bind(&mut ams.host_services, client, true, &intent());
        ams.services.insert(
            key.clone(),
            ServiceRecord {
                package: PKG.into(),
                class: CLASS.into(),
                started: false,
                bind_count: 1,
            },
        );
        ams.pending_binds.push(PendingBind {
            connection: client,
            package: PKG.into(),
            class: CLASS.into(),
            binder: 0,
            auto_create: true,
        });
        assert!(ams.service_work_for_package(PKG));
        ams.drop_binds_of_client(2);
        let _ = ams.host_services.process_died(2);
        assert!(ams.pending_binds.is_empty());
        assert!(!ams.services.contains_key(&key));
        assert!(!ams.service_work_for_package(PKG));
    }

    #[test]
    fn a_late_publish_after_the_last_unbind_of_a_started_service_is_ignored() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        bind(&mut services, CONN_A, true, &intent());
        let first = 0x0000_0001_0000_0021;
        services.publish_service(TOKEN, &intent(), first).expect("publish");
        services.unbind(CONN_A);
        let late = services.publish_service(TOKEN, &intent(), first).expect("late publish");
        assert_eq!(late.map(|d| d.len()), Some(0));
        let out = bind(&mut services, CONN_B, true, &intent());
        assert_eq!(
            methods(&out),
            ["connected"],
            "the binding keeps its binder while the service lives; onBind does not run again"
        );
    }

    #[test]
    fn a_plain_bound_never_started_uncreated_service_is_not_live_for_stop_service() {
        let mut services = table();
        bind(&mut services, CONN_A, false, &intent());
        assert!(!services.service_is_live(PKG, CLASS));
        assert!(!services.package_has_service_work(PKG));
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        assert!(services.service_is_live(PKG, CLASS));
    }
}
