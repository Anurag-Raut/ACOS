//! AOSP `ActiveServices` for a **started** service (`Context.startService` /
//! `startForegroundService`, `stopService`, `Service.stopSelf*`).
//!
//! On a device `ActivityManagerService.startService` resolves the intent to a
//! `ServiceRecord`, records `startRequested`, queues a `StartItem` with the next
//! `startId` (`ServiceRecord.makeNextStartId`), brings the owning process up
//! (lazily, exactly like an activity launch or a bind) and, once the app is
//! attached, runs `realStartServiceLocked` (`scheduleCreateService`) followed by
//! `sendServiceArgsLocked` (`scheduleServiceArgs`, one `ServiceStartArgs` per
//! queued item). The app answers every lifecycle call with
//! `IActivityManager.serviceDoneExecuting`; `onStartCommand`'s return value
//! arrives there and decides whether a killed service is restarted
//! (`stopIfKilled`). `stopService`, `Service.stopSelf` (`stopServiceToken`) and
//! the end of the last `BIND_AUTO_CREATE` connection all end in
//! `bringDownServiceIfNeededLocked`, whose test is `isServiceNeededLocked`: a
//! service stays up while it is started **or** an auto-create connection holds
//! it.
//!
//! ## One service instance, two kinds of state
//!
//! The *instance* (token, owning process, `created`, bound state) is the
//! [`crate::service_bind::BoundService`] record the bind table already owns: the
//! guest keeps one `Service` per `ServiceRecord.token`, so a started service that
//! is bound later (or the other way round) must reuse that token and must never be
//! created twice. A started-only service gets such a record with no connections
//! when it is created. Everything that is specific to *being started* (start ids,
//! queued and delivered start items, `onStartCommand`'s result, the foreground
//! contract) lives here, in [`StartTable`], keyed by component. The bind table
//! consults it through [`StartTable::is_started`] and nothing else.
//!
//! ## Pull, not push
//!
//! Recording a start or a stop only changes this state (it is called from the
//! activity manager's `startService`/`stopService`/`stopServiceToken` handlers,
//! the `PendingIntent` sender and the control ops alike). The deliveries are
//! produced by [`HostServices::apply_starts`], which the host runs where it drains
//! every other `system -> app` queue (after each transaction and control op), so
//! one path serves every way a start can arrive and a start that waits for its
//! process is flushed by the first drain after that process attached.

use std::time::{Duration, Instant};

use acos_parcel::{BinderId, Parcel};
use serde_json::{json, Value as Json};

use crate::ams::IntentFacts;
use crate::error::{Result, ServiceError};
use crate::host::PendingDelivery;
use crate::pms::{AppInfo, ServiceInfo};
use crate::service_bind::{
    default_compat_info, request, BoundIntentFilter, BoundService, HostServices, APP_THREAD,
    PROCESS_STATE_TOP, SCHEDULE_CREATE_SERVICE, SCHEDULE_STOP_SERVICE,
};
use crate::value::{Parcelable, Value};

/// `IApplicationThread.scheduleServiceArgs(IBinder, ParceledListSlice)`.
pub const SCHEDULE_SERVICE_ARGS: u32 = 8;
/// The element class of the `ParceledListSlice` `scheduleServiceArgs` carries.
pub const SERVICE_START_ARGS_CLASS: &str = "android.app.ServiceStartArgs";

/// `ActivityThread.SERVICE_DONE_EXECUTING_ANON`.
pub const SERVICE_DONE_EXECUTING_ANON: i32 = 0;
/// `ActivityThread.SERVICE_DONE_EXECUTING_START`.
pub const SERVICE_DONE_EXECUTING_START: i32 = 1;
/// `ActivityThread.SERVICE_DONE_EXECUTING_STOP`.
pub const SERVICE_DONE_EXECUTING_STOP: i32 = 2;

/// `Service.START_STICKY_COMPATIBILITY`.
pub const START_STICKY_COMPATIBILITY: i32 = 0;
/// `Service.START_STICKY`.
pub const START_STICKY: i32 = 1;
/// `Service.START_NOT_STICKY`.
pub const START_NOT_STICKY: i32 = 2;
/// `Service.START_REDELIVER_INTENT`.
pub const START_REDELIVER_INTENT: i32 = 3;
/// `Service.START_TASK_REMOVED_COMPLETE`.
pub const START_TASK_REMOVED_COMPLETE: i32 = 1000;
/// `Service.STOP_FOREGROUND_REMOVE`.
pub const STOP_FOREGROUND_REMOVE: i32 = 1;
/// `Notification.FLAG_FOREGROUND_SERVICE`.
pub const FLAG_FOREGROUND_SERVICE: i32 = 0x40;
/// `Notification.FLAG_ONGOING_EVENT`.
pub const FLAG_ONGOING_EVENT: i32 = 0x2;
/// The `Notification` payload's `flags` field (MODNOTIF3 codec order).
const NOTIFICATION_FLAGS_FIELD: usize = 13;

/// `ActivityManagerConstants.DEFAULT_SERVICE_START_FOREGROUND_TIMEOUT_MS`
/// (android-14.0.0_r75): how long `startForegroundService` waits for the service
/// to call `startForeground`.
pub const FOREGROUND_START_TIMEOUT: Duration = Duration::from_millis(30_000);

/// Start items kept per service before further starts are refused.
pub const MAX_PENDING_STARTS: usize = 256;
/// Diagnostics kept per session.
const MAX_EVENTS: usize = 64;

/// One queued or delivered `startService` request (AOSP `ServiceRecord.StartItem`).
#[derive(Debug, Clone)]
pub struct StartItem {
    /// `startId`.
    pub id: i32,
    /// The intent the caller started the service with.
    pub intent: IntentFacts,
    /// Times the item was sent to the app.
    pub delivery_count: i32,
    /// Times the app finished it with `START_REDELIVER_INTENT`.
    pub done_executing_count: i32,
}

/// The foreground half of a service (AOSP `ServiceRecord.isForeground`,
/// `foregroundId`, `foregroundServiceType`).
#[derive(Debug, Clone, Default)]
pub struct ForegroundState {
    /// `startForeground` was accepted and `stopForeground` has not run.
    pub active: bool,
    /// `startForegroundService` promised a `startForeground` call that has not come.
    pub required: bool,
    /// When the promise expires; `None` until `onStartCommand` was handed over.
    pub deadline: Option<Instant>,
    /// The notification id.
    pub id: i32,
    /// `foregroundServiceType` the call carried (the manifest value is resolved by
    /// the caller; `FOREGROUND_SERVICE_TYPE_MANIFEST` is recorded as `0` because
    /// the package manager does not parse `android:foregroundServiceType`).
    pub service_type: i32,
}

/// Started-service state of one component (the start-specific part of AOSP's
/// `ServiceRecord`).
#[derive(Debug, Clone)]
pub struct StartRecord {
    /// Owning package.
    pub package: String,
    /// Service class.
    pub class: String,
    /// `startRequested`: nothing has stopped the service since it was started.
    pub start_requested: bool,
    /// `callStart`.
    pub call_start: bool,
    /// `lastStartId`.
    pub last_start_id: i32,
    /// Items the app has not been handed yet.
    pub pending_starts: Vec<StartItem>,
    /// Items the app has but has not finished with `stopSelf(startId)`.
    pub delivered_starts: Vec<StartItem>,
    /// `stopIfKilled`.
    pub stop_if_killed: bool,
    /// `startCommandResult`: the last `onStartCommand` return value.
    pub start_command_result: Option<i32>,
    /// Starts requested over the record's life.
    pub total_starts: u64,
    /// The process tag that asked for the last start.
    pub started_by: Option<u32>,
    /// The process tag the service instance runs in.
    pub owner_tag: Option<u32>,
    /// Foreground state.
    pub foreground: ForegroundState,
    stop_check: bool,
}

impl StartRecord {
    fn new(package: &str, class: &str) -> Self {
        Self {
            package: package.to_string(),
            class: class.to_string(),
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
}

/// A foreground-service notification action the host performs on the
/// notification service (the recorder `core` installs, or `system.notifications`
/// when attached).
#[derive(Debug, Clone)]
pub enum ForegroundEffect {
    /// `ServiceRecord.postNotification`: enqueue the notification with
    /// `FLAG_FOREGROUND_SERVICE`.
    Post {
        /// Posting package.
        package: String,
        /// Notification id.
        id: i32,
        /// The `android.app.Notification` payload.
        notification: Parcelable,
    },
    /// `cancelForegroundNotificationLocked` / `stopForeground`.
    Release {
        /// Owning package.
        package: String,
        /// Notification id.
        id: i32,
        /// `STOP_FOREGROUND_REMOVE`: cancel it; otherwise it only stops being a
        /// foreground-service notification.
        remove: bool,
    },
}

/// A structured note about something AOSP does that ACOS reports instead of
/// performing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceEvent {
    /// `package/class`.
    pub component: String,
    /// Stable machine-readable kind.
    pub kind: &'static str,
    /// Human-readable detail.
    pub detail: String,
}

/// The started-service table (one per [`HostServices`]).
#[derive(Debug, Default, Clone)]
pub struct StartTable {
    records: Vec<StartRecord>,
    effects: Vec<ForegroundEffect>,
    events: Vec<ServiceEvent>,
}

/// An attached guest process a started service can run in.
#[derive(Debug, Clone)]
pub struct ProcessHandle {
    /// The process tag.
    pub tag: u32,
    /// The package it runs.
    pub package: String,
    /// Its `IApplicationThread` binder.
    pub thread: u64,
}

/// What [`HostServices::plan_starts`] says the host has to look up before
/// [`HostServices::apply_starts`] can run (both need state the table does not
/// own: the package manager and the host's node registry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartWork {
    /// Owning package.
    pub package: String,
    /// Service class.
    pub class: String,
    /// The service has no instance record yet, so a token must be minted.
    pub needs_token: bool,
}

impl StartTable {
    /// Whether `package/class` has an outstanding start request (AOSP
    /// `ServiceRecord.startRequested`).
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

    fn note(&mut self, component: String, kind: &'static str, detail: String) {
        eprintln!("acos-services: service {component}: {kind}: {detail}");
        if self.events.len() >= MAX_EVENTS {
            self.events.remove(0);
        }
        self.events.push(ServiceEvent {
            component,
            kind,
            detail,
        });
    }

    /// The structured notes recorded so far (oldest first).
    #[must_use]
    pub fn events(&self) -> &[ServiceEvent] {
        &self.events
    }

    /// The record of one component.
    #[must_use]
    pub fn record(&self, package: &str, class: &str) -> Option<&StartRecord> {
        self.find(package, class)
    }

    /// The service instance is gone: drop its start state and take its
    /// foreground notification down.
    pub fn forget(&mut self, package: &str, class: &str) {
        let Some(index) = self
            .records
            .iter()
            .position(|r| r.package == package && r.class == class)
        else {
            return;
        };
        let record = self.records.remove(index);
        if record.foreground.active {
            self.effects.push(ForegroundEffect::Release {
                package: record.package,
                id: record.foreground.id,
                remove: true,
            });
        }
    }

    /// The foreground notification actions queued since the last call.
    pub fn take_effects(&mut self) -> Vec<ForegroundEffect> {
        std::mem::take(&mut self.effects)
    }

    /// Whether anything is queued for the host to do.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.records.is_empty() && self.effects.is_empty()
    }
}

impl HostServices {
    /// `ActiveServices.startServiceInnerLocked`: record that `package/class` was
    /// started. The create/args deliveries follow from [`Self::apply_starts`].
    ///
    /// `fg_required` is `startForegroundService`'s promise
    /// (`r.fgRequired = fgRequired`, overwritten by every start).
    pub fn record_start(
        &mut self,
        package: &str,
        class: &str,
        intent: &IntentFacts,
        fg_required: bool,
        caller_tag: Option<u32>,
    ) {
        if !self.enabled {
            return;
        }
        let record = self.starts.entry(package, class);
        if record.pending_starts.len() >= MAX_PENDING_STARTS {
            let component = record.key();
            self.starts.note(
                component,
                "start_refused",
                format!("more than {MAX_PENDING_STARTS} start requests are waiting for the service's process"),
            );
            return;
        }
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

    /// `ActiveServices.stopServiceLocked(ServiceRecord)`: the service is no longer
    /// started. The bring-down (if nothing else needs the service) follows from
    /// [`Self::apply_starts`].
    pub fn record_stop(&mut self, package: &str, class: &str) {
        if !self.enabled {
            return;
        }
        if let Some(record) = self.starts.find_mut(package, class) {
            record.start_requested = false;
            record.call_start = false;
            record.stop_check = true;
        }
    }

    /// `ActiveServices.stopServiceTokenLocked`: `Service.stopSelf()` /
    /// `stopSelf(startId)` / `stopSelfResult(startId)`.
    ///
    /// `None` when the token names no live service (AOSP answers `false` and logs).
    pub fn stop_service_token(&mut self, token: u64, start_id: i32) -> Option<bool> {
        let (package, class) = {
            let service = self.by_token(token)?;
            (service.package.clone(), service.class.clone())
        };
        let record = self.starts.entry(&package, &class);
        if start_id >= 0 {
            if let Some(index) = record.find_delivered_start(start_id, false) {
                record.delivered_starts.drain(..=index);
            }
            if record.last_start_id != start_id {
                return Some(false);
            }
        }
        record.start_requested = false;
        record.call_start = false;
        record.stop_check = true;
        Some(true)
    }

    /// `IActivityManager.serviceDoneExecuting` for a started service
    /// (`ActiveServices.serviceDoneExecutingLocked(r, type, startId, res)`).
    ///
    /// `onStartCommand`'s result is recorded here; the other lifecycle callbacks
    /// need no bookkeeping.
    pub fn service_done_executing(&mut self, token: u64, kind: i32, start_id: i32, result: i32) {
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

    /// `ActiveServices.setServiceForegroundLocked`: `Service.startForeground` /
    /// `stopForeground`.
    ///
    /// `id != 0` makes the service a foreground service and queues the
    /// notification; `id == 0` is `stopForeground(flags)`.
    pub fn set_service_foreground(
        &mut self,
        token: u64,
        id: i32,
        notification: Option<Parcelable>,
        flags: i32,
        service_type: i32,
    ) -> Result<()> {
        let Some((package, class)) = self
            .by_token(token)
            .map(|s| (s.package.clone(), s.class.clone()))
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
            if let Parcelable::Ordered { values, .. } = &mut notification {
                if let Some(Value::Int(flags)) = values.get_mut(NOTIFICATION_FLAGS_FIELD) {
                    *flags |= FLAG_FOREGROUND_SERVICE | FLAG_ONGOING_EVENT;
                }
            }
            let stored_type = if service_type < 0 { 0 } else { service_type };
            let owner = self.by_token(token).and_then(|s| s.owner_tag);
            let record = self.starts.entry(&package, &class);
            record.owner_tag = owner.or(record.owner_tag);
            record.foreground.required = false;
            record.foreground.deadline = None;
            record.foreground.active = true;
            record.foreground.id = id;
            record.foreground.service_type = stored_type;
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
        if record.foreground.active {
            let previous = record.foreground.id;
            record.foreground.active = false;
            self.starts.effects.push(ForegroundEffect::Release {
                package,
                id: previous,
                remove: flags & STOP_FOREGROUND_REMOVE != 0,
            });
        }
        Ok(())
    }

    /// `ActiveServices.getForegroundServiceTypeLocked`.
    #[must_use]
    pub fn foreground_service_type(&self, token: u64) -> i32 {
        self.by_token(token)
            .and_then(|s| self.starts.find(&s.package, &s.class))
            .map_or(0, |r| r.foreground.service_type)
    }

    /// A process died: every started service that ran in it loses its start
    /// state (`ActiveServices.killServicesLocked`).
    ///
    /// AOSP restarts a started service whose `onStartCommand` returned a sticky
    /// result (`scheduleServiceRestartLocked`, with a back-off). ACOS does not
    /// implement that restart: the service stays stopped and the fact is recorded
    /// as a `restart_not_implemented` event, never as a silent success.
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
            if record.foreground.active {
                self.starts.effects.push(ForegroundEffect::Release {
                    package: record.package.clone(),
                    id: record.foreground.id,
                    remove: true,
                });
            }
            if record.start_requested {
                let restartable = !record.stop_if_killed;
                self.starts.note(
                    record.key(),
                    if restartable {
                        "restart_not_implemented"
                    } else {
                        "stopped_with_process"
                    },
                    if restartable {
                        format!(
                            "the process died while the service was started (last onStartCommand result {:?}); AOSP would restart it, ACOS does not",
                            record.start_command_result
                        )
                    } else {
                        "the process died and the service had asked not to be restarted (stopIfKilled)".to_string()
                    },
                );
            }
        }
    }

    /// The components [`Self::apply_starts`] has work for, given the attached
    /// processes.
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
            let has_process = processes.iter().any(|p| p.package == record.package);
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

    /// The deliveries every started service owes its process right now
    /// (`realStartServiceLocked` + `sendServiceArgsLocked`, and
    /// `bringDownServiceIfNeededLocked` for a service that was stopped).
    ///
    /// `services` and `tokens` answer [`Self::plan_starts`]: the package
    /// manager's `ServiceInfo`/`ApplicationInfo` per `package/class` and a freshly
    /// minted service token for every component that needed one.
    pub fn apply_starts(
        &mut self,
        processes: &[ProcessHandle],
        services: &std::collections::BTreeMap<String, (ServiceInfo, AppInfo)>,
        tokens: &std::collections::BTreeMap<String, BinderId>,
        now: Instant,
    ) -> Result<Vec<PendingDelivery>> {
        let mut out = Vec::new();
        if !self.enabled {
            return Ok(out);
        }
        let keys: Vec<(String, String)> = self
            .starts
            .records
            .iter()
            .map(|r| (r.package.clone(), r.class.clone()))
            .collect();
        for (package, class) in keys {
            self.apply_foreground_timeout(&package, &class, now);
            out.extend(self.deliver_starts(&package, &class, processes, services, tokens, now)?);
            out.extend(self.bring_down_if_unneeded(&package, &class)?);
        }
        Ok(out)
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
        record.start_requested = false;
        record.call_start = false;
        record.stop_check = true;
        let component = record.key();
        self.starts.note(
            component,
            "foreground_start_timeout",
            format!(
                "startForegroundService() was not followed by startForeground() within {} ms; AOSP stops the service and raises an ANR (ServiceForegroundTimeout), ACOS stops the service and records this event (no ANR is raised)",
                FOREGROUND_START_TIMEOUT.as_millis()
            ),
        );
    }

    fn deliver_starts(
        &mut self,
        package: &str,
        class: &str,
        processes: &[ProcessHandle],
        services: &std::collections::BTreeMap<String, (ServiceInfo, AppInfo)>,
        tokens: &std::collections::BTreeMap<String, BinderId>,
        now: Instant,
    ) -> Result<Vec<PendingDelivery>> {
        let key = format!("{package}/{class}");
        let mut out = Vec::new();
        let Some(record) = self.starts.find(package, class) else {
            return Ok(out);
        };
        if !record.start_requested || record.pending_starts.is_empty() {
            return Ok(out);
        }
        let Some(process) = processes.iter().find(|p| p.package == package) else {
            return Ok(out);
        };
        let existing = self.services.iter().position(|s| s.key() == key);
        let (token, thread, tag) = match existing {
            Some(index) if self.services[index].created => {
                let service = &self.services[index];
                if service.app_thread == 0 {
                    return Ok(out);
                }
                (
                    BinderId(service.token),
                    service.app_thread,
                    service.owner_tag.unwrap_or(process.tag),
                )
            }
            Some(index) => {
                let Some((info, app)) = services.get(&key) else {
                    return Ok(out);
                };
                let token = BinderId(self.services[index].token);
                out.push(schedule_create(token, process.thread, info, app)?);
                let service = &mut self.services[index];
                service.created = true;
                service.owner_tag = Some(process.tag);
                service.app_thread = process.thread;
                (token, process.thread, process.tag)
            }
            None => {
                let (Some((info, app)), Some(token)) = (services.get(&key), tokens.get(&key))
                else {
                    return Ok(out);
                };
                out.push(schedule_create(*token, process.thread, info, app)?);
                self.services.push(BoundService {
                    package: package.to_string(),
                    class: class.to_string(),
                    token: token.0,
                    connections: Vec::new(),
                    created: true,
                    bound: false,
                    binder: 0,
                    owner_tag: Some(process.tag),
                    app_thread: process.thread,
                    bind_seq: 0,
                    intent_filter: BoundIntentFilter::default(),
                });
                (*token, process.thread, process.tag)
            }
        };
        let Some(record) = self.starts.find_mut(package, class) else {
            return Ok(out);
        };
        record.owner_tag = Some(tag);
        let items: Vec<StartItem> = std::mem::take(&mut record.pending_starts);
        let mut delivered = Vec::with_capacity(items.len());
        let mut args = Vec::with_capacity(items.len());
        for mut item in items {
            item.delivery_count += 1;
            let mut flags = 0;
            if item.delivery_count > 1 {
                flags |= 0x2;
            }
            if item.done_executing_count > 0 {
                flags |= 0x1;
            }
            args.push((item.id, flags, item.intent.clone()));
            delivered.push(item);
        }
        record.delivered_starts.extend(delivered);
        if record.foreground.required && !record.foreground.active {
            if record.foreground.deadline.is_none() {
                record.foreground.deadline = Some(now + FOREGROUND_START_TIMEOUT);
            }
        } else {
            record.foreground.required = false;
        }
        out.push(service_args_delivery(token, thread, &args)?);
        Ok(out)
    }

    fn bring_down_if_unneeded(
        &mut self,
        package: &str,
        class: &str,
    ) -> Result<Vec<PendingDelivery>> {
        let mut out = Vec::new();
        let key = format!("{package}/{class}");
        let Some(record) = self.starts.find_mut(package, class) else {
            return Ok(out);
        };
        if !record.stop_check {
            return Ok(out);
        }
        record.stop_check = false;
        if record.start_requested {
            return Ok(out);
        }
        let instance = self.services.iter().position(|s| s.key() == key);
        if let Some(index) = instance {
            if !self.services[index].connections.is_empty() {
                return Ok(out);
            }
        }
        let Some(position) = self
            .starts
            .records
            .iter()
            .position(|r| r.package == package && r.class == class)
        else {
            return Ok(out);
        };
        let record = self.starts.records.remove(position);
        if record.foreground.required {
            self.starts.note(
                record.key(),
                "foreground_contract_violated",
                "the service was brought down while startForeground() was still owed; AOSP crashes the app with ForegroundServiceDidNotStartInTimeException, ACOS records this event (the process is not crashed)".to_string(),
            );
        }
        if record.foreground.active {
            self.starts.effects.push(ForegroundEffect::Release {
                package: record.package.clone(),
                id: record.foreground.id,
                remove: true,
            });
        }
        if let Some(index) = instance {
            let service = self.services.remove(index);
            if service.created && service.app_thread != 0 {
                let data = request(
                    SCHEDULE_STOP_SERVICE,
                    vec![Value::Binder(Some(BinderId(service.token)))],
                )?;
                out.push(PendingDelivery {
                    target: BinderId(service.app_thread),
                    interface: APP_THREAD.to_string(),
                    code: SCHEDULE_STOP_SERVICE,
                    method: "scheduleStopService".into(),
                    data,
                });
            }
        }
        Ok(out)
    }

    /// The started-service state, for `services status` and the verdict notes.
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
                        "notification_id": r.foreground.active.then_some(r.foreground.id),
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

/// AOSP `realStartServiceLocked`'s `thread.scheduleCreateService`.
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

/// AOSP `sendServiceArgsLocked`'s `thread.scheduleServiceArgs(r, slice)`.
///
/// The slice is a `ParceledListSlice<ServiceStartArgs>` written inline
/// (`BaseParceledListSlice.writeToParcel`: count, element class, then per
/// element a presence word and `ServiceStartArgs.writeToParcel`:
/// `taskRemoved`, `startId`, `flags`, then the intent behind a presence word).
fn service_args_delivery(
    token: BinderId,
    thread: u64,
    items: &[(i32, i32, IntentFacts)],
) -> Result<PendingDelivery> {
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
    use std::collections::BTreeMap;

    const PKG: &str = "dev.acos.fixtures.procb";
    const CLASS: &str = "dev.acos.fixtures.procb.StartedService";
    const THREAD: u64 = 0x0000_0001_0000_0002;
    const TOKEN: u64 = 0x0000_0200_0000_0001;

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
            thread: THREAD,
        }]
    }

    fn info() -> BTreeMap<String, (ServiceInfo, AppInfo)> {
        let mut map = BTreeMap::new();
        map.insert(
            format!("{PKG}/{CLASS}"),
            (
                ServiceInfo {
                    name: CLASS.into(),
                    package_name: PKG.into(),
                    process_name: PKG.into(),
                    permission: String::new(),
                    exported: true,
                    enabled: true,
                    flags: 0,
                    foreground_service_type: 0,
                    meta_data: Vec::new(),
                },
                AppInfo::hello_views_fallback(std::path::Path::new("/data/app/proc-b.apk")),
            ),
        );
        map
    }

    fn tokens() -> BTreeMap<String, BinderId> {
        let mut map = BTreeMap::new();
        map.insert(format!("{PKG}/{CLASS}"), BinderId(TOKEN));
        map
    }

    fn apply(services: &mut HostServices) -> Vec<PendingDelivery> {
        services
            .apply_starts(&process(), &info(), &tokens(), Instant::now())
            .expect("apply")
    }

    fn methods(out: &[PendingDelivery]) -> Vec<&str> {
        out.iter().map(|d| d.method.as_str()).collect()
    }

    fn notification() -> Parcelable {
        let mut values = vec![Value::Int(0); 40];
        values[NOTIFICATION_FLAGS_FIELD] = Value::Int(0);
        Parcelable::ordered("android.app.Notification", values)
    }

    #[test]
    fn a_start_waits_for_its_process_and_then_creates_then_sends_args() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, Some(0));
        let out = services
            .apply_starts(&[], &info(), &tokens(), Instant::now())
            .expect("no process yet");
        assert!(out.is_empty(), "the process has not attached");
        assert!(services.services.is_empty(), "no instance before the process exists");

        let out = apply(&mut services);
        assert_eq!(methods(&out), ["scheduleCreateService", "scheduleServiceArgs"]);
        assert_eq!(out[0].code, SCHEDULE_CREATE_SERVICE);
        assert_eq!(out[1].code, SCHEDULE_SERVICE_ARGS);
        assert!(out.iter().all(|d| d.target.0 == THREAD));
        let service = services.by_token(TOKEN).expect("instance record");
        assert!(service.created && !service.bound && service.connections.is_empty());
        let record = services.starts.record(PKG, CLASS).expect("start record");
        assert_eq!(record.last_start_id, 1);
        assert_eq!(record.delivered_starts.len(), 1);
        assert!(record.pending_starts.is_empty());
    }

    #[test]
    fn a_second_start_reuses_the_instance_and_gets_the_next_start_id() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.record_start(PKG, CLASS, &intent(), false, None);
        services.record_start(PKG, CLASS, &intent(), false, None);
        let out = apply(&mut services);
        assert_eq!(methods(&out), ["scheduleServiceArgs"], "created once");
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
            Some(1),
            "a new ServiceRecord starts counting again"
        );
    }

    #[test]
    fn a_bound_service_survives_stop_service_until_the_last_connection_leaves() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        let resolved = DeclaredComponent {
            package: PKG.into(),
            class: CLASS.into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
        };
        let (service_info, app_info) = info().remove(&format!("{PKG}/{CLASS}")).expect("info");
        let bind = services
            .bind(
                &resolved,
                BinderId(TOKEN + 1),
                0x0000_0001_0000_0007,
                &intent(),
                &service_info,
                &app_info,
                Some((1, THREAD)),
                true,
            )
            .expect("bind");
        assert_eq!(
            methods(&bind),
            ["scheduleBindService"],
            "the started instance is bound without a second create"
        );
        assert_eq!(services.services.len(), 1);

        services.record_stop(PKG, CLASS);
        assert!(apply(&mut services).is_empty(), "still bound: nothing is stopped");
        assert_eq!(services.services.len(), 1);

        let (out, gone) = services.unbind(0x0000_0001_0000_0007);
        assert_eq!(
            methods(&out),
            ["scheduleUnbindService", "scheduleStopService"],
            "the last connection leaves a stopped service: unbind then destroy"
        );
        assert_eq!(gone.len(), 1);
    }

    #[test]
    fn a_started_service_survives_the_last_unbind() {
        let mut services = table();
        let resolved = DeclaredComponent {
            package: PKG.into(),
            class: CLASS.into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
        };
        let (service_info, app_info) = info().remove(&format!("{PKG}/{CLASS}")).expect("info");
        services
            .bind(
                &resolved,
                BinderId(TOKEN),
                0x0000_0001_0000_0007,
                &intent(),
                &service_info,
                &app_info,
                Some((1, THREAD)),
                true,
            )
            .expect("bind");
        services.record_start(PKG, CLASS, &intent(), false, None);
        let out = apply(&mut services);
        assert_eq!(methods(&out), ["scheduleServiceArgs"], "already created by the bind");

        let (out, gone) = services.unbind(0x0000_0001_0000_0007);
        assert_eq!(methods(&out), ["scheduleUnbindService"], "onUnbind, but no onDestroy");
        assert!(gone.is_empty());
        assert_eq!(services.services.len(), 1, "the instance lives on");

        services.record_stop(PKG, CLASS);
        let out = apply(&mut services);
        assert_eq!(methods(&out), ["scheduleStopService"]);
        assert!(services.services.is_empty());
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
        assert_eq!(services.stop_service_token(TOKEN, 2), None, "the token is gone");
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
    fn on_start_command_results_are_recorded() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.service_done_executing(TOKEN, SERVICE_DONE_EXECUTING_START, 1, START_STICKY);
        let record = services.starts.record(PKG, CLASS).expect("record");
        assert_eq!(record.start_command_result, Some(START_STICKY));
        assert!(!record.stop_if_killed);
        assert!(record.delivered_starts.is_empty(), "the item is done");

        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services.service_done_executing(TOKEN, SERVICE_DONE_EXECUTING_START, 2, START_NOT_STICKY);
        let record = services.starts.record(PKG, CLASS).expect("record");
        assert_eq!(record.start_command_result, Some(START_NOT_STICKY));
        assert!(record.stop_if_killed, "the last start id finished NOT_STICKY");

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
        assert_eq!(record.delivered_starts.len(), 1, "REDELIVER keeps the item");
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
    fn start_foreground_clears_the_contract_and_queues_the_notification() {
        let mut services = table();
        let before = Instant::now();
        services.record_start(PKG, CLASS, &intent(), true, None);
        services
            .apply_starts(&process(), &info(), &tokens(), before)
            .expect("apply");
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
        assert_eq!(services.foreground_service_type(TOKEN), 0);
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

    #[test]
    fn a_missing_start_foreground_times_out_and_is_reported() {
        let mut services = table();
        let before = Instant::now();
        services.record_start(PKG, CLASS, &intent(), true, None);
        services
            .apply_starts(&process(), &info(), &tokens(), before)
            .expect("apply");
        assert!(services
            .apply_starts(&process(), &info(), &tokens(), before + Duration::from_secs(29))
            .expect("not yet")
            .is_empty());
        let out = services
            .apply_starts(
                &process(),
                &info(),
                &tokens(),
                before + FOREGROUND_START_TIMEOUT + Duration::from_millis(1),
            )
            .expect("timeout");
        assert_eq!(methods(&out), ["scheduleStopService"], "AOSP stops the service");
        let kinds: Vec<&str> = services.starts.events().iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ["foreground_start_timeout"]);
        assert!(services.services.is_empty());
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
    fn stop_foreground_releases_the_notification() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        apply(&mut services);
        services
            .set_service_foreground(TOKEN, 7, Some(notification()), 0, 0)
            .expect("start");
        services.starts.take_effects();
        services
            .set_service_foreground(TOKEN, 0, None, STOP_FOREGROUND_REMOVE, 0)
            .expect("stop");
        let effects = services.starts.take_effects();
        assert!(matches!(
            effects.as_slice(),
            [ForegroundEffect::Release { id: 7, remove: true, .. }]
        ));
        assert!(!services.starts.record(PKG, CLASS).expect("record").foreground.active);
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
        assert!(!work[0].needs_token, "no process yet");
        let work = services.plan_starts(&process(), Instant::now());
        assert!(work[0].needs_token);
        apply(&mut services);
        services.record_start(PKG, CLASS, &intent(), false, None);
        let work = services.plan_starts(&process(), Instant::now());
        assert!(!work[0].needs_token, "the instance exists");
    }

    #[test]
    fn the_args_parcel_is_a_one_element_parceled_list_slice() {
        let mut services = table();
        services.record_start(PKG, CLASS, &intent(), false, None);
        let out = apply(&mut services);
        let mut parcel = Parcel::new();
        parcel.write_interface_token(APP_THREAD).unwrap();
        let args = out.iter().find(|d| d.method == "scheduleServiceArgs").unwrap();
        let mut data = args.data.clone();
        data.set_data_position(0);
        data.enforce_interface(APP_THREAD).expect("interface token");
        let binder = data.read_strong_binder().expect("token");
        assert_eq!(binder.map(|b| b.0), Some(TOKEN));
        assert_eq!(data.read_int32().unwrap(), 1, "typed object present");
        assert_eq!(data.read_int32().unwrap(), 1, "one element");
        assert_eq!(data.read_string16().unwrap().as_deref(), Some(SERVICE_START_ARGS_CLASS));
        assert_eq!(data.read_int32().unwrap(), 1, "element present");
        assert_eq!(data.read_int32().unwrap(), 0, "taskRemoved");
        assert_eq!(data.read_int32().unwrap(), 1, "startId");
        assert_eq!(data.read_int32().unwrap(), 0, "flags");
        assert_eq!(data.read_int32().unwrap(), 1, "intent present");
    }
}
