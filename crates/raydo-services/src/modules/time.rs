use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::ams::{Extra, IntentFacts};
use crate::error::{Result, ServiceError};
use crate::host::{GuestCommand, ServiceHost};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::provider::Namespace;

pub const MODULE_ID: &str = raydo_protocol::scenario::TIME_MODULE_ID;
pub const COMMIT_TIME_OP: &str = "_commit_time";
pub const ABORT_TIME_OP: &str = "_abort_time";
pub const ACTION_TIMEZONE_CHANGED: &str = "android.intent.action.TIMEZONE_CHANGED";
pub const ACTION_TIME_CHANGED: &str = "android.intent.action.TIME_SET";
pub const EXTRA_TIME_ZONE: &str = "time-zone";

const SERVICES: &[ServiceProvide] = &[];
const BROADCASTS: &[&str] = &[ACTION_TIMEZONE_CHANGED, ACTION_TIME_CHANGED];
const CONTROL_OPS: [ControlOp; 3] = [
    ControlOp {
        name: "status",
        args: "none — current timezone, offset_ms and pending state",
    },
    ControlOp {
        name: "set_timezone",
        args: "{tz} — IANA time zone id; sets persist.sys.timezone, TimeZone.getDefault() and broadcasts ACTION_TIMEZONE_CHANGED",
    },
    ControlOp {
        name: "set_time",
        args: "{timestamp_ms} or {offset_ms} — per-session CLOCK_REALTIME offset visible to Java and native clocks; broadcasts ACTION_TIME_CHANGED",
    },
];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "per-session guest time zone and CLOCK_REALTIME offset; sets persist.sys.timezone, TimeZone.getDefault() and auto_time/auto_time_zone settings, broadcasts ACTION_TIMEZONE_CHANGED and ACTION_TIME_CHANGED, leaves monotonic clocks unchanged",
        services: SERVICES,
        replaces: &[],
        features: &[],
        process_initializers: &[],
        providers: &[],
        broadcasts: BROADCASTS,
        windows: &[],
        system_apps: &[],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Real],
        budget: Budget {
            ram_mib: 1,
            startup_ms: 1,
        },
        attach: AttachMode::Hot,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingTime {
    Timezone(String),
    Time { offset_ms: i64 },
}

impl PendingTime {
    fn to_json(&self) -> Value {
        match self {
            PendingTime::Timezone(tz) => json!({"op": "set_timezone", "tz": tz}),
            PendingTime::Time { offset_ms } => {
                json!({"op": "set_time", "offset_ms": offset_ms})
            }
        }
    }
}

pub struct TimeModule {
    profile: Profile,
    timezone: Option<String>,
    offset_ms: i64,
    pending: Option<PendingTime>,
}

impl TimeModule {
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
            timezone: None,
            offset_ms: 0,
            pending: None,
        }
    }

    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }

    fn state_json(&self) -> Value {
        json!({
            "module": MODULE_ID,
            "profile": self.profile.as_str(),
            "timezone": self.timezone,
            "offset_ms": self.offset_ms,
            "pending": self.pending.as_ref().map(PendingTime::to_json),
        })
    }
}

impl Default for TimeModule {
    fn default() -> Self {
        Self::new()
    }
}

fn rejected(detail: impl Into<String>) -> ServiceError {
    ServiceError::ModuleRejected {
        module: MODULE_ID,
        detail: detail.into(),
    }
}

fn illegal_state(detail: impl Into<String>) -> ServiceError {
    ServiceError::IllegalState {
        component: MODULE_ID,
        detail: detail.into(),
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

fn host_now_ms() -> Result<i64> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| rejected(format!("host clock is before the Unix epoch: {error}")))?;
    i64::try_from(duration.as_millis())
        .map_err(|_| rejected("host clock exceeds the i64 millisecond range"))
}

fn parse_timezone_args(args: &Value) -> Result<String> {
    let Some(map) = args.as_object() else {
        return Err(rejected(format!(
            "set_timezone requires an object {{tz}}, got {args}"
        )));
    };
    for key in map.keys() {
        if key != "tz" {
            return Err(rejected(format!(
                "unknown argument {key:?}; accepted key: tz"
            )));
        }
    }
    let Some(tz) = map.get("tz").and_then(Value::as_str) else {
        return Err(rejected(format!(
            "set_timezone requires a string `tz`, got {args}"
        )));
    };
    raydo_protocol::scenario::validate_timezone_id(tz).map_err(rejected)?;
    Ok(tz.to_string())
}

fn parse_time_args(args: &Value) -> Result<i64> {
    let Some(map) = args.as_object() else {
        return Err(rejected(format!(
            "set_time requires an object with exactly one of timestamp_ms or offset_ms, got {args}"
        )));
    };
    for key in map.keys() {
        if !matches!(key.as_str(), "timestamp_ms" | "offset_ms") {
            return Err(rejected(format!(
                "unknown argument {key:?}; accepted keys: timestamp_ms, offset_ms"
            )));
        }
    }
    let timestamp = map.get("timestamp_ms");
    let offset = map.get("offset_ms");
    if timestamp.is_some() == offset.is_some() {
        return Err(rejected(
            "set_time requires exactly one of timestamp_ms or offset_ms",
        ));
    }
    let now = host_now_ms()?;
    if let Some(value) = timestamp {
        let timestamp_ms = value.as_i64().ok_or_else(|| {
            rejected(format!(
                "timestamp_ms must be an integer Unix epoch millisecond value, got {value}"
            ))
        })?;
        let offset_ms = timestamp_ms
            .checked_sub(now)
            .ok_or_else(|| rejected("timestamp_ms is outside the representable offset range"))?;
        if now.checked_add(offset_ms) != Some(timestamp_ms) {
            return Err(rejected(
                "timestamp_ms does not yield an i64 host wall clock after offset",
            ));
        }
        return Ok(offset_ms);
    }
    let value = offset.expect("offset present");
    let offset_ms = value.as_i64().ok_or_else(|| {
        rejected(format!(
            "offset_ms must be an integer millisecond offset, got {value}"
        ))
    })?;
    if now.checked_add(offset_ms).is_none() {
        return Err(rejected(format!(
            "offset_ms {offset_ms} added to the host wall clock overflows i64"
        )));
    }
    Ok(offset_ms)
}

impl Module for TimeModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        _host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if profile != Profile::Real {
            return Err(rejected(format!(
                "profile {profile} is not implemented; use `real`"
            )));
        }
        if !config.is_empty() {
            return Err(rejected(format!(
                "system.time takes no config, got {}",
                config.to_json()
            )));
        }
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, _host: &mut ServiceHost) -> Result<()> {
        self.pending = None;
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, host: &mut ServiceHost, op: &str, args: &Value) -> Result<Value> {
        if !self.profile.is_attached() {
            return Err(rejected(format!(
                "module is off, so {op:?} was not applied; attach `{MODULE_ID}:real`"
            )));
        }
        match op {
            "status" => {
                ensure_empty_args("status", args)?;
                Ok(self.state_json())
            }
            "set_timezone" => {
                if let Some(pending) = &self.pending {
                    return Err(illegal_state(format!(
                        "a time control is already pending: {}",
                        pending.to_json()
                    )));
                }
                let tz = parse_timezone_args(args)?;
                self.pending = Some(PendingTime::Timezone(tz.clone()));
                host.push_guest_command(GuestCommand::SetTimezone {
                    process: 0,
                    tz: tz.clone(),
                });
                Ok(json!({
                    "pending": true,
                    "op": "set_timezone",
                    "tz": tz,
                    "timezone": self.timezone,
                    "offset_ms": self.offset_ms,
                }))
            }
            "set_time" => {
                if let Some(pending) = &self.pending {
                    return Err(illegal_state(format!(
                        "a time control is already pending: {}",
                        pending.to_json()
                    )));
                }
                let offset_ms = parse_time_args(args)?;
                self.pending = Some(PendingTime::Time { offset_ms });
                host.push_guest_command(GuestCommand::SetTime {
                    process: 0,
                    offset_ms,
                });
                Ok(json!({
                    "pending": true,
                    "op": "set_time",
                    "offset_ms": offset_ms,
                    "timezone": self.timezone,
                }))
            }
            COMMIT_TIME_OP => {
                let Some(pending) = self.pending.clone() else {
                    return Err(illegal_state("no pending time control to commit"));
                };
                let Some(settings) = host.settings() else {
                    return Err(illegal_state(
                        "the session has no settings state; cannot record auto_time settings",
                    ));
                };
                match pending {
                    PendingTime::Timezone(tz) => {
                        {
                            let mut settings = settings
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            settings.put(Namespace::Global, "auto_time_zone", "0");
                        }
                        let mut intent = IntentFacts::action(ACTION_TIMEZONE_CHANGED);
                        intent
                            .extras
                            .insert(EXTRA_TIME_ZONE.to_string(), Extra::String(tz.clone()));
                        let matched = host.broadcast_intent(&intent)?;
                        self.pending = None;
                        self.timezone = Some(tz.clone());
                        host.set_status_strip_timezone(Some(tz.clone()));
                        Ok(json!({
                            "timezone": tz,
                            "offset_ms": self.offset_ms,
                            "auto_time_zone": 0,
                            "broadcasts_dispatched": [ACTION_TIMEZONE_CHANGED],
                            "matched_receivers": matched,
                        }))
                    }
                    PendingTime::Time { offset_ms } => {
                        {
                            let mut settings = settings
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            settings.put(Namespace::Global, "auto_time", "0");
                        }
                        let intent = IntentFacts::action(ACTION_TIME_CHANGED);
                        let matched = host.broadcast_intent(&intent)?;
                        self.pending = None;
                        self.offset_ms = offset_ms;
                        host.guest_clock_offset_ms()
                            .store(offset_ms, std::sync::atomic::Ordering::Relaxed);
                        host.refresh_status_strip();
                        Ok(json!({
                            "timezone": self.timezone,
                            "offset_ms": offset_ms,
                            "auto_time": 0,
                            "broadcasts_dispatched": [ACTION_TIME_CHANGED],
                            "matched_receivers": matched,
                        }))
                    }
                }
            }
            ABORT_TIME_OP => {
                let aborted = self.pending.take().is_some();
                Ok(json!({
                    "aborted": aborted,
                    "timezone": self.timezone,
                    "offset_ms": self.offset_ms,
                }))
            }
            other => Err(rejected(format!(
                "unknown control op {other:?}; this module has status, set_timezone, set_time"
            ))),
        }
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile.is_attached() {
            report.reason = Some(
                "guest time zone and CLOCK_REALTIME offset, applied to the primary Guest App Process only (secondary processes keep the Host clock and zone); RTC alarms and location fix times follow the offset; monotonic clocks are unchanged"
                    .to_string(),
            );
            report.details = Some(json!({
                "timezone": self.timezone,
                "offset_ms": self.offset_ms,
                "pending": self.pending.as_ref().map(PendingTime::to_json),
            }));
        }
        report
    }
}
