//! The Settings content provider (`IContentProvider.call`) and the generation
//! counter.
//!
//! `Settings$NameValueCache` talks to the provider through the hand-written
//! `ContentProviderProxy`, which is why the 5 launch / 4 interaction
//! `IContentProvider.call` transactions are missing from the `$Stub$Proxy`
//! attribution (service-layer REPORT §3.7). The provider hands back a
//! `ParcelFileDescriptor`-backed `MemoryIntArray` generation counter, so the
//! boundary is modelled explicitly: [`GenerationBacking`] is the fd the later
//! native layer provides, and [`MemfdGeneration`] is the pure-Rust fallback
//! (a real `memfd`) that unit tests use.
//!
//! Seeded from `research/ambient-state/settings_keys.tsv`.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_parcel::{BinderId, Parcel, ParcelFd};

use crate::cursor::{CursorResult, Field, QueryRequest};
use crate::error::{Result, ServiceError};
use crate::host::{CallResult, PendingDelivery, ServiceObject};
use crate::value::{Bundle, DynamicValue, Parcelable, RawFdValue, Value};

thread_local! {
    /// The binder the `settings` `IContentProvider` was registered under.
    ///
    /// `raydo-services` cannot see the VM, and `raydo-runtime::ams_java` cannot
    /// see `ServiceHost`; recording the binder here lets the `getContentProvider`
    /// reply carry the real `IContentProvider` instead of `null`.
    static SETTINGS_PROVIDER_BINDER: Cell<u64> = const { Cell::new(0) };
}

/// Record the `settings` provider binder at host install time.
pub fn set_settings_provider_binder(binder: u64) {
    SETTINGS_PROVIDER_BINDER.with(|slot| slot.set(binder));
}

/// The `settings` provider binder recorded by [`set_settings_provider_binder`].
#[must_use]
pub fn settings_provider_binder() -> u64 {
    SETTINGS_PROVIDER_BINDER.with(Cell::get)
}

/// A settings namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Namespace {
    /// `Settings.Global`.
    Global,
    /// `Settings.Secure`.
    Secure,
    /// `Settings.System`.
    System,
}

/// The verb of a `SettingsProvider.call` method name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderVerb {
    Get,
    Put,
    Delete,
}

impl Namespace {
    /// Parse a provider method (`GET_global`, `PUT_secure`, ...).
    #[must_use]
    pub fn from_method(method: &str) -> Option<(ProviderVerb, Self)> {
        let (verb, rest) = method.split_once('_')?;
        let ns = match rest {
            "global" => Self::Global,
            "secure" => Self::Secure,
            "system" => Self::System,
            _ => return None,
        };
        match verb {
            "GET" => Some((ProviderVerb::Get, ns)),
            "PUT" => Some((ProviderVerb::Put, ns)),
            "DELETE" => Some((ProviderVerb::Delete, ns)),
            _ => None,
        }
    }

    /// Stable index for the generation array.
    #[must_use]
    pub fn index(self) -> usize {
        match self {
            Self::Global => 0,
            Self::Secure => 1,
            Self::System => 2,
        }
    }

    /// Wire name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Secure => "secure",
            Self::System => "system",
        }
    }
}

/// The fd-backed `MemoryIntArray` boundary.
pub trait GenerationBacking: Send {
    /// Current generation for `namespace`.
    fn generation(&self, namespace: Namespace) -> i32;
    /// Bump and return the new generation.
    fn bump(&mut self, namespace: Namespace) -> i32;
    /// The file descriptor the native layer reads (the `MemoryIntArray`).
    fn file_descriptor(&self) -> Option<ParcelFd>;
}

/// A pure in-memory counter (used when `memfd_create` is unavailable).
#[derive(Debug, Default)]
pub struct InMemoryGeneration {
    counters: [i32; 3],
}

impl InMemoryGeneration {
    /// New zeroed counters.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl GenerationBacking for InMemoryGeneration {
    fn generation(&self, namespace: Namespace) -> i32 {
        self.counters[namespace.index()]
    }

    fn bump(&mut self, namespace: Namespace) -> i32 {
        let slot = &mut self.counters[namespace.index()];
        *slot = slot.wrapping_add(1);
        *slot
    }

    fn file_descriptor(&self) -> Option<ParcelFd> {
        None
    }
}

/// A `memfd`-backed counter (the Raydo default).
#[derive(Debug)]
pub struct MemfdGeneration {
    counters: [i32; 3],
    fd: Option<ParcelFd>,
}

impl MemfdGeneration {
    /// Create a 12-byte memfd-backed counter.
    ///
    /// The memfd is sized immediately: the client's `MemoryIntArray.size()`
    /// calls `nativeSize`, which reports the backing file length, and it reads
    /// the array before the first `PUT` (which is what would otherwise extend
    /// the file via [`Self::sync`]). An unsized memfd reports length 0 and the
    /// first `MemoryIntArray.get(0)` throws `IndexOutOfBoundsException`.
    #[must_use]
    pub fn new() -> Self {
        let state = Self {
            counters: [0; 3],
            fd: ParcelFd::memfd("raydo-settings-generation").ok(),
        };
        state.sync();
        state
    }

    fn sync(&self) {
        let Some(fd) = self.fd.as_ref() else {
            return;
        };
        let mut bytes = [0u8; 12];
        for (i, counter) in self.counters.iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&counter.to_le_bytes());
        }
        // The fd is owned by `ParcelFd`; write through a borrowed `File`.
        let Ok(owned) = fd.as_fd().try_clone_to_owned() else {
            return;
        };
        let mut file = std::fs::File::from(owned);
        use std::io::{Seek, SeekFrom, Write};
        let _ = file.seek(SeekFrom::Start(0));
        let _ = file.write_all(&bytes);
    }
}

impl Default for MemfdGeneration {
    fn default() -> Self {
        Self::new()
    }
}

impl GenerationBacking for MemfdGeneration {
    fn generation(&self, namespace: Namespace) -> i32 {
        self.counters[namespace.index()]
    }

    fn bump(&mut self, namespace: Namespace) -> i32 {
        let slot = &mut self.counters[namespace.index()];
        *slot = slot.wrapping_add(1);
        let value = *slot;
        self.sync();
        value
    }

    fn file_descriptor(&self) -> Option<ParcelFd> {
        self.fd.as_ref().and_then(|fd| fd.try_clone().ok())
    }
}

/// The seeded `Settings` / `DeviceConfig` tables.
///
/// The values are the stock API-34 emulator's (the reference ART image) and are
/// only defaults: a harness overrides any of them with [`SettingsState::seed`] /
/// [`SettingsState::seed_config`], and the runtime can pass a whole map through
/// [`SettingsState::with_defaults`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsDefaults {
    /// `Settings.Global` rows.
    pub global: BTreeMap<String, String>,
    /// `Settings.Secure` rows.
    pub secure: BTreeMap<String, String>,
    /// `Settings.System` rows.
    pub system: BTreeMap<String, String>,
    /// `DeviceConfig` rows, composite `namespace/name`.
    pub config: BTreeMap<String, String>,
}

impl SettingsDefaults {
    /// A stock Android 14 (API-34) emulator image.
    ///
    /// Values an `adb shell settings` / `adb shell device_config` session would
    /// show on a freshly booted emulator, including the `ime/` DeviceConfig
    /// namespace `Settings$Config.getStrings` reads while the IME initialises
    /// (the path `hello-views`'s `EditText` blocked on, P2a §4).
    #[must_use]
    pub fn api34() -> Self {
        let mut defaults = Self::default();
        for (key, value) in [
            // Provisioned, debuggable emulator.
            ("device_provisioned", "1"),
            ("adb_enabled", "1"),
            ("development_settings_enabled", "1"),
            ("airplane_mode_on", "0"),
            ("auto_time", "1"),
            ("auto_time_zone", "1"),
            ("wifi_on", "1"),
            ("bluetooth_on", "0"),
            ("stay_on_while_plugged_in", "0"),
            ("package_verifier_enable", "1"),
            ("boot_count", "0"),
        ] {
            defaults.global.insert(key.into(), value.into());
        }
        for (key, value) in [
            ("android_id", "raydo0000000000ff"),
            ("user_setup_complete", "1"),
            ("install_non_market_apps", "0"),
            ("mock_location", "0"),
            ("accessibility_enabled", "0"),
            ("touch_exploration_enabled", "0"),
            ("bluetooth_name", "Raydo"),
            ("bluetooth_address", "02:00:00:00:00:00"),
            (
                "default_input_method",
                "com.android.inputmethod.latin/.LatinIME",
            ),
            (
                "enabled_input_methods",
                "com.android.inputmethod.latin/.LatinIME",
            ),
            ("show_ime_with_hard_keyboard", "0"),
            ("selected_input_method_subtype", "-1"),
        ] {
            defaults.secure.insert(key.into(), value.into());
        }
        for (key, value) in [
            ("screen_brightness", "102"),
            ("screen_brightness_mode", "1"),
            ("screen_off_timeout", "60000"),
            ("sound_effects_enabled", "0"),
            ("vibrate_when_ringing", "1"),
            ("haptic_feedback_enabled", "1"),
            ("font_scale", "1.0"),
            ("accelerometer_rotation", "1"),
            ("user_rotation", "0"),
            ("time_12_24", "12"),
            ("date_format", ""),
            ("text_show_password", "0"),
        ] {
            defaults.system.insert(key.into(), value.into());
        }
        // `DeviceConfig` as a stock emulator has it: the IME namespace exists
        // (the framework asks for it), the textclassifier one does not.
        for (key, value) in [
            (
                "ime/enabled_input_methods",
                "com.android.inputmethod.latin/.LatinIME",
            ),
            (
                "ime/default_input_method",
                "com.android.inputmethod.latin/.LatinIME",
            ),
            ("ime/show_ime_with_hard_keyboard", "false"),
        ] {
            defaults.config.insert(key.into(), value.into());
        }
        defaults
    }

    /// Merge `other` over `self` (harness overrides).
    pub fn override_with(&mut self, other: &SettingsDefaults) {
        self.global.extend(other.global.clone());
        self.secure.extend(other.secure.clone());
        self.system.extend(other.system.clone());
        self.config.extend(other.config.clone());
    }
}

/// The Settings provider state.
pub struct SettingsState {
    /// `Settings.Global`.
    pub global: BTreeMap<String, String>,
    /// `Settings.Secure`.
    pub secure: BTreeMap<String, String>,
    /// `Settings.System`.
    pub system: BTreeMap<String, String>,
    /// `Settings.Config` (DeviceConfig): composite `namespace/name` -> value.
    ///
    /// The reference API-34 emulator has no DeviceConfig entries set, so this
    /// is empty; `LIST_config` must still answer with a well-formed empty
    /// `HashMap` (`DeviceConfig.getProperties` reads the reply through
    /// `Bundle.getSerializable`).
    pub config: BTreeMap<String, String>,
    /// `Settings.Config` sync-disabled mode (`0` none, `1` persistent,
    /// `2` until reboot).
    pub sync_disabled_mode: i32,
    /// The generation counter backing.
    pub generation: Box<dyn GenerationBacking>,
    /// The namespaces whose generation fd has already been handed out.
    pub generation_sent: [bool; 3],
    /// Registered `IContentObserver` registrations.
    pub observers: Vec<ContentObserverEntry>,
    /// Content-change log `(namespace, key)` for evidence.
    pub changes: Vec<(Namespace, String)>,
    pending_notifications: Vec<(Namespace, String)>,
    core_settings_dirty: bool,
}

/// One `IContentObserver` registration from `registerContentObserver`.
#[derive(Debug, Clone)]
pub struct ContentObserverEntry {
    pub uri: String,
    pub descendants: bool,
    pub binder: u64,
    pub user_handle: i32,
}

fn is_core_setting(namespace: Namespace, key: &str) -> bool {
    match namespace {
        Namespace::Secure => matches!(
            key,
            "long_press_timeout"
                | "multi_press_timeout"
                | "key_repeat_timeout_ms"
                | "key_repeat_delay_ms"
        ),
        Namespace::System => key == "time_12_24",
        Namespace::Global => matches!(
            key,
            "debug_view_attributes"
                | "debug_view_attributes_application_package"
                | "angle_debug_package"
                | "angle_gl_driver_all_angle"
                | "angle_gl_driver_selection_pkgs"
                | "angle_gl_driver_selection_values"
                | "angle_egl_features"
                | "show_angle_in_use_dialog_box"
                | "enable_gpu_debug_layers"
                | "gpu_debug_app"
                | "gpu_debug_layers"
                | "gpu_debug_layers_gles"
                | "gpu_debug_layer_app"
                | "updatable_driver_all_apps"
                | "updatable_driver_production_opt_in_apps"
                | "updatable_driver_prerelease_opt_in_apps"
                | "updatable_driver_production_opt_out_apps"
                | "updatable_driver_production_denylist"
                | "updatable_driver_production_allowlist"
                | "updatable_driver_production_denylists"
                | "updatable_driver_sphal_libraries"
        ),
    }
}

/// Encode `IContentObserver.onChangeEtc` deliveries for every observer that
/// watches one of `uris`.
pub fn observer_deliveries(
    state: &SettingsState,
    uris: &[String],
    caller_observer: Option<u64>,
    self_notify: bool,
    flags: i32,
    user: i32,
) -> Vec<PendingDelivery> {
    let mut deliveries = Vec::new();
    if uris.is_empty() {
        return deliveries;
    }
    for entry in &state.observers {
        let self_change = caller_observer.is_some_and(|caller| caller == entry.binder);
        if self_change && !self_notify {
            continue;
        }
        if user != -1 && entry.user_handle != -1 && entry.user_handle != -2 && user != entry.user_handle {
            continue;
        }
        let matched: Vec<&String> = uris
            .iter()
            .filter(|uri| content_uri_matches(&entry.uri, entry.descendants, uri, flags))
            .collect();
        if matched.is_empty() || entry.binder == 0 {
            continue;
        }
        let mut data = Parcel::new();
        if data
            .write_interface_token("android.database.IContentObserver")
            .is_err()
        {
            continue;
        }
        let _ = data.write_int32(i32::from(self_change));
        let _ = data.write_int32(i32::try_from(matched.len()).unwrap_or(0));
        let mut encoded = true;
        for uri in matched {
            let value = Parcelable::ordered(
                "android.net.Uri",
                vec![Value::Int(1), Value::Str8(Some(uri.clone()))],
            );
            data.write_int32(1);
            if crate::parcelable::write_payload(&mut data, &value).is_err() {
                encoded = false;
                break;
            }
        }
        if !encoded {
            continue;
        }
        let _ = data.write_int32(flags);
        let _ = data.write_int32(user);
        deliveries.push(PendingDelivery {
            target: BinderId(entry.binder),
            interface: "android.database.IContentObserver".to_string(),
            code: 2,
            method: "onChangeEtc".to_string(),
            data,
        });
    }
    deliveries
}

fn parse_content_uri_segments(uri: &str) -> Option<(&str, &str, Vec<&str>)> {
    let base = uri.split(['?', '#']).next().unwrap_or(uri);
    let (scheme, rest) = base.split_once("://")?;
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, path),
        None => (rest, ""),
    };
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    Some((scheme, authority, segments))
}

fn content_uri_matches(registered: &str, descendants: bool, changed: &str, flags: i32) -> bool {
    const NOTIFY_SKIP_NOTIFY_FOR_DESCENDANTS: i32 = 1 << 1;
    let Some((r_scheme, r_auth, r_segs)) = parse_content_uri_segments(registered) else {
        return registered == changed;
    };
    let Some((c_scheme, c_auth, c_segs)) = parse_content_uri_segments(changed) else {
        return false;
    };
    if r_scheme != c_scheme || r_auth != c_auth {
        return false;
    }
    if c_segs.len() == r_segs.len() {
        return c_segs == r_segs;
    }
    if c_segs.len() < r_segs.len() {
        return r_segs.starts_with(&c_segs)
            && (flags & NOTIFY_SKIP_NOTIFY_FOR_DESCENDANTS) == 0;
    }
    descendants && c_segs.starts_with(&r_segs)
}

impl SettingsState {
    /// The API-34 device defaults (a stock emulator image).
    #[must_use]
    pub fn new() -> Self {
        Self::with_defaults(SettingsDefaults::api34())
    }

    /// A state seeded from `defaults` (the configurable map the harness can
    /// point at a different device or test).
    #[must_use]
    pub fn with_defaults(defaults: SettingsDefaults) -> Self {
        let mut state = Self {
            global: defaults.global,
            secure: defaults.secure,
            system: defaults.system,
            config: defaults.config,
            sync_disabled_mode: 0,
            generation: Box::new(MemfdGeneration::new()),
            generation_sent: [false; 3],
            observers: Vec::new(),
            changes: Vec::new(),
            pending_notifications: Vec::new(),
            core_settings_dirty: false,
        };
        // `settings_keys.tsv` (captured from the reference ART run) records the
        // four `System.*` text-keyboard preferences as set to `1`; the
        // `Global.*` keys the launch reads (`force_resizable_activities`,
        // `render_shadows_in_compositor`, `show_angle_in_use_dialog_box`) are
        // unset on the reference, so they stay absent and `Settings.getInt`
        // falls back to the caller's default exactly as on device.
        for (key, value) in [
            ("auto_caps", "1"),
            ("auto_punctuate", "1"),
            ("auto_replace", "1"),
            ("show_password", "1"),
        ] {
            state
                .system
                .entry(key.to_string())
                .or_insert_with(|| value.to_string());
        }
        state
    }

    /// Override one seeded value without recording a change (harness setup).
    pub fn seed(&mut self, namespace: Namespace, key: &str, value: &str) {
        self.map_mut(namespace)
            .insert(key.to_string(), value.to_string());
    }

    /// Override one DeviceConfig value (`namespace/name`).
    pub fn seed_config(&mut self, composite_name: &str, value: &str) {
        self.config
            .insert(composite_name.to_string(), value.to_string());
    }

    /// A state with an injected generation backing (the native boundary).
    #[must_use]
    pub fn with_generation(generation: Box<dyn GenerationBacking>) -> Self {
        let mut state = Self::new();
        state.generation = generation;
        state
    }
    /// The map for a namespace.
    #[must_use]
    pub fn map(&self, namespace: Namespace) -> &BTreeMap<String, String> {
        match namespace {
            Namespace::Global => &self.global,
            Namespace::Secure => &self.secure,
            Namespace::System => &self.system,
        }
    }

    fn map_mut(&mut self, namespace: Namespace) -> &mut BTreeMap<String, String> {
        match namespace {
            Namespace::Global => &mut self.global,
            Namespace::Secure => &mut self.secure,
            Namespace::System => &mut self.system,
        }
    }

    /// `GET_*`: the value, or `None` when unset.
    #[must_use]
    pub fn get(&self, namespace: Namespace, key: &str) -> Option<String> {
        self.map(namespace).get(key).cloned()
    }

    /// `PUT_*`: set the value and bump the generation.
    pub fn put(&mut self, namespace: Namespace, key: &str, value: &str) -> i32 {
        self.map_mut(namespace)
            .insert(key.to_string(), value.to_string());
        self.changes.push((namespace, key.to_string()));
        self.pending_notifications.push((namespace, key.to_string()));
        self.core_settings_dirty |= is_core_setting(namespace, key);
        self.generation.bump(namespace)
    }

    /// `DELETE_*`: remove the row when present, bump the generation and
    /// notify observers.
    pub fn delete(&mut self, namespace: Namespace, key: &str) -> bool {
        let removed = self.map_mut(namespace).remove(key).is_some();
        if !removed {
            return false;
        }
        self.changes.push((namespace, key.to_string()));
        self.pending_notifications.push((namespace, key.to_string()));
        self.core_settings_dirty |= is_core_setting(namespace, key);
        self.generation.bump(namespace);
        true
    }

    /// Take the settings rows changed since the last drain.
    pub fn take_pending_notifications(&mut self) -> Vec<(Namespace, String)> {
        std::mem::take(&mut self.pending_notifications)
    }

    /// Take whether a `CoreSettingsObserver` key changed since the last drain.
    pub fn take_core_settings_dirty(&mut self) -> bool {
        std::mem::take(&mut self.core_settings_dirty)
    }

    /// Current generation for a namespace.
    #[must_use]
    pub fn generation(&self, namespace: Namespace) -> i32 {
        self.generation.generation(namespace)
    }

    /// Handle `IContentProvider.call`.
    pub fn call(&mut self, method: &str, arg: &str, extras: Option<&Bundle>) -> Result<Bundle> {
        if method == "LIST_config" {
            return self.list_config(extras);
        }
        if method == "GET_config" {
            return self.get_config(arg);
        }
        if method == "PUT_config" {
            let value = extras
                .and_then(|b| b.get("value"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !arg.is_empty() {
                self.config.insert(arg.to_string(), value);
            }
            return Ok(Bundle::new());
        }
        if method == "DELETE_config" {
            if arg.is_empty() {
                self.config.clear();
            } else {
                self.config.remove(arg);
            }
            return Ok(Bundle::new());
        }
        if method == "RESET_config" {
            let prefix = extras
                .and_then(|b| b.get("_prefix"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            self.config.retain(|key, _| !key.starts_with(prefix));
            return Ok(Bundle::new());
        }
        if method == "SET_ALL_config" {
            let prefix = extras
                .and_then(|b| b.get("_prefix"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            self.config.retain(|key, _| !key.starts_with(prefix));
            if let Some(Value::Map(Some(entries))) = extras.and_then(|b| b.get("_flags")) {
                for (key, value) in entries {
                    let DynamicValue::String(Some(key)) = key else { continue };
                    let DynamicValue::String(Some(value)) = value else { continue };
                    self.config.insert(key.clone(), value.clone());
                }
            }
            let mut bundle = Bundle::new();
            bundle.put("config_set_all_return", Value::Int(1));
            return Ok(bundle);
        }
        if method == "SET_SYNC_DISABLED_MODE_config" {
            self.sync_disabled_mode = extras
                .and_then(|b| b.get("_disabled_mode"))
                .and_then(Value::as_int)
                .unwrap_or(0);
            return Ok(Bundle::new());
        }
        if method == "GET_SYNC_DISABLED_MODE_config" {
            let mut bundle = Bundle::new();
            bundle.put(
                "config_get_sync_disabled_mode_return",
                Value::Int(self.sync_disabled_mode),
            );
            return Ok(bundle);
        }
        let Some((verb, namespace)) = Namespace::from_method(method) else {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: "android.content.IContentProvider".into(),
                code: 0,
                method: method.to_string(),
            });
        };
        let mut bundle = Bundle::new();
        if verb == ProviderVerb::Put {
            match extras.and_then(|b| b.get("value")) {
                Some(Value::Str(Some(value))) | Some(Value::Str8(Some(value))) => {
                    self.put(namespace, arg, value);
                }
                Some(Value::Str(None)) | Some(Value::Str8(None)) | None => {
                    self.delete(namespace, arg);
                }
                Some(_) => {
                    self.put(namespace, arg, "");
                }
            }
            bundle.put("value", Value::Skipped);
        } else if verb == ProviderVerb::Delete {
            self.delete(namespace, arg);
            bundle.put("value", Value::Skipped);
        } else {
            match self.get(namespace, arg) {
                Some(value) => bundle.put("value", Value::Str(Some(value))),
                None => bundle.put("value", Value::Skipped),
            }
            // The generation counter is observable as a plain int (test /
            // evidence) and, on the first read per namespace, as the real
            // fd-backed `MemoryIntArray` `Settings$GenerationTracker` uses.
            bundle.put(
                "generation_int",
                Value::Int(self.generation.generation(namespace)),
            );
            if !self.generation_sent[namespace.index()] {
                if let Some(fd) = self.generation.file_descriptor() {
                    let pfd = Parcelable::ordered(
                        "android.os.ParcelFileDescriptor",
                        vec![Value::Int(0), Value::RawFd(Some(RawFdValue(fd)))],
                    );
                    bundle.put(
                        "generation",
                        Value::Parcelable(Parcelable::ordered(
                            "android.util.MemoryIntArray",
                            vec![Value::NamedParcelable(pfd)],
                        )),
                    );
                    self.generation_sent[namespace.index()] = true;
                }
            }
        }
        Ok(bundle)
    }

    /// `Settings$Config.CALL_METHOD_LIST_CONFIG`.
    ///
    /// The client (`Settings$NameValueCache.getStringsForPrefix`) sends the
    /// namespace prefix in the `_prefix` extra and expects a `Bundle` whose
    /// `value` key is a `HashMap<String, String>` of composite
    /// (`namespace/name`) keys. `DeviceConfig.getProperties` turns that into a
    /// `Properties`; an empty map is the honest answer when no DeviceConfig
    /// entry is set (the reference image has none).
    fn list_config(&self, extras: Option<&Bundle>) -> Result<Bundle> {
        let prefix = extras
            .and_then(|b| b.get("_prefix"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let entries: Vec<(DynamicValue, DynamicValue)> = self
            .config
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, v)| {
                (
                    DynamicValue::String(Some(k.clone())),
                    DynamicValue::String(Some(v.clone())),
                )
            })
            .collect();
        let mut bundle = Bundle::new();
        bundle.put("value", Value::Map(Some(entries)));
        Ok(bundle)
    }

    /// `Settings$Config.CALL_METHOD_GET_CONFIG`.
    fn get_config(&self, composite_name: &str) -> Result<Bundle> {
        let mut bundle = Bundle::new();
        match self.config.get(composite_name) {
            Some(value) => bundle.put("value", Value::Str(Some(value.clone()))),
            None => bundle.put("value", Value::Skipped),
        }
        Ok(bundle)
    }

    /// `IContentProvider.query` for the `settings` authority.
    ///
    /// Supported URIs and arguments are the ones the framework itself sends:
    /// `content://settings/<system|secure|global>` with `projection` (`_id`,
    /// `name`, `value`; `null` means all three), the SQL selection `name=?`
    /// (+ one argument) or none, and the `content://settings/config` table with
    /// `name=?` in composite `namespace/name` form. Anything else is a
    /// structured [`ServiceError::UnsupportedAndroidApi`], never an empty
    /// cursor that would read like "the key does not exist".
    pub fn query(
        &self,
        uri: &str,
        projection: Option<&[String]>,
        query_args: Option<&Bundle>,
    ) -> Result<CursorResult> {
        let table = uri
            .strip_prefix("content://settings/")
            .ok_or_else(|| invalid_uri(uri))?;
        let (table, key_from_path) = match table.split_once('/') {
            Some((table, item)) => (table, Some(item.to_string())),
            None => (table, None),
        };

        let columns = projection_columns(projection)?;
        let selection = selection_key(query_args)?;
        if key_from_path.is_some() && selection.is_some() {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: "android.content.IContentProvider".into(),
                code: 1,
                method: "query(item uri with a name= ? selection)".into(),
            });
        }
        let wanted = key_from_path.or(selection);

        let rows: Vec<(&str, &str)> = match table {
            "system" | "secure" | "global" => {
                let namespace = Namespace::from_method(&format!("GET_{table}"))
                    .map(|(_, ns)| ns)
                    .ok_or_else(|| invalid_uri(uri))?;
                self.map(namespace)
                    .iter()
                    .filter(|(name, _)| wanted.as_ref().is_none_or(|key| key == *name))
                    .map(|(name, value)| (name.as_str(), value.as_str()))
                    .collect()
            }
            "config" => self
                .config
                .iter()
                .filter(|(name, _)| wanted.as_ref().is_none_or(|key| key == *name))
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect(),
            other => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: "android.content.IContentProvider".into(),
                    code: 1,
                    method: format!("query(table {other})"),
                })
            }
        };

        let width = columns.len();
        let mut out_rows = Vec::with_capacity(rows.len());
        for (index, (name, value)) in rows.iter().enumerate() {
            let mut row = Vec::with_capacity(width);
            for column in &columns {
                row.push(match column.as_str() {
                    "_id" => Field::Long(i64::try_from(index + 1).unwrap_or(i64::MAX)),
                    "name" => Field::text(*name),
                    "value" => Field::text(*value),
                    _ => unreachable!("projection validated above"),
                });
            }
            out_rows.push(row);
        }
        Ok(CursorResult::new(columns, out_rows))
    }
}

/// `content://settings/<table>` with no table is not a query the provider
/// serves; say exactly that instead of returning an empty cursor.
fn invalid_uri(uri: &str) -> ServiceError {
    ServiceError::BadRequest {
        interface: "android.content.IContentProvider".into(),
        method: "query".into(),
        detail: format!("not a settings content uri: {uri}"),
    }
}

/// The columns of a settings row (`Settings.NameValueTable`: `_id`, `name`,
/// `value`). `null` or an empty projection means all of them, exactly like
/// `SQLiteQueryBuilder` + `ContentProvider.query`.
fn projection_columns(projection: Option<&[String]>) -> Result<Vec<String>> {
    let all = ["_id", "name", "value"];
    let Some(projection) = projection.filter(|p| !p.is_empty()) else {
        return Ok(all.iter().map(|c| (*c).to_string()).collect());
    };
    let mut columns = Vec::with_capacity(projection.len());
    for column in projection {
        if !all.contains(&column.as_str()) {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: "android.content.IContentProvider".into(),
                code: 1,
                method: format!("query(projection column {column})"),
            });
        }
        columns.push(column.clone());
    }
    Ok(columns)
}

/// `ContentResolver.createSqlQueryBundle("name=?", [key], null)` → the key.
///
/// The framework's `Settings$NameValueCache` uses exactly this selection for a
/// single-row read; anything richer is a structured
/// [`ServiceError::UnsupportedAndroidApi`] rather than a silently ignored
/// filter (which would read as "the key does not exist").
fn selection_key(query_args: Option<&Bundle>) -> Result<Option<String>> {
    const SELECTION: &str = "android:query-arg-sql-selection";
    const SELECTION_ARGS: &str = "android:query-arg-sql-selection-args";
    let Some(query_args) = query_args else {
        return Ok(None);
    };
    let selection = query_args.get(SELECTION).and_then(Value::as_str);
    let Some(selection) = selection else {
        // No SQL selection: the caller wants every row of the table.
        if query_args.get(SELECTION_ARGS).is_some() {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: "android.content.IContentProvider".into(),
                code: 1,
                method: "query(selection args without a selection)".into(),
            });
        }
        return Ok(None);
    };
    let normalised: String = selection.chars().filter(|c| !c.is_whitespace()).collect();
    if normalised != "name=?" {
        return Err(ServiceError::UnsupportedAndroidApi {
            interface: "android.content.IContentProvider".into(),
            code: 1,
            method: format!("query(selection {selection:?})"),
        });
    }
    let args = match query_args.get(SELECTION_ARGS) {
        Some(Value::StringArray(Some(args))) => args,
        _ => {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: "android.content.IContentProvider".into(),
                code: 1,
                method: "query(name=? without selection args)".into(),
            })
        }
    };
    match args.as_slice() {
        [Some(key)] => Ok(Some(key.clone())),
        other => Err(ServiceError::UnsupportedAndroidApi {
            interface: "android.content.IContentProvider".into(),
            code: 1,
            method: format!("query(name=? with {} arguments)", other.len()),
        }),
    }
}

impl Default for SettingsState {
    fn default() -> Self {
        Self::new()
    }
}

impl core::fmt::Debug for SettingsState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SettingsState")
            .field("global", &self.global)
            .field("secure", &self.secure)
            .field("system", &self.system)
            .field("generation_sent", &self.generation_sent)
            .field("observers", &self.observers)
            .field("changes", &self.changes)
            .finish_non_exhaustive()
    }
}

/// `IContentProvider` handler for `settings`.
pub struct ProviderService {
    state: Arc<Mutex<SettingsState>>,
    atms: Option<Arc<Mutex<crate::atms::AtmsState>>>,
}

impl ProviderService {
    /// Wrap shared settings state.
    #[must_use]
    pub fn new(state: Arc<Mutex<SettingsState>>) -> Self {
        Self { state, atms: None }
    }

    /// Check the permissions of a caller that writes a setting.
    #[must_use]
    pub fn with_atms(mut self, atms: Arc<Mutex<crate::atms::AtmsState>>) -> Self {
        self.atms = Some(atms);
        self
    }

    /// The write checks of `SettingsProvider.call` and `DeviceConfig`.
    fn enforce_write(&self, method: &str) -> Result<()> {
        const OP_WRITE_SETTINGS: i32 = 23;
        let Some((verb, table)) = method.rsplit_once('_') else {
            return Ok(());
        };
        let uid = raydo_parcel::calling_uid();
        let Some(atms) = &self.atms else {
            return Ok(());
        };
        if verb.starts_with("GET")
            || verb.starts_with("LIST")
            || matches!(uid % 100_000, 0 | crate::permissions::SYSTEM_UID)
        {
            return Ok(());
        }
        let state = atms.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let holds = |permission: &str| {
            state.check_permission_for_uid(permission, i32::try_from(uid).unwrap_or(-1)) == 0
        };
        let denied = |message: String| {
            Err(ServiceError::android(crate::exception::EX_SECURITY, message))
        };
        match table {
            "config" if !holds("android.permission.WRITE_DEVICE_CONFIG") => denied(
                "Permission denial to mutate flag, must have root, WRITE_DEVICE_CONFIG, or \
                 WRITE_ALLOWLISTED_DEVICE_CONFIG"
                    .into(),
            ),
            "secure" | "global" if !holds("android.permission.WRITE_SECURE_SETTINGS") => denied(
                "Permission denial: writing to settings requires:\
                 android.permission.WRITE_SECURE_SETTINGS"
                    .into(),
            ),
            "system" if !holds("android.permission.WRITE_SECURE_SETTINGS") => {
                let package = state.ams.package_for_uid(uid).unwrap_or_default();
                if state.ams.receiver_allowed_app_op(OP_WRITE_SETTINGS, uid, &package) {
                    return Ok(());
                }
                denied(format!(
                    "{package} was not granted  this permission: android.permission.WRITE_SETTINGS."
                ))
            }
            _ => Ok(()),
        }
    }
}
impl ServiceObject for ProviderService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.content.IContentProvider" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let reply = match method.name.as_str() {
            "call" => {
                // `ContentProviderProxy.call(AttributionSource, authority, method, arg, extras)`.
                let provider_method = args.get(2).and_then(Value::as_str).unwrap_or_default();
                let arg = args.get(3).and_then(Value::as_str).unwrap_or_default();
                let extras = args.get(4).and_then(Value::as_bundle);
                self.enforce_write(provider_method)?;
                let mut state = self.state.lock().unwrap();
                let bundle = state.call(provider_method, arg, extras)?;
                vec![Value::Bundle(Some(bundle))]
            }
            "getType" => vec![Value::Str(None)],
            "query" | "insert" | "delete" | "update" | "bulkInsert" => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }

    /// `IContentProvider.query` for the `settings` authority.
    ///
    /// The request is decoded with the framework's own `ContentProviderNative`
    /// layout ([`QueryRequest`]), not the generated AIDL table (which records
    /// the projection as a single `Str16`); the host then writes the
    /// `BulkCursorDescriptor` + `CursorWindow` reply and allocates the
    /// `IBulkCursor` binder.
    fn content_query(
        &mut self,
        interface: &str,
        data: &mut Parcel,
    ) -> Result<Option<CursorResult>> {
        if interface != "android.content.IContentProvider" {
            return Ok(None);
        }
        let request = QueryRequest::read(data)?;
        let state = self
            .state
            .lock()
            .map_err(|_| ServiceError::Internal("settings state poisoned".into()))?;
        Ok(Some(state.query(
            &request.uri,
            request.projection.as_deref(),
            request.query_args.as_ref(),
        )?))
    }
}

/// One content provider the host serves.
///
/// `authority` is the key the framework asks `IActivityManager.getContentProvider`
/// for; `binder` is the `IContentProvider` handle `ServiceHost` dispatches to and
/// `connection` is the `ContentProviderConnection` token handed back in the
/// holder (the framework only ever writes it back to
/// `removeContentProvider`/`refContentProvider`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderEntry {
    /// `android:authorities`.
    pub authority: String,
    /// Owning package (`com.android.providers.settings`).
    pub package: String,
    /// Provider class (`SettingsProvider`).
    pub class: String,
    /// `ProviderInfo.processName`.
    pub process_name: String,
    /// `ProviderInfo.readPermission`.
    pub read_permission: String,
    /// `ProviderInfo.writePermission`.
    pub write_permission: String,
    /// `ProviderInfo.exported`.
    pub exported: bool,
    /// `ProviderInfo.grantUriPermissions`.
    pub grant_uri_permissions: bool,
    /// `ProviderInfo.initOrder`.
    pub init_order: i32,
    /// The `android.content.IContentProvider` binder.
    pub binder: u64,
    /// The `ContentProviderConnection` binder (`0` when untracked).
    pub connection: u64,
    /// `ContentProviderHolder.noReleaseNeeded`.
    pub no_release_needed: bool,
}

/// The structured record of one provider transaction.
///
/// Every `getContentProvider`, `getContentProviderExternal`,
/// `removeContentProvider`, `removeContentProviderExternal` and
/// `refContentProvider` appends one of these, so a miss is evidence (a null
/// holder) instead of an unexplained null.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderLookup {
    /// `getContentProvider`, `removeContentProvider`, …
    pub method: String,
    /// The authority asked for (empty when the call carried a connection only).
    pub authority: String,
    /// `callingPackage` (`""` when the transaction does not carry one).
    pub caller: String,
    /// Whether the registry answered with a provider.
    pub hit: bool,
    /// The `IContentProvider` binder in the holder (`0` on a miss).
    pub binder: u64,
    /// The stable reference count after this transaction.
    pub refcount: i32,
}

/// The authorities the host serves, and their reference counts.
///
/// This is the registry `IActivityManager.getContentProvider` consults. It is a
/// plain value (no I/O): a miss appends a [`ProviderLookup`] with `hit: false`
/// and the caller returns a `null` holder, which is what Android returns for an
/// unknown authority.
/// The most provider lookups [`ProviderRegistry`] retains. A guest that loops on
/// `getContentProvider` must not be able to grow the host's heap through the
/// evidence log (the same class of bug as the logd sink: `R1`).
pub const MAX_PROVIDER_LOOKUPS: usize = 10_000;

#[derive(Debug, Default)]
pub struct ProviderRegistry {
    entries: BTreeMap<String, ProviderEntry>,
    refcounts: BTreeMap<String, i32>,
    /// `ContentProviderConnection` binder -> authority.
    connections: BTreeMap<u64, String>,
    lookups: Vec<ProviderLookup>,
    /// Lookups evicted from the front of `lookups` once it hit the cap.
    lookups_dropped: u64,
}

impl ProviderRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Serve `entry` under its authority.
    pub fn register(&mut self, entry: ProviderEntry) {
        if entry.connection != 0 {
            self.connections
                .insert(entry.connection, entry.authority.clone());
        }
        self.refcounts.entry(entry.authority.clone()).or_insert(0);
        self.entries.insert(entry.authority.clone(), entry);
    }

    /// The entry for `authority`, if served.
    #[must_use]
    pub fn get(&self, authority: &str) -> Option<&ProviderEntry> {
        self.entries.get(authority)
    }

    /// Served authorities (sorted).
    #[must_use]
    pub fn authorities(&self) -> Vec<&str> {
        self.entries.keys().map(String::as_str).collect()
    }

    /// The stable reference count for `authority`.
    #[must_use]
    pub fn refcount(&self, authority: &str) -> i32 {
        self.refcounts.get(authority).copied().unwrap_or(0)
    }

    /// Append a lookup to the evidence log, dropping the oldest once the cap is
    /// reached and counting the drops (never growing without bound).
    fn record(&mut self, lookup: ProviderLookup) {
        if self.lookups.len() >= MAX_PROVIDER_LOOKUPS {
            let drop_n = (self.lookups.len() / 8).max(1);
            self.lookups.drain(..drop_n);
            self.lookups_dropped = self.lookups_dropped.saturating_add(drop_n as u64);
        }
        self.lookups.push(lookup);
    }

    /// `getContentProvider(…)` / `getContentProviderExternal(…)`: the entry plus
    /// a bumped reference count, or `None` with a recorded miss.
    pub fn acquire(
        &mut self,
        method: &str,
        authority: &str,
        caller: &str,
    ) -> Option<ProviderEntry> {
        let entry = self.entries.get(authority).cloned();
        let (hit, binder, refcount) = match &entry {
            Some(entry) => {
                let count = self.refcounts.entry(authority.to_string()).or_insert(0);
                *count += 1;
                (true, entry.binder, *count)
            }
            None => (false, 0, 0),
        };
        self.record(ProviderLookup {
            method: method.to_string(),
            authority: authority.to_string(),
            caller: caller.to_string(),
            hit,
            binder,
            refcount,
        });
        entry
    }

    /// `removeContentProvider`/`removeContentProviderExternal`: drop one stable
    /// reference. Returns the authority the connection/name resolved to.
    pub fn release(
        &mut self,
        method: &str,
        authority: Option<&str>,
        connection: u64,
        caller: &str,
    ) -> Option<String> {
        let resolved = authority
            .map(str::to_string)
            .or_else(|| self.connections.get(&connection).cloned());
        let (hit, binder, refcount) = match resolved
            .as_deref()
            .and_then(|a| self.entries.get(a).map(|e| (a, e.binder)))
        {
            Some((authority, binder)) => {
                let count = self.refcounts.entry(authority.to_string()).or_insert(0);
                *count = (*count - 1).max(0);
                (true, binder, *count)
            }
            None => (false, 0, 0),
        };
        self.record(ProviderLookup {
            method: method.to_string(),
            authority: resolved.clone().unwrap_or_default(),
            caller: caller.to_string(),
            hit,
            binder,
            refcount,
        });
        resolved
    }

    /// `refContentProvider(IBinder connection, int stable, int unstable)`.
    ///
    /// `true` when the connection belongs to a served authority (the framework
    /// asserts on a `false` reply), after adjusting the count by
    /// `stable + unstable`.
    pub fn ref_content_provider(&mut self, connection: u64, stable: i32, unstable: i32) -> bool {
        let authority = self.connections.get(&connection).cloned();
        let (hit, binder, refcount) = match authority
            .as_deref()
            .and_then(|a| self.entries.get(a).map(|e| (a, e.binder)))
        {
            Some((authority, binder)) => {
                let count = self.refcounts.entry(authority.to_string()).or_insert(0);
                *count = (*count + stable + unstable).max(0);
                (true, binder, *count)
            }
            None => (false, 0, 0),
        };
        self.record(ProviderLookup {
            method: "refContentProvider".to_string(),
            authority: authority.unwrap_or_default(),
            caller: String::new(),
            hit,
            binder,
            refcount,
        });
        hit
    }

    /// Every recorded transaction, oldest first (at most
    /// [`MAX_PROVIDER_LOOKUPS`]).
    #[must_use]
    pub fn lookups(&self) -> &[ProviderLookup] {
        &self.lookups
    }

    /// How many lookups fell out of the evidence log.
    #[must_use]
    pub fn lookups_dropped(&self) -> u64 {
        self.lookups_dropped
    }
}

/// The `ContentProviderConnection` token handed back in a
/// [`crate::atms`] `ContentProviderHolder`.
///
/// The framework's `ContentProviderHolder.connection` is a real Binder object
/// (`com.android.server.am.ContentProviderConnection extends Binder`); the
/// client never transacts on it, it only writes it back as the identity token of
/// `IActivityManager.removeContentProvider` / `refContentProvider`. Raydo serves
/// it from `ServiceHost` so the holder carries a real handle, and any attempted
/// transaction is the structured unsupported error (the token has no interface).
pub struct ProviderConnectionService;

impl ServiceObject for ProviderConnectionService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: format!("{} on a ContentProviderConnection token", method.name),
        })
    }
}

#[derive(Debug, Clone)]
struct SyncAdapterInfo {
    authority: String,
    account_type: String,
    package: String,
    class: String,
    process_name: String,
    user_visible: bool,
    supports_uploading: bool,
    is_always_syncable: bool,
    allow_parallel_syncs: bool,
    settings_activity: Option<String>,
}

fn installed_sync_adapters(pms: &crate::pms::PmsState) -> Vec<SyncAdapterInfo> {
    let mut adapters = Vec::new();
    for package in &pms.packages {
        for service in &package.services {
            if !pms.is_component_enabled(&package.package.package_name, &service.name) {
                continue;
            }
            let Some(resource_id) = service.meta_data.iter().find_map(|entry| {
                if entry.name == "android.content.SyncAdapter" {
                    match entry.value {
                        crate::pms::MetaDataValue::Reference(id) => Some(id),
                        _ => None,
                    }
                } else {
                    None
                }
            }) else {
                continue;
            };
            let Ok(apk) = raydo_apk::Apk::open(&package.apk_path) else {
                continue;
            };
            let Ok(Some(resources)) = apk.resources() else {
                continue;
            };
            let Some(path) = resources.resolve_string(resource_id) else {
                continue;
            };
            let Some(bytes) = apk.entry_bytes(&path) else {
                continue;
            };
            let Ok(document) = raydo_apk::axml::parse(&bytes) else {
                continue;
            };
            let nodes: Vec<&raydo_apk::XmlNode> = if document.root.name == "sync-adapter" {
                vec![&document.root]
            } else {
                document.root.children_named("sync-adapter").collect()
            };
            for node in nodes {
                let text = |name: &str| -> Option<String> {
                    match node.attribute(name)?.value.clone() {
                        raydo_apk::TypedValue::String(value) => Some(value),
                        _ => None,
                    }
                };
                let flag = |name: &str| -> bool {
                    matches!(
                        node.attribute(name).map(|a| &a.value),
                        Some(raydo_apk::TypedValue::Boolean(true))
                    )
                };
                let Some(authority) = text("contentAuthority") else {
                    continue;
                };
                let Some(account_type) = text("accountType") else {
                    continue;
                };
                adapters.push(SyncAdapterInfo {
                    authority,
                    account_type,
                    package: package.package.package_name.clone(),
                    class: service.name.clone(),
                    process_name: service.process_name.clone(),
                    user_visible: node.attribute("userVisible").is_none_or(|_| flag("userVisible")),
                    supports_uploading: node.attribute("supportsUploading").is_none()
                        || flag("supportsUploading"),
                    is_always_syncable: flag("isAlwaysSyncable"),
                    allow_parallel_syncs: flag("allowParallelSyncs"),
                    settings_activity: text("settingsActivity"),
                });
            }
        }
    }
    adapters
}

fn sync_adapter_types(pms: &crate::pms::PmsState) -> Vec<Value> {
    installed_sync_adapters(pms)
        .into_iter()
        .map(|adapter| {
            Value::Parcelable(Parcelable::ordered(
                "android.content.SyncAdapterType",
                vec![
                    Value::Str(Some(adapter.authority)),
                    Value::Str(Some(adapter.account_type)),
                    Value::Int(i32::from(adapter.user_visible)),
                    Value::Int(i32::from(adapter.supports_uploading)),
                    Value::Int(i32::from(adapter.is_always_syncable)),
                    Value::Int(i32::from(adapter.allow_parallel_syncs)),
                    Value::Str(adapter.settings_activity),
                    Value::Str(Some(adapter.package)),
                ],
            ))
        })
        .collect()
}

fn content_sync_key(args: &[Value]) -> Option<(String, String, String)> {
    let account = args.first()?.as_parcelable()?;
    let name = account.field(0)?.as_str()?.to_string();
    let kind = account.field(1)?.as_str()?.to_string();
    let authority = args.get(1)?.as_str()?.to_string();
    Some((name, kind, authority))
}

fn account_pair(value: Option<&Value>) -> Option<(String, String)> {
    let account = value?.as_parcelable()?;
    if matches!(account, Parcelable::Null) {
        return None;
    }
    let name = account.field(0)?.as_str()?.to_string();
    let kind = account.field(1)?.as_str()?.to_string();
    Some((name, kind))
}

const SYNC_ADAPTER_ACTION: &str = "android.content.SyncAdapter";
const SYNC_ADAPTER_DESCRIPTOR: &str = "android.content.ISyncAdapter";
const SYNC_CONTEXT_DESCRIPTOR: &str = "android.content.ISyncContext";

struct SyncTokenService;

impl ServiceObject for SyncTokenService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }
}

struct SyncContextService {
    sync: std::sync::Weak<Mutex<SyncState>>,
    token: Arc<std::sync::atomic::AtomicU64>,
}

impl ServiceObject for SyncContextService {
    fn serves_raw(&self, interface: &str, method: &str) -> bool {
        interface == SYNC_CONTEXT_DESCRIPTOR && matches!(method, "sendHeartbeat" | "onFinished")
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        _data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != SYNC_CONTEXT_DESCRIPTOR {
            return Ok(false);
        }
        if code == 2 {
            let token = BinderId(self.token.load(std::sync::atomic::Ordering::Acquire));
            if let Some(sync) = self.sync.upgrade() {
                sync.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_sync_finished(token);
            }
        }
        crate::exception::write_no_exception(reply);
        Ok(true)
    }

    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        if interface == SYNC_CONTEXT_DESCRIPTOR
            && matches!(method.name.as_str(), "sendHeartbeat" | "onFinished")
        {
            if method.name == "onFinished" {
                let token = BinderId(self.token.load(std::sync::atomic::Ordering::Acquire));
                if let Some(sync) = self.sync.upgrade() {
                    sync.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_sync_finished(token);
                }
            }
            return Ok(CallResult {
                reply: Vec::new(),
                deliveries: Vec::new(),
            });
        }
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }
}

#[derive(Debug, Clone)]
struct PendingSyncStart {
    account_name: String,
    account_type: String,
    authority: String,
    extras: Bundle,
}

#[derive(Debug, Clone)]
struct SyncBinding {
    package: String,
    class: String,
    process_name: String,
    token: BinderId,
    service_binder: Option<BinderId>,
    bind_sent: bool,
    bind_seq: i64,
    pending_starts: Vec<PendingSyncStart>,
}

#[derive(Debug, Clone)]
struct ActiveSync {
    account_name: String,
    account_type: String,
    authority: String,
    adapter_binder: BinderId,
    sync_context: BinderId,
}

#[derive(Debug, Default)]
pub struct SyncPublishOutcome {
    pub deliveries: Vec<PendingDelivery>,
    pub retained: Vec<BinderId>,
    pub released: Vec<BinderId>,
    pub drop_nodes: Vec<BinderId>,
}

pub struct SyncState {
    pms: Arc<Mutex<crate::pms::PmsState>>,
    atms: Arc<Mutex<crate::atms::AtmsState>>,
    account: Arc<Mutex<crate::account::AccountState>>,
    nodes: crate::host::NodeRegistrar,
    self_ref: std::sync::Weak<Mutex<SyncState>>,
    pub master_sync: bool,
    pub syncable: BTreeMap<(String, String, String), i32>,
    pub sync_auto: BTreeMap<(String, String, String), bool>,
    bindings: BTreeMap<(String, String), SyncBinding>,
    active_syncs: Vec<ActiveSync>,
    app_threads: BTreeMap<(String, String), u64>,
    next_bind_seq: i64,
    deliveries: Vec<PendingDelivery>,
    spawn_requests: Vec<crate::ams::ProcessSpawnRequest>,
    retained: Vec<BinderId>,
    released: Vec<BinderId>,
    stale_nodes: Vec<BinderId>,
}

impl SyncState {
    pub fn new(
        pms: Arc<Mutex<crate::pms::PmsState>>,
        atms: Arc<Mutex<crate::atms::AtmsState>>,
        account: Arc<Mutex<crate::account::AccountState>>,
        nodes: crate::host::NodeRegistrar,
    ) -> Arc<Mutex<Self>> {
        let state = Arc::new(Mutex::new(Self {
            pms,
            atms,
            account,
            nodes,
            self_ref: std::sync::Weak::new(),
            master_sync: false,
            syncable: BTreeMap::new(),
            sync_auto: BTreeMap::new(),
            bindings: BTreeMap::new(),
            active_syncs: Vec::new(),
            app_threads: BTreeMap::new(),
            next_bind_seq: 1,
            deliveries: Vec::new(),
            spawn_requests: Vec::new(),
            retained: Vec::new(),
            released: Vec::new(),
            stale_nodes: Vec::new(),
        }));
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .self_ref = Arc::downgrade(&state);
        state
    }

    #[must_use]
    pub fn owns_token(&self, token: u64) -> bool {
        token != 0 && self.bindings.values().any(|b| b.token.0 == token)
    }

    pub fn on_app_attached(
        &mut self,
        package: &str,
        process_name: &str,
        thread: u64,
    ) -> Vec<PendingDelivery> {
        if thread != 0 && !package.is_empty() {
            self.app_threads
                .insert((package.to_string(), process_name.to_string()), thread);
        }
        let keys: Vec<(String, String)> = self
            .bindings
            .iter()
            .filter(|(_, b)| {
                b.package == package
                    && !b.bind_sent
                    && (b.process_name == process_name || process_name.is_empty())
            })
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::new();
        for key in keys {
            out.extend(self.send_bind_for(&key, thread));
        }
        out
    }

    pub fn on_primary_app_attached(&mut self, thread: u64) -> Vec<PendingDelivery> {
        let atms = self
            .atms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let primary = atms.primary_package.clone();
        let process_name = primary.as_deref().and_then(|package| {
            atms.processes
                .iter()
                .find(|p| p.app_thread == Some(thread) && p.package_name == package)
                .or_else(|| atms.processes.iter().find(|p| p.package_name == package))
                .map(|p| {
                    if p.process_name.is_empty() {
                        package.to_string()
                    } else {
                        p.process_name.clone()
                    }
                })
        });
        drop(atms);
        match (primary, process_name) {
            (Some(package), Some(process)) => self.on_app_attached(&package, &process, thread),
            _ => Vec::new(),
        }
    }

    pub fn on_account_added(&mut self, name: &str, kind: &str) {
        let adapters = {
            let pms = self
                .pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            installed_sync_adapters(&pms)
        };
        for adapter in adapters {
            if adapter.account_type != kind {
                continue;
            }
            let key = (name.to_string(), kind.to_string(), adapter.authority.clone());
            if self.syncable.get(&key).copied() == Some(0) {
                continue;
            }
            let mut extras = Bundle::new();
            extras.put("initialize", Value::Bool(true));
            self.schedule_adapter_sync(&adapter, name, kind, extras);
        }
    }

    pub fn request_sync(
        &mut self,
        caller_uid: u32,
        account: Option<(String, String)>,
        authority: Option<String>,
        extras: Bundle,
    ) {
        let adapters = {
            let pms = self
                .pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            installed_sync_adapters(&pms)
        };
        for adapter in adapters {
            if let Some(auth) = authority.as_deref() {
                if adapter.authority != auth {
                    continue;
                }
            }
            if let Some((_, ref kind)) = account {
                if adapter.account_type != *kind {
                    continue;
                }
            }
            let targets: Vec<(String, String)> = match &account {
                Some(pair) => vec![pair.clone()],
                None => self
                    .account
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .accounts_of_type(&adapter.account_type),
            };
            let account_state = self
                .account
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let targets: Vec<(String, String)> = targets
                .into_iter()
                .filter(|(name, kind)| {
                    account_state.account_accessible(caller_uid, name, kind)
                })
                .collect();
            drop(account_state);
            for (acc_name, acc_type) in targets {
                let key = (
                    acc_name.clone(),
                    acc_type.clone(),
                    adapter.authority.clone(),
                );
                if self.syncable.get(&key).copied() == Some(0) {
                    continue;
                }
                self.schedule_adapter_sync(&adapter, &acc_name, &acc_type, extras.clone());
            }
        }
    }

    fn schedule_adapter_sync(
        &mut self,
        adapter: &SyncAdapterInfo,
        account_name: &str,
        account_type: &str,
        extras: Bundle,
    ) {
        let key = (adapter.package.clone(), adapter.class.clone());
        let start = PendingSyncStart {
            account_name: account_name.to_string(),
            account_type: account_type.to_string(),
            authority: adapter.authority.clone(),
            extras,
        };
        if let Some(binder) = self.bindings.get(&key).and_then(|b| b.service_binder) {
            if let Some(delivery) = self.dispatch_start_sync(binder, start) {
                self.deliveries.push(delivery);
            }
            return;
        }
        let need_bind = if let Some(binding) = self.bindings.get_mut(&key) {
            binding.pending_starts.push(start);
            !binding.bind_sent
        } else {
            let token = self
                .nodes
                .register("android.os.Binder", Box::new(SyncTokenService));
            let bind_seq = self.next_bind_seq;
            self.next_bind_seq += 1;
            self.bindings.insert(
                key.clone(),
                SyncBinding {
                    package: adapter.package.clone(),
                    class: adapter.class.clone(),
                    process_name: adapter.process_name.clone(),
                    token,
                    service_binder: None,
                    bind_sent: false,
                    bind_seq,
                    pending_starts: vec![start],
                },
            );
            true
        };
        if !need_bind {
            return;
        }
        if let Some(thread) = self.find_app_thread(&adapter.package, &adapter.process_name) {
            let deliveries = self.send_bind_for(&key, thread);
            self.deliveries.extend(deliveries);
        } else {
            self.spawn_requests.push(crate::ams::ProcessSpawnRequest {
                package: adapter.package.clone(),
                component: format!("{}/{}", adapter.package, adapter.class),
                reason: "syncAdapter".into(),
                process_name: adapter.process_name.clone(),
                isolated: false,
            });
        }
    }

    fn find_app_thread(&self, package: &str, process_name: &str) -> Option<u64> {
        if let Some(&thread) =
            self.app_threads
                .get(&(package.to_string(), process_name.to_string()))
        {
            if thread != 0 {
                return Some(thread);
            }
        }
        let atms = self
            .atms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        atms.processes
            .iter()
            .find(|p| {
                p.app_thread.is_some_and(|t| t != 0)
                    && p.package_name == package
                    && p.process_name == process_name
            })
            .and_then(|p| p.app_thread)
    }

    fn send_bind_for(&mut self, key: &(String, String), thread: u64) -> Vec<PendingDelivery> {
        let Some(binding) = self.bindings.get_mut(key) else {
            return Vec::new();
        };
        if binding.bind_sent || thread == 0 {
            return Vec::new();
        }
        let token = binding.token;
        let package = binding.package.clone();
        let class = binding.class.clone();
        let bind_seq = binding.bind_seq;
        let (service_info, app_info) = {
            let pms = self
                .pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(pkg) = pms
                .packages
                .iter()
                .find(|p| p.package.package_name == package)
            else {
                return Vec::new();
            };
            let Some(svc) = pkg.services.iter().find(|s| s.name == class) else {
                return Vec::new();
            };
            (svc.clone(), pkg.app.clone())
        };
        let Some(method_create) =
            raydo_aidl::lookup(crate::service_bind::APP_THREAD, crate::service_bind::SCHEDULE_CREATE_SERVICE)
        else {
            return Vec::new();
        };
        let Some(method_bind) =
            raydo_aidl::lookup(crate::service_bind::APP_THREAD, crate::service_bind::SCHEDULE_BIND_SERVICE)
        else {
            return Vec::new();
        };
        let create_args = vec![
            Value::Binder(Some(token)),
            Value::Parcelable(service_info.to_parcelable(&app_info)),
            Value::Parcelable(crate::service_bind::default_compat_info()),
            Value::Int(2),
        ];
        let Ok(create) =
            crate::codec::build_request(crate::service_bind::APP_THREAD, method_create, &create_args)
        else {
            return Vec::new();
        };
        let intent = Parcelable::ordered(
            crate::parcelable::INTENT_CLASS,
            vec![
                Value::Str(Some(SYNC_ADAPTER_ACTION.to_string())),
                Value::Str(None),
                Value::Str(None),
                Value::Str(None),
                Value::Int(0),
                Value::Str(None),
                Value::Parcelable(Parcelable::ordered(
                    "android.content.ComponentName",
                    vec![
                        Value::Str(Some(package)),
                        Value::Str(Some(class)),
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
        );
        let bind_args = vec![
            Value::Binder(Some(token)),
            Value::Parcelable(intent),
            Value::Bool(false),
            Value::Int(2),
            Value::Long(bind_seq),
        ];
        let Ok(bind_req) =
            crate::codec::build_request(crate::service_bind::APP_THREAD, method_bind, &bind_args)
        else {
            return Vec::new();
        };
        binding.bind_sent = true;
        vec![
            PendingDelivery {
                target: BinderId(thread),
                interface: crate::service_bind::APP_THREAD.to_string(),
                code: crate::service_bind::SCHEDULE_CREATE_SERVICE,
                method: "scheduleCreateService".into(),
                data: create,
            },
            PendingDelivery {
                target: BinderId(thread),
                interface: crate::service_bind::APP_THREAD.to_string(),
                code: crate::service_bind::SCHEDULE_BIND_SERVICE,
                method: "scheduleBindService".into(),
                data: bind_req,
            },
        ]
    }

    fn dispatch_start_sync(
        &mut self,
        adapter_binder: BinderId,
        start: PendingSyncStart,
    ) -> Option<PendingDelivery> {
        let token_slot = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let sync_context = self.nodes.register(
            SYNC_CONTEXT_DESCRIPTOR,
            Box::new(SyncContextService {
                sync: self.self_ref.clone(),
                token: Arc::clone(&token_slot),
            }),
        );
        token_slot.store(sync_context.0, std::sync::atomic::Ordering::Release);
        let mut data = Parcel::new();
        data.write_interface_token(SYNC_ADAPTER_DESCRIPTOR).ok()?;
        data.write_strong_binder(sync_context);
        data.write_string16_opt(Some(&start.authority)).ok()?;
        data.write_int32(1);
        let account_parcelable = Parcelable::ordered(
            "android.accounts.Account",
            vec![
                Value::Str(Some(start.account_name.clone())),
                Value::Str(Some(start.account_type.clone())),
                Value::Str(None),
            ],
        );
        crate::parcelable::write_payload(&mut data, &account_parcelable).ok()?;
        data.write_int32(1);
        crate::parcelable::write_bundle(&mut data, Some(&start.extras)).ok()?;
        self.active_syncs.push(ActiveSync {
            account_name: start.account_name,
            account_type: start.account_type,
            authority: start.authority,
            adapter_binder,
            sync_context,
        });
        Some(PendingDelivery {
            target: adapter_binder,
            interface: SYNC_ADAPTER_DESCRIPTOR.to_string(),
            code: 2,
            method: "startSync".into(),
            data,
        })
    }

    pub fn on_publish_service(&mut self, args: &[Value]) -> Result<SyncPublishOutcome> {
        let token = args
            .first()
            .and_then(Value::as_binder)
            .map(|b| b.0)
            .unwrap_or(0);
        let service_binder = args.get(2).and_then(Value::as_binder);
        let Some(key) = self
            .bindings
            .iter()
            .find(|(_, b)| b.token.0 == token)
            .map(|(k, _)| k.clone())
        else {
            return Ok(SyncPublishOutcome::default());
        };
        let mut outcome = SyncPublishOutcome::default();
        let pending = {
            let Some(binding) = self.bindings.get_mut(&key) else {
                return Ok(outcome);
            };
            binding.service_binder = service_binder;
            std::mem::take(&mut binding.pending_starts)
        };
        if let Some(binder) = service_binder {
            outcome.retained.push(binder);
            for start in pending {
                if let Some(delivery) = self.dispatch_start_sync(binder, start) {
                    outcome.deliveries.push(delivery);
                }
            }
        }
        outcome.drop_nodes.extend(std::mem::take(&mut self.stale_nodes));
        Ok(outcome)
    }

    pub fn cancel_sync(&mut self, account: Option<&(String, String)>, authority: Option<&str>) {
        let matches = |acc_name: &str, acc_type: &str, auth: &str| -> bool {
            let acc_ok = account.is_none_or(|(n, t)| n == acc_name && t == acc_type);
            let auth_ok = authority.is_none_or(|a| a == auth);
            acc_ok && auth_ok
        };
        for binding in self.bindings.values_mut() {
            binding
                .pending_starts
                .retain(|s| !matches(&s.account_name, &s.account_type, &s.authority));
        }
        let mut remaining = Vec::with_capacity(self.active_syncs.len());
        for active in std::mem::take(&mut self.active_syncs) {
            if matches(&active.account_name, &active.account_type, &active.authority) {
                let mut data = Parcel::new();
                if data.write_interface_token(SYNC_ADAPTER_DESCRIPTOR).is_ok() {
                    data.write_strong_binder(active.sync_context);
                    self.deliveries.push(PendingDelivery {
                        target: active.adapter_binder,
                        interface: SYNC_ADAPTER_DESCRIPTOR.to_string(),
                        code: 3,
                        method: "cancelSync".into(),
                        data,
                    });
                }
                self.stale_nodes.push(active.sync_context);
            } else {
                remaining.push(active);
            }
        }
        self.active_syncs = remaining;
    }

    pub fn on_sync_finished(&mut self, sync_context: BinderId) {
        self.active_syncs.retain(|a| a.sync_context != sync_context);
        self.stale_nodes.push(sync_context);
    }

    #[must_use]
    pub fn is_sync_active(&self, account: Option<&(String, String)>, authority: Option<&str>) -> bool {
        self.active_syncs.iter().any(|a| {
            account.is_none_or(|(n, t)| n == &a.account_name && t == &a.account_type)
                && authority.is_none_or(|auth| auth == a.authority)
        })
    }

    #[must_use]
    pub fn is_sync_pending(&self, account: Option<&(String, String)>, authority: Option<&str>) -> bool {
        self.bindings.values().any(|b| {
            b.pending_starts.iter().any(|s| {
                account.is_none_or(|(n, t)| n == &s.account_name && t == &s.account_type)
                    && authority.is_none_or(|auth| auth == s.authority)
            })
        })
    }

    pub fn process_died(&mut self, owned_binders: &[BinderId]) -> (Vec<BinderId>, Vec<BinderId>) {
        let dead: std::collections::HashSet<u64> =
            owned_binders.iter().map(|binder| binder.0).collect();
        let dead_processes: Vec<(String, String)> = self
            .app_threads
            .iter()
            .filter(|(_, thread)| dead.contains(thread))
            .map(|(key, _)| key.clone())
            .collect();
        self.app_threads.retain(|_, thread| !dead.contains(thread));
        let mut released = Vec::new();
        for binding in self.bindings.values_mut() {
            let process_dead = dead_processes.iter().any(|(package, process)| {
                package == &binding.package && process == &binding.process_name
            });
            if process_dead
                || binding
                    .service_binder
                    .is_some_and(|binder| dead.contains(&binder.0))
            {
                if let Some(binder) = binding.service_binder.take() {
                    released.push(binder);
                }
                binding.bind_sent = false;
            }
        }
        let mut stale_nodes = Vec::new();
        let mut remaining = Vec::with_capacity(self.active_syncs.len());
        for active in std::mem::take(&mut self.active_syncs) {
            if dead.contains(&active.adapter_binder.0) {
                released.push(active.adapter_binder);
                stale_nodes.push(active.sync_context);
            } else {
                remaining.push(active);
            }
        }
        self.active_syncs = remaining;
        released.sort_unstable();
        released.dedup();
        (released, stale_nodes)
    }

    pub fn take_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.deliveries)
    }

    pub fn take_stale_nodes(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.stale_nodes)
    }

    pub fn take_spawn_requests(&mut self) -> Vec<crate::ams::ProcessSpawnRequest> {
        std::mem::take(&mut self.spawn_requests)
    }

    pub fn take_retained(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.retained)
    }

    pub fn take_released(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.released)
    }
}

#[derive(Debug, Clone)]
struct PeriodicSyncEntry {
    extras: Bundle,
    period: i64,
    flex_time: i64,
}

/// `IContentService` handler (`registerContentObserver` + `onChange`).
pub struct ContentServiceService {
    state: Arc<Mutex<SettingsState>>,
    shared: Option<Arc<Mutex<crate::shared_storage::SharedStorage>>>,
    retained: Vec<BinderId>,
    released: Vec<BinderId>,
    master_sync: bool,
    syncable: BTreeMap<(String, String, String), i32>,
    sync_auto: BTreeMap<(String, String, String), bool>,
    periodic_syncs: BTreeMap<(String, String, String), Vec<PeriodicSyncEntry>>,
    pms: Option<Arc<Mutex<crate::pms::PmsState>>>,
    permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
    sync: Option<Arc<Mutex<SyncState>>>,
    cache: BTreeMap<(String, String), Bundle>,
}

impl ContentServiceService {
    /// Wrap shared settings state.
    #[must_use]
    pub fn new(state: Arc<Mutex<SettingsState>>) -> Self {
        Self {
            state,
            shared: None,
            retained: Vec::new(),
            released: Vec::new(),
            master_sync: false,
            syncable: BTreeMap::new(),
            sync_auto: BTreeMap::new(),
            periodic_syncs: BTreeMap::new(),
            pms: None,
            permissions: None,
            sync: None,
            cache: BTreeMap::new(),
        }
    }

    /// Also route `content://media` observers to the shared storage state.
    #[must_use]
    pub fn with_shared_storage(
        mut self,
        shared: Arc<Mutex<crate::shared_storage::SharedStorage>>,
    ) -> Self {
        self.shared = Some(shared);
        self
    }

    /// Read installed sync adapters from the package manager state.
    #[must_use]
    pub fn with_pms(mut self, pms: Arc<Mutex<crate::pms::PmsState>>) -> Self {
        self.pms = Some(pms);
        self
    }

    /// Check `CACHE_CONTENT` of the callers that use the content cache.
    #[must_use]
    pub fn with_permissions(
        mut self,
        permissions: Arc<Mutex<crate::permissions::PermissionStore>>,
    ) -> Self {
        self.permissions = Some(permissions);
        self
    }

    #[must_use]
    pub fn with_sync(mut self, sync: Arc<Mutex<SyncState>>) -> Self {
        self.sync = Some(sync);
        self
    }

    fn enforce_permission(&self, permission: &str) -> Result<()> {
        let uid = raydo_parcel::calling_uid();
        if matches!(uid % 100_000, 0 | crate::permissions::SYSTEM_UID) {
            return Ok(());
        }
        let allowed = self.permissions.as_ref().is_some_and(|permissions| {
            permissions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .check_uid_permission(uid, permission)
                == crate::permissions::PERMISSION_GRANTED
        });
        if !allowed {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("ContentService: Neither user {uid} nor current process has {permission}."),
            ));
        }
        Ok(())
    }

    fn enforce_cross_user(&self, user_handle: i32) -> Result<()> {
        const INTERACT_ACROSS_USERS_FULL: &str = "android.permission.INTERACT_ACROSS_USERS_FULL";
        const USER_CURRENT: i32 = -2;
        let uid = raydo_parcel::calling_uid();
        let calling_user = (uid / 100_000) as i32;
        if user_handle == calling_user || user_handle == USER_CURRENT {
            return Ok(());
        }
        if matches!(uid % 100_000, 0 | crate::permissions::SYSTEM_UID) {
            return Ok(());
        }
        let allowed = self.permissions.as_ref().is_some_and(|permissions| {
            permissions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .check_uid_permission(uid, INTERACT_ACROSS_USERS_FULL)
                == crate::permissions::PERMISSION_GRANTED
        });
        if !allowed {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!(
                    "Permission Denial: uid={uid} requires {INTERACT_ACROSS_USERS_FULL} for user {user_handle}"
                ),
            ));
        }
        Ok(())
    }

    fn enforce_cross_user_observer(&self, user_handle: i32) -> Result<()> {
        self.enforce_cross_user(user_handle)
    }

    fn cache_key(&self, args: &[Value]) -> Result<(String, String)> {
        const CACHE_CONTENT: &str = "android.permission.CACHE_CONTENT";
        let uid = raydo_parcel::calling_uid();
        let allowed = self.permissions.as_ref().is_some_and(|permissions| {
            permissions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .check_uid_permission(uid, CACHE_CONTENT)
                == crate::permissions::PERMISSION_GRANTED
        });
        if !allowed {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("ContentService: Neither user {uid} nor current process has {CACHE_CONTENT}."),
            ));
        }
        let package = args.first().and_then(Value::as_str).unwrap_or_default();
        let uri = args
            .get(1)
            .and_then(Value::as_parcelable)
            .and_then(crate::cursor::uri_string)
            .unwrap_or_default();
        Ok((package.to_string(), uri))
    }
}

impl ServiceObject for ContentServiceService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.content.IContentService" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let mut deliveries = Vec::new();
        let reply = match method.name.as_str() {
            "registerContentObserver" => {
                let Some(uri) = args
                    .first()
                    .and_then(Value::as_parcelable)
                    .and_then(crate::cursor::uri_string)
                else {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "You must pass a valid uri and observer",
                    ));
                };
                let Some(observer) = args.get(2).and_then(Value::as_binder) else {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "You must pass a valid uri and observer",
                    ));
                };
                let user_handle = args.get(3).and_then(Value::as_int).unwrap_or(0);
                self.enforce_cross_user_observer(user_handle)?;
                let descendants = args.get(1).and_then(Value::as_bool).unwrap_or(false);
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .observers
                    .push(ContentObserverEntry {
                        uri: uri.clone(),
                        descendants,
                        binder: observer.0,
                        user_handle,
                    });
                self.retained.push(observer);
                if uri.starts_with("content://media") {
                    if let Some(shared) = &self.shared {
                        shared
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .observe(&uri, descendants, observer);
                    }
                }
                Vec::new()
            }
            "unregisterContentObserver" => {
                if let Some(observer) = args.first().and_then(Value::as_binder) {
                    let removed = {
                        let mut state = self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let before = state.observers.len();
                        state.observers.retain(|entry| entry.binder != observer.0);
                        before - state.observers.len()
                    };
                    for _ in 0..removed {
                        self.released.push(observer);
                    }
                    if let Some(shared) = &self.shared {
                        shared
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .unobserve(observer);
                    }
                }
                Vec::new()
            }
            "notifyChange" => {
                let uris: Vec<String> = match args.first() {
                    Some(Value::List(Some(items))) => items
                        .iter()
                        .filter_map(|item| match item {
                            Value::Parcelable(uri) => crate::cursor::uri_string(uri),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                let caller_observer = args.get(1).and_then(Value::as_binder);
                let self_notify = args.get(2).and_then(Value::as_bool).unwrap_or(false);
                let flags = args.get(3).and_then(Value::as_int).unwrap_or(0);
                let user = args.get(4).and_then(Value::as_int).unwrap_or(0);
                self.enforce_cross_user(user)?;
                self.cache.retain(|(_, key), _| {
                    !uris
                        .iter()
                        .any(|uri| content_uri_matches(key, true, uri, 0))
                });
                if !uris.is_empty() {
                    let state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    deliveries.extend(observer_deliveries(
                        &state,
                        &uris,
                        caller_observer.map(|b| b.0),
                        self_notify,
                        flags,
                        user,
                    ));
                }
                Vec::new()
            }
            "putCache" => {
                let user = args.get(3).and_then(Value::as_int).unwrap_or(-2);
                self.enforce_cross_user(user)?;
                let key = self.cache_key(args)?;
                match args.get(2).and_then(Value::as_bundle) {
                    Some(value) => {
                        self.cache.insert(key, value.clone());
                    }
                    None => {
                        self.cache.remove(&key);
                    }
                }
                Vec::new()
            }
            "getCache" => {
                let user = args.get(2).and_then(Value::as_int).unwrap_or(-2);
                self.enforce_cross_user(user)?;
                let key = self.cache_key(args)?;
                vec![Value::Bundle(self.cache.get(&key).cloned())]
            }
            "requestSync" => {
                let uid = raydo_parcel::calling_uid();
                let account = account_pair(args.first());
                let authority = args.get(1).and_then(Value::as_str).map(str::to_string);
                let extras = args.get(2).and_then(Value::as_bundle).cloned().unwrap_or_default();
                if let Some(sync) = &self.sync {
                    let mut sync = sync
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sync.request_sync(uid, account, authority, extras);
                    deliveries.extend(sync.take_deliveries());
                }
                Vec::new()
            }
            "sync" | "syncAsUser" => {
                if method.name == "syncAsUser" {
                    let user = args.get(1).and_then(Value::as_int).unwrap_or(-2);
                    self.enforce_cross_user(user)?;
                }
                if let Some(req) = args.first().and_then(Value::as_parcelable) {
                    if req.field(3).and_then(Value::as_int).unwrap_or(0) != 0 {
                        self.enforce_permission("android.permission.WRITE_SYNC_SETTINGS")?;
                    }
                    let uid = raydo_parcel::calling_uid();
                    let extras = req
                        .field(0)
                        .and_then(Value::as_bundle)
                        .cloned()
                        .unwrap_or_default();
                    let account = account_pair(req.field(8));
                    let authority = req.field(9).and_then(Value::as_str).map(str::to_string);
                    if let Some(sync) = &self.sync {
                        let mut sync = sync
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        sync.request_sync(uid, account, authority, extras);
                        deliveries.extend(sync.take_deliveries());
                    }
                }
                Vec::new()
            }
            "setMasterSyncAutomatically" | "setMasterSyncAutomaticallyAsUser" => {
                if method.name == "setMasterSyncAutomaticallyAsUser" {
                    let user = args.get(1).and_then(Value::as_int).unwrap_or(-2);
                    self.enforce_cross_user(user)?;
                }
                self.enforce_permission("android.permission.WRITE_SYNC_SETTINGS")?;
                let value = args.first().and_then(Value::as_bool).unwrap_or(false);
                self.master_sync = value;
                if let Some(sync) = &self.sync {
                    sync.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .master_sync = value;
                }
                Vec::new()
            }
            "getMasterSyncAutomatically" | "getMasterSyncAutomaticallyAsUser" => {
                if method.name == "getMasterSyncAutomaticallyAsUser" {
                    let user = args.first().and_then(Value::as_int).unwrap_or(-2);
                    self.enforce_cross_user(user)?;
                }
                self.enforce_permission("android.permission.READ_SYNC_SETTINGS")?;
                let value = self.sync.as_ref().map_or(self.master_sync, |sync| {
                    sync.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .master_sync
                });
                vec![Value::Bool(value)]
            }
            "setSyncAutomatically" | "setSyncAutomaticallyAsUser" => {
                self.enforce_permission("android.permission.WRITE_SYNC_SETTINGS")?;
                if method.name == "setSyncAutomaticallyAsUser" {
                    let user = args.get(3).and_then(Value::as_int).unwrap_or(-2);
                    self.enforce_cross_user(user)?;
                }
                if let Some(key) = content_sync_key(args) {
                    let value = args.get(2).and_then(Value::as_bool).unwrap_or(false);
                    self.sync_auto.insert(key.clone(), value);
                    if let Some(sync) = &self.sync {
                        sync.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .sync_auto
                            .insert(key, value);
                    }
                }
                Vec::new()
            }
            "getSyncAutomatically" | "getSyncAutomaticallyAsUser" => {
                if method.name == "getSyncAutomaticallyAsUser" {
                    let user = args.get(2).and_then(Value::as_int).unwrap_or(-2);
                    self.enforce_cross_user(user)?;
                }
                self.enforce_permission("android.permission.READ_SYNC_SETTINGS")?;
                let value = content_sync_key(args)
                    .and_then(|key| {
                        if let Some(sync) = &self.sync {
                            sync.lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .sync_auto
                                .get(&key)
                                .copied()
                        } else {
                            self.sync_auto.get(&key).copied()
                        }
                    })
                    .unwrap_or(false);
                vec![Value::Bool(value)]
            }
            "setIsSyncable" | "setIsSyncableAsUser" => {
                self.enforce_permission("android.permission.WRITE_SYNC_SETTINGS")?;
                if method.name == "setIsSyncableAsUser" {
                    let user = args.get(3).and_then(Value::as_int).unwrap_or(-2);
                    self.enforce_cross_user(user)?;
                }
                if let Some(key) = content_sync_key(args) {
                    let value = args.get(2).and_then(Value::as_int).unwrap_or(0);
                    self.syncable.insert(key.clone(), value);
                    if let Some(sync) = &self.sync {
                        sync.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .syncable
                            .insert(key, value);
                    }
                }
                Vec::new()
            }
            "getIsSyncable" | "getIsSyncableAsUser" => {
                if method.name == "getIsSyncableAsUser" {
                    let user = args.get(2).and_then(Value::as_int).unwrap_or(-2);
                    self.enforce_cross_user(user)?;
                }
                self.enforce_permission("android.permission.READ_SYNC_SETTINGS")?;
                let value = content_sync_key(args)
                    .and_then(|key| {
                        if let Some(sync) = &self.sync {
                            sync.lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .syncable
                                .get(&key)
                                .copied()
                        } else {
                            self.syncable.get(&key).copied()
                        }
                    })
                    .unwrap_or(0);
                vec![Value::Int(value)]
            }
            "getSyncAdapterTypes" | "getSyncAdapterTypesAsUser" => {
                if method.name == "getSyncAdapterTypesAsUser" {
                    let user = args.first().and_then(Value::as_int).unwrap_or(-2);
                    self.enforce_cross_user(user)?;
                }
                let adapters = self
                    .pms
                    .as_ref()
                    .map(|pms| {
                        let state = pms
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        sync_adapter_types(&state)
                    })
                    .unwrap_or_default();
                vec![Value::List(Some(adapters))]
            }
            "getSyncAdapterPackagesForAuthorityAsUser" => {
                let user = args.get(1).and_then(Value::as_int).unwrap_or(-2);
                self.enforce_cross_user(user)?;
                let authority = args.first().and_then(Value::as_str).unwrap_or_default();
                let pkgs: Vec<Option<String>> = self
                    .pms
                    .as_ref()
                    .map(|pms| {
                        let state = pms
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        installed_sync_adapters(&state)
                            .into_iter()
                            .filter(|a| a.authority == authority)
                            .map(|a| Some(a.package))
                            .collect()
                    })
                    .unwrap_or_default();
                vec![Value::StringArray(Some(pkgs))]
            }
            "cancelSync" | "cancelSyncAsUser" => {
                self.enforce_permission("android.permission.WRITE_SYNC_SETTINGS")?;
                if method.name == "cancelSyncAsUser" {
                    let user = args.get(3).and_then(Value::as_int).unwrap_or(-2);
                    self.enforce_cross_user(user)?;
                }
                let account = account_pair(args.first());
                let authority = args.get(1).and_then(Value::as_str);
                if let Some(sync) = &self.sync {
                    let mut sync = sync
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sync.cancel_sync(account.as_ref(), authority);
                    deliveries.extend(sync.take_deliveries());
                }
                Vec::new()
            }
            "cancelRequest" => {
                if let Some(req) = args.first().and_then(Value::as_parcelable) {
                    if req.field(3).and_then(Value::as_int).unwrap_or(0) != 0 {
                        self.enforce_permission("android.permission.WRITE_SYNC_SETTINGS")?;
                    }
                    let account = account_pair(req.field(8));
                    let authority = req.field(9).and_then(Value::as_str);
                    if let Some(sync) = &self.sync {
                        let mut sync = sync
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        sync.cancel_sync(account.as_ref(), authority);
                        deliveries.extend(sync.take_deliveries());
                    }
                }
                Vec::new()
            }
            "isSyncActive" => {
                self.enforce_permission("android.permission.READ_SYNC_STATS")?;
                let account = account_pair(args.first());
                let authority = args.get(1).and_then(Value::as_str);
                let active = self.sync.as_ref().is_some_and(|sync| {
                    sync.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .is_sync_active(account.as_ref(), authority)
                });
                vec![Value::Bool(active)]
            }
            "isSyncPending" | "isSyncPendingAsUser" => {
                self.enforce_permission("android.permission.READ_SYNC_STATS")?;
                if method.name == "isSyncPendingAsUser" {
                    let user = args.get(3).and_then(Value::as_int).unwrap_or(-2);
                    self.enforce_cross_user(user)?;
                }
                let account = account_pair(args.first());
                let authority = args.get(1).and_then(Value::as_str);
                let pending = self.sync.as_ref().is_some_and(|sync| {
                    sync.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .is_sync_pending(account.as_ref(), authority)
                });
                vec![Value::Bool(pending)]
            }
            "getPeriodicSyncs" => {
                self.enforce_permission("android.permission.READ_SYNC_SETTINGS")?;
                let Some(account) = account_pair(args.first()) else {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "Account must not be null",
                    ));
                };
                let authority = args.get(1).and_then(Value::as_str).unwrap_or_default();
                if authority.is_empty() {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "Authority must not be empty.",
                    ));
                }
                let key = (account.0.clone(), account.1.clone(), authority.to_string());
                let items: Vec<Value> = self
                    .periodic_syncs
                    .get(&key)
                    .into_iter()
                    .flatten()
                    .map(|entry| {
                        Value::Parcelable(Parcelable::ordered(
                            "android.content.PeriodicSync",
                            vec![
                                Value::Parcelable(Parcelable::ordered(
                                    "android.accounts.Account",
                                    vec![
                                        Value::Str(Some(account.0.clone())),
                                        Value::Str(Some(account.1.clone())),
                                        Value::Str(None),
                                    ],
                                )),
                                Value::Str(Some(authority.to_string())),
                                Value::Bundle(Some(entry.extras.clone())),
                                Value::Long(entry.period),
                                Value::Long(entry.flex_time),
                            ],
                        ))
                    })
                    .collect();
                vec![Value::List(Some(items))]
            }
            "addPeriodicSync" => {
                self.enforce_permission("android.permission.WRITE_SYNC_SETTINGS")?;
                let Some(account) = account_pair(args.first()) else {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "Account must not be null",
                    ));
                };
                let authority = args.get(1).and_then(Value::as_str).unwrap_or_default();
                if authority.is_empty() {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "Authority must not be empty.",
                    ));
                }
                let extras = args
                    .get(2)
                    .and_then(Value::as_bundle)
                    .cloned()
                    .unwrap_or_default();
                let requested = args.get(3).and_then(Value::as_long).unwrap_or(0);
                let period = requested.max(900);
                let flex_time = period / 10;
                let key = (account.0, account.1, authority.to_string());
                let entries = self.periodic_syncs.entry(key).or_default();
                if let Some(existing) = entries.iter_mut().find(|entry| entry.extras == extras) {
                    existing.period = period;
                    existing.flex_time = flex_time;
                } else {
                    entries.push(PeriodicSyncEntry {
                        extras,
                        period,
                        flex_time,
                    });
                }
                Vec::new()
            }
            "removePeriodicSync" => {
                self.enforce_permission("android.permission.WRITE_SYNC_SETTINGS")?;
                let Some(account) = account_pair(args.first()) else {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "Account must not be null",
                    ));
                };
                let authority = args.get(1).and_then(Value::as_str).unwrap_or_default();
                if authority.is_empty() {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "Authority must not be empty.",
                    ));
                }
                let extras = args
                    .get(2)
                    .and_then(Value::as_bundle)
                    .cloned()
                    .unwrap_or_default();
                let key = (account.0, account.1, authority.to_string());
                if let Some(entries) = self.periodic_syncs.get_mut(&key) {
                    entries.retain(|entry| entry.extras != extras);
                    if entries.is_empty() {
                        self.periodic_syncs.remove(&key);
                    }
                }
                Vec::new()
            }
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries,
        })
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.retained)
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.released)
    }
}

/// Encode a `Bundle` reply for evidence.
#[must_use]
pub fn bundle_summary(bundle: &Bundle) -> String {
    let parts: Vec<String> = bundle
        .entries
        .iter()
        .map(|(k, v)| format!("{k}={v:?}"))
        .collect();
    format!("{{{}}}", parts.join(", "))
}

/// A `Parcelable` for the `android.net.Uri` argument (curated).
#[must_use]
pub fn uri(s: impl Into<String>) -> Parcelable {
    Parcelable::ordered("android.net.Uri", vec![Value::Str(Some(s.into()))])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_config_returns_an_empty_hash_map_bundle() {
        // W134-A: `Settings$NameValueCache.getStringsForPrefix` reads the
        // `LIST_config` reply's `value` key as a `HashMap` (parcel `VAL_MAP`).
        // The reference API-34 image has no DeviceConfig entries, so the
        // honest answer is a well-formed empty map; `DeviceConfig.getProperties`
        // then yields an empty `Properties` instead of failing the inflate.
        let mut state = SettingsState::new();
        let mut extras = Bundle::new();
        extras.put("_prefix", Value::Str(Some("textclassifier/".into())));
        let bundle = state.call("LIST_config", "", Some(&extras)).unwrap();
        let value = bundle.get("value").expect("value key");
        match value {
            Value::Map(Some(entries)) => assert!(entries.is_empty()),
            other => panic!("expected an empty map, got {other:?}"),
        }
    }

    #[test]
    fn list_config_filters_by_prefix() {
        let mut state = SettingsState::new();
        state
            .config
            .insert("textclassifier/foo".into(), "bar".into());
        state.config.insert("other/baz".into(), "qux".into());
        let mut extras = Bundle::new();
        extras.put("_prefix", Value::Str(Some("textclassifier/".into())));
        let bundle = state.call("LIST_config", "", Some(&extras)).unwrap();
        let Value::Map(Some(entries)) = bundle.get("value").unwrap() else {
            panic!("expected map");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].0,
            crate::value::DynamicValue::String(Some("textclassifier/foo".into()))
        );
    }

    #[test]
    fn config_put_delete_and_sync_mode_round_trip() {
        let mut state = SettingsState::new();
        let mut extras = Bundle::new();
        extras.put("value", Value::Str(Some("1".into())));
        state
            .call("PUT_config", "namespace/key", Some(&extras))
            .unwrap();
        let bundle = state.call("GET_config", "namespace/key", None).unwrap();
        assert_eq!(
            bundle.get("value"),
            Some(&Value::Str(Some("1".into())))
        );

        let mut sync = Bundle::new();
        sync.put("_disabled_mode", Value::Int(2));
        state
            .call("SET_SYNC_DISABLED_MODE_config", "", Some(&sync))
            .unwrap();
        let bundle = state
            .call("GET_SYNC_DISABLED_MODE_config", "", None)
            .unwrap();
        assert_eq!(
            bundle.get("config_get_sync_disabled_mode_return"),
            Some(&Value::Int(2))
        );

        state.call("DELETE_config", "namespace/key", None).unwrap();
        assert!(!state.config.contains_key("namespace/key"));
    }

    #[test]
    fn seeded_keys_match_settings_keys_tsv() {
        let state = SettingsState::new();
        assert_eq!(
            state.get(Namespace::System, "auto_caps").as_deref(),
            Some("1")
        );
        assert_eq!(
            state.get(Namespace::System, "show_password").as_deref(),
            Some("1")
        );
        assert_eq!(
            state.get(Namespace::Global, "force_resizable_activities"),
            None
        );
        assert_eq!(
            state.get(Namespace::Global, "render_shadows_in_compositor"),
            None
        );
    }

    #[test]
    fn get_returns_value_bundle_and_generation_memintarray() {
        let mut state = SettingsState::new();
        let bundle = state.call("GET_system", "auto_caps", None).unwrap();
        assert_eq!(bundle.get("value").and_then(Value::as_str), Some("1"));
        let generation = bundle
            .get("generation")
            .and_then(Value::as_parcelable)
            .expect("generation parcelable");
        assert_eq!(generation.class(), Some("android.util.MemoryIntArray"));
        // The fd is handed out once per namespace.
        let again = state.call("GET_system", "auto_caps", None).unwrap();
        assert!(again.get("generation").is_none());
    }

    #[test]
    fn put_updates_value_and_bumps_generation() {
        let mut state = SettingsState::new();
        let before = state.generation(Namespace::Global);
        let mut extras = Bundle::new();
        extras.put("value", Value::Str(Some("42".into())));
        state.call("PUT_global", "answer", Some(&extras)).unwrap();
        assert_eq!(
            state.get(Namespace::Global, "answer").as_deref(),
            Some("42")
        );
        assert_eq!(state.generation(Namespace::Global), before + 1);
        // A real change resets the generation-fd hand-out.
        let bundle = state.call("GET_global", "answer", None).unwrap();
        assert_eq!(bundle.get("value").and_then(Value::as_str), Some("42"));
        assert!(bundle.get("generation").is_some());
    }

    #[test]
    fn change_count_is_exactly_one_per_real_change() {
        // "observer fires once per change, never spuriously" at the state
        // machine level: a GET never records a change, a PUT records exactly
        // one, and a failed/unknown method records none.
        let mut state = SettingsState::new();
        assert!(state.changes.is_empty());
        state
            .call("GET_global", "animator_duration_scale", None)
            .unwrap();
        assert!(state.changes.is_empty(), "a read is not a change");
        let mut extras = Bundle::new();
        extras.put("value", Value::Str(Some("1".into())));
        state.call("PUT_global", "k", Some(&extras)).unwrap();
        assert_eq!(state.changes.len(), 1, "one PUT is one change");
        state.call("GET_global", "k", None).unwrap();
        assert_eq!(state.changes.len(), 1, "a read after a change adds none");
        state.call("PUT_global", "k", Some(&extras)).unwrap();
        assert_eq!(state.changes.len(), 2, "a second PUT is a second change");
    }

    #[test]
    fn unknown_provider_method_is_structured() {
        let mut state = SettingsState::new();
        let err = state.call("DROP_global", "x", None).unwrap_err();
        assert_eq!(err.code(), crate::codes::UNSUPPORTED_ANDROID_API);
    }

    #[test]
    fn injected_generation_backing_is_used() {
        let state = SettingsState::with_generation(Box::new(InMemoryGeneration::new()));
        assert_eq!(state.generation(Namespace::Secure), 0);
    }

    #[test]
    fn delete_removes_row_and_notifies() {
        let mut state = SettingsState::new();
        state.put(Namespace::System, "time_12_24", "24");
        let before = state.generation(Namespace::System);
        let _ = state.take_pending_notifications();
        assert!(state.delete(Namespace::System, "time_12_24"));
        assert_eq!(state.get(Namespace::System, "time_12_24"), None);
        assert_eq!(state.generation(Namespace::System), before + 1);
        assert_eq!(
            state.take_pending_notifications(),
            vec![(Namespace::System, "time_12_24".to_string())]
        );
        assert!(!state.delete(Namespace::System, "time_12_24"));
        assert!(state.take_pending_notifications().is_empty());
    }

    #[test]
    fn provider_delete_method_and_core_dirty() {
        let mut state = SettingsState::new();
        let mut extras = Bundle::new();
        extras.put("value", Value::Str(Some("1".into())));
        state
            .call(
                "PUT_global",
                "debug_view_attributes",
                Some(&extras),
            )
            .unwrap();
        assert!(state.take_core_settings_dirty());
        state.call("PUT_system", "auto_caps", Some(&extras)).unwrap();
        assert!(!state.take_core_settings_dirty());
        state.call("DELETE_global", "debug_view_attributes", None).unwrap();
        assert_eq!(state.get(Namespace::Global, "debug_view_attributes"), None);
        assert!(state.take_core_settings_dirty());
    }

    #[test]
    fn observer_deliveries_match_descendant_uri() {
        let mut state = SettingsState::new();
        state.observers.push(ContentObserverEntry {
            uri: "content://settings/system/time_12_24".into(),
            descendants: true,
            binder: 42,
            user_handle: 0,
        });
        let deliveries = observer_deliveries(
            &state,
            &["content://settings/system/time_12_24".into()],
            None,
            false,
            0,
            0,
        );
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].target.0, 42);
        assert_eq!(deliveries[0].interface, "android.database.IContentObserver");
        assert_eq!(deliveries[0].method, "onChangeEtc");
        assert!(observer_deliveries(
            &state,
            &["content://settings/system/auto_caps".into()],
            None,
            false,
            0,
            0,
        )
        .is_empty());
    }
}
