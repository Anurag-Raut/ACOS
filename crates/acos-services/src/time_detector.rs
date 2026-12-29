//! `ITimeDetectorService` and the shell state behind `cmd time_detector` and
//! `cmd device_config`.
//!
//! The CTS `SystemClockNetworkTimeTest` sets the network time the platform
//! exposes through `SystemClock.currentNetworkTimeMillis()`. On Android 14 that
//! call reads `ITimeDetectorService.latestNetworkTime()` (transaction code 11),
//! which returns a `UnixEpochTime` parcelable or throws a `ParcelableException`
//! caused by `java.time.DateTimeException` when no network time is held.
//!
//! The service is a raw node because the reply is a typed `Parcelable` and an
//! `EX_PARCELABLE` exception, neither of which the generic `Value` codec can
//! express.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::error::{Result, ServiceError};
use crate::host::{CallResult, ServiceObject};
use crate::value::Value;

/// `ServiceManager` name of the time detector.
pub const SERVICE_NAME: &str = "time_detector";
/// AIDL descriptor of `ITimeDetectorService`.
pub const DESCRIPTOR: &str = "android.app.timedetector.ITimeDetectorService";

/// The network time pair the detector holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkTime {
    /// Guest `elapsedRealtime` milliseconds at which the value was recorded.
    pub elapsed_realtime_ms: i64,
    /// Unix epoch time in milliseconds.
    pub unix_epoch_time_ms: i64,
    /// Reported uncertainty in milliseconds.
    pub uncertainty_ms: i32,
}

/// Per-session time detector state.
#[derive(Debug, Clone, Default)]
pub struct TimeDetectorState {
    /// The current system-clock network time, if one was set.
    pub latest_network_time: Option<NetworkTime>,
    /// Auto time detection flag (`cmd time_detector is_auto_detection_enabled`).
    pub auto_detection_enabled: bool,
    /// Last `set_time_state_for_tests` pair, if one was set.
    pub time_state: Option<(i64, i64, bool)>,
}

impl TimeDetectorState {
    /// Empty detector state: no network time until a test injects one.
    #[must_use]
    pub fn new() -> Self {
        Self {
            latest_network_time: None,
            auto_detection_enabled: true,
            time_state: None,
        }
    }

    pub fn clear_network_time(&mut self) {
        self.latest_network_time = None;
    }

    pub fn set_network_time(&mut self, value: NetworkTime) {
        self.latest_network_time = Some(value);
    }

    /// Format `cmd time_detector get_network_time` output.
    #[must_use]
    pub fn network_time_text(&self) -> String {
        let Some(time) = self.latest_network_time else {
            return "null".to_string();
        };
        format!(
            "NetworkTimeSuggestion{{mUnixEpochTime=UnixEpochTime{{mElapsedRealtimeMillis={}, mUnixEpochTimeMillis={}}}, mUncertaintyMillis={}, mDebugInfo=[test]}}",
            time.elapsed_realtime_ms, time.unix_epoch_time_ms, time.uncertainty_ms
        )
    }
}

/// `cmd device_config` state: namespace entries and the test sync mode.
#[derive(Debug, Clone)]
pub struct DeviceConfigState {
    /// Test sync mode (`none`, `until_reboot`, `persistent`).
    pub sync_disabled: String,
    /// Namespace -> key -> value.
    pub namespaces: BTreeMap<String, BTreeMap<String, String>>,
}

impl Default for DeviceConfigState {
    fn default() -> Self {
        Self {
            sync_disabled: "none".to_string(),
            namespaces: BTreeMap::new(),
        }
    }
}

impl DeviceConfigState {
    #[must_use]
    pub fn list(&self, namespace: &str) -> String {
        self.namespaces
            .get(namespace)
            .map(|entries| {
                entries
                    .iter()
                    .map(|(key, value)| format!("{key}={value}\n"))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn put(&mut self, namespace: &str, key: &str, value: &str) {
        self.namespaces
            .entry(namespace.to_string())
            .or_default()
            .insert(key.to_string(), value.to_string());
    }

    pub fn delete(&mut self, namespace: &str, key: &str) {
        if let Some(entries) = self.namespaces.get_mut(namespace) {
            entries.remove(key);
        }
    }
}

/// The raw `ITimeDetectorService` node.
pub struct TimeDetectorService {
    state: Arc<Mutex<TimeDetectorState>>,
}

impl TimeDetectorService {
    #[must_use]
    pub fn new(state: Arc<Mutex<TimeDetectorState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for TimeDetectorService {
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
        _data: &mut acos_parcel::Parcel,
        reply: &mut acos_parcel::Parcel,
    ) -> Result<bool> {
        if interface != DESCRIPTOR {
            return Ok(false);
        }
        match code {
            // UnixEpochTime latestNetworkTime()
            11 => {
                let time = self
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .latest_network_time;
                match time {
                    Some(time) => {
                        crate::exception::write_no_exception(reply);
                        reply.write_int32(1);
                        reply.write_int64(time.elapsed_realtime_ms);
                        reply.write_int64(time.unix_epoch_time_ms);
                    }
                    None => {
                        crate::exception::write_parcelable_exception(
                            reply,
                            "java.time.DateTimeException",
                            "Missing network time fix",
                        )?;
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acos_parcel::Parcel;

    #[test]
    fn latest_network_time_returns_the_stored_pair() {
        let state = Arc::new(Mutex::new(TimeDetectorState::new()));
        state
            .lock()
            .unwrap()
            .set_network_time(NetworkTime {
                elapsed_realtime_ms: 12345,
                unix_epoch_time_ms: 1910908800000,
                uncertainty_ms: 100,
            });
        let mut service = TimeDetectorService::new(Arc::clone(&state));
        let mut reply = Parcel::new();
        assert!(service
            .raw_transact(DESCRIPTOR, 11, &mut Parcel::new(), &mut reply)
            .unwrap());
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int64().unwrap(), 12345);
        assert_eq!(reply.read_int64().unwrap(), 1910908800000);
    }

    #[test]
    fn missing_network_time_writes_parcelable_datetime_exception() {
        let state = Arc::new(Mutex::new(TimeDetectorState::new()));
        let mut service = TimeDetectorService::new(state);
        let mut reply = Parcel::new();
        assert!(service
            .raw_transact(DESCRIPTOR, 11, &mut Parcel::new(), &mut reply)
            .unwrap());
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().unwrap(), crate::exception::EX_PARCELABLE);
        assert_eq!(
            reply.read_string16().unwrap().as_deref(),
            Some("java.time.DateTimeException: Missing network time fix")
        );
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert!(reply.read_int32().unwrap() > 0);
        assert_eq!(
            reply.read_string16().unwrap().as_deref(),
            Some("android.os.ParcelableException")
        );
        assert_eq!(
            reply.read_string16().unwrap().as_deref(),
            Some("java.time.DateTimeException")
        );
        assert_eq!(
            reply.read_string16().unwrap().as_deref(),
            Some("Missing network time fix")
        );
    }

    #[test]
    fn device_config_list_put_delete_and_sync_mode() {
        let mut state = DeviceConfigState::default();
        assert_eq!(state.sync_disabled, "none");
        state.put("system_time", "lower_bound", "42");
        assert_eq!(state.list("system_time"), "lower_bound=42\n");
        state.delete("system_time", "lower_bound");
        assert_eq!(state.list("system_time"), "");
    }
}
