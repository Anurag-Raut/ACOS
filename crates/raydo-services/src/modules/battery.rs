use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_parcel::Parcel;
use serde_json::{json, Value};

use crate::ams::{Extra, IntentFacts, FLAG_RECEIVER_REGISTERED_ONLY};
use crate::error::{Result, ServiceError};
use crate::exception::write_no_exception;
use crate::host::{CallResult, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::value::Value as WireValue;

pub const MODULE_ID: &str = "system.battery";
pub const BATTERY_PROPERTIES_SERVICE: &str = "batteryproperties";
pub const BATTERY_PROPERTIES_DESCRIPTOR: &str = "android.os.IBatteryPropertiesRegistrar";
pub const BATTERY_STATS_SERVICE: &str = "batterystats";
pub const BATTERY_STATS_DESCRIPTOR: &str = "com.android.internal.app.IBatteryStats";
const PERMISSION_UPDATE_DEVICE_STATS: &str = "android.permission.UPDATE_DEVICE_STATS";
const PERMISSION_BATTERY_STATS: &str = "android.permission.BATTERY_STATS";
const BATTERY_STATS_NOTE_METHODS: &[&str] = &[
    "noteStartSensor",
    "noteStopSensor",
    "noteStartVideo",
    "noteStopVideo",
    "noteStartAudio",
    "noteStopAudio",
    "noteResetVideo",
    "noteResetAudio",
    "noteFlashlightOn",
    "noteFlashlightOff",
    "noteStartCamera",
    "noteStopCamera",
    "noteResetCamera",
    "noteResetFlashlight",
];

pub const ACTION_BATTERY_CHANGED: &str = "android.intent.action.BATTERY_CHANGED";
pub const ACTION_BATTERY_LOW: &str = "android.intent.action.BATTERY_LOW";
pub const ACTION_BATTERY_OKAY: &str = "android.intent.action.BATTERY_OKAY";
pub const ACTION_POWER_CONNECTED: &str = "android.intent.action.ACTION_POWER_CONNECTED";
pub const ACTION_POWER_DISCONNECTED: &str = "android.intent.action.ACTION_POWER_DISCONNECTED";
pub const ACTION_DEVICE_STORAGE_LOW: &str = "android.intent.action.DEVICE_STORAGE_LOW";
pub const ACTION_DEVICE_STORAGE_OK: &str = "android.intent.action.DEVICE_STORAGE_OK";

pub const EXTRA_STATUS: &str = "status";
pub const EXTRA_HEALTH: &str = "health";
pub const EXTRA_PRESENT: &str = "present";
pub const EXTRA_LEVEL: &str = "level";
pub const EXTRA_BATTERY_LOW: &str = "battery_low";
pub const EXTRA_SCALE: &str = "scale";
pub const EXTRA_ICON_SMALL: &str = "icon-small";
pub const EXTRA_PLUGGED: &str = "plugged";
pub const EXTRA_VOLTAGE: &str = "voltage";
pub const EXTRA_TEMPERATURE: &str = "temperature";
pub const EXTRA_TECHNOLOGY: &str = "technology";
pub const EXTRA_SEQUENCE: &str = "seq";
pub const EXTRA_INVALID_CHARGER: &str = "invalid_charger";
pub const EXTRA_MAX_CHARGING_CURRENT: &str = "max_charging_current";
pub const EXTRA_MAX_CHARGING_VOLTAGE: &str = "max_charging_voltage";
pub const EXTRA_CHARGE_COUNTER: &str = "charge_counter";
pub const EXTRA_CYCLE_COUNT: &str = "android.os.extra.CYCLE_COUNT";
pub const EXTRA_CHARGING_STATUS: &str = "android.os.extra.CHARGING_STATUS";

pub const BATTERY_STATUS_CHARGING: i32 = 2;
pub const BATTERY_STATUS_DISCHARGING: i32 = 3;
pub const BATTERY_STATUS_FULL: i32 = 5;

pub const BATTERY_HEALTH_GOOD: i32 = 2;
pub const BATTERY_HEALTH_UNKNOWN: i32 = 1;
pub const BATTERY_STATUS_UNKNOWN: i32 = 1;

pub const BATTERY_PLUGGED_NONE: i32 = 0;
pub const BATTERY_PLUGGED_AC: i32 = 1;

pub const BATTERY_PROPERTY_CHARGE_COUNTER: i32 = 1;
pub const BATTERY_PROPERTY_CURRENT_NOW: i32 = 2;
pub const BATTERY_PROPERTY_CURRENT_AVERAGE: i32 = 3;
pub const BATTERY_PROPERTY_CAPACITY: i32 = 4;
pub const BATTERY_PROPERTY_ENERGY_COUNTER: i32 = 5;
pub const BATTERY_PROPERTY_STATUS: i32 = 6;

pub const BATTERY_LOW_WARNING_LEVEL: i32 = 20;
pub const BATTERY_LOW_CLOSE_WARNING_BUMP: i32 = 5;
pub const BATTERY_LOW_CLOSE_WARNING_LEVEL: i32 =
    BATTERY_LOW_WARNING_LEVEL + BATTERY_LOW_CLOSE_WARNING_BUMP;
pub const DEFAULT_BATTERY_LEVEL: i32 = 80;
const FLAG_RECEIVER_REPLACE_PENDING: i32 = 0x2000_0000;
const FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT: i32 = 0x0400_0000;
const FLAG_RECEIVER_INCLUDE_BACKGROUND: i32 = 0x0100_0000;
const FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS: i32 = 0x0020_0000;

const TX_GET_PROPERTY: u32 = 1;
const TX_SCHEDULE_UPDATE: u32 = 2;

const SERVICES: &[ServiceProvide] = &[
    ServiceProvide {
        name: BATTERY_PROPERTIES_SERVICE,
        descriptor: BATTERY_PROPERTIES_DESCRIPTOR,
    },
    ServiceProvide {
        name: BATTERY_STATS_SERVICE,
        descriptor: BATTERY_STATS_DESCRIPTOR,
    },
];

const BROADCASTS: &[&str] = &[
    ACTION_BATTERY_CHANGED,
    ACTION_POWER_CONNECTED,
    ACTION_POWER_DISCONNECTED,
    ACTION_BATTERY_LOW,
    ACTION_BATTERY_OKAY,
    ACTION_DEVICE_STORAGE_LOW,
    ACTION_DEVICE_STORAGE_OK,
];

const CONTROL_OPS: [ControlOp; 3] = [
    ControlOp {
        name: "status",
        args: "none — current charging, level, battery_low, sent_low, idle, storage_low state and sticky broadcast status",
    },
    ControlOp {
        name: "set",
        args: "{charging?: bool, level?: 0..=100, idle?: bool, storage_low?: bool} — update scripted battery/idle/storage state (battery_low enters unplugged at level <= 20, clears on plug or level >= 25), refresh sticky ACTION_BATTERY_CHANGED and dispatch transition broadcasts",
    },
    ControlOp {
        name: "reset",
        args: "none — reset to scripted defaults (charging=false, level=80, idle=false, storage_low=false) and update sticky broadcast",
    },
];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "scripted battery, charging, device-idle and storage-low state with sticky \
                  ACTION_BATTERY_CHANGED, transition broadcasts, batteryproperties and \
                  batterystats; no real hardware",
        services: SERVICES,
        replaces: &[],
        process_initializers: &[],
        features: &[],
        providers: &[],
        broadcasts: BROADCASTS,
        windows: &[],
        system_apps: &[],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Scripted],
        budget: Budget {
            ram_mib: 1,
            startup_ms: 5,
        },
        attach: AttachMode::Hot,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryState {
    pub charging: bool,
    pub level: i32,
    pub idle: bool,
    pub storage_low: bool,
    pub low: bool,
    pub sent_low: bool,
    pub sticky_published: bool,
    pub sequence: i32,
}

pub fn next_battery_level_low(
    was_low: bool,
    plugged: bool,
    status: i32,
    level: i32,
    force: bool,
) -> bool {
    if !was_low {
        !plugged && status != BATTERY_STATUS_UNKNOWN && level <= BATTERY_LOW_WARNING_LEVEL
    } else if plugged {
        false
    } else if level >= BATTERY_LOW_CLOSE_WARNING_LEVEL {
        false
    } else if force && level >= BATTERY_LOW_WARNING_LEVEL {
        false
    } else {
        true
    }
}

pub fn should_send_battery_low(
    plugged: bool,
    status: i32,
    level: i32,
    previous_plugged: bool,
    previous_level: i32,
) -> bool {
    !plugged
        && status != BATTERY_STATUS_UNKNOWN
        && level <= BATTERY_LOW_WARNING_LEVEL
        && (previous_plugged || previous_level > BATTERY_LOW_WARNING_LEVEL)
}

impl Default for BatteryState {
    fn default() -> Self {
        Self {
            charging: false,
            level: DEFAULT_BATTERY_LEVEL,
            idle: false,
            storage_low: false,
            low: false,
            sent_low: false,
            sticky_published: false,
            sequence: 1,
        }
    }
}

impl BatteryState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn battery_low(&self) -> bool {
        self.low
    }

    fn update_low_state(&mut self, force: bool) {
        self.low = next_battery_level_low(
            self.low,
            self.charging,
            self.battery_status(),
            self.level,
            force,
        );
    }

    #[must_use]
    pub fn battery_status(&self) -> i32 {
        if self.charging {
            if self.level >= 100 {
                BATTERY_STATUS_FULL
            } else {
                BATTERY_STATUS_CHARGING
            }
        } else {
            BATTERY_STATUS_DISCHARGING
        }
    }

    #[must_use]
    pub fn plugged(&self) -> i32 {
        if self.charging {
            BATTERY_PLUGGED_AC
        } else {
            BATTERY_PLUGGED_NONE
        }
    }

    #[must_use]
    pub fn voltage_mv(&self) -> i32 {
        3700 + (self.level.clamp(0, 100) * 5)
    }

    #[must_use]
    pub fn temperature_tenths_c(&self) -> i32 {
        250
    }

    #[must_use]
    pub fn property_value(&self, id: i32) -> Option<i64> {
        match id {
            BATTERY_PROPERTY_CHARGE_COUNTER => Some(i64::from(self.level.clamp(0, 100)) * 40_000),
            BATTERY_PROPERTY_CURRENT_NOW => Some(if self.charging { 1_500_000 } else { -500_000 }),
            BATTERY_PROPERTY_CURRENT_AVERAGE => {
                Some(if self.charging { 1_200_000 } else { -450_000 })
            }
            BATTERY_PROPERTY_CAPACITY => Some(i64::from(self.level.clamp(0, 100))),
            BATTERY_PROPERTY_ENERGY_COUNTER => {
                Some(i64::from(self.level.clamp(0, 100)) * 150_000_000)
            }
            BATTERY_PROPERTY_STATUS => Some(i64::from(self.battery_status())),
            _ => None,
        }
    }

    #[must_use]
    pub fn to_battery_changed_intent(&self) -> IntentFacts {
        let mut intent = IntentFacts::action(ACTION_BATTERY_CHANGED);
        intent.flags = FLAG_RECEIVER_REGISTERED_ONLY | FLAG_RECEIVER_REPLACE_PENDING;
        intent
            .extras
            .insert(EXTRA_SEQUENCE.to_string(), Extra::Int(self.sequence));
        intent
            .extras
            .insert(EXTRA_STATUS.to_string(), Extra::Int(self.battery_status()));
        intent
            .extras
            .insert(EXTRA_HEALTH.to_string(), Extra::Int(BATTERY_HEALTH_GOOD));
        intent
            .extras
            .insert(EXTRA_PRESENT.to_string(), Extra::Bool(true));
        intent
            .extras
            .insert(EXTRA_LEVEL.to_string(), Extra::Int(self.level));
        intent
            .extras
            .insert(EXTRA_BATTERY_LOW.to_string(), Extra::Bool(self.sent_low));
        intent
            .extras
            .insert(EXTRA_SCALE.to_string(), Extra::Int(100));
        intent
            .extras
            .insert(EXTRA_ICON_SMALL.to_string(), Extra::Int(0));
        intent
            .extras
            .insert(EXTRA_PLUGGED.to_string(), Extra::Int(self.plugged()));
        intent
            .extras
            .insert(EXTRA_VOLTAGE.to_string(), Extra::Int(self.voltage_mv()));
        intent.extras.insert(
            EXTRA_TEMPERATURE.to_string(),
            Extra::Int(self.temperature_tenths_c()),
        );
        intent.extras.insert(
            EXTRA_TECHNOLOGY.to_string(),
            Extra::String("Li-ion".to_string()),
        );
        intent
            .extras
            .insert(EXTRA_INVALID_CHARGER.to_string(), Extra::Int(0));
        intent.extras.insert(
            EXTRA_MAX_CHARGING_CURRENT.to_string(),
            Extra::Int(0),
        );
        intent.extras.insert(
            EXTRA_MAX_CHARGING_VOLTAGE.to_string(),
            Extra::Int(0),
        );
        intent
            .extras
            .insert(EXTRA_CHARGE_COUNTER.to_string(), Extra::Int(0));
        intent
            .extras
            .insert(EXTRA_CYCLE_COUNT.to_string(), Extra::Int(0));
        intent
            .extras
            .insert(EXTRA_CHARGING_STATUS.to_string(), Extra::Int(0));
        intent
    }

    #[must_use]
    pub fn missing() -> Self {
        Self {
            charging: false,
            level: 0,
            idle: false,
            storage_low: false,
            low: false,
            sent_low: false,
            sticky_published: false,
            sequence: 1,
        }
    }

    #[must_use]
    pub fn to_missing_battery_intent(&self) -> IntentFacts {
        let mut intent = IntentFacts::action(ACTION_BATTERY_CHANGED);
        intent.flags = FLAG_RECEIVER_REGISTERED_ONLY | FLAG_RECEIVER_REPLACE_PENDING;
        intent
            .extras
            .insert(EXTRA_SEQUENCE.to_string(), Extra::Int(self.sequence));
        intent
            .extras
            .insert(EXTRA_STATUS.to_string(), Extra::Int(BATTERY_STATUS_UNKNOWN));
        intent
            .extras
            .insert(EXTRA_HEALTH.to_string(), Extra::Int(BATTERY_HEALTH_UNKNOWN));
        intent
            .extras
            .insert(EXTRA_PRESENT.to_string(), Extra::Bool(false));
        intent
            .extras
            .insert(EXTRA_LEVEL.to_string(), Extra::Int(0));
        intent
            .extras
            .insert(EXTRA_BATTERY_LOW.to_string(), Extra::Bool(false));
        intent
            .extras
            .insert(EXTRA_SCALE.to_string(), Extra::Int(100));
        intent
            .extras
            .insert(EXTRA_ICON_SMALL.to_string(), Extra::Int(0));
        intent
            .extras
            .insert(EXTRA_PLUGGED.to_string(), Extra::Int(BATTERY_PLUGGED_NONE));
        intent
            .extras
            .insert(EXTRA_VOLTAGE.to_string(), Extra::Int(0));
        intent
            .extras
            .insert(EXTRA_TEMPERATURE.to_string(), Extra::Int(0));
        intent.extras.insert(
            EXTRA_TECHNOLOGY.to_string(),
            Extra::String(String::new()),
        );
        intent
            .extras
            .insert(EXTRA_INVALID_CHARGER.to_string(), Extra::Int(0));
        intent.extras.insert(
            EXTRA_MAX_CHARGING_CURRENT.to_string(),
            Extra::Int(0),
        );
        intent.extras.insert(
            EXTRA_MAX_CHARGING_VOLTAGE.to_string(),
            Extra::Int(0),
        );
        intent
            .extras
            .insert(EXTRA_CHARGE_COUNTER.to_string(), Extra::Int(0));
        intent
            .extras
            .insert(EXTRA_CYCLE_COUNT.to_string(), Extra::Int(0));
        intent
            .extras
            .insert(EXTRA_CHARGING_STATUS.to_string(), Extra::Int(0));
        intent
    }

    #[must_use]
    pub fn to_storage_low_intent(&self) -> IntentFacts {
        let mut intent = IntentFacts::action(ACTION_DEVICE_STORAGE_LOW);
        intent.flags = FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT
            | FLAG_RECEIVER_INCLUDE_BACKGROUND
            | FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS;
        intent
            .extras
            .insert(EXTRA_SEQUENCE.to_string(), Extra::Int(self.sequence));
        intent
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "module": MODULE_ID,
            "profile": Profile::Scripted.as_str(),
            "charging": self.charging,
            "level": self.level,
            "battery_low": self.battery_low(),
            "sent_low": self.sent_low,
            "idle": self.idle,
            "storage_low": self.storage_low,
            "status": self.battery_status(),
            "plugged": self.plugged(),
            "voltage_mv": self.voltage_mv(),
            "temperature_tenths_c": self.temperature_tenths_c(),
            "sticky_published": self.sticky_published,
            "sequence": self.sequence,
        })
    }
}

fn rejected(detail: impl Into<String>) -> ServiceError {
    ServiceError::ModuleRejected {
        module: MODULE_ID,
        detail: detail.into(),
    }
}

fn state_of(shared: &Arc<Mutex<BatteryState>>) -> std::sync::MutexGuard<'_, BatteryState> {
    shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keep `IPowerManager`'s battery presence, plug state and discharge prediction
/// in step with the scripted battery module.
fn sync_power_state(host: &ServiceHost, present: bool, charging: bool) {
    if let Some(power) = host.power_state() {
        power
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_battery(present, charging);
    }
}

fn ensure_empty_args(op: &str, args: &Value) -> Result<()> {
    match args {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        Value::Object(map) => {
            let keys: Vec<&str> = map.keys().map(String::as_str).collect();
            Err(rejected(format!(
                "{op} takes no arguments, got unexpected keys: {keys:?}"
            )))
        }
        other => Err(rejected(format!("{op} takes no arguments, got {other}"))),
    }
}

fn apply_fields(state: &mut BatteryState, map: &serde_json::Map<String, Value>) -> Result<()> {
    let mut charging = state.charging;
    let mut level = state.level;
    let mut idle = state.idle;
    let mut storage_low = state.storage_low;

    for (key, value) in map {
        match key.as_str() {
            "charging" => {
                charging = value
                    .as_bool()
                    .ok_or_else(|| rejected(format!("charging must be a bool, got {value}")))?;
            }
            "level" => {
                let raw = value
                    .as_i64()
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| {
                        rejected(format!("level must be an integer in 0..=100, got {value}"))
                    })?;
                if !(0..=100).contains(&raw) {
                    return Err(rejected(format!("level {raw} is out of range (0..=100)")));
                }
                level = raw;
            }
            "idle" => {
                idle = value
                    .as_bool()
                    .ok_or_else(|| rejected(format!("idle must be a bool, got {value}")))?;
            }
            "storage_low" => {
                storage_low = value
                    .as_bool()
                    .ok_or_else(|| rejected(format!("storage_low must be a bool, got {value}")))?;
            }
            other => {
                return Err(rejected(format!(
                    "unknown argument {other:?}; accepted keys: charging, level, idle, storage_low"
                )));
            }
        }
    }

    state.charging = charging;
    state.level = level;
    state.idle = idle;
    state.storage_low = storage_low;
    Ok(())
}

fn make_transition_intent(action: &str, sequence: i32, flags: i32) -> IntentFacts {
    let mut intent = IntentFacts::action(action);
    intent.flags = flags;
    intent
        .extras
        .insert(EXTRA_SEQUENCE.to_string(), Extra::Int(sequence));
    intent
}

#[derive(Debug, Clone, Copy)]
struct BatterySnapshot {
    charging: bool,
    level: i32,
    storage_low: bool,
}

fn snapshot_of(state: &BatteryState) -> BatterySnapshot {
    BatterySnapshot {
        charging: state.charging,
        level: state.level,
        storage_low: state.storage_low,
    }
}

fn publish_state_and_transitions(
    host: &mut ServiceHost,
    state: &mut BatteryState,
    previous: Option<BatterySnapshot>,
) -> Result<(Vec<String>, i32)> {
    let mut dispatched = Vec::new();
    let mut matched_total = 0i32;

    state.update_low_state(false);

    let mut low_transition = None;
    if let Some(previous) = previous {
        if should_send_battery_low(
            state.charging,
            state.battery_status(),
            state.level,
            previous.charging,
            previous.level,
        ) {
            state.sent_low = true;
            low_transition = Some(ACTION_BATTERY_LOW);
        } else if state.sent_low && state.level >= BATTERY_LOW_CLOSE_WARNING_LEVEL {
            state.sent_low = false;
            low_transition = Some(ACTION_BATTERY_OKAY);
        }
    }

    if !host.has_activity_manager() {
        state.sticky_published = false;
        return Ok((dispatched, matched_total));
    }

    let battery_intent = state.to_battery_changed_intent();
    host.set_sticky_broadcast(battery_intent.clone())?;
    state.sticky_published = true;
    matched_total += host.broadcast_intent(&battery_intent)?;
    dispatched.push(ACTION_BATTERY_CHANGED.to_string());

    if let Some(previous) = previous {
        if state.charging != previous.charging {
            let action = if state.charging {
                ACTION_POWER_CONNECTED
            } else {
                ACTION_POWER_DISCONNECTED
            };
            let intent = make_transition_intent(
                action,
                state.sequence,
                FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT,
            );
            matched_total += host.broadcast_intent(&intent)?;
            dispatched.push(action.to_string());
        }
    }

    if let Some(action) = low_transition {
        let intent = make_transition_intent(
            action,
            state.sequence,
            FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT,
        );
        matched_total += host.broadcast_intent(&intent)?;
        dispatched.push(action.to_string());
    }

    let prev_storage_low = previous.map(|previous| previous.storage_low);
    if state.storage_low {
        if prev_storage_low != Some(true) {
            let low_intent = state.to_storage_low_intent();
            host.set_sticky_broadcast(low_intent.clone())?;
            matched_total += host.broadcast_intent(&low_intent)?;
            dispatched.push(ACTION_DEVICE_STORAGE_LOW.to_string());
        }
    } else if prev_storage_low == Some(true) {
        let _ = host.remove_sticky_broadcast(ACTION_DEVICE_STORAGE_LOW)?;
        let ok_intent = make_transition_intent(
            ACTION_DEVICE_STORAGE_OK,
            state.sequence,
            FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT
                | FLAG_RECEIVER_INCLUDE_BACKGROUND
                | FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS,
        );
        matched_total += host.broadcast_intent(&ok_intent)?;
        dispatched.push(ACTION_DEVICE_STORAGE_OK.to_string());
    }

    Ok((dispatched, matched_total))
}

struct BatteryPropertiesService {
    state: Arc<Mutex<BatteryState>>,
}

impl ServiceObject for BatteryPropertiesService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[WireValue],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: format!("{MODULE_ID}: {} is handled via raw_transact", method.name),
        })
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != BATTERY_PROPERTIES_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            TX_GET_PROPERTY => {
                let id = data.read_int32().map_err(|error| ServiceError::BadRequest {
                    interface: BATTERY_PROPERTIES_DESCRIPTOR.to_string(),
                    method: "getProperty".to_string(),
                    detail: error.to_string(),
                })?;
                let value = state_of(&self.state).property_value(id);
                write_no_exception(reply);
                match value {
                    Some(prop_val) => {
                        reply.write_int32(0);
                        reply.write_int32(1);
                        reply.write_int64(prop_val);
                    }
                    None => {
                        reply.write_int32(-22);
                        reply.write_int32(0);
                    }
                }
                Ok(true)
            }
            TX_SCHEDULE_UPDATE => Ok(true),
            _ => Ok(false),
        }
    }
}

struct BatteryPropertiesOffService;

impl ServiceObject for BatteryPropertiesOffService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[WireValue],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: format!("{MODULE_ID}: {} is handled via raw_transact", method.name),
        })
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != BATTERY_PROPERTIES_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            TX_GET_PROPERTY => {
                let _id = data.read_int32().map_err(|error| ServiceError::BadRequest {
                    interface: BATTERY_PROPERTIES_DESCRIPTOR.to_string(),
                    method: "getProperty".to_string(),
                    detail: error.to_string(),
                })?;
                write_no_exception(reply);
                reply.write_int32(-22);
                reply.write_int32(0);
                Ok(true)
            }
            TX_SCHEDULE_UPDATE => Ok(true),
            _ => Ok(false),
        }
    }
}

fn stats_permission_granted(
    permissions: Option<&Arc<Mutex<crate::permissions::PermissionStore>>>,
    uid: u32,
    permission: &str,
) -> bool {
    match permissions {
        Some(store) => {
            store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .check_uid_permission(uid, permission)
                == crate::permissions::PERMISSION_GRANTED
        }
        None => matches!(uid % 100_000, 0 | 1000),
    }
}

fn require_stats_permission(
    permissions: Option<&Arc<Mutex<crate::permissions::PermissionStore>>>,
    permission: &str,
) -> Result<()> {
    let uid = raydo_parcel::calling_uid();
    if stats_permission_granted(permissions, uid, permission) {
        Ok(())
    } else {
        Err(ServiceError::android(
            crate::exception::EX_SECURITY,
            format!("enforcing {permission}"),
        ))
    }
}

struct BatteryStatsService {
    state: Arc<Mutex<BatteryState>>,
    permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
}

impl ServiceObject for BatteryStatsService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[WireValue],
    ) -> Result<CallResult> {
        if interface != BATTERY_STATS_DESCRIPTOR {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let name = method.name.as_str();
        if BATTERY_STATS_NOTE_METHODS.contains(&name) {
            require_stats_permission(self.permissions.as_ref(), PERMISSION_UPDATE_DEVICE_STATS)?;
        }
        if matches!(
            name,
            "getBatteryUsageStats"
                | "computeBatteryScreenOffRealtimeMs"
                | "getScreenOffDischargeMah"
        ) {
            require_stats_permission(self.permissions.as_ref(), PERMISSION_BATTERY_STATS)?;
        }
        let reply = match name {
            "isCharging" => vec![WireValue::Bool(state_of(&self.state).charging)],
            "computeBatteryTimeRemaining" | "computeChargeTimeRemaining" => {
                vec![WireValue::Long(-1)]
            }
            "noteWakeupSensorEvent" => Vec::new(),
            _ if BATTERY_STATS_NOTE_METHODS.contains(&name) => Vec::new(),
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                });
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

struct BatteryStatsOffService;

impl ServiceObject for BatteryStatsOffService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[WireValue],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: format!("{MODULE_ID}: {} is handled via raw_transact", method.name),
        })
    }

    /// Answers the no-battery `IBatteryStats` surface: native accounting
    /// no-ops only with `UPDATE_DEVICE_STATS`, disabled-device queries with no
    /// permission, and statistics-only calls denied to ordinary apps.
    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != BATTERY_STATS_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            1..=14 => {
                let ints = match code {
                    1 | 2 => 2,
                    3..=6 | 9..=12 => 1,
                    _ => 0,
                };
                for _ in 0..ints {
                    data.read_int32().map_err(|error| ServiceError::BadRequest {
                        interface: BATTERY_STATS_DESCRIPTOR.to_string(),
                        method: format!("code {code}"),
                        detail: error.to_string(),
                    })?;
                }
                require_stats_permission(None, PERMISSION_UPDATE_DEVICE_STATS)?;
                write_no_exception(reply);
                Ok(true)
            }
            15 => {
                data.read_int64().map_err(|error| ServiceError::BadRequest {
                    interface: BATTERY_STATS_DESCRIPTOR.to_string(),
                    method: "noteWakeupSensorEvent".to_string(),
                    detail: error.to_string(),
                })?;
                for _ in 0..2 {
                    data.read_int32().map_err(|error| ServiceError::BadRequest {
                        interface: BATTERY_STATS_DESCRIPTOR.to_string(),
                        method: "noteWakeupSensorEvent".to_string(),
                        detail: error.to_string(),
                    })?;
                }
                write_no_exception(reply);
                Ok(true)
            }
            16 | 20 | 21 => {
                require_stats_permission(None, PERMISSION_BATTERY_STATS)?;
                Err(ServiceError::UnsupportedAndroidApi {
                    interface: BATTERY_STATS_DESCRIPTOR.to_string(),
                    code,
                    method: match code {
                        16 => "getBatteryUsageStats",
                        20 => "computeBatteryScreenOffRealtimeMs",
                        _ => "getScreenOffDischargeMah",
                    }
                    .to_string(),
                })
            }
            17 => {
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            18 | 19 => {
                write_no_exception(reply);
                reply.write_int64(-1);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

pub struct BatteryModule {
    profile: Profile,
    state: Option<Arc<Mutex<BatteryState>>>,
}

impl BatteryModule {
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

impl Default for BatteryModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for BatteryModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if profile != Profile::Scripted {
            return Err(rejected(format!(
                "profile {profile} is not implemented: Raydo has no battery hardware, so use `scripted`"
            )));
        }
        let mut initial = BatteryState::default();
        if let Some(map) = config.to_json().as_object() {
            apply_fields(&mut initial, map)?;
        }
        initial.low = next_battery_level_low(
            false,
            initial.charging,
            initial.battery_status(),
            initial.level,
            false,
        );
        initial.sent_low = initial.low;
        let state = Arc::new(Mutex::new(initial));
        host.register_dynamic_named(
            BATTERY_PROPERTIES_SERVICE,
            BATTERY_PROPERTIES_DESCRIPTOR,
            Box::new(BatteryPropertiesService {
                state: Arc::clone(&state),
            }),
        );
        let stats_state = Arc::clone(&state);
        let stats_permissions = host.permission_store();
        host.register(
            BATTERY_STATS_SERVICE,
            BATTERY_STATS_DESCRIPTOR,
            move |_w| {
                Box::new(BatteryStatsService {
                    state: Arc::clone(&stats_state),
                    permissions: stats_permissions.clone(),
                }) as Box<dyn ServiceObject>
            },
        );
        host.set_battery_state(Some(Arc::clone(&state)));
        {
            let mut guard = state_of(&state);
            sync_power_state(host, true, guard.charging);
            let _ = publish_state_and_transitions(host, &mut guard, None)?;
        }
        host.refresh_status_strip();
        self.state = Some(state);
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, host: &mut ServiceHost) -> Result<()> {
        if host.has_activity_manager() {
            let _ = host.remove_sticky_broadcast(ACTION_BATTERY_CHANGED);
            let _ = host.remove_sticky_broadcast(ACTION_DEVICE_STORAGE_LOW);
        }
        host.set_battery_state(None);
        sync_power_state(host, false, false);
        if let Some(state) = self.state.take() {
            let mut guard = state_of(&state);
            *guard = BatteryState::default();
        }
        host.refresh_status_strip();
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, host: &mut ServiceHost, op: &str, args: &Value) -> Result<Value> {
        let Some(shared) = self.state.as_ref().cloned() else {
            return Err(rejected(format!(
                "module is off, so {op:?} was not applied; attach `system.battery:scripted`"
            )));
        };
        match op {
            "status" => {
                ensure_empty_args("status", args)?;
                Ok(state_of(&shared).to_json())
            }
            "set" => {
                let Some(map) = args.as_object() else {
                    return Err(rejected(format!(
                        "`set` requires an object {{charging?, level?, idle?, storage_low?}}, got {args}"
                    )));
                };
                let (snapshot, dispatched, matched_receivers) = {
                    let mut state = state_of(&shared);
                    let previous = snapshot_of(&state);
                    apply_fields(&mut state, map)?;
                    state.sequence = state.sequence.saturating_add(1);
                    sync_power_state(host, true, state.charging);
                    let (dispatched, matched_receivers) =
                        publish_state_and_transitions(host, &mut state, Some(previous))?;
                    (state.to_json(), dispatched, matched_receivers)
                };
                host.refresh_status_strip();
                let mut out = snapshot;
                if let Value::Object(obj) = &mut out {
                    obj.insert("broadcasts_dispatched".into(), json!(dispatched));
                    obj.insert("matched_receivers".into(), json!(matched_receivers));
                }
                Ok(out)
            }
            "reset" => {
                ensure_empty_args("reset", args)?;
                let (snapshot, dispatched, matched_receivers) = {
                    let mut state = state_of(&shared);
                    let previous = snapshot_of(&state);
                    let next_seq = state.sequence.saturating_add(1);
                    *state = BatteryState {
                        sequence: next_seq,
                        low: state.low,
                        sent_low: state.sent_low,
                        ..BatteryState::default()
                    };
                    sync_power_state(host, true, state.charging);
                    let (dispatched, matched_receivers) =
                        publish_state_and_transitions(host, &mut state, Some(previous))?;
                    (state.to_json(), dispatched, matched_receivers)
                };
                host.refresh_status_strip();
                let mut out = snapshot;
                if let Value::Object(obj) = &mut out {
                    obj.insert("broadcasts_dispatched".into(), json!(dispatched));
                    obj.insert("matched_receivers".into(), json!(matched_receivers));
                }
                Ok(out)
            }
            other => Err(rejected(format!(
                "unknown control op {other:?}; this module has status, set, reset"
            ))),
        }
    }

    fn off_nodes(&self) -> Vec<crate::module::OffNode> {
        vec![
            crate::module::OffNode {
                service: BATTERY_PROPERTIES_SERVICE,
                descriptor: BATTERY_PROPERTIES_DESCRIPTOR,
                node: Box::new(BatteryPropertiesOffService),
            },
            crate::module::OffNode {
                service: BATTERY_STATS_SERVICE,
                descriptor: BATTERY_STATS_DESCRIPTOR,
                node: Box::new(BatteryStatsOffService),
            },
        ]
    }

    fn on_off(&mut self, host: &mut ServiceHost) {
        if host.has_activity_manager() {
            let state = BatteryState::missing();
            let _ = host.set_sticky_broadcast(state.to_missing_battery_intent());
        }
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile == Profile::Off {
            report.reason = Some(
                "module is off; no battery hardware: batteryproperties answers AOSP unsupported \
                 properties (status -22, BatteryManager getIntProperty/getLongProperty return \
                 MIN_VALUE), AOSP's no-battery sticky ACTION_BATTERY_CHANGED is published with \
                 present=false, and batterystats is an off node answering the no-battery state \
                 (isCharging false, time-remaining -1, accounting no-ops only with \
                 UPDATE_DEVICE_STATS); attach `system.battery:scripted` for scripted battery \
                 state"
                    .to_string(),
            );
        }
        if self.profile == Profile::Scripted {
            let details = self.state.as_ref().map(|s| state_of(s).to_json());
            report.reason = Some(
                "scripted battery/charging/idle/storage state (no real battery hardware); sticky \
                 ACTION_BATTERY_CHANGED and batteryproperties/batterystats reflect scripted values"
                    .to_string(),
            );
            report.details = details;
        }
        report
    }
}
