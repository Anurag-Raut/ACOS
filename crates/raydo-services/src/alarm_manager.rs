//! `IAlarmManager` ("alarm"): the honest core state of the alarm service.
//!
//! Following `AlarmManagerService.mService` (android-14.0.0_r75):
//!
//! * `set` keeps the alarm as the service does: type, trigger time, window,
//!   (clamped) interval, flags, the `PendingIntent` sender **or** the
//!   `IAlarmListener` binder plus its tag, and an optional `AlarmClockInfo`.
//!   Setting an alarm with the same operation/listener replaces the old one;
//!   `remove` / `removeAll` delete by the same identity.
//! * `setAlarmClock` no longer throws: `AlarmClockInfo` has a codec, the
//!   earliest alarm clock is what `getNextAlarmClock` answers, and
//!   `ACTION_NEXT_ALARM_CLOCK_CHANGED` is broadcast when that answer changes.
//! * **Nothing fires.** No alarm is ever delivered, whatever its trigger time:
//!   there is no timer and no wake-up. Delivering an alarm on the agent's
//!   request is the upcoming `system.jobs` module
//!   (`docs/BACKGROUND_JOBS_PLAN.md`); this core never fakes a delivery.
//! * `canScheduleExactAlarms` stays `true` (owner decision D6): the
//!   `SCHEDULE_EXACT_ALARM` gate Android 14 applies to apps targeting 33+ is
//!   not enforced here, so exact alarms are accepted.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use raydo_aidl::MethodInfo;
use raydo_parcel::BinderId;

use crate::ams::IntentFacts;
use crate::error::{Result, ServiceError};
use crate::exception::{EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE, EX_SECURITY};
use crate::host::{CallResult, ServiceObject};
use crate::pms::{is_application_uid, PmsState};
use crate::refs::GuestRefs;
use crate::value::{Parcelable, Value};

/// `AlarmManager.ACTION_NEXT_ALARM_CLOCK_CHANGED`.
pub const ACTION_NEXT_ALARM_CLOCK_CHANGED: &str = "android.app.action.NEXT_ALARM_CLOCK_CHANGED";
/// `AlarmManager$AlarmClockInfo`.
pub const ALARM_CLOCK_INFO_CLASS: &str = "android.app.AlarmManager$AlarmClockInfo";
/// `AlarmManager.RTC_WAKEUP`.
pub const RTC_WAKEUP: i32 = 0;
/// `AlarmManager.ELAPSED_REALTIME`.
pub const ELAPSED_REALTIME: i32 = 3;
/// `AlarmManager.FLAG_STANDALONE`.
pub const FLAG_STANDALONE: i32 = 1 << 0;
/// `AlarmManager.FLAG_WAKE_FROM_IDLE`.
pub const FLAG_WAKE_FROM_IDLE: i32 = 1 << 1;
/// `AlarmManager.FLAG_ALLOW_WHILE_IDLE_UNRESTRICTED`.
pub const FLAG_ALLOW_WHILE_IDLE_UNRESTRICTED: i32 = 1 << 3;
/// `AlarmManager.FLAG_IDLE_UNTIL`.
pub const FLAG_IDLE_UNTIL: i32 = 1 << 4;
/// `AlarmManager.FLAG_ALLOW_WHILE_IDLE_COMPAT`.
pub const FLAG_ALLOW_WHILE_IDLE_COMPAT: i32 = 1 << 5;
/// `Constants.DEFAULT_MIN_INTERVAL` (`AlarmManagerService.java:751`).
pub const MIN_INTERVAL_MS: i64 = 60 * 1000;
/// `Constants.DEFAULT_MAX_INTERVAL` (`:752`), 365 days.
pub const MAX_INTERVAL_MS: i64 = 365 * 24 * 60 * 60 * 1000;
/// `Constants.DEFAULT_MAX_ALARMS_PER_UID` (`:756`).
pub const MAX_ALARMS_PER_UID: usize = 500;
/// `Intent.FLAG_RECEIVER_REPLACE_PENDING | FLAG_RECEIVER_INCLUDE_BACKGROUND`.
const NEXT_ALARM_CLOCK_INTENT_FLAGS: i32 = 0x2000_0000 | 0x0100_0000;

const DESCRIPTOR: &str = "android.app.IAlarmManager";
pub const ALARM_LISTENER_DESCRIPTOR: &str = "android.app.IAlarmListener";
pub const ALARM_COMPLETE_LISTENER_DESCRIPTOR: &str = "android.app.IAlarmCompleteListener";
pub const ALARM_LISTENER_DO_ALARM: u32 = 1;
pub const ALARM_COMPLETE_LISTENER_ALARM_COMPLETE: u32 = 1;

/// `AlarmManager.AlarmClockInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlarmClock {
    /// `getTriggerTime()`.
    pub trigger_at_ms: i64,
    /// `getShowIntent()`'s `IIntentSender` binder.
    pub show_intent: Option<BinderId>,
}

/// One pending alarm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlarmRecord {
    /// The calling package (validated against the calling uid).
    pub package: String,
    /// The uid that set it.
    pub uid: i32,
    /// `AlarmManager.RTC_WAKEUP`..`ELAPSED_REALTIME`.
    pub kind: i32,
    /// The requested trigger time in the type's clock (ms).
    pub trigger_at_ms: i64,
    /// The requested window (`0` exact, `-1` heuristic, else the window length).
    pub window_ms: i64,
    /// The repeat interval after the service's clamp (`0` one-shot).
    pub interval_ms: i64,
    /// The flags after the service's rewrite.
    pub flags: i32,
    /// The `PendingIntent` sender, for an operation alarm.
    pub sender: Option<BinderId>,
    /// The `IAlarmListener` binder, for a listener alarm.
    pub listener: Option<BinderId>,
    pub listener_process_tag: Option<u32>,
    /// The listener's tag.
    pub listener_tag: Option<String>,
    /// The `AlarmClockInfo` of an `setAlarmClock`.
    pub alarm_clock: Option<AlarmClock>,
    /// A `WorkSource` was supplied.
    pub has_work_source: bool,
    /// Host wall clock (ms) when it was set.
    pub set_at_ms: u64,
    /// Set order.
    pub seq: u64,
}

impl AlarmRecord {
    fn matches(&self, operation: Option<BinderId>, listener: Option<BinderId>) -> bool {
        match (operation, listener) {
            (Some(op), _) => self.sender == Some(op),
            (None, Some(l)) => self.listener == Some(l),
            (None, None) => false,
        }
    }
}

/// `IAlarmManager` state: the pending alarms.
#[derive(Debug, Default)]
pub struct AlarmState {
    /// Pending alarms in set order.
    pub alarms: Vec<AlarmRecord>,
    /// The listener binders the service holds a strong reference on.
    pub refs: GuestRefs,
    next_seq: u64,
    /// The alarm clock the last `ACTION_NEXT_ALARM_CLOCK_CHANGED` announced.
    announced_clock: Option<AlarmClock>,
}

impl AlarmState {
    /// New empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Alarms set by `uid`.
    #[must_use]
    pub fn count_for_uid(&self, uid: i32) -> usize {
        self.alarms.iter().filter(|a| a.uid == uid).count()
    }

    /// `getNextAlarmClock`: the earliest alarm clock (ties: first set).
    #[must_use]
    pub fn next_alarm_clock(&self) -> Option<AlarmClock> {
        self.alarms
            .iter()
            .filter_map(|a| a.alarm_clock.map(|c| (c.trigger_at_ms, a.seq, c)))
            .min_by_key(|(t, seq, _)| (*t, *seq))
            .map(|(_, _, c)| c)
    }

    fn listener_referenced(&self, id: BinderId) -> bool {
        self.alarms.iter().any(|a| a.listener == Some(id))
    }

    fn drop_listener_refs(&mut self, removed: &[AlarmRecord]) {
        for alarm in removed {
            if let Some(listener) = alarm.listener {
                if !self.listener_referenced(listener) {
                    self.refs.release(listener);
                }
            }
        }
    }

    fn remove_matching(&mut self, mut predicate: impl FnMut(&AlarmRecord) -> bool) -> usize {
        let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.alarms)
            .into_iter()
            .partition(|a| predicate(a));
        self.alarms = kept;
        self.drop_listener_refs(&removed);
        removed.len()
    }

    /// `removeLocked`: delete every alarm with this operation or listener.
    pub fn remove(&mut self, operation: Option<BinderId>, listener: Option<BinderId>) -> usize {
        self.remove_matching(|a| a.matches(operation, listener))
    }

    /// `removeAll(package)`: delete the alarms `uid` set for `package`.
    pub fn remove_all(&mut self, package: &str, uid: i32) -> usize {
        self.remove_matching(|a| a.package == package && a.uid == uid)
    }

    pub fn remove_by_seq(&mut self, seq: u64) -> Option<AlarmRecord> {
        let index = self.alarms.iter().position(|a| a.seq == seq)?;
        let removed = self.alarms.remove(index);
        self.drop_listener_refs(std::slice::from_ref(&removed));
        Some(removed)
    }

    pub fn remove_matching_package(&mut self, package: Option<&str>) -> usize {
        match package {
            Some(pkg) => self.remove_matching(|a| a.package == pkg),
            None => self.remove_matching(|_| true),
        }
    }

    pub fn remove_for_process(&mut self, tag: u32, owned_binders: &[BinderId]) -> usize {
        self.remove_matching(|a| {
            let Some(listener) = a.listener else {
                return false;
            };
            a.listener_process_tag == Some(tag)
                || (listener.0 & crate::host::GUEST_BINDER_TAG != 0
                    && crate::atms::process_tag_of(listener.0) == tag)
                || owned_binders.contains(&listener)
        })
    }

    /// Add an alarm, replacing one with the same operation/listener.
    pub fn set(&mut self, mut alarm: AlarmRecord) {
        self.remove(
            alarm.sender,
            alarm.listener.filter(|_| alarm.sender.is_none()),
        );
        self.next_seq += 1;
        alarm.seq = self.next_seq;
        if let Some(listener) = alarm.listener {
            if alarm.listener_process_tag.is_none()
                && listener.0 & crate::host::GUEST_BINDER_TAG != 0
            {
                alarm.listener_process_tag = Some(crate::atms::process_tag_of(listener.0));
            }
            self.refs.hold(listener);
        }
        self.alarms.push(alarm);
    }

    /// If the next alarm clock changed since it was last announced, record the
    /// new one and say so.
    pub fn take_clock_change(&mut self) -> bool {
        let now = self.next_alarm_clock();
        if now == self.announced_clock {
            return false;
        }
        self.announced_clock = now;
        true
    }
}

#[derive(Debug, Default)]
struct AlarmCompletionInner {
    completed: bool,
    who: Option<BinderId>,
    detached: bool,
    delivered: bool,
    dropped: bool,
    drop_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlarmDeliverySnapshot {
    pub completed: bool,
    pub delivered: bool,
    pub dropped: bool,
    pub drop_reason: Option<String>,
}

#[derive(Debug)]
pub struct AlarmCompletion {
    alarm_id: u64,
    expected_listener: BinderId,
    state: Mutex<AlarmCompletionInner>,
    cv: Condvar,
}

impl AlarmCompletion {
    #[must_use]
    pub fn new(alarm_id: u64, expected_listener: BinderId) -> Self {
        Self {
            alarm_id,
            expected_listener,
            state: Mutex::new(AlarmCompletionInner::default()),
            cv: Condvar::new(),
        }
    }

    #[must_use]
    pub fn alarm_id(&self) -> u64 {
        self.alarm_id
    }

    #[must_use]
    pub fn expected_listener(&self) -> BinderId {
        self.expected_listener
    }

    pub fn mark_completed(&self, who: Option<BinderId>) -> bool {
        let Some(who_id) = who else {
            return false;
        };
        if who_id != self.expected_listener {
            return false;
        }
        let mut inner = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        inner.completed = true;
        inner.delivered = true;
        inner.who = Some(who_id);
        self.cv.notify_all();
        true
    }

    pub fn mark_delivered(&self) {
        let mut inner = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !inner.dropped {
            inner.delivered = true;
        }
        self.cv.notify_all();
    }

    pub fn mark_dropped(&self, reason: impl Into<String>) {
        let mut inner = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !inner.delivered {
            inner.dropped = true;
            inner.drop_reason = Some(reason.into());
        }
        self.cv.notify_all();
    }

    #[must_use]
    pub fn is_delivered(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .delivered
    }

    #[must_use]
    pub fn is_dropped(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .dropped
    }

    #[must_use]
    pub fn drop_reason(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drop_reason
            .clone()
    }

    #[must_use]
    pub fn delivery_snapshot(&self) -> AlarmDeliverySnapshot {
        let inner = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        AlarmDeliverySnapshot {
            completed: inner.completed,
            delivered: inner.delivered,
            dropped: inner.dropped,
            drop_reason: inner.drop_reason.clone(),
        }
    }

    #[must_use]
    pub fn is_settled(&self) -> bool {
        let inner = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        inner.completed || inner.detached || inner.dropped
    }

    pub fn mark_detached(&self) {
        let mut inner = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        inner.detached = true;
        self.cv.notify_all();
    }

    #[must_use]
    pub fn is_completed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .completed
    }

    #[must_use]
    pub fn who(&self) -> Option<BinderId> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).who
    }

    #[must_use]
    pub fn is_detached(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .detached
    }

    #[must_use]
    pub fn wait_bounded(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut inner = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while !inner.completed && !inner.detached && !inner.dropped {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (guard, _) = self
                .cv
                .wait_timeout(inner, deadline - now)
                .unwrap_or_else(PoisonError::into_inner);
            inner = guard;
        }
        inner.completed
    }
}

pub struct AlarmCompleteListenerNode {
    completion: Arc<AlarmCompletion>,
    held_listener: Option<BinderId>,
    finished: bool,
}

impl AlarmCompleteListenerNode {
    #[must_use]
    pub fn new(completion: Arc<AlarmCompletion>) -> Self {
        Self {
            completion,
            held_listener: None,
            finished: false,
        }
    }

    #[must_use]
    pub fn with_retained_listener(completion: Arc<AlarmCompletion>, listener: BinderId) -> Self {
        Self {
            completion,
            held_listener: Some(listener),
            finished: false,
        }
    }

    #[must_use]
    pub fn expected_listener(&self) -> BinderId {
        self.completion.expected_listener()
    }
}

impl Drop for AlarmCompleteListenerNode {
    fn drop(&mut self) {
        if !self.completion.is_completed() {
            self.completion.mark_detached();
        }
    }
}

impl ServiceObject for AlarmCompleteListenerNode {
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        Err(unsupported(interface, method))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if interface != ALARM_COMPLETE_LISTENER_DESCRIPTOR
            || code != ALARM_COMPLETE_LISTENER_ALARM_COMPLETE
        {
            return Ok(false);
        }
        let who = data.read_strong_binder().map_err(ServiceError::Parcel)?;
        if self.completion.mark_completed(who) {
            self.finished = true;
        }
        reply.reset();
        crate::exception::write_no_exception(reply);
        Ok(true)
    }

    fn finished(&self) -> bool {
        self.finished
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        self.held_listener.take().into_iter().collect()
    }
}

pub fn build_do_alarm_delivery(
    listener: BinderId,
    complete_listener: BinderId,
) -> Result<crate::host::PendingDelivery> {
    let mut data = raydo_parcel::Parcel::new();
    data.write_interface_token(ALARM_LISTENER_DESCRIPTOR)
        .map_err(ServiceError::Parcel)?;
    data.write_strong_binder(complete_listener);
    Ok(crate::host::PendingDelivery {
        target: listener,
        interface: ALARM_LISTENER_DESCRIPTOR.to_string(),
        code: ALARM_LISTENER_DO_ALARM,
        method: "doAlarm".to_string(),
        data,
    })
}

#[must_use]
pub fn next_alarm_clock_intent() -> IntentFacts {
    IntentFacts {
        action: Some(ACTION_NEXT_ALARM_CLOCK_CHANGED.to_string()),
        flags: NEXT_ALARM_CLOCK_INTENT_FLAGS,
        ..IntentFacts::default()
    }
}

/// `IAlarmManager` handler.
pub struct AlarmService {
    state: Arc<Mutex<AlarmState>>,
    pms: Option<Arc<Mutex<PmsState>>>,
    nodes: Option<crate::host::NodeRegistrar>,
    broadcasts: Vec<IntentFacts>,
    scoped_over_core: bool,
    guest_commands: Option<Arc<Mutex<Vec<crate::host::GuestCommand>>>>,
    guest_clock_offset_ms: Option<Arc<std::sync::atomic::AtomicI64>>,
}

fn android(code: i32, message: impl Into<String>) -> ServiceError {
    ServiceError::Android {
        code,
        message: message.into(),
    }
}

fn unsupported(interface: &str, method: &MethodInfo) -> ServiceError {
    ServiceError::UnsupportedAndroidApi {
        interface: interface.to_string(),
        code: method.code,
        method: method.name.clone(),
    }
}

fn long_arg(args: &[Value], index: usize) -> i64 {
    args.get(index).and_then(Value::as_long).unwrap_or(0)
}

fn pending_intent_sender(value: Option<&Value>) -> Option<BinderId> {
    value
        .and_then(Value::as_parcelable)
        .and_then(|p| p.field(0))
        .and_then(Value::as_binder)
}

/// Decode the `AlarmClockInfo` argument (`writeLong` + `writeParcelable`).
fn alarm_clock_arg(value: Option<&Value>) -> Option<AlarmClock> {
    let info = value.and_then(Value::as_parcelable)?;
    if info.class() != Some(ALARM_CLOCK_INFO_CLASS) {
        return None;
    }
    let trigger_at_ms = info.field(0).and_then(Value::as_long)?;
    let show_intent = info
        .field(1)
        .and_then(Value::as_parcelable)
        .and_then(|p| p.field(0))
        .and_then(Value::as_binder);
    Some(AlarmClock {
        trigger_at_ms,
        show_intent,
    })
}

/// The `AlarmClockInfo` reply value (`null` when there is none).
#[must_use]
pub fn alarm_clock_value(clock: Option<AlarmClock>) -> Value {
    let Some(clock) = clock else {
        return Value::TypedObject(Parcelable::Null);
    };
    let show = match clock.show_intent {
        Some(id) => Value::NamedParcelable(Parcelable::ordered(
            "android.app.PendingIntent",
            vec![Value::Binder(Some(id))],
        )),
        None => Value::NamedParcelable(Parcelable::Null),
    };
    Value::TypedObject(Parcelable::ordered(
        ALARM_CLOCK_INFO_CLASS,
        vec![Value::Long(clock.trigger_at_ms), show],
    ))
}

impl AlarmService {
    /// Wrap shared state (no package manager: the package/uid check is skipped).
    #[must_use]
    pub fn new(state: Arc<Mutex<AlarmState>>) -> Self {
        Self {
            state,
            pms: None,
            nodes: None,
            broadcasts: Vec::new(),
            scoped_over_core: false,
            guest_commands: None,
            guest_clock_offset_ms: None,
        }
    }

    /// Wrap shared state and check packages/permissions against `pms`.
    #[must_use]
    pub fn with_pms(state: Arc<Mutex<AlarmState>>, pms: Arc<Mutex<PmsState>>) -> Self {
        Self {
            state,
            pms: Some(pms),
            nodes: None,
            broadcasts: Vec::new(),
            scoped_over_core: false,
            guest_commands: None,
            guest_clock_offset_ms: None,
        }
    }

    #[must_use]
    pub fn scoped_over_core(mut self) -> Self {
        self.scoped_over_core = true;
        self
    }

    #[must_use]
    pub fn with_pms_and_nodes(
        state: Arc<Mutex<AlarmState>>,
        pms: Arc<Mutex<PmsState>>,
        nodes: crate::host::NodeRegistrar,
    ) -> Self {
        Self {
            state,
            pms: Some(pms),
            nodes: Some(nodes),
            broadcasts: Vec::new(),
            scoped_over_core: false,
            guest_commands: None,
            guest_clock_offset_ms: None,
        }
    }

    #[must_use]
    pub fn with_time_control(
        mut self,
        guest_commands: Arc<Mutex<Vec<crate::host::GuestCommand>>>,
        guest_clock_offset_ms: Arc<std::sync::atomic::AtomicI64>,
    ) -> Self {
        self.guest_commands = Some(guest_commands);
        self.guest_clock_offset_ms = Some(guest_clock_offset_ms);
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, AlarmState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn announce_if_changed(&mut self, state: &mut AlarmState) {
        if state.take_clock_change() {
            self.broadcasts.push(next_alarm_clock_intent());
        }
    }

    /// `callingUid != getPackageUid(callingPackage)` -> `SecurityException`.
    fn check_package(&self, uid: i32, package: &str) -> Result<()> {
        let Some(pms) = &self.pms else {
            return Ok(());
        };
        // uid 0 / system: no application identity to check (host-side call).
        if !is_application_uid(uid as u32) {
            return Ok(());
        }
        let pms = pms.lock().unwrap_or_else(PoisonError::into_inner);
        let owner = if package.is_empty() {
            None
        } else {
            pms.lookup(Some(package)).map(|r| r.app.uid)
        };
        if owner == Some(uid) {
            Ok(())
        } else {
            Err(android(
                EX_SECURITY,
                format!("Package {package} does not belong to the calling uid {uid}"),
            ))
        }
    }

    fn holds_update_device_stats(&self, uid: i32, package: &str) -> bool {
        let Some(pms) = &self.pms else {
            return false;
        };
        if !is_application_uid(uid as u32) {
            return true;
        }
        let pms = pms.lock().unwrap_or_else(PoisonError::into_inner);
        pms.check_permission_for(Some(package), "android.permission.UPDATE_DEVICE_STATS") == 0
    }

    fn holds_permission(&self, uid: i32, permission: &str) -> bool {
        let Some(pms) = &self.pms else {
            return !is_application_uid(uid as u32);
        };
        let pms = pms.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(store) = pms.runtime_permissions.as_ref() {
            let store = store
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            return store.check_uid_permission(uid as u32, permission)
                == crate::permissions::PERMISSION_GRANTED;
        }
        !is_application_uid(uid as u32) || pms.check_permission_for(None, permission) == 0
    }

    /// `AlarmManagerService.mService.set` + `setImpl`.
    fn set(&mut self, args: &[Value]) -> Result<()> {
        let uid = raydo_parcel::calling_uid() as i32;
        let package = args
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let kind = args.get(1).and_then(Value::as_int).unwrap_or(0);
        let trigger = long_arg(args, 2);
        let mut window = long_arg(args, 3);
        let mut interval = long_arg(args, 4);
        let mut flags = args.get(5).and_then(Value::as_int).unwrap_or(0);
        let sender = pending_intent_sender(args.get(6));
        let listener = args.get(7).and_then(Value::as_binder);
        let tag = args.get(8).and_then(Value::as_str).map(str::to_string);
        let has_work_source = args
            .get(9)
            .and_then(Value::as_parcelable)
            .is_some_and(|p| p.class().is_some());
        let alarm_clock = alarm_clock_arg(args.get(10));

        self.check_package(uid, &package)?;
        if interval != 0 && listener.is_some() {
            return Err(android(
                EX_ILLEGAL_ARGUMENT,
                "Repeating alarms cannot use AlarmReceivers",
            ));
        }
        if has_work_source && !self.holds_update_device_stats(uid, &package) {
            return Err(android(
                EX_SECURITY,
                format!("Neither user {uid} nor current process has android.permission.UPDATE_DEVICE_STATS."),
            ));
        }
        if flags & FLAG_IDLE_UNTIL != 0 && uid != 1000 {
            flags &= !FLAG_IDLE_UNTIL;
        }
        flags &= !(FLAG_WAKE_FROM_IDLE
            | FLAG_ALLOW_WHILE_IDLE_UNRESTRICTED
            | FLAG_ALLOW_WHILE_IDLE_COMPAT);
        // An alarm clock is always exact and wakes from idle.
        if alarm_clock.is_some() {
            flags |= FLAG_WAKE_FROM_IDLE;
            window = 0;
        }
        if window == 0 {
            flags |= FLAG_STANDALONE;
        }

        // `setImpl`: exactly one of operation / listener, else silently dropped
        // ("previous releases failed silently here").
        if sender.is_none() == listener.is_none() {
            return Ok(());
        }
        if interval > 0 && interval < MIN_INTERVAL_MS {
            interval = MIN_INTERVAL_MS;
        } else if interval > MAX_INTERVAL_MS {
            interval = MAX_INTERVAL_MS;
        }
        if !(RTC_WAKEUP..=ELAPSED_REALTIME).contains(&kind) {
            return Err(android(
                EX_ILLEGAL_ARGUMENT,
                format!("Invalid alarm type {kind}"),
            ));
        }
        let trigger = trigger.max(0);

        let state = Arc::clone(&self.state);
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.count_for_uid(uid) >= MAX_ALARMS_PER_UID && uid != 1000 {
            return Err(android(
                EX_ILLEGAL_STATE,
                format!(
                    "Maximum limit of concurrent alarms {MAX_ALARMS_PER_UID} reached for uid: {uid}, callingPackage: {package}"
                ),
            ));
        }
        let listener_process_tag = listener.and_then(|id| {
            self.nodes
                .as_ref()
                .and_then(|nodes| nodes.binder_owner(id))
                .or_else(|| {
                    (id.0 & crate::host::GUEST_BINDER_TAG != 0)
                        .then(|| crate::atms::process_tag_of(id.0))
                })
        });
        state.set(AlarmRecord {
            package,
            uid,
            kind,
            trigger_at_ms: trigger,
            window_ms: window,
            interval_ms: interval,
            flags,
            sender,
            listener,
            listener_process_tag,
            listener_tag: tag,
            alarm_clock,
            has_work_source,
            set_at_ms: crate::intents::now_ms(),
            seq: 0,
        });
        self.announce_if_changed(&mut state);
        Ok(())
    }
}

impl ServiceObject for AlarmService {
    fn drain_retained(&mut self) -> Vec<BinderId> {
        self.lock().refs.drain_retained()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        self.lock().refs.drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        self.lock().refs.release_all()
    }

    fn release_scope_refs(&mut self) -> Vec<BinderId> {
        if self.scoped_over_core {
            Vec::new()
        } else {
            self.release_all_refs()
        }
    }

    fn drain_broadcasts(&mut self) -> Vec<IntentFacts> {
        std::mem::take(&mut self.broadcasts)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != DESCRIPTOR {
            return Err(unsupported(interface, method));
        }
        let reply = match method.name.as_str() {
            "set" => {
                self.set(args)?;
                Vec::new()
            }
            "remove" => {
                let operation = pending_intent_sender(args.first());
                let listener = args.get(1).and_then(Value::as_binder);
                if operation.is_some() || listener.is_some() {
                    let state = Arc::clone(&self.state);
                    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
                    state.remove(operation, listener);
                    self.announce_if_changed(&mut state);
                }
                Vec::new()
            }
            "removeAll" => {
                let uid = raydo_parcel::calling_uid() as i32;
                let package = args
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                // The system uid is refused with a log line, not an exception.
                if uid != 1000 {
                    self.check_package(uid, &package)?;
                    let state = Arc::clone(&self.state);
                    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
                    state.remove_all(&package, uid);
                    self.announce_if_changed(&mut state);
                }
                Vec::new()
            }
            // boolean setTime(long millis): require SET_TIME, then move the
            // guest wall clock through the shared time controls.
            "setTime" => {
                let uid = raydo_parcel::calling_uid() as i32;
                if !self.holds_permission(uid, "android.permission.SET_TIME") {
                    return Err(android(
                        EX_SECURITY,
                        format!(
                            "Caller uid {uid} does not have android.permission.SET_TIME"
                        ),
                    ));
                }
                let millis = args.first().and_then(Value::as_long).unwrap_or(0);
                if let (Some(commands), Some(offset)) =
                    (&self.guest_commands, &self.guest_clock_offset_ms)
                {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_err(|error| {
                            android(EX_ILLEGAL_STATE, format!("host clock error: {error}"))
                        })?
                        .as_millis();
                    let now = i64::try_from(now)
                        .map_err(|_| android(EX_ILLEGAL_STATE, "host clock out of range"))?;
                    let offset_ms = millis
                        .checked_sub(now)
                        .ok_or_else(|| android(EX_ILLEGAL_STATE, "time out of range"))?;
                    offset.store(offset_ms, std::sync::atomic::Ordering::Relaxed);
                    commands
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(crate::host::GuestCommand::SetTime {
                            process: 0,
                            offset_ms,
                        });
                }
                vec![Value::Bool(true)]
            }
            // No idle deadline is scheduled; `Long.MAX_VALUE` is the platform's
            // "no next wake from idle" value.
            "getNextWakeFromIdleTime" => vec![Value::Long(i64::MAX)],
            "getNextAlarmClock" => vec![alarm_clock_value(self.lock().next_alarm_clock())],
            // Owner decision D6: exact alarms stay schedulable.
            "canScheduleExactAlarms" | "hasScheduleExactAlarm" => vec![Value::Bool(true)],
            "getConfigVersion" => vec![Value::Int(0)],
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
    use crate::parcelable;
    use raydo_parcel::Parcel;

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

    fn pms_for(package: &str, uid: i32) -> Arc<Mutex<PmsState>> {
        let mut pms = PmsState::new();
        pms.packages[0].app.package_name = package.to_string();
        pms.packages[0].app.uid = uid;
        pms.packages[0].package.package_name = package.to_string();
        pms.packages[0].package.application.package_name = package.to_string();
        pms.packages[0].package.application.uid = uid;
        pms.packages[0].manifest.package = package.to_string();
        pms.packages[0].manifest.uid = uid;
        pms.uid_packages = vec![(uid, package.to_string())];
        Arc::new(Mutex::new(pms))
    }

    fn method(name: &str) -> &'static MethodInfo {
        raydo_aidl::lookup_by_name(DESCRIPTOR, name).unwrap()
    }

    fn pending_intent(id: BinderId) -> Value {
        Value::TypedObject(Parcelable::ordered(
            "android.app.PendingIntent",
            vec![Value::Binder(Some(id))],
        ))
    }

    fn alarm_clock_info(trigger_at_ms: i64, show_intent: Option<BinderId>) -> Value {
        let show = match show_intent {
            Some(id) => Value::NamedParcelable(Parcelable::ordered(
                "android.app.PendingIntent",
                vec![Value::Binder(Some(id))],
            )),
            None => Value::NamedParcelable(Parcelable::Null),
        };
        Value::TypedObject(Parcelable::ordered(
            ALARM_CLOCK_INFO_CLASS,
            vec![Value::Long(trigger_at_ms), show],
        ))
    }

    struct SetArgs<'a> {
        package: &'a str,
        kind: i32,
        trigger: i64,
        window: i64,
        interval: i64,
        sender: Option<BinderId>,
        listener: Option<BinderId>,
        tag: Option<&'a str>,
        clock: Option<(i64, Option<BinderId>)>,
    }

    fn set_args(a: SetArgs<'_>) -> Vec<Value> {
        vec![
            Value::Str(Some(a.package.to_string())),
            Value::Int(a.kind),
            Value::Long(a.trigger),
            Value::Long(a.window),
            Value::Long(a.interval),
            Value::Int(0),
            match a.sender {
                Some(id) => pending_intent(id),
                None => Value::TypedObject(Parcelable::Null),
            },
            Value::Binder(a.listener),
            Value::Str(a.tag.map(str::to_string)),
            Value::TypedObject(Parcelable::Null),
            match a.clock {
                Some((t, show)) => alarm_clock_info(t, show),
                None => Value::TypedObject(Parcelable::Null),
            },
        ]
    }

    #[test]
    fn alarm_clock_info_codec_round_trips_with_and_without_show_intent() {
        for show in [Some(BinderId(42)), None] {
            let mut parcel = Parcel::new();
            let value = alarm_clock_info(1_700_000_000_000, show);
            let Value::TypedObject(p) = &value else {
                panic!("expected typed object");
            };
            parcel.write_int32(1);
            parcelable::write_payload(&mut parcel, p).unwrap();
            parcel.set_data_position(0);
            assert_eq!(parcel.read_int32().unwrap(), 1);
            let decoded = parcelable::read_payload(ALARM_CLOCK_INFO_CLASS, &mut parcel).unwrap();
            let parsed = alarm_clock_arg(Some(&Value::TypedObject(decoded))).unwrap();
            assert_eq!(parsed.trigger_at_ms, 1_700_000_000_000);
            assert_eq!(parsed.show_intent, show);
        }
    }

    #[test]
    fn set_alarm_clock_and_remove_maintain_next_clock_and_broadcasts() {
        let state = Arc::new(Mutex::new(AlarmState::new()));
        let pms = pms_for("dev.raydo.app", 10001);
        let mut svc = AlarmService::with_pms(Arc::clone(&state), pms);
        let _uid = CallingUidGuard::set(10001);

        svc.call(
            DESCRIPTOR,
            method("set"),
            &set_args(SetArgs {
                package: "dev.raydo.app",
                kind: RTC_WAKEUP,
                trigger: 5_000,
                window: 0,
                interval: 1_000,
                sender: Some(BinderId(11)),
                listener: None,
                tag: None,
                clock: Some((5_000, Some(BinderId(101)))),
            }),
        )
        .unwrap();
        let broadcasts = svc.drain_broadcasts();
        assert_eq!(broadcasts.len(), 1);
        assert_eq!(
            broadcasts[0].action.as_deref(),
            Some(ACTION_NEXT_ALARM_CLOCK_CHANGED)
        );
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.alarms.len(), 1);
            assert_eq!(guard.alarms[0].interval_ms, MIN_INTERVAL_MS);
            assert_ne!(guard.alarms[0].flags & FLAG_WAKE_FROM_IDLE, 0);
            assert_ne!(guard.alarms[0].flags & FLAG_STANDALONE, 0);
        }

        svc.call(
            DESCRIPTOR,
            method("set"),
            &set_args(SetArgs {
                package: "dev.raydo.app",
                kind: RTC_WAKEUP,
                trigger: 9_000,
                window: 0,
                interval: 0,
                sender: Some(BinderId(12)),
                listener: None,
                tag: None,
                clock: Some((9_000, None)),
            }),
        )
        .unwrap();
        assert!(svc.drain_broadcasts().is_empty());

        let next = svc
            .call(DESCRIPTOR, method("getNextAlarmClock"), &[Value::Int(0)])
            .unwrap();
        assert_eq!(
            next.reply,
            vec![alarm_clock_value(Some(AlarmClock {
                trigger_at_ms: 5_000,
                show_intent: Some(BinderId(101)),
            }))]
        );

        svc.call(
            DESCRIPTOR,
            method("remove"),
            &[pending_intent(BinderId(11)), Value::Binder(None)],
        )
        .unwrap();
        assert_eq!(svc.drain_broadcasts().len(), 1);
        let next = svc
            .call(DESCRIPTOR, method("getNextAlarmClock"), &[Value::Int(0)])
            .unwrap();
        assert_eq!(
            next.reply,
            vec![alarm_clock_value(Some(AlarmClock {
                trigger_at_ms: 9_000,
                show_intent: None,
            }))]
        );

        svc.call(
            DESCRIPTOR,
            method("removeAll"),
            &[Value::Str(Some("dev.raydo.app".to_string()))],
        )
        .unwrap();
        assert_eq!(svc.drain_broadcasts().len(), 1);
        let next = svc
            .call(DESCRIPTOR, method("getNextAlarmClock"), &[Value::Int(0)])
            .unwrap();
        assert_eq!(next.reply, vec![alarm_clock_value(None)]);
        assert!(state.lock().unwrap().alarms.is_empty());
    }

    #[test]
    fn listener_refs_validation_and_limits() {
        let state = Arc::new(Mutex::new(AlarmState::new()));
        let pms = pms_for("dev.raydo.app", 10001);
        let mut svc = AlarmService::with_pms(Arc::clone(&state), pms);
        let _uid = CallingUidGuard::set(10001);

        let listener = BinderId(0x1_0000_0055);
        svc.call(
            DESCRIPTOR,
            method("set"),
            &set_args(SetArgs {
                package: "dev.raydo.app",
                kind: ELAPSED_REALTIME,
                trigger: 2_000,
                window: 100,
                interval: 0,
                sender: None,
                listener: Some(listener),
                tag: Some("probe-tag"),
                clock: None,
            }),
        )
        .unwrap();
        assert_eq!(svc.drain_retained(), vec![listener]);
        assert_eq!(
            state.lock().unwrap().alarms[0].listener_tag.as_deref(),
            Some("probe-tag")
        );

        svc.call(
            DESCRIPTOR,
            method("remove"),
            &[
                Value::TypedObject(Parcelable::Null),
                Value::Binder(Some(listener)),
            ],
        )
        .unwrap();
        assert_eq!(svc.drain_released(), vec![listener]);

        let wrong_pkg = svc
            .call(
                DESCRIPTOR,
                method("set"),
                &set_args(SetArgs {
                    package: "dev.raydo.other",
                    kind: RTC_WAKEUP,
                    trigger: 1_000,
                    window: 0,
                    interval: 0,
                    sender: Some(BinderId(1)),
                    listener: None,
                    tag: None,
                    clock: None,
                }),
            )
            .unwrap_err();
        assert_eq!(wrong_pkg.exception_code(), EX_SECURITY);

        let repeat_listener = svc
            .call(
                DESCRIPTOR,
                method("set"),
                &set_args(SetArgs {
                    package: "dev.raydo.app",
                    kind: RTC_WAKEUP,
                    trigger: 1_000,
                    window: 0,
                    interval: 60_000,
                    sender: None,
                    listener: Some(listener),
                    tag: None,
                    clock: None,
                }),
            )
            .unwrap_err();
        assert_eq!(repeat_listener.exception_code(), EX_ILLEGAL_ARGUMENT);

        let bad_kind = svc
            .call(
                DESCRIPTOR,
                method("set"),
                &set_args(SetArgs {
                    package: "dev.raydo.app",
                    kind: 99,
                    trigger: 1_000,
                    window: 0,
                    interval: 0,
                    sender: Some(BinderId(1)),
                    listener: None,
                    tag: None,
                    clock: None,
                }),
            )
            .unwrap_err();
        assert_eq!(bad_kind.exception_code(), EX_ILLEGAL_ARGUMENT);

        let exact = svc
            .call(
                DESCRIPTOR,
                method("canScheduleExactAlarms"),
                &[Value::Str(Some("dev.raydo.app".to_string()))],
            )
            .unwrap();
        assert_eq!(exact.reply, vec![Value::Bool(true)]);
    }

    #[test]
    fn work_source_is_rejected_when_ordinary_app_declares_update_device_stats() {
        let state = Arc::new(Mutex::new(AlarmState::new()));
        let pms = pms_for("dev.raydo.app", 10001);
        pms.lock().unwrap().packages[0]
            .granted_permissions
            .push("android.permission.UPDATE_DEVICE_STATS".to_string());
        let mut svc = AlarmService::with_pms(state, pms);
        let _uid = CallingUidGuard::set(10001);

        let mut args = set_args(SetArgs {
            package: "dev.raydo.app",
            kind: RTC_WAKEUP,
            trigger: 1_000,
            window: 0,
            interval: 0,
            sender: Some(BinderId(1)),
            listener: None,
            tag: None,
            clock: None,
        });
        args[9] = Value::TypedObject(Parcelable::ordered(
            "android.os.WorkSource",
            vec![Value::Int(0)],
        ));
        let err = svc.call(DESCRIPTOR, method("set"), &args).unwrap_err();
        assert_eq!(err.exception_code(), EX_SECURITY);
    }

    #[test]
    fn process_death_cleans_up_listener_alarms_and_refs_without_touching_pending_intents() {
        let mut host = crate::host::ServiceHost::standard();
        let alarm_state = host.alarm_state().expect("alarm state");
        let pms_binder = host.check_service("package").unwrap().unwrap();
        let _ = pms_binder;
        let pms = host
            .ensure("android.content.pm.IPackageManager")
            .unwrap()
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<crate::pms::PmsService>())
            .unwrap()
            .shared_state();
        let pkg = pms.lock().unwrap().primary().package.package_name.clone();
        let uid = pms.lock().unwrap().primary().app.uid;

        let listener_proc2 = BinderId(crate::host::GUEST_BINDER_TAG | (2u64 << 34) | 0x55);
        let listener_proc0 = BinderId(crate::host::GUEST_BINDER_TAG | 0x66);
        let sender_proc2 = BinderId(0x9001);

        let alarm_binder = host.check_service("alarm").unwrap().unwrap();
        let set_method = method("set");
        let _uid = CallingUidGuard::set(uid as u32);

        let transact_set = |host: &mut crate::host::ServiceHost, args: Vec<Value>| {
            let mut data = crate::codec::build_request(DESCRIPTOR, set_method, &args).unwrap();
            data.set_data_position(0);
            let mut reply = Parcel::new();
            host.transact(alarm_binder, set_method.code, &mut data, &mut reply, 0)
                .unwrap();
        };

        transact_set(
            &mut host,
            set_args(SetArgs {
                package: &pkg,
                kind: ELAPSED_REALTIME,
                trigger: 2_000,
                window: 0,
                interval: 0,
                sender: None,
                listener: Some(listener_proc2),
                tag: Some("proc2-listener"),
                clock: None,
            }),
        );
        transact_set(
            &mut host,
            set_args(SetArgs {
                package: &pkg,
                kind: ELAPSED_REALTIME,
                trigger: 3_000,
                window: 0,
                interval: 0,
                sender: None,
                listener: Some(listener_proc0),
                tag: Some("proc0-listener"),
                clock: None,
            }),
        );
        transact_set(
            &mut host,
            set_args(SetArgs {
                package: &pkg,
                kind: RTC_WAKEUP,
                trigger: 4_000,
                window: 0,
                interval: 0,
                sender: Some(sender_proc2),
                listener: None,
                tag: None,
                clock: None,
            }),
        );

        assert_eq!(alarm_state.lock().unwrap().count_for_uid(uid), 3);
        assert!(alarm_state.lock().unwrap().refs.holds(listener_proc2));
        assert_eq!(host.held_refs(listener_proc2), 1);
        assert_eq!(host.held_refs(listener_proc0), 1);
        let _ = host.take_released_binders();

        host.service_process_died(2);

        let guard = alarm_state.lock().unwrap();
        assert_eq!(guard.count_for_uid(uid), 2);
        assert!(!guard.refs.holds(listener_proc2));
        assert!(guard.refs.holds(listener_proc0));
        assert!(guard
            .alarms
            .iter()
            .all(|a| a.listener != Some(listener_proc2)));
        assert!(guard.alarms.iter().any(|a| a.sender == Some(sender_proc2)));
        drop(guard);

        assert_eq!(host.held_refs(listener_proc2), 0);
        assert_eq!(host.held_refs(listener_proc0), 1);
        assert!(host.take_released_binders().contains(&listener_proc2));
    }

    #[test]
    fn cancelling_pending_intent_sender_removes_alarm_clock_and_broadcasts_next() {
        let mut host = crate::host::ServiceHost::standard();
        let alarm_state = host.alarm_state().expect("alarm state");
        let pms = host
            .ensure("android.content.pm.IPackageManager")
            .unwrap()
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<crate::pms::PmsService>())
            .unwrap()
            .shared_state();
        let pkg = pms.lock().unwrap().primary().package.package_name.clone();
        let uid = pms.lock().unwrap().primary().app.uid;

        let am_binder = host.check_service("activity").unwrap().unwrap();
        let alarm_binder = host.check_service("alarm").unwrap().unwrap();
        let _uid = CallingUidGuard::set(uid as u32);

        let receiver_binder = BinderId(crate::host::GUEST_BINDER_TAG | 0x77);
        host.ensure("android.app.IActivityManager")
            .unwrap()
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<crate::atms::AtmsService>())
            .unwrap()
            .register_receiver(
                receiver_binder.0,
                &pkg,
                vec![ACTION_NEXT_ALARM_CLOCK_CHANGED.to_string()],
                Vec::new(),
                0,
            );

        fn make_sender(
            host: &mut crate::host::ServiceHost,
            am_binder: BinderId,
            pkg: &str,
            code: i32,
            flags: i32,
        ) -> BinderId {
            let get_method =
                raydo_aidl::lookup_by_name("android.app.IActivityManager", "getIntentSender")
                    .unwrap();
            let intent = IntentFacts::action("dev.raydo.ALARM_CLOCK").to_parcelable();
            let args = vec![
                Value::Int(crate::pending_intent::TYPE_BROADCAST),
                Value::Str(Some(pkg.to_string())),
                Value::Binder(None),
                Value::Str(None),
                Value::Int(code),
                Value::List(Some(vec![Value::Parcelable(intent)])),
                Value::StringArray(None),
                Value::Int(flags),
                Value::Bundle(None),
                Value::Int(0),
            ];
            let mut data =
                crate::codec::build_request("android.app.IActivityManager", get_method, &args)
                    .unwrap();
            data.set_data_position(0);
            let mut reply = Parcel::new();
            host.transact(am_binder, get_method.code, &mut data, &mut reply, 0)
                .unwrap();
            reply.set_data_position(0);
            assert_eq!(reply.read_int32().unwrap(), 0);
            reply.read_strong_binder().unwrap().unwrap()
        }

        let sender_p = make_sender(
            &mut host,
            am_binder,
            &pkg,
            1,
            crate::pending_intent::FLAG_IMMUTABLE,
        );
        let sender_q = make_sender(
            &mut host,
            am_binder,
            &pkg,
            2,
            crate::pending_intent::FLAG_IMMUTABLE,
        );

        let set_method = method("set");
        for (sender, trigger) in [(sender_p, 5_000), (sender_q, 9_000)] {
            let args = set_args(SetArgs {
                package: &pkg,
                kind: RTC_WAKEUP,
                trigger,
                window: 0,
                interval: 0,
                sender: Some(sender),
                listener: None,
                tag: None,
                clock: Some((trigger, None)),
            });
            let mut data = crate::codec::build_request(DESCRIPTOR, set_method, &args).unwrap();
            data.set_data_position(0);
            let mut reply = Parcel::new();
            host.transact(alarm_binder, set_method.code, &mut data, &mut reply, 0)
                .unwrap();
        }
        let _ = host.take_deliveries();

        let sender_p_updated = make_sender(
            &mut host,
            am_binder,
            &pkg,
            1,
            crate::pending_intent::FLAG_IMMUTABLE | crate::pending_intent::FLAG_UPDATE_CURRENT,
        );
        assert_eq!(sender_p_updated, sender_p);
        assert_eq!(alarm_state.lock().unwrap().alarms.len(), 2);

        let cancel_method =
            raydo_aidl::lookup_by_name("android.app.IActivityManager", "cancelIntentSender")
                .unwrap();
        let mut cancel_data = crate::codec::build_request(
            "android.app.IActivityManager",
            cancel_method,
            &[Value::Binder(Some(sender_p))],
        )
        .unwrap();
        cancel_data.set_data_position(0);
        let mut cancel_reply = Parcel::new();
        host.transact(
            am_binder,
            cancel_method.code,
            &mut cancel_data,
            &mut cancel_reply,
            0,
        )
        .unwrap();

        let deliveries = host.take_deliveries();
        assert!(
            deliveries
                .iter()
                .any(|d| d.target == receiver_binder && d.method == "performReceive"),
            "expected ACTION_NEXT_ALARM_CLOCK_CHANGED broadcast, got {deliveries:?}"
        );

        let get_next = method("getNextAlarmClock");
        let mut next_data =
            crate::codec::build_request(DESCRIPTOR, get_next, &[Value::Int(0)]).unwrap();
        next_data.set_data_position(0);
        let mut next_reply = Parcel::new();
        host.transact(
            alarm_binder,
            get_next.code,
            &mut next_data,
            &mut next_reply,
            0,
        )
        .unwrap();
        next_reply.set_data_position(0);
        assert_eq!(next_reply.read_int32().unwrap(), 0);
        assert_eq!(next_reply.read_int32().unwrap(), 1);
        let decoded = parcelable::read_payload(ALARM_CLOCK_INFO_CLASS, &mut next_reply).unwrap();
        let parsed = alarm_clock_arg(Some(&Value::TypedObject(decoded))).unwrap();
        assert_eq!(parsed.trigger_at_ms, 9_000);
        assert_eq!(alarm_state.lock().unwrap().alarms.len(), 1);
    }

    fn alarm_complete(node: &mut AlarmCompleteListenerNode, who: Option<BinderId>) -> bool {
        let mut data = Parcel::new();
        data.write_strong_binder_opt(who);
        data.set_data_position(0);
        let mut reply = Parcel::new();
        node.raw_transact(
            ALARM_COMPLETE_LISTENER_DESCRIPTOR,
            ALARM_COMPLETE_LISTENER_ALARM_COMPLETE,
            &mut data,
            &mut reply,
        )
        .expect("alarmComplete")
    }

    #[test]
    fn alarm_complete_requires_who_to_match_the_fired_listener() {
        let listener = BinderId(0x4000_0000_0000_0099);
        let stranger = BinderId(0x4000_0000_0000_0042);
        let completion = Arc::new(AlarmCompletion::new(7, listener));
        let mut node = AlarmCompleteListenerNode::new(Arc::clone(&completion));

        assert!(alarm_complete(&mut node, None));
        assert!(!completion.is_completed());
        assert!(!node.finished());

        assert!(alarm_complete(&mut node, Some(stranger)));
        assert!(!completion.is_completed());
        assert!(!node.finished());
        assert_eq!(completion.who(), None);

        assert!(alarm_complete(&mut node, Some(listener)));
        assert!(completion.is_completed());
        assert!(completion.is_delivered());
        assert!(node.finished());
        assert_eq!(completion.who(), Some(listener));
    }

    #[test]
    fn alarm_completion_tracks_delivery_and_drop_outcomes() {
        let listener = BinderId(0x4000_0000_0000_0099);
        let delivered = AlarmCompletion::new(1, listener);
        assert!(!delivered.is_delivered());
        assert!(!delivered.is_dropped());
        delivered.mark_delivered();
        assert!(delivered.is_delivered());
        delivered.mark_dropped("late");
        assert!(!delivered.is_dropped());
        assert!(!delivered.is_settled());

        let dropped = AlarmCompletion::new(2, listener);
        dropped.mark_dropped("no connection");
        assert!(dropped.is_dropped());
        assert!(!dropped.is_delivered());
        assert_eq!(dropped.drop_reason().as_deref(), Some("no connection"));
        assert!(dropped.is_settled());
        let start = Instant::now();
        assert!(!dropped.wait_bounded(Duration::from_secs(5)));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn delivery_snapshot_reports_consistent_fields() {
        let listener = BinderId(0x4000_0000_0000_0099);
        let fresh = AlarmCompletion::new(1, listener);
        assert_eq!(fresh.delivery_snapshot(), AlarmDeliverySnapshot::default());

        let dropped = AlarmCompletion::new(2, listener);
        dropped.mark_dropped("no connection");
        dropped.mark_delivered();
        assert_eq!(
            dropped.delivery_snapshot(),
            AlarmDeliverySnapshot {
                completed: false,
                delivered: false,
                dropped: true,
                drop_reason: Some("no connection".into()),
            }
        );

        let completed = AlarmCompletion::new(3, listener);
        assert!(completed.mark_completed(Some(listener)));
        completed.mark_dropped("late");
        assert_eq!(
            completed.delivery_snapshot(),
            AlarmDeliverySnapshot {
                completed: true,
                delivered: true,
                dropped: false,
                drop_reason: None,
            }
        );
    }

    #[test]
    fn set_time_requires_set_time_and_set_time_zone_stays_unsupported() {
        let state = Arc::new(Mutex::new(AlarmState::new()));
        let mut svc = AlarmService::with_pms(state, pms_for("dev.raydo.app", 10001));
        let err = svc
            .call(DESCRIPTOR, method("setTimeZone"), &[Value::Str(Some("x".into()))])
            .expect_err("alarm service must not fake time zone control success");
        assert_eq!(err.code(), "UNSUPPORTED_ANDROID_API");
        let _uid = CallingUidGuard::set(10001);
        let err = svc
            .call(DESCRIPTOR, method("setTime"), &[Value::Long(1_900_000_000_000)])
            .expect_err("an application without SET_TIME must be refused");
        assert_eq!(err.exception_code(), EX_SECURITY);
    }

    #[test]
    fn set_time_from_shell_moves_guest_clock_and_queues_time_command() {
        let state = Arc::new(Mutex::new(AlarmState::new()));
        let pms = pms_for("dev.raydo.app", 10001);
        let commands = Arc::new(Mutex::new(Vec::new()));
        let offset = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let mut svc = AlarmService::with_pms(state, pms)
            .with_time_control(Arc::clone(&commands), Arc::clone(&offset));
        let _uid = CallingUidGuard::set(2000);
        let target = 1_900_000_000_000i64;
        let reply = svc
            .call(DESCRIPTOR, method("setTime"), &[Value::Long(target)])
            .expect("shell holds SET_TIME");
        assert_eq!(reply.reply, vec![Value::Bool(true)]);
        let offset_ms = offset.load(std::sync::atomic::Ordering::Relaxed);
        assert!(offset_ms > 0);
        let queued = commands.lock().unwrap();
        assert_eq!(
            queued.as_slice(),
            &[crate::host::GuestCommand::SetTime {
                process: 0,
                offset_ms,
            }]
        );
    }
}
