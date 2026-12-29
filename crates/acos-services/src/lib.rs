//! # acos-services — the in-process Android system services
//!
//! ACOS runs the real Android 14 framework bytecode on a Rust VM. The framework's
//! AIDL proxies write real `Parcel` bytes through a single native
//! (`BinderProxy.transactNative`); this crate is the other end. It answers those
//! transactions **in process** with pure-Rust service state machines, so it has
//! no dependency on the VM: it only sees typed values and `Parcel` buffers, and
//! is therefore unit-testable today.
//!
//! The later native layer calls:
//!
//! ```text
//! ServiceHost::transact(binder_handle, code, &mut data, &mut reply, flags) -> Result<()>
//! ```
//!
//! ## Design
//!
//! * [`host::ServiceHost`] owns the [`acos_parcel::BinderRegistry`] and the
//!   service objects. It dispatches on the **interface token** in the request
//!   parcel and looks up `(descriptor, code)` in the tables decoded by
//!   [`acos_aidl`] from the real boot DEX — there is no hand-typed code table.
//! * [`codec`] reads the arguments in the mechanically-decoded
//!   [`acos_aidl::WireOp`] order, so a handler cannot write fields out of order.
//! * [`parcelable`] holds the field-order codecs, transcribed from the
//!   framework's own `writeToParcel` bytecode (see its `scan` oracle).
//! * Services are constructed **lazily** on first `checkService`/`transact`, so
//!   merely hosting the launch set costs almost nothing.
//! * Unknown `(descriptor, code)` pairs are a structured
//!   [`error::codes::UNSUPPORTED_ANDROID_API`], never a default success.
//! * A per-call trace ([`trace`]) feeds the agent evidence stream; it is off by
//!   default.
//!
//! ## Scope
//!
//! This crate owns `registry`, `pms`, `atms`, `provider`, `display` and the
//! small services. `IWindowManager`/`IWindowSession`/`IWindow` and the IME
//! interfaces are owned by the concurrent `acos-wm` agent and are reported as
//! [`registry::owner_of`] (`acos-wm`), never faked.

#![forbid(unsafe_code)]

pub mod account;
pub mod alarm_manager; // J1c: IAlarmManager honest core state (records, AlarmClockInfo)
pub mod a11y_bind; // MODA11Y2: system -> app AccessibilityService bind
pub mod a11y_event;
pub mod a11y_config; // MODA11Y6: <accessibility-service> meta-data -> capabilities
pub mod a11y_native; // MODA11YNATIVE: gesture steps + HardwareBuffer payloads
pub mod ams;
pub mod animation;
pub mod apk_facts; // PERF-REL3b: one APK open per launch facts set (manifest, budget)
pub mod apk_verify;
pub mod atms;
pub mod capability_prompts; // v0.6.1: on-demand capability prompts for humans and agents
pub mod client_transaction; // MPROC6: host-built launch transactions (ADR-0029)
pub mod clipboard;
pub mod codec;
pub mod compositor_client;
pub mod connectivity; // NET1: IConnectivityManager default network + callbacks
pub mod core_module; // ADR-0029: today's registrations as the always-attached `core` module
pub mod cursor;
pub mod declared;
pub mod display;
pub mod display_events;
pub mod download_provider;
pub mod error;
pub mod exception;
pub mod external_storage;
pub mod extras;
pub mod fill_in; // PIFILLIN: `Intent.fillIn`, the one implementation (AOSP rules)
pub mod frame_hash;
pub mod host;
pub mod ime;
pub mod ime_wire;
pub mod input;
pub mod input_channel;
pub mod instrumentation;
pub mod intents;
pub mod job_bind;
pub mod job_info; // J1a: JobInfo wire codec (image order, raw bytes kept)
pub mod job_scheduler; // J1a/J1b: IJobScheduler pending list + schedule validation
pub mod keychars; // W16: stock KeyCharacterMap (KCM) -> native parcel
pub mod manifest_resolve; // W27: MAIN/LAUNCHER resolution incl. <activity-alias>
pub mod media_provider;
pub mod misc;
pub mod module;
pub mod modules; // ADR-0029: the shipped non-core modules
pub mod native_libs; // W17: APK x86_64 libs -> per-run nativeLibraryDir
pub mod netd; // the relay's control surface: protocol, client, `acos_net`'s schema
pub mod network; // ADR-0029/NET5: which network profile this session attached
pub mod package_installer;
pub mod parcel_dump; // WV2: ACOS_PARCEL_DUMP=<path> reply byte dump
pub mod parcelable;
// SYSUI3B: the platform permission catalog (AOSP labels/groups/descriptions).
pub mod permission_catalog;
pub mod pending_intent; // MODNOTIF4: PendingIntent sender records + the IIntentSender nodes
pub mod permissions; // MODNOTIF2: the one runtime-permission table
pub mod picker_provider; // Tier 1 Slice B: host-backed content://com.acos.picker/... provider
pub mod pip_bounds;
pub mod pms;
pub mod projection;
pub mod shared_libraries;
pub mod provider;
pub mod refs; // BINDERREF2: the guest-binder registration ledger (host strong refs)
pub mod registry;
pub mod sensors; // MODSENS: native sensorservice (SensorManager/SensorEventConnection)
pub mod service_bind; // MPROC8: host-side ActiveServices for a guest bindService
pub mod service_start;
pub mod shared_storage;
pub mod shell;
pub mod shell_permissions;
pub mod uri_grants;
pub mod status_strip;
pub mod surface_client;
pub mod time_detector;
pub mod trace;
// ADR-0031: the `webviewupdate` peer (`IWebViewUpdateService`).
pub mod value;
pub mod ui_automation;
pub mod webview;
pub mod window_bind;
pub mod window_session;
pub mod wms;

pub use error::{codes, Result, ServiceError};
pub use host::{
    CallResult, DeliveryWake, GuestCommand, PendingDelivery, ServiceHost, ServiceObject,
    UnsupportedNote, Wiring,
};
pub use module::{
    Module, ModuleConfig, ModuleManifest, ModuleRegistry, ModuleReport, ModuleSpec, Profile,
};
pub use parcelable::{FieldOp, ParcelableSpec, Verification};
pub use value::{Bundle, Parcelable, Value};

/// Resolve a repo-relative path from the install root, the CWD or the crate
/// manifest dir.
///
/// Tests run with the crate directory as their CWD, so the fixture/DEX paths in
/// the repo root are found by walking ancestors. An installed ACOS resolves them
/// against `$ACOS_HOME` first (REL1a). The runtime never depends on this: in
/// production the native layer passes explicit paths.
#[must_use]
pub fn workspace_path(rel: &str) -> Option<std::path::PathBuf> {
    let mut bases = Vec::new();
    if let Some(home) = std::env::var_os("ACOS_HOME") {
        if !home.is_empty() {
            let home = std::path::PathBuf::from(home);
            let candidate = home.join(rel);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        bases.push(cwd);
    }
    if let Some(dir) = option_env!("CARGO_MANIFEST_DIR") {
        bases.push(std::path::PathBuf::from(dir));
    }
    for base in bases {
        for ancestor in base.ancestors() {
            let candidate = ancestor.join(rel);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(test)]
pub(crate) mod test_env {
    use std::ffi::{OsStr, OsString};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, MutexGuard};

    static ENV_LOCK: Mutex<()> = Mutex::new(());
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    pub(crate) struct EnvGuard {
        _lock: MutexGuard<'static, ()>,
        saved: Vec<(&'static str, Option<OsString>)>,
    }

    impl EnvGuard {
        pub(crate) fn new(vars: &[&'static str]) -> Self {
            let lock = ENV_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let saved = vars.iter().map(|&k| (k, std::env::var_os(k))).collect();
            Self { _lock: lock, saved }
        }

        pub(crate) fn set(&self, key: &str, value: impl AsRef<OsStr>) {
            std::env::set_var(key, value);
        }

        pub(crate) fn remove(&self, key: &str) {
            std::env::remove_var(key);
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, old) in self.saved.iter().rev() {
                match old {
                    Some(val) => std::env::set_var(key, val),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    pub(crate) struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        pub(crate) fn new(prefix: &str) -> Self {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "acos-{prefix}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }

        pub(crate) fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}
