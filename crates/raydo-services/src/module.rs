//! Service modules: attachable Android building blocks (ADR-0029).
//!
//! Today's service set is one **module** (`core`) that is always attached. A
//! module owns a set of Android system pieces (ServiceManager names, content
//! providers, broadcasts, windows, system apps), carries a manifest that says
//! what it provides, what it requires, which profiles it supports and what it
//! costs, and is attached to / detached from a session through one interface:
//!
//! ```text
//! attach(host, profile, config) -> Result<()>
//! detach(host)                  -> Result<()>
//! control(op, args)             -> Result<Value>
//! report()                      -> ModuleReport
//! ```
//!
//! `attach` sits on the existing [`ServiceHost::register`] seam. `detach` uses
//! [`ServiceHost::begin_scope`]/[`ServiceHost::end_scope`], so *every*
//! registration the module made (services, aux binders, dynamic nodes, aliases)
//! is rolled back as a unit: a detached module leaves no registration, no
//! dynamic node and no queued delivery behind. Threads and fds a module opened
//! are its own responsibility and are measured by the conformance kit
//! ([`conformance`]).
//!
//! ## Tombstones
//!
//! A name that a real phone publishes but this build has no module for must
//! never answer a silent `null` that an app reads as a working phone. The
//! [`TOMBSTONES`] table names those names, the module that will own them, and —
//! per name — what the AOSP client code does with a **null** binder today. Where
//! a present-but-throwing binder is safe (AOSP only stores the proxy during
//! initialization) the name answers with a tombstone that always reports
//! [`ServiceError::ModuleUnavailable`]: `UNSUPPORTED_ANDROID_API` naming the
//! module and the attach call. Where AOSP needs the missing service to stay
//! `null` (it builds a working "disabled" manager from it, or the client source
//! is not in the offline AOSP tree and a throwing binder is unverified) the name
//! keeps answering `null` and is reported as `off` with that reason.
//!
//! [`ServiceManager`]: https://android.googlesource.com/platform/frameworks/base/+/refs/tags/android-14.0.0_r1/core/java/android/os/ServiceManager.java

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use serde_json::{json, Value};

use crate::error::{Result, ServiceError};
use crate::host::{
    FirstUseHookOutcome, RegistrationScope, ServiceHost, ServiceObject,
};

/// The five profiles a module can be attached with (ADR-0029 item 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Profile {
    /// Not attached: the framework takes its real "missing" path and every reply
    /// says the module is off.
    Off,
    /// Fixed, documented answers (no behaviour, but no lie either).
    Stub,
    /// The agent drives the state (`control` ops).
    Scripted,
    /// A real implementation.
    Real,
    /// Opt-in stock microG Services and Companion profile. Staging is
    /// reserved; activation stays fail-closed until authenticated activation is
    /// installed.
    Microg,
}

impl Profile {
    /// Every profile, weakest first.
    pub const ALL: [Profile; 5] = [
        Profile::Off,
        Profile::Stub,
        Profile::Scripted,
        Profile::Real,
        Profile::Microg,
    ];

    /// The wire/CLI spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Off => "off",
            Profile::Stub => "stub",
            Profile::Scripted => "scripted",
            Profile::Real => "real",
            Profile::Microg => "microg",
        }
    }

    /// Parse the wire/CLI spelling (`--service wifi:scripted`).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Profile::ALL
            .into_iter()
            .find(|profile| profile.as_str() == value)
    }

    /// `true` when the profile leaves the module attached.
    #[must_use]
    pub fn is_attached(self) -> bool {
        self != Profile::Off
    }
}

impl core::fmt::Display for Profile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// When a module can be attached (ADR-0029 item 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachMode {
    /// Only while the session is being created (`raydo_launch {services: [...]}`).
    AtLaunch,
    /// At launch **and** on a live session (`raydo_services {op: "attach"}`).
    Hot,
}

impl AttachMode {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            AttachMode::AtLaunch => "at-launch",
            AttachMode::Hot => "hot",
        }
    }
}

/// The security class of a module: what it needs in order to exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecurityClass {
    /// Pure in-process service state, no host access.
    InProcess,
    /// Needs a host tool (a relay, the shared Chromium) through the host broker.
    HostTool,
    /// Needs elevated capability inside the session sandbox.
    Privileged,
}

impl SecurityClass {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SecurityClass::InProcess => "in-process",
            SecurityClass::HostTool => "host-tool",
            SecurityClass::Privileged => "privileged",
        }
    }
}

/// A module's declared RAM and startup budget (ADR-0029 item 1).
///
/// The conformance kit checks the RAM figure against the measured attach cost
/// and the density run; a module whose budget is exceeded fails the kit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// Resident memory the attached module may add, in MiB.
    pub ram_mib: u32,
    /// Attach-to-first-answer startup time the module may add, in ms.
    pub startup_ms: u32,
}

/// One `ServiceManager` name a module provides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServiceProvide {
    /// `ServiceManager` name (`vibrator_manager`).
    pub name: &'static str,
    /// AIDL interface descriptor the client proxy writes in its interface token.
    pub descriptor: &'static str,
}

/// A control operation a module accepts (`raydo_service_ctl {module, op, args}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlOp {
    /// Operation name (`set_online`).
    pub name: &'static str,
    /// One-line description of its arguments, for the generated docs.
    pub args: &'static str,
}

/// A framework initializer the **guest process** must run before any app code
/// (`Application.onCreate`), for a manager AOSP's own process bootstrap does not
/// install.
///
/// AOSP's per-process bootstrap is `ActivityThread.main` ->
/// `ActivityThread.initializeMainlineModules()`
/// (`base/core/java/android/app/ActivityThread.java:8601-8610`; image authority:
/// `framework/classes.dex` `ActivityThread.main` insn 001c). It installs the
/// telephony, stats, media platform + media, Bluetooth, NFC and DeviceConfig
/// managers in **every** app process, before BIND_APPLICATION. The guest
/// launcher runs that same framework call once per process (REFAPPBOOT), so those
/// managers are never a module's job: their setters throw
/// `IllegalStateException` on a second call, and a module that declared one
/// would double-register.
///
/// This field therefore stays for the case AOSP does not cover — a manager a
/// mainline module's *own* process installs and no app-process bootstrap call
/// does. None is known today, so every manifest declares `&[]`; the mechanism is
/// kept because the alternative (a per-module branch in the launcher) is the
/// thing ADR-0029 item 1 forbids. When a module does declare one, the session
/// runs it in the guest once, before the app boots, and *only* while the module
/// is attached, because a manager installed without its module would hand the
/// app a binder nothing serves. The data lives in the manifest (never in a
/// per-module environment variable) and the guest side is one generic reflective
/// installer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessInitializer {
    /// Framework class holding the initializer (`android.telephony.TelephonyFrameworkInitializer`).
    pub class: &'static str,
    /// Static setter on that class (`setTelephonyServiceManager`).
    pub method: &'static str,
    /// The manager class the setter takes; constructed with its no-argument
    /// constructor (`android.os.TelephonyServiceManager`).
    pub manager: &'static str,
    /// The AOSP source that makes this necessary (file:line), quoted in the
    /// report so a reviewer can check the claim instead of trusting it.
    pub evidence: &'static str,
}

impl ProcessInitializer {
    /// The `class#method#manager` wire form the launcher forwards to the guest.
    #[must_use]
    pub fn wire(&self) -> String {
        format!("{}#{}#{}", self.class, self.method, self.manager)
    }

    /// The one-row description for the manifest/capability JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "class": self.class,
            "method": self.method,
            "manager": self.manager,
            "evidence": self.evidence,
        })
    }
}

/// Everything a module promises about itself (ADR-0029 item 1).
///
/// A manifest is static data: one row in the registry, never per-session. The
/// per-session state (which profile is attached) lives in the module object and
/// in [`ModuleReport`].
#[derive(Debug)]
pub struct ModuleManifest {
    /// Stable module id (`net.wifi`), used in API calls and verdicts.
    pub id: &'static str,
    /// Manifest version of this module implementation.
    pub version: &'static str,
    /// One line for the generated capability/limits tables.
    pub summary: &'static str,
    /// `ServiceManager` names (with their AIDL descriptors) the module provides.
    pub services: &'static [ServiceProvide],
    /// `ServiceManager` names this module **replaces** from `core`.
    ///
    /// A name listed here must also appear in [`Self::services`], must be a
    /// name `core` registers (ADR-0029 amendment: `notification`, `statusbar`,
    /// `permission` move out of `core` into their modules), and is served by
    /// `core` **only while the module is off**: attaching the module overwrites
    /// core's registration, detaching it restores it. A module may not replace
    /// a name another non-core module owns.
    pub replaces: &'static [&'static str],
    /// `PackageManager` system features the module makes available
    /// (`android.hardware.telephony`). Attach turns them on, detach off, so
    /// `hasSystemFeature` agrees with the attached set.
    pub features: &'static [&'static str],
    /// Framework initializers the guest process runs before `Application.onCreate`
    /// and that AOSP's per-process `ActivityThread.initializeMainlineModules()`
    /// does **not** install (see [`ProcessInitializer`]); empty for a module that
    /// needs none — which is every module today.
    pub process_initializers: &'static [ProcessInitializer],
    /// Content-provider authorities the module provides.
    pub providers: &'static [&'static str],
    /// Broadcasts the module starts or answers.
    pub broadcasts: &'static [&'static str],
    /// Window types (layer stack) the module owns.
    pub windows: &'static [&'static str],
    /// System apps the module installs.
    pub system_apps: &'static [&'static str],
    /// Module ids that must be attached first.
    pub requires: &'static [&'static str],
    /// Host tools the module needs (`pasta`, `chrome-headless-shell`).
    pub requires_host_tools: &'static [&'static str],
    /// Profiles this module implements. `off` is always possible and is not
    /// listed; `stub`/`scripted`/`real` are listed only when implemented.
    pub profiles: &'static [Profile],
    /// Declared cost.
    pub budget: Budget,
    /// Whether it can be attached to a live session.
    pub attach: AttachMode,
    /// Control operations (`scripted` state).
    pub controls: &'static [ControlOp],
    /// What it needs from the sandbox.
    pub security: SecurityClass,
}

impl ModuleManifest {
    /// Check the manifest against the rules the conformance kit enforces
    /// (ADR-0029 item 7: "manifest valid").
    ///
    /// Every rule here is a test that would otherwise only fail much later, at
    /// attach time or in an agent's verdict: an empty id, a duplicate service
    /// name, a `real` profile a module does not implement, a budget of zero.
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.id.is_empty() {
            return Err("module id is empty".into());
        }
        if !self
            .id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        {
            return Err(format!(
                "module id {:?} must be lowercase ascii letters/digits/'.'/'-'",
                self.id
            ));
        }
        if self.version.is_empty() {
            return Err(format!("module {:?}: version is empty", self.id));
        }
        if self.summary.is_empty() {
            return Err(format!("module {:?}: summary is empty", self.id));
        }
        if self.services.is_empty()
            && self.providers.is_empty()
            && self.broadcasts.is_empty()
            && self.windows.is_empty()
            && self.system_apps.is_empty()
        {
            return Err(format!(
                "module {:?} provides nothing (no service, provider, broadcast, window or system app)",
                self.id
            ));
        }
        let mut seen_names: Vec<&str> = Vec::new();
        for service in self.services {
            if service.name.is_empty() || service.descriptor.is_empty() {
                return Err(format!(
                    "module {:?}: service entry {service:?} needs a name and a descriptor",
                    self.id
                ));
            }
            if seen_names.contains(&service.name) {
                return Err(format!(
                    "module {:?}: service name {:?} is listed twice",
                    self.id, service.name
                ));
            }
            seen_names.push(service.name);
        }
        let mut seen_profiles: Vec<Profile> = Vec::new();
        for profile in self.profiles {
            if *profile == Profile::Off {
                return Err(format!(
                    "module {:?}: `off` is implicit and must not be listed in profiles",
                    self.id
                ));
            }
            if seen_profiles.contains(profile) {
                return Err(format!(
                    "module {:?}: profile {profile} is listed twice",
                    self.id
                ));
            }
            seen_profiles.push(*profile);
        }
        if self.budget.ram_mib == 0 {
            return Err(format!(
                "module {:?}: budget.ram_mib must be > 0 (a module that cannot say what it costs cannot be scheduled)",
                self.id
            ));
        }
        if self.budget.startup_ms == 0 {
            return Err(format!(
                "module {:?}: budget.startup_ms must be > 0",
                self.id
            ));
        }
        let mut seen_initializers: Vec<&str> = Vec::new();
        for initializer in self.process_initializers {
            if initializer.class.is_empty()
                || initializer.method.is_empty()
                || initializer.manager.is_empty()
            {
                return Err(format!(
                    "module {:?}: process initializer {initializer:?} needs a class, a method and a manager class",
                    self.id
                ));
            }
            if !initializer.class.contains('.') || !initializer.manager.contains('.') {
                return Err(format!(
                    "module {:?}: process initializer {:?} needs fully qualified class names",
                    self.id, initializer.class
                ));
            }
            if initializer.evidence.is_empty() {
                return Err(format!(
                    "module {:?}: process initializer {:?} has no AOSP evidence",
                    self.id, initializer.class
                ));
            }
            if seen_initializers.contains(&initializer.class) {
                return Err(format!(
                    "module {:?}: process initializer {:?} is listed twice",
                    self.id, initializer.class
                ));
            }
            seen_initializers.push(initializer.class);
        }
        let mut seen_ops: Vec<&str> = Vec::new();
        for op in self.controls {
            if op.name.is_empty() {
                return Err(format!("module {:?}: a control op has no name", self.id));
            }
            if seen_ops.contains(&op.name) {
                return Err(format!(
                    "module {:?}: control op {:?} is listed twice",
                    self.id, op.name
                ));
            }
            seen_ops.push(op.name);
        }
        for replaced in self.replaces {
            if !seen_names.contains(replaced) {
                return Err(format!(
                    "module {:?}: replaces {:?} but does not provide it; a replaced name must be one of its own services",
                    self.id, replaced
                ));
            }
            if self.id == "core" {
                return Err(
                    "module \"core\": core cannot replace a name (it is the implementation being replaced)"
                        .into(),
                );
            }
        }
        if self.controls.is_empty() && self.profiles.contains(&Profile::Scripted) {
            return Err(format!(
                "module {:?}: declares the scripted profile but no control ops",
                self.id
            ));
        }
        Ok(())
    }

    /// The profiles this module accepts, `off` included.
    #[must_use]
    pub fn profiles_with_off(&self) -> Vec<Profile> {
        let mut profiles = vec![Profile::Off];
        profiles.extend_from_slice(self.profiles);
        profiles
    }

    /// Whether `profile` is implemented.
    #[must_use]
    pub fn supports(&self, profile: Profile) -> bool {
        profile == Profile::Off || self.profiles.contains(&profile)
    }

    /// The generated one-row capability description.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "version": self.version,
            "summary": self.summary,
            "attach": self.attach.as_str(),
            "profiles": self.profiles_with_off().iter().map(|p| p.as_str()).collect::<Vec<_>>(),
            "provides": {
                "features": self.features,
                "services": self.services.iter().map(|s| json!({
                    "name": s.name,
                    "descriptor": s.descriptor,
                })).collect::<Vec<_>>(),
                "providers": self.providers,
                "broadcasts": self.broadcasts,
                "windows": self.windows,
                "system_apps": self.system_apps,
            },
            "process_initializers": self
                .process_initializers
                .iter()
                .map(ProcessInitializer::to_json)
                .collect::<Vec<_>>(),
            "requires": self.requires,
            "requires_host_tools": self.requires_host_tools,
            "budget": {
                "ram_mib": self.budget.ram_mib,
                "startup_ms": self.budget.startup_ms,
                // ADR-0029 item 7: the manifest's budget is an estimate until
                // the batched ART memory run measures it. The reply must not
                // present an estimate as a measurement.
                "basis": "estimated",
            },
            "security": self.security.as_str(),
            "controls": self.controls.iter().map(|op| json!({
                "op": op.name,
                "args": op.args,
            })).collect::<Vec<_>>(),
        })
    }
}

/// One `services:` entry from a launch request or scenario.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleSpec {
    /// Module id.
    pub id: String,
    /// Requested profile (`off` detaches).
    pub profile: Profile,
    /// Module-specific configuration (launch config, scripted state).
    pub config: ModuleConfig,
    /// Why the launcher added this spec itself (never read from JSON input).
    pub auto: Option<String>,
}

impl ModuleSpec {
    /// A spec at `profile` with no config.
    #[must_use]
    pub fn new(id: impl Into<String>, profile: Profile) -> Self {
        Self {
            id: id.into(),
            profile,
            config: ModuleConfig::default(),
            auto: None,
        }
    }

    /// Parse the CLI spelling `id[:profile][,config]` (`vibrator:scripted`,
    /// `vibrator:stub,{"x":1}`).
    ///
    /// An unknown profile or a config that is not a JSON object is an error,
    /// never a silent fallback: `wifi:rela` must not attach something the agent
    /// did not ask for, and `wifi:stub,enable` must not attach with defaults.
    pub fn parse(text: &str) -> Result<Self> {
        let (head, config) = match text.split_once(',') {
            Some((head, config)) => (head, Some(config)),
            None => (text, None),
        };
        let (id, profile) = match head.split_once(':') {
            Some((id, profile)) => (id, profile),
            None => (head, "real"),
        };
        if id.is_empty() {
            return Err(ServiceError::ModuleRejected {
                module: "<launch>",
                detail: format!("service spec {text:?} has no module id"),
            });
        }
        let Some(profile) = Profile::parse(profile) else {
            return Err(ServiceError::ModuleRejected {
                module: "<launch>",
                detail: format!(
                    "service spec {text:?} names unknown profile {profile:?}; use one of {}",
                    Profile::ALL
                        .iter()
                        .map(|p| p.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
        };
        let mut spec = Self::new(id, profile);
        if let Some(config) = config {
            let value: Value =
                serde_json::from_str(config).map_err(|error| ServiceError::ModuleRejected {
                    module: "<launch>",
                    detail: format!(
                        "service spec {text:?} has a config that is not JSON: {error}; use \
                         `id[:profile][,{{\"key\": value}}]`"
                    ),
                })?;
            spec.config = ModuleConfig::from_json("<launch>", &value)?;
        }
        Ok(spec)
    }

    /// Build a spec from the object form (`{id, profile, config}`).
    ///
    /// This is the launch request / scenario spelling; `null` and an absent
    /// profile mean the module's default profile, never a guess at a stronger
    /// one.
    pub fn from_json(value: &Value) -> Result<Self> {
        let Some(object) = value.as_object() else {
            return Err(ServiceError::ModuleRejected {
                module: "<launch>",
                detail: format!("services entry must be an object, got {value}"),
            });
        };
        for key in object.keys() {
            if !matches!(key.as_str(), "id" | "profile" | "config") {
                return Err(ServiceError::ModuleRejected {
                    module: "<launch>",
                    detail: format!(
                        "services entry has unknown field {key:?}; use only id, profile, config"
                    ),
                });
            }
        }
        let Some(id) = object.get("id").and_then(Value::as_str) else {
            return Err(ServiceError::ModuleRejected {
                module: "<launch>",
                detail: format!("services entry {value} has no string `id`"),
            });
        };
        if id.is_empty() {
            return Err(ServiceError::ModuleRejected {
                module: "<launch>",
                detail: "services entry has an empty `id`".to_string(),
            });
        }
        let mut spec = match object.get("profile") {
            None | Some(Value::Null) => Self::new(id, Profile::Real),
            Some(Value::String(profile)) => match Profile::parse(profile) {
                Some(profile) => Self::new(id, profile),
                None => {
                    return Err(ServiceError::ModuleRejected {
                        module: "<launch>",
                        detail: format!(
                            "profile {profile:?} is unknown; use one of {}",
                            Profile::ALL
                                .iter()
                                .map(|p| p.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    })
                }
            },
            Some(other) => {
                return Err(ServiceError::ModuleRejected {
                    module: "<launch>",
                    detail: format!("`profile` must be a string, got {other}"),
                })
            }
        };
        if let Some(config) = object.get("config") {
            spec.config = ModuleConfig::from_json("<launch>", config)?;
        }
        Ok(spec)
    }

    /// Parse a JSON array of specs (`services: [...]`) and validate the set.
    pub fn parse_list(value: &Value) -> Result<Vec<Self>> {
        let specs = match value {
            Value::Null => Ok(Vec::new()),
            Value::Array(items) => items.iter().map(Self::from_json).collect(),
            other => Err(ServiceError::ModuleRejected {
                module: "<launch>",
                detail: format!("`services` must be an array, got {other}"),
            }),
        }?;
        validate_specs(&specs)?;
        Ok(specs)
    }

    /// The launch-reply / verdict row for this request.
    #[must_use]
    pub fn to_json(&self) -> Value {
        if let Some(reason) = &self.auto {
            return json!({
                "id": self.id,
                "profile": self.profile.as_str(),
                "config": self.config.to_json(),
                "auto": reason,
            });
        }
        json!({
            "id": self.id,
            "profile": self.profile.as_str(),
            "config": self.config.to_json(),
        })
    }
}

/// Validate a service spec set before launch staging or session attach.
///
/// Refuses unknown modules, unsupported profiles, invalid `gms` config
/// (including scripted FCM config on the microG profile), and the exclusive
/// `gms`/`network` combinations. This is a pure read of the registry: it reads
/// no APK cache and makes no host change, so a refused launch stages nothing.
pub fn validate_specs(specs: &[ModuleSpec]) -> Result<()> {
    let registry = ModuleRegistry::standard();
    for spec in specs {
        let Some(manifest) = registry.manifest(&spec.id) else {
            return Err(ServiceError::ModuleRejected {
                module: "<launch>",
                detail: format!(
                    "unknown module {:?}; known modules: {}",
                    spec.id,
                    registry.ids().join(", ")
                ),
            });
        };
        if !manifest.supports(spec.profile) {
            return Err(ServiceError::ModuleRejected {
                module: manifest.id,
                detail: format!(
                    "profile {} is not implemented; this module implements {}",
                    spec.profile,
                    manifest
                        .profiles_with_off()
                        .iter()
                        .map(|profile| profile.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
        }
        if spec.id == crate::modules::gms::MODULE_ID {
            crate::modules::gms::validate_config(spec.profile, &spec.config)?;
        }
        if spec.id == crate::modules::network::MODULE_ID {
            crate::modules::network::validate_config(&spec.config)?;
        }
        if spec.id == crate::modules::permissions::MODULE_ID {
            crate::modules::permissions::validate_config(&spec.config)?;
        }
    }
    let gms_specs: Vec<&ModuleSpec> = specs
        .iter()
        .filter(|spec| spec.id == crate::modules::gms::MODULE_ID)
        .collect();
    let microg_count = gms_specs
        .iter()
        .filter(|spec| spec.profile == Profile::Microg)
        .count();
    if microg_count > 1 || (microg_count == 1 && gms_specs.len() > 1) {
        return Err(ServiceError::ModuleRejected {
            module: crate::modules::gms::MODULE_ID,
            detail: format!(
                "gms:microg is mutually exclusive with another gms profile (or another gms:microg entry) in one Session; select one gms spec per Session (got {} gms specs, {} microg)",
                gms_specs.len(),
                microg_count
            ),
        });
    }
    if microg_count == 1
        && specs.iter().any(|spec| {
            spec.id == crate::modules::network::MODULE_ID && spec.profile.is_attached()
        })
    {
        return Err(ServiceError::ModuleRejected {
            module: crate::modules::gms::MODULE_ID,
            detail: "gms:microg requires an offline Session: keep the network module off and remove the network spec".to_string(),
        });
    }
    Ok(())
}

/// The host APK files a session must install for the `real` and `microg`
/// modules in `specs` (ADR-0029: a manifest's `system_apps`).
///
/// A module that owns a system app names it in its manifest; the launcher needs
/// the **file** before the guest boots (the package table is how the framework
/// finds a provider), so this resolves each declared system app to its APK. It
/// is a pure function of the specs: no host, no module state, so the staging
/// step and the attach step cannot disagree.
///
/// An unknown module id or a module with no resolver is not an error here —
/// `attach` refuses it with the module's own message.
#[must_use]
pub fn system_apks(specs: &[ModuleSpec]) -> Vec<std::path::PathBuf> {
    let mut out: Vec<std::path::PathBuf> = Vec::new();
    for spec in specs {
        if !matches!(spec.profile, Profile::Real | Profile::Microg) {
            continue;
        }
        let Some(manifest) = ModuleRegistry::standard()
            .manifests()
            .into_iter()
            .find(|manifest| manifest.id == spec.id)
        else {
            continue;
        };
        for app in manifest.system_apps {
            let resolved = crate::modules::system_app_apk_for_profile(
                &spec.id,
                spec.profile,
                app,
                &spec.config,
            );
            if let Some(path) = resolved {
                if !out.contains(&path) {
                    out.push(path);
                }
            }
        }
    }
    out
}

/// One `real` or `microg` module's declared system app whose host APK is not
/// staged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingSystemApk {
    /// Module that needs it.
    pub module: &'static str,
    /// System package the manifest declares (`system_apps`).
    pub app: &'static str,
    /// Resolved host path that should hold the APK.
    pub path: std::path::PathBuf,
    /// How the caller can stage the missing APK.
    pub staging: String,
}

/// Return the first `real` or `microg` module system APK that is missing from
/// disk.
///
/// The launcher calls this before staging anything else, so a missing
/// `com.android.permissioncontroller` or `com.android.webview` provider is a
/// structured pre-guest refusal naming the missing piece and how to stage it,
/// never an I/O crash inside the staging loop or a fake success.
#[must_use]
pub fn missing_system_apk(specs: &[ModuleSpec]) -> Option<MissingSystemApk> {
    let registry = ModuleRegistry::standard();
    for spec in specs {
        if !matches!(spec.profile, Profile::Real | Profile::Microg) {
            continue;
        }
        let Some(manifest) = registry.manifests().into_iter().find(|m| m.id == spec.id) else {
            continue;
        };
        for app in manifest.system_apps {
            let resolved = crate::modules::system_app_apk_for_profile(
                &spec.id,
                spec.profile,
                app,
                &spec.config,
            );
            let missing = resolved
                .as_ref()
                .is_none_or(|path| !path.is_file());
            if !missing {
                continue;
            }
            let path = resolved.unwrap_or_else(|| std::path::PathBuf::from(app));
            let staging = staging_hint(manifest.id, app, &path);
            return Some(MissingSystemApk {
                module: manifest.id,
                app,
                path,
                staging,
            });
        }
    }
    None
}

fn staging_hint(module: &str, app: &str, path: &std::path::Path) -> String {
    if module == crate::modules::permissions::MODULE_ID {
        return format!(
            "stage the permission controller APK at {}: run \
             `RAYDO_APP_ONLY=permissioncontroller tools/build/build-apps.sh` (or \
             `tools/release/install.sh`), or point RAYDO_PERMISSION_CONTROLLER_APK at \
             a built permissioncontroller.apk, or set services config {{\"apk\": \"...\"}}; \
             the session needs the {} system app to answer requestPermissions",
            path.display(),
            app
        );
    }
    if module == crate::modules::gms::MODULE_ID {
        return format!(
            "stage the microG APKs at {}: run `tools/gms/fetch-microg.sh` to download and \
             verify the official microG Services and Companion releases into the host cache; \
             the session needs the {} package for the microg gms profile",
            path.display(),
            app
        );
    }
    if module == crate::modules::downloads::MODULE_ID {
        return format!(
            "extract the stock download provider to {}: run `tools/fetch/art-sysroot.sh`, or \
             point RAYDO_DOWNLOAD_PROVIDER_APK at a DownloadProvider.apk of an API 34 image; \
             DownloadManager needs the {} package",
            path.display(),
            app
        );
    }
    if module == crate::modules::media_projection::MODULE_ID {
        return format!(
            "stage the System UI APK at {}: run `RAYDO_BUILD_ONLY=systemui tools/build/build-apps.sh` \
             (or `tools/release/install.sh`), or point RAYDO_SYSTEMUI_APK at a built systemui.apk, \
             or set services config {{\"apk\": \"...\"}}; the session needs the {} consent activity \
             for MediaProjection",
            path.display(),
            app
        );
    }
    if module == crate::modules::webview::MODULE_ID {
        return format!(
            "stage the WebView provider APK at {}: run \
             `tools/build/build-webview-provider.sh --out fixtures/build/apps/webview-provider.apk` \
             (or `tools/release/install.sh`), or point RAYDO_WEBVIEW_PROVIDER_APK at a built \
             webview-provider.apk, or set services config {{\"provider_apk\": \"...\"}}; \
             the session needs the {} package for android.webkit.WebView",
            path.display(),
            app
        );
    }
    format!(
        "stage the {} system app APK at {} and pass its path in the module config",
        app,
        path.display()
    )
}

/// Per-session module configuration (`services: [{id, profile, config}]`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModuleConfig {
    values: serde_json::Map<String, Value>,
}

impl ModuleConfig {
    /// Wrap a JSON object.
    ///
    /// A non-object is refused (`ModuleRejected`) rather than ignored: an agent
    /// that passes `config: "enable"` instead of `config: {enable: [...]}` must
    /// learn that before the module silently attaches with defaults.
    pub fn from_json(module: &'static str, value: &Value) -> Result<Self> {
        match value {
            Value::Null => Ok(Self::default()),
            Value::Object(map) => Ok(Self {
                values: map.clone(),
            }),
            other => Err(ServiceError::ModuleRejected {
                module,
                detail: format!("config must be a JSON object, got {other}"),
            }),
        }
    }

    /// A raw value.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    /// A string value.
    #[must_use]
    pub fn string(&self, key: &str) -> Option<&str> {
        self.values.get(key).and_then(Value::as_str)
    }

    /// An array of strings (`{enable: ["com.app/.Service"]}`).
    #[must_use]
    pub fn string_array(&self, key: &str) -> Vec<String> {
        self.values
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The JSON form, for the launch reply and the verdict.
    #[must_use]
    pub fn to_json(&self) -> Value {
        Value::Object(self.values.clone())
    }

    /// True when nothing was configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// The honest state of one module in a session (ADR-0029 item 5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleReport {
    /// Module id (must equal the manifest's, checked by the kit).
    pub id: &'static str,
    /// Version from the manifest.
    pub version: &'static str,
    /// The profile it is attached with, `None` when detached.
    pub profile: Option<Profile>,
    /// Whether it is attached.
    pub attached: bool,
    /// Why it is not attached, or what is degraded while it is. Never empty for
    /// an unattached module: a report that cannot say why is not honest.
    pub reason: Option<String>,
    /// `ServiceManager` names it provides.
    pub services: Vec<&'static str>,
    /// Declared cost.
    pub budget: Budget,
    /// Attach mode.
    pub attach: AttachMode,
    /// Module ids it requires.
    pub requires: &'static [&'static str],
    /// The control operations it accepts.
    pub controls: Vec<&'static str>,
    /// Module-specific honest state (enabled services, connection and event
    /// counts). `None` for a module with nothing extra to say.
    pub details: Option<Value>,
}

impl ModuleReport {
    /// Build a report from a manifest and the current profile.
    #[must_use]
    pub fn of(manifest: &'static ModuleManifest, profile: Profile) -> Self {
        let attached = profile.is_attached();
        Self {
            id: manifest.id,
            version: manifest.version,
            profile: attached.then_some(profile),
            attached,
            reason: if attached {
                None
            } else {
                Some(format!(
                    "module is off; attach it: {}",
                    attach_call(manifest.id, default_profile(manifest))
                ))
            },
            services: manifest.services.iter().map(|s| s.name).collect(),
            budget: manifest.budget,
            attach: manifest.attach,
            requires: manifest.requires,
            controls: manifest.controls.iter().map(|op| op.name).collect(),
            details: None,
        }
    }

    /// The JSON form (launch reply, `raydo_services`, verdict.json).
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "version": self.version,
            "attached": self.attached,
            "profile": self.profile.map(Profile::as_str),
            "reason": self.reason,
            "attach": self.attach.as_str(),
            "services": self.services,
            "requires": self.requires,
            "controls": self.controls,
            "details": self.details,
            "budget": {
                "ram_mib": self.budget.ram_mib,
                "startup_ms": self.budget.startup_ms,
                // ADR-0029 item 7: the manifest's budget is an estimate until
                // the batched ART memory run measures it. The reply must not
                // present an estimate as a measurement.
                "basis": "estimated",
            },
        })
    }
}

/// The default attach profile a module is offered with when the caller does not
/// name one: the strongest profile it implements.
#[must_use]
pub fn default_profile(manifest: &ModuleManifest) -> Profile {
    for candidate in [
        Profile::Real,
        Profile::Scripted,
        Profile::Stub,
        Profile::Microg,
    ] {
        if manifest.profiles.contains(&candidate) {
            return candidate;
        }
    }
    Profile::Stub
}

/// The exact call that attaches a module, embedded in every tombstone.
#[must_use]
pub fn attach_call(id: &str, profile: Profile) -> String {
    format!("raydo_launch {{\"services\": [{{\"id\": \"{id}\", \"profile\": \"{profile}\"}}]}}")
}

/// One honest disabled-service node a module serves while it is `off`.
pub struct OffNode {
    /// `ServiceManager` name the node answers under.
    pub service: &'static str,
    /// AIDL interface descriptor the node answers for.
    pub descriptor: &'static str,
    /// The disabled-device service object.
    pub node: Box<dyn ServiceObject>,
}

/// A module: one unit of Android system pieces with a manifest.
///
/// One object per session (a [`ModuleRegistry`] is per session), so the
/// attached profile can live in the module itself.
pub trait Module: Send {
    /// The static manifest.
    fn manifest(&self) -> &'static ModuleManifest;

    /// Attach to `host` with `profile` and `config`.
    ///
    /// Called inside a [`ServiceHost::begin_scope`] scope; the registry rolls
    /// the scope back when this returns `Err`, so a failed attach registers
    /// nothing.
    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()>;

    /// Detach from `host`.
    ///
    /// The registry rolls back every registration made since `attach` whether or
    /// not this removed them itself, so the contract is: stop whatever runs, and
    /// leave the host consistent. Removing registrations here too is allowed
    /// (and preferred when a module must drop a registration *before* a thread
    /// stops).
    fn detach(&mut self, host: &mut ServiceHost) -> Result<()>;

    /// Drive scripted state (`raydo_service_ctl`). Must refuse when detached.
    ///
    /// `host` is the session's service host: a control op that changes what the
    /// app observes (an incoming SMS, a call-state event, an authentication
    /// result) must be able to deliver it through the same path the framework
    /// uses ([`ServiceHost::broadcast_intent`], [`ServiceHost::queue_delivery`]).
    /// The peer thread flushes those deliveries after the control returns.
    fn control(&mut self, host: &mut ServiceHost, op: &str, args: &Value) -> Result<Value>;

    /// The honest state (ADR-0029 item 5).
    fn report(&self) -> ModuleReport;

    /// Session handles this module publishes to the launcher
    /// ([`crate::registry::LiveHandles`]). Only `core` has any; every other
    /// module returns `None`. This is how the launch path attaches modules and
    /// still gets the compositor/input state a live session drives.
    fn take_session_handles(&mut self) -> Option<crate::registry::LiveHandles> {
        None
    }

    /// The nodes that answer this module's names while it is **off**.
    ///
    /// ADR-0029's default is "no node": the name answers `null` (AOSP's own
    /// missing path) or the gap tombstone. A hardware module needs a
    /// present-but-disabled node when a missing name would crash a manager or
    /// when the manager reports no hardware through its binder (biometric,
    /// fingerprint, usb, midi, camera). There are two ways to get one and they
    /// are not interchangeable:
    ///
    /// * **`core` publishes it** and the module fills it
    ///   ([`crate::core_module::FILLED_BY_MODULE`], ADR-0029 note MODSENS) — this
    ///   is what `sensorservice` and `location` do, because their framework
    ///   client caches the proxy for the process's life and a hot attach must
    ///   reuse the binder. The module has no off node; a detach empties the
    ///   node in place.
    /// * **the module hands one back here** when the name is the module's own and
    ///   no client caches the proxy: [`ModuleRegistry::detach`] installs it after
    ///   the attach scope has been rolled back (so it is not undone with the
    ///   module's own registrations).
    ///
    /// A returned node must answer the *disabled* device state, never data:
    /// the conformance kit's honest-report check rejects a detached module whose
    /// name still serves a working answer.
    fn off_nodes(&self) -> Vec<OffNode> {
        Vec::new()
    }

    fn on_off(&mut self, _host: &mut ServiceHost) {}
}

/// The AOSP behaviour a tombstone name is decided by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AospReaction {
    /// AOSPs client stores the binder and only calls it later: a
    /// present-but-throwing binder cannot break initialization, and today's
    /// `null` either throws at `getSystemService` or turns the call into a
    /// silent no-op. So the name gets a tombstone.
    Tombstone,
    /// AOSP builds *working* behaviour out of `null` (a disabled manager), or
    /// the client resolves the name lazily inside a `try/catch` and reports the
    /// missing feature. Keep `null`; report the name as `off`.
    Null,
    /// A stock phone without the hardware still publishes the service and the
    /// manager reports no hardware through it (BiometricManager
    /// `BIOMETRIC_ERROR_NO_HARDWARE`, FingerprintManager false, UsbManager empty
    /// device list, MidiManager empty devices, CameraManager empty id list).
    /// The module's off nodes serve that AOSP no-hardware state.
    OffNode,
}

/// One name a real phone publishes and this build has no module for.
#[derive(Clone, Copy, Debug)]
pub struct Tombstone {
    /// `ServiceManager` name (`vibrator_manager`).
    pub name: &'static str,
    /// AIDL interface descriptor the client proxy uses.
    pub descriptor: &'static str,
    /// Module id that will own it.
    pub module: &'static str,
    /// What is missing, in one line, for the agent.
    pub reason: &'static str,
    /// The decision for this name.
    pub reaction: AospReaction,
    /// Where the decision comes from (AOSP file + line/function).
    pub evidence: &'static str,
}

impl Tombstone {
    /// The tombstone body: the error every transaction on the name answers.
    #[must_use]
    pub fn error(&self, interface: &str) -> ServiceError {
        let profile = ModuleRegistry::standard()
            .manifest(self.module)
            .map(default_profile)
            .unwrap_or(Profile::Real);
        ServiceError::ModuleUnavailable {
            service: self.name.to_string(),
            interface: interface.to_string(),
            module: self.module,
            attach: attach_call(self.module, profile),
        }
    }
}

/// The gap list of `docs/STATE_AND_PLAN_2026-11-15.md` §6, name by name, with
/// the AOSP evidence for what happens when the name answers `null` today.
///
/// Order follows the gap list. Every entry appears in `raydo_capabilities` either
/// as a tombstone or as `off` with its reason (ADR-0029 item 3/6).
pub const TOMBSTONES: &[Tombstone] = &[
    Tombstone {
        name: "vibrator_manager",
        descriptor: "android.os.IVibratorManagerService",
        module: "feedback.vibrator",
        reason: "no vibrator hardware model; off reports hasVibrator=false and a cached absent manager requires a Guest App Process relaunch after hot attach",
        reaction: AospReaction::Null,
        evidence: "base/core/java/android/os/SystemVibratorManager.java:57-83 caches the proxy (null when absent) and returns new int[0] from getVibratorIds(); SystemVibrator.java:65-79,97-103 returns EMPTY_VIBRATOR_INFO and hasVibrator()=false. SystemServiceRegistry.java:760-772 caches the wrapper with its initial service reference, so hot attach requires a Guest App Process relaunch",
    },
    Tombstone {
        name: "vibrator",
        descriptor: "android.os.IVibrator",
        module: "feedback.vibrator",
        reason: "no vibrator hardware model",
        reaction: AospReaction::Null,
        evidence: "SystemVibrator does not look `vibrator` up itself; it resolves `vibrator_manager` (SystemVibrator.java:61) and does everything through it, so `vibrator_manager` stays null there too and this name stays null as on API-34 (no client reads it)",
    },
    Tombstone {
        name: "usb",
        descriptor: "android.hardware.usb.IUsbManager",
        module: "hw.usb",
        reason: "no USB host/device model",
        reaction: AospReaction::OffNode,
        evidence: "SystemServiceRegistry.java:735-740 fetches with getServiceOrThrow, so a null name already throws ServiceNotFoundException out of getSystemService(UsbManager.class); a stock phone without USB hardware still publishes usb and UsbManager answers getDeviceList()={}, getCurrentAccessory()=null, openDevice()/openAccessory()=null, permission queries false and getCurrentFunctions()=0 (the AOSP no-USB-device state); hw.usb off nodes serve that instead of a crash",
    },
    Tombstone {
        name: "midi",
        descriptor: "android.media.midi.IMidiManager",
        module: "hw.midi",
        reason: "no MIDI device model",
        reaction: AospReaction::OffNode,
        evidence: "SystemServiceRegistry.java:1077-1083 uses getServiceOrThrow + `new MidiManager(proxy)`, so a null name throws at getSystemService(MidiManager.class); a stock phone without MIDI hardware publishes midi and MidiManager answers getDevices()=[] (empty MidiDeviceInfo[]), getDeviceStatus/getServiceDeviceInfo null and listener registration a no-op; hw.midi off nodes serve that state",
    },
    Tombstone {
        name: "usagestats",
        descriptor: "android.app.usage.IUsageStatsManager",
        module: "system.usage",
        reason: "no usage-stats service (nothing records app usage)",
        reaction: AospReaction::Tombstone,
        evidence: "SystemServiceRegistry.java:1022-1028 getServiceOrThrow + UsageStatsManager.java:448-451 stores the proxy; null already throws at getSystemService",
    },
    Tombstone {
        name: "dropbox",
        // The image's DropBoxManager imports
        // `com.android.internal.os.IDropBoxManagerService`; the AIDL token the
        // client writes carries that package, so the tombstone must too.
        descriptor: "com.android.internal.os.IDropBoxManagerService",
        module: "system.dropbox",
        reason: "no DropBox service",
        reaction: AospReaction::Tombstone,
        evidence: "SystemServiceRegistry.java:488-494 getServiceOrThrow + DropBoxManager.java:299-302 stores the proxy; null already throws at getSystemService",
    },
    Tombstone {
        name: "device_policy",
        descriptor: "android.app.admin.IDevicePolicyManager",
        module: "system.dpm",
        reason: "no device admin or owner (no managed device/profile)",
        reaction: AospReaction::OffNode,
        evidence: "SystemServiceRegistry.java:462-466 getServiceOrThrow + DevicePolicyManager.java:246-252 stores the proxy; a stock unmanaged device answers with no admin and no owner (isAdminActive/packageHasActiveAdmins/hasGrantedPolicy false, getActiveAdmins null, device/profile owner null, hasDeviceOwner false, getDeviceOwnerUserId USER_NULL, policy getters default 0/null/empty), so the system.dpm off node serves that state and keeps every mutator UNSUPPORTED_ANDROID_API",
    },
    Tombstone {
        name: "batterystats",
        descriptor: "com.android.internal.app.IBatteryStats",
        module: "system.battery",
        reason: "no battery-stats service",
        reaction: AospReaction::OffNode,
        evidence: "core/java/com/android/internal/app/IBatteryStats.aidl (codes 1-14 enforce UPDATE_DEVICE_STATS as void no-ops, 15 has no permission, 16/20/21 enforce BATTERY_STATS, 17-19 need none) + services/core/java/com/android/server/am/BatteryStatsService.java (isCharging/computeBatteryTimeRemaining/computeChargeTimeRemaining return -1 when nothing is computed); a device without a battery publishes batterystats and reports that state, so the system.battery off node answers the no-battery surface and keeps statistics-only calls unsupported",
    },
    Tombstone {
        name: "batteryproperties",
        descriptor: "android.os.IBatteryPropertiesRegistrar",
        module: "system.battery",
        reason: "no battery hardware",
        reaction: AospReaction::OffNode,
        evidence: "SystemServiceRegistry resolves batteryproperties and BatteryManager queries the BatteryPropertiesRegistrar; a device without a battery HAL publishes batteryproperties and reports unsupported properties (status -22, BatteryManager getIntProperty/getLongProperty MIN_VALUE); system.battery off node serves that no-hardware state",
    },
    Tombstone {
        name: "fingerprint",
        descriptor: "android.hardware.fingerprint.IFingerprintService",
        module: "hw.biometric",
        reason: "no fingerprint/biometric HAL",
        reaction: AospReaction::OffNode,
        evidence: "SystemServiceRegistry.java:916-927 getServiceOrThrow for targetSdk >= O would crash on null; a phone without a fingerprint sensor publishes fingerprint and FingerprintManager reports isHardwareDetected()/hasEnrolledFingerprints() false, getEnrolledFingerprints() [], getSensorPropertiesInternal() [] and getAuthenticatorId() 0; hw.biometric off nodes serve that no-hardware state",
    },
    Tombstone {
        name: "auth",
        descriptor: "android.hardware.biometrics.IAuthService",
        module: "hw.biometric",
        reason: "no biometric authentication service",
        reaction: AospReaction::OffNode,
        evidence: "SystemServiceRegistry.java:958-967 getServiceOrThrow(Context.AUTH_SERVICE) for BiometricManager would crash on null; a phone without biometric hardware publishes auth and BiometricManager.canAuthenticate()=BIOMETRIC_ERROR_NO_HARDWARE (12), hasEnrolledBiometrics() false, getAuthenticatorIds() [] and BiometricPrompt.authenticate() answers onError(TYPE_FINGERPRINT, BIOMETRIC_ERROR_NO_HARDWARE, 0); hw.biometric off nodes serve that state",
    },
    Tombstone {
        name: "print",
        descriptor: "android.print.IPrintManager",
        module: "system.print",
        reason: "no print service",
        reaction: AospReaction::Tombstone,
        evidence: "SystemServiceRegistry.java:857-868 only looks the name up when PMS reports FEATURE_PRINTING; Raydo reports the feature absent, so a tombstone is only reached if the feature is turned on and then answers the structured error instead of a null proxy",
    },
    Tombstone {
        name: "country_detector",
        descriptor: "android.location.ICountryDetector",
        module: "geo.country",
        reason: "no country detector",
        reaction: AospReaction::Tombstone,
        evidence: "SystemServiceRegistry.java:454-459 getServiceOrThrow; null already throws at getSystemService",
    },
    Tombstone {
        name: "wallpaper",
        descriptor: "android.app.IWallpaperManager",
        module: "system.wallpaper",
        reason: "no wallpaper is configured and none can be set; attach system.wallpaper:real for the live wallpaper chooser preview",
        reaction: AospReaction::OffNode,
        evidence: "SystemServiceRegistry.java:774-799 answers a null binder with `DisabledWallpaperManager` only when config_enableWallpaperService is false; this image sets it true, so a null binder logs `No wallpaper service` and builds a WallpaperManager without `sGlobals` (WallpaperManager.java:907-912) that NPEs on getWallpaperColors(); the system.wallpaper off node answers the no-wallpaper state instead (colors and info null, id -1, supported/allowed false) and every setter stays UNSUPPORTED_ANDROID_API",
    },
    Tombstone {
        name: "wifi",
        descriptor: "android.net.wifi.IWifiManager",
        module: "net.wifi",
        reason: "no Wi-Fi stack (the network module owns real internet, ADR-0030)",
        reaction: AospReaction::Null,
        evidence: "packages/modules/Wifi framework/java/android/net/wifi/WifiFrameworkInitializer.java:75-85 registers a context-aware factory that returns null when PMS reports no FEATURE_WIFI, and WifiManager.java:2202-2209 only stores the proxy/looper; Raydo publishes `android.hardware.wifi` only while `net.wifi` is attached (the `network` module publishes no Wi-Fi feature, MERGE040H), so with `net.wifi` off PMS reports no Wi-Fi feature and Android's real missing path answers `null` (re-decided from source, 2026-11-16)",
    },
    Tombstone {
        name: "servicediscovery",
        descriptor: "android.net.nsd.INsdManager",
        module: "net.wifi",
        reason: "no network service discovery without the Wi-Fi module",
        reaction: AospReaction::Null,
        evidence: "packages/modules/Connectivity framework-t/src/android/net/nsd/INsdManager.aidl defines `connect(INsdManagerCallback, boolean)`; NsdManager acquires the INsdManager binder and connects before any operation; Raydo serves it only while net.wifi is attached, so with net.wifi off the service name resolves to null",
    },
    Tombstone {
        name: "phone",
        descriptor: "com.android.internal.telephony.ITelephony",
        module: "net.telephony",
        reason: "no telephony stack",
        reaction: AospReaction::Null,
        evidence: "base/telephony/java/android/telephony/TelephonyManager.java:513-524 constructs the manager from the context only (no binder at init); the service is resolved lazily in getITelephony() (:6641-6649) and callers handle a null proxy (:579-588 return null, :480-488 fall back to INVALID_SUBSCRIPTION_ID), so null is the working AOSP path and a tombstone would turn handled calls into binder exceptions",
    },
    Tombstone {
        name: "bluetooth",
        descriptor: "android.bluetooth.IBluetoothManager",
        module: "hw.bluetooth",
        reason: "no Bluetooth stack",
        reaction: AospReaction::Null,
        evidence: "packages/modules/Bluetooth framework/java/android/bluetooth/BluetoothAdapter.java:1096-1114 logs `BluetoothServiceManager is null` / `Bluetooth service is null` and returns a null adapter (BluetoothManager.java:65-67 passes that through), which is AOSP's documented no-Bluetooth path; a tombstone would make the adapter constructor throw while initialising the framework's own service",
    },
    Tombstone {
        name: "bluetooth_manager",
        descriptor: "android.bluetooth.IBluetoothManager",
        module: "hw.bluetooth",
        reason: "no Bluetooth stack",
        reaction: AospReaction::Null,
        evidence: "as `bluetooth`: BluetoothFrameworkInitializer.java:99-104 always builds BluetoothManager, but BluetoothManager.java:65-67 returns the null adapter from BluetoothAdapter.createAdapter (BluetoothAdapter.java:1096-1114), so no binder is ever required for `bluetooth_manager`",
    },
    Tombstone {
        name: "nfc",
        descriptor: "android.nfc.INfcAdapter",
        module: "hw.nfc",
        reason: "no NFC stack",
        reaction: AospReaction::Null,
        evidence: "base/nfc/java/android/nfc/NfcAdapter.java:749-780 gates on FEATURE_NFC/FEATURE_NFC_HOST_CARD_EMULATION and throws UnsupportedOperationException when the device has none, before any ServiceManager lookup; Raydo reports the features absent, so `null` (the name is never read) is AOSP's real missing path",
    },
    Tombstone {
        name: "media.camera",
        descriptor: "android.hardware.ICameraService",
        module: "hw.camera",
        reason: "no camera attached (module `hw.camera` is off; getCameraIdList returns [], openCamera/connectDevice answers UNSUPPORTED_ANDROID_API)",
        reaction: AospReaction::OffNode,
        evidence: "CameraManager is constructed lazily without transacting; a camera-less phone publishes media.camera and CameraManager.getCameraIdList() returns [] (getNumberOfCameras() 0, addListener() an empty CameraStatus[]), while openCamera/connectDevice/getCameraCharacteristics answer structured UNSUPPORTED_ANDROID_API naming hw.camera (`profile: \"stub\"`); hw.camera off nodes serve that state",
    },
    Tombstone {
        name: "media_session",
        descriptor: "android.media.session.ISessionManager",
        module: "media.session",
        reason: "no media-session service",
        reaction: AospReaction::Tombstone,
        evidence: "base/media/java/android/media/session/MediaSessionManager.java:124-133 stores the proxy from MediaFrameworkPlatformInitializer.getMediaSessionServiceRegisterer().get() without transacting (plus MEDIA_COMMUNICATION_SERVICE), so a throwing binder cannot break getSystemService; null makes every later call an NPE",
    },
    Tombstone {
        name: "search",
        descriptor: "android.app.ISearchManager",
        module: "system.search",
        reason: "no search service",
        reaction: AospReaction::Tombstone,
        evidence: "base/core/java/android/app/SearchManager.java:557-562 builds the proxy with `ISearchManager.Stub.asInterface(ServiceManager.getServiceOrThrow(SEARCH_SERVICE))` in its constructor, so a null name already throws ServiceNotFoundException out of getSystemService(SearchManager.class); a tombstone moves that to a structured error at first use and cannot break init (the constructor never transacts)",
    },
    Tombstone {
        name: "role",
        descriptor: "android.app.role.IRoleManager",
        module: "system.role",
        reason: "no role service (no role holders or default role applications)",
        reaction: AospReaction::OffNode,
        evidence: "packages/modules/Permission framework-s/java/android/app/role/RoleFrameworkInitializer.java:44-46 registers `new RoleManager(context, IRoleManager.Stub.asInterface(serviceBinder))` with no null check (a null binder builds a RoleManager that NPEs on every call); the image's IRoleManager AIDL table answers role queries as a device with no holders (isRoleAvailable/isRoleHeld false, holder lists empty, default/browser/sms holder null) and keeps role mutators UNSUPPORTED_ANDROID_API, so the system.role off node serves that state instead of a crash",
    },
    Tombstone {
        name: "carrier_config",
        descriptor: "com.android.internal.telephony.ICarrierConfigLoader",
        module: "net.telephony",
        reason: "no telephony stack",
        reaction: AospReaction::Null,
        evidence: "TelephonyFrameworkInitializer.java:83-86 registers CarrierConfigManager only when PMS reports FEATURE_TELEPHONY_SUBSCRIPTION, and CarrierConfigManager.java:151-153 stores the context without resolving the binder; Raydo reports no telephony feature, so Android's real missing path (`null`) is already the honest answer and a tombstone would never be reached",
    },
    Tombstone {
        name: "webviewupdate",
        descriptor: "android.webkit.IWebViewUpdateService",
        module: crate::modules::webview::MODULE_ID,
        reason: "no WebView provider package installed (module `webview` is off; ADR-0031)",
        reaction: AospReaction::Null,
        evidence: "base/core/java/android/webkit/WebViewFactory.java:614-625 resolves the service lazily and :295-300 catches the failure of `waitForAndGetProvider()` and returns a LIBLOAD_* status, so null is a handled, reported path; a tombstone would only change the logged exception, not the outcome. With the `webview` module `real`, `core` does publish the name and it answers from the installed provider package (`crate::webview`), so this row is what an unattached session reports",
    },
    Tombstone {
        name: "media.player",
        descriptor: "android.media.IMediaPlayerService",
        module: "media.playback",
        reason: "no media-playback service",
        reaction: AospReaction::Tombstone,
        evidence: "libmedia.so IMediaDeathNotifier::getMediaPlayerService and MediaMetadataRetriever::getService loop infinitely when getService(\"media.player\") returns null; a tombstone returns immediately so MediaPlayer and MediaMetadataRetriever fail fast instead of hanging",
    },
    Tombstone {
        name: "media.extractor",
        descriptor: "android.IMediaExtractorService",
        module: "media.playback",
        reason: "no media-extractor service",
        reaction: AospReaction::Tombstone,
        evidence: "libmedia.so MediaExtractor calls waitForService(\"media.extractor\") which stalls 5 s when null; a tombstone resolves immediately and answers UNSUPPORTED_ANDROID_API so MediaExtractor throws IOException without stalling",
    },
    Tombstone {
        name: "media.audio_flinger",
        descriptor: "android.media.IAudioFlingerService",
        module: "media.playback",
        reason: "no audio-flinger service",
        reaction: AospReaction::Tombstone,
        evidence: "libaudioclient.so AudioSystem::get_audio_flinger loops infinitely when getService(\"media.audio_flinger\") returns null; a tombstone returns immediately so AudioTrack/MediaPlayer fail fast without hanging",
    },
    Tombstone {
        name: "media.audio_policy",
        descriptor: "android.media.IAudioPolicyService",
        module: "media.playback",
        reason: "no audio-policy service",
        reaction: AospReaction::Tombstone,
        evidence: "libaudioclient.so AudioSystem::get_audio_policy_service loops when getService(\"media.audio_policy\") returns null; a tombstone returns immediately and fails transactions with UNSUPPORTED_ANDROID_API",
    },
    Tombstone {
        name: "media.metrics",
        descriptor: "android.media.IMediaMetricsService",
        module: "media.playback",
        reason: "no media-metrics service",
        reaction: AospReaction::Tombstone,
        evidence: "libmediametrics.so BaseItem::getService resolves \"media.metrics\"; a tombstone resolves immediately and refuses transactions with UNSUPPORTED_ANDROID_API",
    },
    Tombstone {
        name: "media.aaudio",
        descriptor: "aaudio.IAAudioService",
        module: "media.playback",
        reason: "no AAudio service",
        reaction: AospReaction::Tombstone,
        evidence: "libaaudio_internal.so resolves \"media.aaudio\"; a tombstone resolves immediately and refuses transactions with UNSUPPORTED_ANDROID_API",
    },
    Tombstone {
        name: "media.resource_manager",
        descriptor: "android.media.IResourceManagerService",
        module: "media.playback",
        reason: "no media resource-manager service",
        reaction: AospReaction::Tombstone,
        evidence: "libmedia.so/libstagefright.so resolve \"media.resource_manager\"; a tombstone resolves immediately and refuses transactions with UNSUPPORTED_ANDROID_API",
    },
];

/// The tombstone for a `ServiceManager` name, when the gap list has one.
#[must_use]
pub fn tombstone_for(name: &str) -> Option<&'static Tombstone> {
    TOMBSTONES.iter().find(|t| t.name == name)
}

/// Lookup `(AttachMode, preferred_profile)` for a shipped module id.
///
/// Used when recording a [`crate::capability_prompts::CapabilityPrompt`] for a
/// tombstone hit so humans and agents know whether the module can be hot-attached
/// or requires a session relaunch.
#[must_use]
pub fn module_attach_hint(module_id: &str) -> (AttachMode, Profile) {
    let reg = ModuleRegistry::standard();
    if let Some(manifest) = reg.manifest(module_id) {
        let profile = if manifest.supports(Profile::Real) {
            Profile::Real
        } else if manifest.supports(Profile::Scripted) {
            Profile::Scripted
        } else {
            manifest
                .profiles
                .first()
                .copied()
                .unwrap_or(Profile::Scripted)
        };
        return (manifest.attach, profile);
    }
    (AttachMode::AtLaunch, Profile::Real)
}

/// A service object that answers every transaction with the tombstone error.
struct TombstoneService {
    tombstone: &'static Tombstone,
    audio: Option<Arc<Mutex<crate::misc::AudioState>>>,
}

impl ServiceObject for TombstoneService {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<crate::host::CallResult> {
        Err(self.tombstone.error(interface)).map_err(|error| {
            let _ = method;
            error
        })
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if self.tombstone.descriptor == crate::modules::media_session::MANAGER_DESCRIPTOR
            && matches!(code, 7 | 8 | 9)
        {
            let audio = self.audio.get_or_insert_with(|| {
                Arc::new(Mutex::new(crate::misc::AudioState::new()))
            });
            return crate::modules::media_session::dispatch_volume_transaction(
                code, interface, data, reply, audio,
            );
        }
        let _ = (code, data, reply);
        Err(self.tombstone.error(interface))
    }

    fn drain_broadcasts(&mut self) -> Vec<crate::ams::IntentFacts> {
        self.audio
            .as_ref()
            .map(|audio| {
                audio
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .drain_broadcasts()
            })
            .unwrap_or_default()
    }
}

/// Register a tombstone for `tombstone` on `host` and return its binder.
///
/// The node is dynamic (it has no decoded table and no factory) and named, so
/// `IServiceManager.checkService(name)` answers it on the first try. Every
/// transaction on it answers [`ServiceError::ModuleUnavailable`].
pub fn install_tombstone(
    host: &mut ServiceHost,
    tombstone: &'static Tombstone,
) -> raydo_parcel::BinderId {
    let audio = host.audio_state();
    host.register_dynamic_named(
        tombstone.name,
        tombstone.descriptor,
        Box::new(TombstoneService { tombstone, audio }),
    )
}

/// One attached module in a session.
struct Entry {
    module: Box<dyn Module>,
    profile: Profile,
    scope: Option<RegistrationScope>,
    auto: Option<String>,
}

/// Stages the `media.playback` codec bridge where the guest can load it.
pub type MediaBridge = Box<dyn Fn() -> std::result::Result<(), String> + Send>;

/// The per-session module registry state behind [`ModuleRegistry`]'s mutex.
struct RegistryState {
    entries: Vec<Entry>,
    /// Runtime-added module ids, for diagnostics.
    attached_order: Vec<&'static str>,
    /// Service name -> module id, from the manifests.
    providers: HashMap<&'static str, &'static str>,
    /// Tombstones registered by [`ModuleRegistry::install_tombstones`].
    tombstoned: Vec<&'static str>,
    /// Off-node service names currently registered.
    off_nodes_installed: Vec<&'static str>,
    /// Modules the caller configured explicitly (attach/detach/off spec). An
    /// explicit choice always wins over first-use auto attach.
    explicit: HashSet<&'static str>,
    /// Modules whose one-shot first-use attach was already attempted.
    first_use_attempted: HashSet<&'static str>,
    /// Binder handle each module's one-shot first-use hook is installed on.
    first_use_hooks: HashMap<&'static str, raydo_parcel::BinderId>,
    /// Lightweight `raydo.keystore` node installed for omitted-default first use.
    keystore_first_use_node: Option<raydo_parcel::BinderId>,
    /// Launcher-injected Session-private vault path for `security.keystore`.
    keystore_vault: Option<std::path::PathBuf>,
    /// Stages the guest codec bridge; `None` where the launch path cannot load
    /// it, which leaves the `media.playback` first-use hooks out.
    media_bridge: Option<MediaBridge>,
    /// Binders that carry the `media.playback` first-use hook now.
    playback_hooks: Vec<raydo_parcel::BinderId>,
    /// Weak self-reference so the host hook can lock this state without a cycle.
    self_weak: Weak<Mutex<RegistryState>>,
}

impl RegistryState {
    fn new(self_weak: Weak<Mutex<RegistryState>>) -> Self {
        Self {
            entries: Vec::new(),
            attached_order: Vec::new(),
            providers: HashMap::new(),
            tombstoned: Vec::new(),
            off_nodes_installed: Vec::new(),
            explicit: HashSet::new(),
            first_use_attempted: HashSet::new(),
            first_use_hooks: HashMap::new(),
            keystore_first_use_node: None,
            keystore_vault: None,
            media_bridge: None,
            playback_hooks: Vec::new(),
            self_weak,
        }
    }

    /// Add a module. Returns the manifest-validation error when the manifest is
    /// invalid; a module with an invalid manifest is never installed.
    pub fn add(&mut self, module: Box<dyn Module>) -> std::result::Result<(), String> {
        let manifest = module.manifest();
        manifest.validate()?;
        for service in manifest.services {
            if let Some(owner) = self.providers.get(service.name).copied() {
                // ADR-0029 amendment: a module may take a name over from `core`
                // when its manifest says so (`replaces`); `core` answers that
                // name only while the module is `off`, so the two never serve
                // it at the same time and detach restores core's answer.
                let takes_over_core = owner == "core" && manifest.replaces.contains(&service.name);
                if !takes_over_core {
                    return Err(format!(
                        "module {:?} provides {:?}, which module {owner:?} already provides{}",
                        manifest.id,
                        service.name,
                        if owner == "core" {
                            " (declare it in `replaces` to take it over)"
                        } else {
                            ""
                        }
                    ));
                }
                // The module is the owner from now on; `core` still answers the
                // name while the module is off, which is a runtime property of
                // the host, not of the ownership table.
                self.providers.insert(service.name, manifest.id);
                continue;
            }
            self.providers.insert(service.name, manifest.id);
        }
        self.entries.push(Entry {
            module,
            profile: Profile::Off,
            scope: None,
            auto: None,
        });
        Ok(())
    }

    /// Every manifest, in registration order.
    #[must_use]
    pub fn manifests(&self) -> Vec<&'static ModuleManifest> {
        self.entries
            .iter()
            .map(|entry| entry.module.manifest())
            .collect()
    }

    /// The manifest for `id`.
    #[must_use]
    pub fn manifest(&self, id: &str) -> Option<&'static ModuleManifest> {
        self.entries
            .iter()
            .find(|entry| entry.module.manifest().id == id)
            .map(|entry| entry.module.manifest())
    }

    /// The module id that provides a `ServiceManager` name.
    #[must_use]
    pub fn module_of_service(&self, name: &str) -> Option<&'static str> {
        self.providers.get(name).copied()
    }

    /// The current profile of `id` (`Off` when it does not exist).
    #[must_use]
    pub fn profile(&self, id: &str) -> Option<Profile> {
        self.entries
            .iter()
            .find(|entry| entry.module.manifest().id == id)
            .map(|entry| entry.profile)
    }

    /// True when the module exists.
    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.manifest(id).is_some()
    }

    /// Every id, in registration order.
    #[must_use]
    pub fn ids(&self) -> Vec<&'static str> {
        self.entries
            .iter()
            .map(|entry| entry.module.manifest().id)
            .collect()
    }

    /// Set the Session-private host vault path used when the omitted
    /// `security.keystore` module attaches on first use. No directory or file
    /// is created here.
    pub fn set_keystore_vault(&mut self, path: Option<std::path::PathBuf>) {
        self.keystore_vault = path;
    }

    pub fn set_media_bridge(&mut self, bridge: MediaBridge) {
        self.media_bridge = Some(bridge);
    }

    /// The microG/network mutual exclusion checked at launch and re-checked
    /// before every attach (including live hot attachment), so an attached
    /// network backend can never authorize microG activation and vice versa.
    fn check_microg_network_exclusion(&self, id: &str, profile: Profile) -> Result<()> {
        if id == crate::modules::gms::MODULE_ID && profile == Profile::Microg {
            let network_attached = self.entries.iter().any(|entry| {
                entry.module.manifest().id == crate::modules::network::MODULE_ID
                    && entry.profile.is_attached()
            });
            if network_attached {
                return Err(ServiceError::ModuleRejected {
                    module: crate::modules::gms::MODULE_ID,
                    detail: "gms:microg requires an offline Session: keep the network module off and remove the network spec".to_string(),
                });
            }
        }
        if id == crate::modules::network::MODULE_ID && profile.is_attached() {
            let microg_attached = self.entries.iter().any(|entry| {
                entry.module.manifest().id == crate::modules::gms::MODULE_ID
                    && entry.profile == Profile::Microg
            });
            if microg_attached {
                return Err(ServiceError::ModuleRejected {
                    module: crate::modules::gms::MODULE_ID,
                    detail: "network is mutually exclusive with an attached gms:microg backend: gms:microg requires an offline Session; detach gms first and use a separate Session for network".to_string(),
                });
            }
        }
        Ok(())
    }

    /// Attach `id` with `profile`.
    ///
    /// * `off` detaches (a requested `off` is remembered so the reply can say it
    ///   was asked for).
    /// * An unknown id, a profile the module does not implement, an unmet
    ///   `requires` entry or a failed `attach` is an error and leaves the host
    ///   exactly as it was.
    pub fn attach(
        &mut self,
        host: &mut ServiceHost,
        id: &str,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.module.manifest().id == id)
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: "<launch>",
                detail: format!(
                    "unknown module {id:?}; known modules: {}",
                    self.ids().join(", ")
                ),
            })?;
        let id_static = self.entries[index].module.manifest().id;
        self.check_microg_network_exclusion(id, profile)?;
        if id == crate::modules::gms::MODULE_ID && profile.is_attached() {
            let current = self.entries[index].profile;
            if current.is_attached()
                && (current == Profile::Microg) != (profile == Profile::Microg)
            {
                return Err(ServiceError::ModuleRejected {
                    module: crate::modules::gms::MODULE_ID,
                    detail: format!(
                        "gms:{profile} is mutually exclusive with the attached gms:{current} backend in one Session; detach gms first and use a separate Session for each backend"
                    ),
                });
            }
        }
        self.explicit.insert(id_static);
        self.clear_all_first_use_hooks(host);
        let manifest = self.entries[index].module.manifest();
        if !manifest.supports(profile) {
            let result = Err(ServiceError::ModuleRejected {
                module: manifest.id,
                detail: format!(
                    "profile {profile:?} is not implemented; this module implements {}",
                    manifest
                        .profiles_with_off()
                        .iter()
                        .map(|p| p.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
            self.sync_first_use_hooks(host);
            return result;
        }
        for required in manifest.requires {
            let attached = self
                .entries
                .iter()
                .find(|entry| entry.module.manifest().id == *required)
                .map(|entry| entry.profile.is_attached())
                .unwrap_or(false);
            if !attached {
                let result = Err(ServiceError::ModuleRejected {
                    module: manifest.id,
                    detail: format!(
                        "requires module {required:?}, which is not attached; attach it first: {}",
                        attach_call(required, Profile::Real)
                    ),
                });
                self.sync_first_use_hooks(host);
                return result;
            }
        }
        let result = self.attach_inner(host, index, profile, config, None);
        self.sync_first_use_hooks(host);
        result
    }

    /// Shared attach path for explicit/live calls and one-shot first-use auto
    /// attach. `auto_reason` is set on the attached entry after success.
    fn attach_inner(
        &mut self,
        host: &mut ServiceHost,
        index: usize,
        profile: Profile,
        config: &ModuleConfig,
        auto_reason: Option<String>,
    ) -> Result<()> {
        let id_for_attach = self.entries[index].module.manifest().id;
        if !profile.is_attached() {
            return self.detach_inner(host, id_for_attach);
        }
        if self.entries[index].profile.is_attached() {
            // Re-attach with a different profile: detach first so the module's
            // registrations are always covered by exactly one scope.
            self.detach_inner(host, id_for_attach)?;
        }
        let off_services: Vec<&'static str> = self.entries[index]
            .module
            .off_nodes()
            .into_iter()
            .map(|node| node.service)
            .collect();
        let replaced: Vec<&'static str> = {
            let manifest = self.entries[index].module.manifest();
            let mut names: Vec<&'static str> = manifest
                .services
                .iter()
                .map(|service| service.name)
                .filter(|name| self.tombstoned.contains(name))
                .collect();
            for name in off_services {
                if self.off_nodes_installed.contains(&name) && !names.contains(&name) {
                    names.push(name);
                }
            }
            names
        };
        let scope = host.begin_scope();
        // The media modules keep the tombstone binders the guest caches (a
        // Java proxy, `AudioSystem`'s service pointers): the module overwrites
        // the dynamic objects in place and the scope restores them.
        let preserve_tombstone_binders = matches!(
            id_for_attach,
            crate::modules::media_session::MODULE_ID | crate::modules::media_playback::MODULE_ID
        );
        for name in &replaced {
            if preserve_tombstone_binders && self.tombstoned.contains(name) {
                continue;
            }
            host.remove_service(name);
            self.tombstoned.retain(|tombstoned| tombstoned != name);
            self.off_nodes_installed.retain(|installed| installed != name);
        }
        host.clear_detached_binders(id_for_attach);
        let attach_result = self.entries[index].module.attach(host, profile, config);
        match attach_result {
            Ok(()) => {
                let manifest = self.entries[index].module.manifest();
                for feature in manifest.features {
                    if let Err(error) = host.set_system_feature(feature, true) {
                        // A feature the module promises but cannot publish would
                        // make `hasSystemFeature` disagree with the attached
                        // set; roll the attach back rather than lie.
                        let detach_result = self.entries[index].module.detach(host);
                        host.end_scope(scope);
                        self.install_tombstones(host);
                        if let Err(detach_error) = detach_result {
                            return Err(detach_error);
                        }
                        return Err(error);
                    }
                }
                let id = self.entries[index].module.manifest().id;
                self.entries[index].profile = profile;
                self.entries[index].scope = Some(scope);
                self.entries[index].auto = auto_reason;
                self.attached_order.push(id);
                Ok(())
            }
            Err(error) => {
                host.end_scope(scope);
                self.install_tombstones(host);
                Err(error)
            }
        }
    }

    /// Mark `id` explicitly detached and apply the detach path.
    pub fn detach(&mut self, host: &mut ServiceHost, id: &str) -> Result<()> {
        if let Some(entry) = self
            .entries
            .iter()
            .find(|entry| entry.module.manifest().id == id)
        {
            self.explicit.insert(entry.module.manifest().id);
        }
        self.clear_all_first_use_hooks(host);
        let result = self.detach_inner(host, id);
        self.sync_first_use_hooks(host);
        result
    }

    /// Detach `id`, removing every registration it made.
    fn detach_inner(&mut self, host: &mut ServiceHost, id: &str) -> Result<()> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.module.manifest().id == id)
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: "<launch>",
                detail: format!("unknown module {id:?}"),
            })?;
        if !self.entries[index].profile.is_attached() {
            // Detaching what is not attached is a no-op, not an error: a
            // scenario that asks for `off` twice must not fail the run.
            return Ok(());
        }
        self.entries[index].module.detach(host)?;
        let mut freed = Vec::new();
        if let Some(scope) = self.entries[index].scope.take() {
            freed = host.end_scope(scope);
        }
        // A feature another attached module still provides stays on; one this
        // module alone published is turned off again.
        let released: Vec<&'static str> = {
            let mine = self.entries[index].module.manifest().features;
            mine.iter()
                .copied()
                .filter(|feature| {
                    !self.entries.iter().enumerate().any(|(i, entry)| {
                        i != index
                            && entry.profile.is_attached()
                            && entry.module.manifest().features.contains(feature)
                    })
                })
                .collect()
        };
        self.entries[index].profile = Profile::Off;
        for feature in released {
            let _ = host.set_system_feature(feature, false);
        }
        let id = self.entries[index].module.manifest().id;
        self.attached_order.retain(|attached| *attached != id);

        let off_nodes = self.entries[index].module.off_nodes();
        let off_names: Vec<&'static str> = off_nodes.iter().map(|node| node.service).collect();
        for node in off_nodes {
            if self.off_nodes_installed.contains(&node.service) {
                continue;
            }
            host.register_dynamic_named(node.service, node.descriptor, node.node);
            self.off_nodes_installed.push(node.service);
        }
        self.entries[index].module.on_off(host);
        let restore: Vec<&'static Tombstone> = TOMBSTONES
            .iter()
            .filter(|tombstone| tombstone.module == id)
            .filter(|tombstone| tombstone.reaction == AospReaction::Tombstone)
            .filter(|tombstone| !off_names.contains(&tombstone.name))
            .filter(|tombstone| !self.tombstoned.contains(&tombstone.name))
            .collect();
        for tombstone in restore {
            install_tombstone(host, tombstone);
            self.tombstoned.push(tombstone.name);
        }
        // ADR-0029 item 2: the guest may still hold a `BinderProxy` for each
        // handle this detach freed. Answering a bare `unknown binder handle`
        // would be a service-layer error an agent cannot act on, so the handles
        // are remembered and answer the structured "module is off, attach it".
        let id_for_dead = self.entries[index].module.manifest().id;
        for binder in freed {
            host.mark_detached_binder(binder, id_for_dead);
        }
        self.entries[index].auto = None;
        Ok(())
    }

    /// Attach a module to a **live** session (`raydo_services {op: "attach"}`).
    ///
    /// Only `hot` modules can come and go; an `at-launch` module refuses with a
    /// structured error naming the launch call, because its registrations are
    /// part of the service table the guest booted against (ADR-0029 item 4).
    pub fn attach_live(
        &mut self,
        host: &mut ServiceHost,
        id: &str,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        let manifest = self
            .manifest(id)
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: "<live>",
                detail: format!(
                    "unknown module {id:?}; known modules: {}",
                    self.ids().join(", ")
                ),
            })?;
        self.check_microg_network_exclusion(id, profile)?;
        if manifest.attach != AttachMode::Hot {
            return Err(ServiceError::ModuleRejected {
                module: manifest.id,
                detail: format!(
                    "module is `at-launch` only and cannot be attached to a live session; attach it at launch: {}",
                    attach_call(manifest.id, default_profile(manifest))
                ),
            });
        }
        self.attach(host, id, profile, config)
    }

    /// Detach a module from a **live** session, with the same `hot` rule.
    pub fn detach_live(&mut self, host: &mut ServiceHost, id: &str) -> Result<()> {
        let manifest = self
            .manifest(id)
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: "<live>",
                detail: format!("unknown module {id:?}"),
            })?;
        if manifest.attach != AttachMode::Hot {
            return Err(ServiceError::ModuleRejected {
                module: manifest.id,
                detail: "module is `at-launch` only and cannot be detached from a live session"
                    .to_string(),
            });
        }
        self.detach(host, id)
    }

    /// Record that a module is already installed on the host (the zygote host
    /// template installs `core` once, before any session exists). No
    /// registration is made here: the caller owns the host.
    pub fn adopt_attached(&mut self, id: &str, profile: Profile) -> Result<()> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.module.manifest().id == id)
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: "<launch>",
                detail: format!("unknown module {id:?}"),
            })?;
        let id_static = self.entries[index].module.manifest().id;
        self.entries[index].profile = profile;
        self.explicit.insert(id_static);
        Ok(())
    }

    /// Attach every requested spec, in order. `core` is attached first and
    /// always, at `real`.
    ///
    /// Used by the launch path (item 4) and by the tests: the same calls the
    /// agent API makes.
    pub fn attach_session(
        &mut self,
        host: &mut ServiceHost,
        specs: &[ModuleSpec],
    ) -> Result<Vec<(&'static str, Profile)>> {
        validate_specs(specs)?;
        // `core` is attached once. A host that already carries it (the zygote
        // host template) is adopted, not installed twice.
        if self.contains("core") && !self.profile("core").is_some_and(Profile::is_attached) {
            self.attach(host, "core", Profile::Real, &ModuleConfig::default())?;
        }
        for spec in specs {
            self.attach(host, &spec.id, spec.profile, &spec.config)?;
            if let Some(entry) = self
                .entries
                .iter_mut()
                .find(|entry| entry.module.manifest().id == spec.id)
            {
                entry.auto = spec.auto.clone();
            }
        }
        self.sync_first_use_hooks(host);
        Ok(self.attached())
    }

    /// The attached modules and their profiles, in attach order.
    #[must_use]
    pub fn attached(&self) -> Vec<(&'static str, Profile)> {
        self.entries
            .iter()
            .filter(|entry| entry.profile.is_attached())
            .map(|entry| (entry.module.manifest().id, entry.profile))
            .collect()
    }

    /// Every module's honest report, attached or not.
    #[must_use]
    pub fn reports(&self) -> Vec<ModuleReport> {
        self.entries
            .iter()
            .map(|entry| first_use_report(entry, entry.module.report()))
            .collect()
    }

    /// Take the session handles a module published at attach (`core` only).
    pub fn take_session_handles(&mut self) -> Option<crate::registry::LiveHandles> {
        self.entries
            .iter_mut()
            .find_map(|entry| entry.module.take_session_handles())
    }

    /// Every `ServiceManager` name some module in this registry can provide,
    /// attached or not.
    ///
    /// The session declares these on its host
    /// ([`ServiceHost::declare_service_name`]) so `ServiceManager.isDeclared` and
    /// `registerForNotifications` know that a name which is not registered *yet*
    /// (the module is `off`) is nevertheless real — AOSP's VINTF declaration.
    #[must_use]
    pub fn provided_names(&self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = Vec::new();
        for entry in &self.entries {
            for service in entry.module.manifest().services {
                if !names.contains(&service.name) {
                    names.push(service.name);
                }
            }
            for node in entry.module.off_nodes() {
                if !names.contains(&node.service) {
                    names.push(node.service);
                }
            }
        }
        names.sort_unstable();
        names
    }

    /// The framework initializers the **guest process** must run before the app
    /// boots, for the modules attached to this session (ADR-0029 item 1).
    ///
    /// In registry (standard-set) order, so the guest's log line is stable, and
    /// deduplicated by `class#method`: two modules may need the same initializer
    /// and the guest must not install a manager twice (the framework setters
    /// throw `IllegalStateException` on a second call). A detached module
    /// contributes nothing, which is the whole point: the manager is present
    /// exactly when something can serve it.
    #[must_use]
    pub fn process_initializers(&self) -> Vec<ProcessInitializer> {
        let mut out: Vec<ProcessInitializer> = Vec::new();
        for entry in &self.entries {
            if !entry.profile.is_attached() {
                continue;
            }
            for initializer in entry.module.manifest().process_initializers {
                if !out.iter().any(|seen| {
                    seen.class == initializer.class && seen.method == initializer.method
                }) {
                    out.push(*initializer);
                }
            }
        }
        out
    }

    /// The attached set as the `verdict.json` / launch-reply rows.
    ///
    /// One row per module the session *asked for* plus every module that is
    /// attached, sorted by id, so a verdict can never omit the module it lied
    /// about. `state` is the honest one: `attached` only for a module whose
    /// profile really is attached (`off` detaches), `off` otherwise. `fidelity`
    /// is `real` only for `real`; `stub`/`scripted` passes are labelled so a
    /// verdict that relied on one says so. A report whose details name a
    /// distinct fidelity (for example `gms:microg+spoofed-signature`) carries
    /// it as `fidelity_label` on every verdict row.
    #[must_use]
    pub fn verdict_modules(&self) -> Vec<Value> {
        self.entries
            .iter()
            .map(|entry| {
                let manifest = entry.module.manifest();
                let report = first_use_report(entry, entry.module.report());
                let profile = report.profile;
                let profile_str = profile.unwrap_or(Profile::Off).as_str();
                let mut row = json!({
                    "id": manifest.id,
                    "profile": profile_str,
                    "attach": manifest.attach.as_str(),
                    "state": if report.attached { "attached" } else { "off" },
                    "fidelity": profile_str,
                    "auto": entry.auto,
                    "reason": report.reason,
                    "details": report.details,
                });
                if let Some(label) = report
                    .details
                    .as_ref()
                    .and_then(|details| details.get("fidelity"))
                    .and_then(Value::as_str)
                    .filter(|label| *label != profile_str)
                {
                    row["fidelity_label"] = json!(label);
                }
                row
            })
            .collect()
    }

    /// Drive scripted state on an attached module.
    pub fn control(
        &mut self,
        host: &mut ServiceHost,
        id: &str,
        op: &str,
        args: &Value,
    ) -> Result<Value> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.module.manifest().id == id)
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: "<launch>",
                detail: format!("unknown module {id:?}"),
            })?;
        if !self.entries[index].profile.is_attached() {
            return Err(ServiceError::ModuleRejected {
                module: id_static(self.entries[index].module.as_ref()),
                detail: format!(
                    "module is off, so {op:?} was not applied (no fake success); attach it: {}",
                    attach_call(
                        id_static(self.entries[index].module.as_ref()),
                        default_profile(self.entries[index].module.manifest())
                    )
                ),
            });
        }
        let reply = self.entries[index].module.control(host, op, args);
        // A control op can answer a request a module was holding a callback
        // reference for (the scripted biometric result is the one-shot case).
        // There is no binder transaction to drain after, so the host drains the
        // reference changes here — otherwise the guest's node stays rooted
        // until its next call.
        host.drain_refs();
        reply
    }

    /// Run `f` with the module object for `id` (tests and the launch reply).
    pub fn with_module<R>(&mut self, id: &str, f: impl FnOnce(&mut dyn Module) -> R) -> Option<R> {
        self.entries
            .iter_mut()
            .find(|entry| entry.module.manifest().id == id)
            .map(|entry| f(entry.module.as_mut()))
    }

    /// Register a tombstone for every gap-list name whose module is **not**
    /// attached, and return the names that now answer the structured error.
    ///
    /// Names kept `null` by the AOSP decision are not registered: they answer
    /// `null` like a phone without the feature, and appear as `off` in
    /// [`Self::status_json`] with the reason.
    pub fn install_tombstones(&mut self, host: &mut ServiceHost) -> Vec<&'static str> {
        let mut installed = Vec::new();
        for tombstone in TOMBSTONES {
            if tombstone.reaction != AospReaction::Tombstone {
                continue;
            }
            if self.tombstoned.contains(&tombstone.name) {
                continue;
            }
            let attached = self.entries.iter().any(|entry| {
                entry.module.manifest().id == tombstone.module && entry.profile.is_attached()
            });
            if attached {
                continue;
            }
            // A module that exists and is attached may legitimately register the
            // name itself; the registry only tombstones what nobody serves.
            if let Some(owner) = self.providers.get(tombstone.name) {
                let served = self.entries.iter().any(|entry| {
                    entry.module.manifest().id == *owner && entry.profile.is_attached()
                });
                if served {
                    continue;
                }
            }
            let has_off_node = self.entries.iter().any(|entry| {
                entry.module.manifest().id == tombstone.module
                    && entry
                        .module
                        .off_nodes()
                        .iter()
                        .any(|node| node.service == tombstone.name)
            });
            if has_off_node {
                continue;
            }
            install_tombstone(host, tombstone);
            self.tombstoned.push(tombstone.name);
            installed.push(tombstone.name);
        }
        self.install_off_nodes(host);
        self.sync_first_use_hooks(host);
        installed
    }

    /// Install the honest "off" nodes of every module that is not attached and
    /// declares them ([`Module::off_nodes`]).
    ///
    /// Idempotent: an already installed off node stays in place.
    pub fn install_off_nodes(&mut self, host: &mut ServiceHost) -> Vec<&'static str> {
        let mut installed = Vec::new();
        for index in 0..self.entries.len() {
            if self.entries[index].profile.is_attached() {
                continue;
            }
            for node in self.entries[index].module.off_nodes() {
                if self.off_nodes_installed.contains(&node.service)
                    || self.tombstoned.contains(&node.service)
                {
                    continue;
                }
                host.register_dynamic_named(node.service, node.descriptor, node.node);
                self.off_nodes_installed.push(node.service);
                installed.push(node.service);
            }
            self.entries[index].module.on_off(host);
        }
        installed
    }

    /// Remove the registered first-use hook for `id` from the host, if any.
    fn clear_first_use_hook(&mut self, host: &mut ServiceHost, id: &'static str) {
        if let Some(binder) = self.first_use_hooks.remove(id) {
            host.clear_first_use_hook(binder);
        }
    }

    /// Remove every first-use hook this registry installed.
    fn clear_all_first_use_hooks(&mut self, host: &mut ServiceHost) {
        for (_, binder) in self.first_use_hooks.drain() {
            host.clear_first_use_hook(binder);
        }
        self.clear_playback_first_use_hooks(host);
        host.clear_service_lookup_hook(crate::modules::wifi::SERVICE_NAME);
        host.clear_service_lookup_hook(crate::modules::wifi::NSD_SERVICE_NAME);
        host.clear_service_lookup_hook(crate::modules::launcher_apps::SERVICE_NAME);
        for name in crate::modules::telephony::SERVICE_NAMES {
            host.clear_service_lookup_hook(name);
        }
        for name in crate::modules::bluetooth::SERVICE_NAMES {
            host.clear_service_lookup_hook(name);
        }
    }

    /// Reconcile both module first-use hooks and the keystore lightweight node.
    fn sync_first_use_hooks(&mut self, host: &mut ServiceHost) {
        self.sync_media_first_use_hook(host);
        self.sync_keystore_first_use_hook(host);
        self.sync_wifi_first_use_hook(host);
        self.sync_playback_first_use_hooks(host);
        self.sync_launcherapps_first_use_hook(host);
        self.sync_telephony_first_use_hook(host);
        self.sync_bluetooth_first_use_hook(host);
    }

    fn clear_playback_first_use_hooks(&mut self, host: &mut ServiceHost) {
        for binder in self.playback_hooks.drain(..) {
            host.clear_first_use_hook(binder);
        }
    }

    fn playback_first_use_index(&self) -> Option<usize> {
        use crate::modules::media_playback::MODULE_ID;
        self.entries.iter().position(|entry| {
            let manifest = entry.module.manifest();
            manifest.id == MODULE_ID
                && !entry.profile.is_attached()
                && manifest.supports(Profile::Real)
                && !self.explicit.contains(MODULE_ID)
                && !self.first_use_attempted.contains(MODULE_ID)
                && self.media_bridge.is_some()
        })
    }

    /// Keep the `media.playback` hook on every service the module provides (the
    /// media tombstones and the core `audio` service) exactly while the module
    /// may still attach on first use.
    fn sync_playback_first_use_hooks(&mut self, host: &mut ServiceHost) {
        let desired: Vec<(raydo_parcel::BinderId, &'static str)> =
            if self.playback_first_use_index().is_some() {
                crate::modules::media_playback::SERVICES
                    .iter()
                    .filter_map(|service| {
                        let binder = host.check_service(service.name).ok().flatten()?;
                        Some((binder, service.descriptor))
                    })
                    .collect()
            } else {
                Vec::new()
            };
        if desired.iter().map(|(binder, _)| *binder).eq(self.playback_hooks.iter().copied()) {
            return;
        }
        self.clear_playback_first_use_hooks(host);
        for (binder, descriptor) in desired {
            let state = self.self_weak.clone();
            host.set_first_use_hook(binder, move |host, code, _data| {
                if !crate::modules::media_playback::is_first_use_op(descriptor, code) {
                    return FirstUseHookOutcome::Keep;
                }
                let Some(state) = state.upgrade() else {
                    return FirstUseHookOutcome::Keep;
                };
                let mut state = lock_state(&state);
                state.handle_playback_first_use(host)
            });
            self.playback_hooks.push(binder);
        }
    }

    /// One-shot first-use path for `media.playback`: stage the codec bridge,
    /// attach `real`, and let the new owner answer the original transaction.
    fn handle_playback_first_use(&mut self, host: &mut ServiceHost) -> FirstUseHookOutcome {
        use crate::modules::media_playback::MODULE_ID;
        let Some(index) = self.playback_first_use_index() else {
            return FirstUseHookOutcome::Keep;
        };
        self.first_use_attempted.insert(MODULE_ID);
        self.clear_playback_first_use_hooks(host);
        let reason = crate::modules::auto_attach::PLAYBACK_FIRST_USE_AUTO.to_string();
        self.entries[index].auto = Some(reason.clone());
        if let Some(Err(detail)) = self.media_bridge.as_ref().map(|stage| stage()) {
            return FirstUseHookOutcome::Failed(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("the codec bridge could not be staged: {detail}"),
            });
        }
        match self.attach_inner(
            host,
            index,
            Profile::Real,
            &ModuleConfig::default(),
            Some(reason),
        ) {
            Ok(()) => FirstUseHookOutcome::Handled,
            Err(error) => FirstUseHookOutcome::Failed(error),
        }
    }

    fn sync_wifi_first_use_hook(&mut self, host: &mut ServiceHost) {
        use crate::modules::wifi::{MODULE_ID, NSD_SERVICE_NAME, SERVICE_NAME};
        let eligible = self
            .entries
            .iter()
            .find(|entry| entry.module.manifest().id == MODULE_ID)
            .is_some_and(|entry| {
                let manifest = entry.module.manifest();
                !entry.profile.is_attached()
                    && manifest.supports(Profile::Scripted)
                    && !self.explicit.contains(MODULE_ID)
                    && !self.first_use_attempted.contains(MODULE_ID)
            });
        if !eligible {
            host.clear_service_lookup_hook(SERVICE_NAME);
            host.clear_service_lookup_hook(NSD_SERVICE_NAME);
            return;
        }
        for name in [SERVICE_NAME, NSD_SERVICE_NAME] {
            if host.has_service_lookup_hook(name) {
                continue;
            }
            let state = self.self_weak.clone();
            host.set_service_lookup_hook(name, move |host| {
                let Some(state) = state.upgrade() else {
                    return Ok(());
                };
                let mut state = lock_state(&state);
                state.handle_wifi_first_use(host)
            });
        }
    }

    fn handle_wifi_first_use(&mut self, host: &mut ServiceHost) -> Result<()> {
        use crate::modules::wifi::{MODULE_ID, NSD_SERVICE_NAME, SERVICE_NAME};
        host.clear_service_lookup_hook(SERVICE_NAME);
        host.clear_service_lookup_hook(NSD_SERVICE_NAME);
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.module.manifest().id == MODULE_ID)
        else {
            return Ok(());
        };
        let manifest = self.entries[index].module.manifest();
        if self.entries[index].profile.is_attached()
            || !manifest.supports(Profile::Scripted)
            || self.explicit.contains(MODULE_ID)
            || self.first_use_attempted.contains(MODULE_ID)
        {
            return Ok(());
        }
        self.first_use_attempted.insert(MODULE_ID);
        let reason = crate::modules::auto_attach::WIFI_FIRST_USE_AUTO.to_string();
        self.entries[index].auto = Some(reason.clone());
        self.attach_inner(
            host,
            index,
            Profile::Scripted,
            &ModuleConfig::default(),
            Some(reason),
        )
    }

    fn sync_launcherapps_first_use_hook(&mut self, host: &mut ServiceHost) {
        use crate::modules::launcher_apps::{MODULE_ID, SERVICE_NAME};
        let eligible = self
            .entries
            .iter()
            .find(|entry| entry.module.manifest().id == MODULE_ID)
            .is_some_and(|entry| {
                let manifest = entry.module.manifest();
                !entry.profile.is_attached()
                    && manifest.supports(Profile::Real)
                    && !self.explicit.contains(MODULE_ID)
                    && !self.first_use_attempted.contains(MODULE_ID)
            });
        if !eligible {
            host.clear_service_lookup_hook(SERVICE_NAME);
            return;
        }
        if host.has_service_lookup_hook(SERVICE_NAME) {
            return;
        }
        let state = self.self_weak.clone();
        host.set_service_lookup_hook(SERVICE_NAME, move |host| {
            let Some(state) = state.upgrade() else {
                return Ok(());
            };
            let mut state = lock_state(&state);
            state.handle_launcherapps_first_use(host)
        });
    }

    fn handle_launcherapps_first_use(&mut self, host: &mut ServiceHost) -> Result<()> {
        use crate::modules::launcher_apps::{MODULE_ID, SERVICE_NAME};
        host.clear_service_lookup_hook(SERVICE_NAME);
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.module.manifest().id == MODULE_ID)
        else {
            return Ok(());
        };
        let manifest = self.entries[index].module.manifest();
        if self.entries[index].profile.is_attached()
            || !manifest.supports(Profile::Real)
            || self.explicit.contains(MODULE_ID)
            || self.first_use_attempted.contains(MODULE_ID)
        {
            return Ok(());
        }
        self.first_use_attempted.insert(MODULE_ID);
        let reason = crate::modules::auto_attach::LAUNCHER_APPS_FIRST_USE_AUTO.to_string();
        self.entries[index].auto = Some(reason.clone());
        self.attach_inner(
            host,
            index,
            Profile::Real,
            &ModuleConfig::default(),
            Some(reason),
        )
    }

    fn sync_telephony_first_use_hook(&mut self, host: &mut ServiceHost) {
        use crate::modules::telephony::{MODULE_ID, SERVICE_NAMES};
        let eligible = self
            .entries
            .iter()
            .find(|entry| entry.module.manifest().id == MODULE_ID)
            .is_some_and(|entry| {
                let manifest = entry.module.manifest();
                !entry.profile.is_attached()
                    && manifest.supports(Profile::Stub)
                    && !self.explicit.contains(MODULE_ID)
                    && !self.first_use_attempted.contains(MODULE_ID)
            });
        if !eligible {
            for name in SERVICE_NAMES {
                host.clear_service_lookup_hook(name);
            }
            return;
        }
        for name in SERVICE_NAMES {
            if host.has_service_lookup_hook(name) {
                continue;
            }
            let state = self.self_weak.clone();
            host.set_service_lookup_hook(name, move |host| {
                let Some(state) = state.upgrade() else {
                    return Ok(());
                };
                let mut state = lock_state(&state);
                state.handle_telephony_first_use(host)
            });
        }
    }

    fn handle_telephony_first_use(&mut self, host: &mut ServiceHost) -> Result<()> {
        use crate::modules::telephony::{MODULE_ID, SERVICE_NAMES};
        for name in SERVICE_NAMES {
            host.clear_service_lookup_hook(name);
        }
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.module.manifest().id == MODULE_ID)
        else {
            return Ok(());
        };
        let manifest = self.entries[index].module.manifest();
        if self.entries[index].profile.is_attached()
            || !manifest.supports(Profile::Stub)
            || self.explicit.contains(MODULE_ID)
            || self.first_use_attempted.contains(MODULE_ID)
        {
            return Ok(());
        }
        self.first_use_attempted.insert(MODULE_ID);
        let reason = crate::modules::auto_attach::TELEPHONY_FIRST_USE_AUTO.to_string();
        self.entries[index].auto = Some(reason.clone());
        let config = ModuleConfig::from_json(
            MODULE_ID,
            &serde_json::json!({
                "state": {
                    "sim_state": "absent",
                    "icc_present": false,
                    "line1": null,
                    "network_type": "unknown"
                }
            }),
        )?;
        self.attach_inner(host, index, Profile::Stub, &config, Some(reason))
    }

    fn sync_bluetooth_first_use_hook(&mut self, host: &mut ServiceHost) {
        use crate::modules::bluetooth::{MODULE_ID, SERVICE_NAMES};
        let eligible = self
            .entries
            .iter()
            .find(|entry| entry.module.manifest().id == MODULE_ID)
            .is_some_and(|entry| {
                let manifest = entry.module.manifest();
                !entry.profile.is_attached()
                    && manifest.supports(Profile::Stub)
                    && !self.explicit.contains(MODULE_ID)
                    && !self.first_use_attempted.contains(MODULE_ID)
            });
        if !eligible {
            for name in SERVICE_NAMES {
                host.clear_service_lookup_hook(name);
            }
            return;
        }
        for name in SERVICE_NAMES {
            if host.has_service_lookup_hook(name) {
                continue;
            }
            let state = self.self_weak.clone();
            host.set_service_lookup_hook(name, move |host| {
                let Some(state) = state.upgrade() else {
                    return Ok(());
                };
                let mut state = lock_state(&state);
                state.handle_bluetooth_first_use(host)
            });
        }
    }

    fn handle_bluetooth_first_use(&mut self, host: &mut ServiceHost) -> Result<()> {
        use crate::modules::bluetooth::{MODULE_ID, SERVICE_NAMES};
        for name in SERVICE_NAMES {
            host.clear_service_lookup_hook(name);
        }
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.module.manifest().id == MODULE_ID)
        else {
            return Ok(());
        };
        let manifest = self.entries[index].module.manifest();
        if self.entries[index].profile.is_attached()
            || !manifest.supports(Profile::Stub)
            || self.explicit.contains(MODULE_ID)
            || self.first_use_attempted.contains(MODULE_ID)
        {
            return Ok(());
        }
        self.first_use_attempted.insert(MODULE_ID);
        let reason = crate::modules::auto_attach::BLUETOOTH_FIRST_USE_AUTO.to_string();
        self.entries[index].auto = Some(reason.clone());
        self.attach_inner(
            host,
            index,
            Profile::Stub,
            &ModuleConfig::default(),
            Some(reason),
        )
    }

    /// Keep the media.session first-use hook installed exactly when the module
    /// is on its default detached tombstone: off, not explicitly configured,
    /// not attempted, and the manager name still resolves to the tombstone.
    fn sync_media_first_use_hook(&mut self, host: &mut ServiceHost) {
        use crate::modules::media_session::{MANAGER_DESCRIPTOR, MANAGER_NAME, MODULE_ID};
        let eligible = self
            .entries
            .iter()
            .find(|entry| entry.module.manifest().id == MODULE_ID)
            .is_some_and(|entry| {
                let manifest = entry.module.manifest();
                !entry.profile.is_attached()
                    && manifest.supports(Profile::Scripted)
                    && !self.explicit.contains(MODULE_ID)
                    && !self.first_use_attempted.contains(MODULE_ID)
                    && self.tombstoned.contains(&MANAGER_NAME)
            });
        let desired = if eligible {
            host.check_service(MANAGER_NAME).ok().flatten().filter(|binder| {
                host.descriptor_of(*binder) == Some(MANAGER_DESCRIPTOR)
            })
        } else {
            None
        };
        if self.first_use_hooks.get(MODULE_ID).copied() == desired {
            return;
        }
        self.clear_first_use_hook(host, MODULE_ID);
        let Some(binder) = desired else {
            return;
        };
        self.install_media_first_use_hook(host, binder);
    }

    /// Install (or reinstall after a rejected request) the one-shot media
    /// first-use hook on `binder` with the registry's weak self reference.
    fn install_media_first_use_hook(
        &mut self,
        host: &mut ServiceHost,
        binder: raydo_parcel::BinderId,
    ) {
        use crate::modules::media_session::MODULE_ID;
        let state = self.self_weak.clone();
        host.set_first_use_hook(binder, move |host, code, data| {
            let Some(state) = state.upgrade() else {
                return FirstUseHookOutcome::Keep;
            };
            let mut state = lock_state(&state);
            state.handle_media_first_use(host, code, data)
        });
        self.first_use_hooks.insert(MODULE_ID, binder);
    }

    /// Keep the `security.keystore` lightweight node and one-shot hook
    /// installed exactly when the module is omitted-default: off, not
    /// explicitly configured, not attempted, the vault path is known, and
    /// `raydo.keystore` still resolves to the lightweight descriptor.
    fn sync_keystore_first_use_hook(&mut self, host: &mut ServiceHost) {
        use crate::modules::keystore::{
            KeystoreFirstUseNode, MODULE_ID, SERVICE_DESCRIPTOR, SERVICE_NAME,
        };
        let (present, attached) = self
            .entries
            .iter()
            .find(|entry| entry.module.manifest().id == MODULE_ID)
            .map_or((false, false), |entry| {
                (true, entry.profile.is_attached())
            });
        if !present || attached {
            self.clear_first_use_hook(host, MODULE_ID);
            return;
        }
        let explicit = self.explicit.contains(MODULE_ID);
        let attempted = self.first_use_attempted.contains(MODULE_ID);
        let desired = !explicit
            && !attempted
            && self.keystore_vault.is_some()
            && self
                .entries
                .iter()
                .find(|entry| entry.module.manifest().id == MODULE_ID)
                .is_some_and(|entry| entry.module.manifest().supports(Profile::Real));
        if desired {
            let existing = host
                .check_service(SERVICE_NAME)
                .ok()
                .flatten()
                .filter(|binder| host.descriptor_of(*binder) == Some(SERVICE_DESCRIPTOR))
                .or_else(|| {
                    self.keystore_first_use_node.filter(|binder| {
                        host.descriptor_of(*binder) == Some(SERVICE_DESCRIPTOR)
                    })
                });
            let binder = existing.unwrap_or_else(|| {
                let binder = host.register_dynamic_named(
                    SERVICE_NAME,
                    SERVICE_DESCRIPTOR,
                    Box::new(KeystoreFirstUseNode),
                );
                self.keystore_first_use_node = Some(binder);
                binder
            });
            if self.first_use_hooks.get(MODULE_ID).copied() == Some(binder) {
                return;
            }
            self.clear_first_use_hook(host, MODULE_ID);
            let state = self.self_weak.clone();
            host.set_first_use_hook(binder, move |host, code, data| {
                let Some(state) = state.upgrade() else {
                    return FirstUseHookOutcome::Keep;
                };
                let mut state = lock_state(&state);
                state.handle_keystore_first_use(host, code, data)
            });
            self.first_use_hooks.insert(MODULE_ID, binder);
            return;
        }
        // Explicit off (or explicit detach) removes the lightweight node so the
        // guest sees no host `raydo.keystore` node at all. A failed first-use
        // attempt keeps it, without a hook, so the refusal stays honest.
        self.clear_first_use_hook(host, MODULE_ID);
        if explicit && !attempted {
            if let Some(binder) = self.keystore_first_use_node.take() {
                if host.descriptor_of(binder) == Some(SERVICE_DESCRIPTOR) {
                    let _ = host.remove_service(SERVICE_NAME);
                }
            }
        }
    }

    /// One-shot first-use path for media.session. The request has already been
    /// authenticated read-only by the hook; mark the attempt, attach scripted
    /// once through the normal attach path, and preserve structured errors.
    fn handle_media_first_use(
        &mut self,
        host: &mut ServiceHost,
        code: u32,
        data: &raydo_parcel::Parcel,
    ) -> FirstUseHookOutcome {
        use crate::modules::media_session::{
            authenticate_create_session_package, parse_create_session_claim, CreateSessionClaim,
            MODULE_ID,
        };
        let package = match parse_create_session_claim(code, data) {
            CreateSessionClaim::Malformed => return FirstUseHookOutcome::Keep,
            CreateSessionClaim::MissingPackage => {
                let error = ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    "createSession requires a non-empty packageName".to_string(),
                );
                if let Some(binder) = self.first_use_hooks.get(MODULE_ID).copied() {
                    self.install_media_first_use_hook(host, binder);
                }
                return FirstUseHookOutcome::Failed(error);
            }
            CreateSessionClaim::Package(package) => package,
        };
        let pms = host.pms_state();
        if let Err(error) = authenticate_create_session_package(&package, pms.as_ref()) {
            if let Some(binder) = self.first_use_hooks.get(MODULE_ID).copied() {
                self.install_media_first_use_hook(host, binder);
            }
            return FirstUseHookOutcome::Failed(error);
        }
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.module.manifest().id == MODULE_ID)
        else {
            return FirstUseHookOutcome::Keep;
        };
        let manifest = self.entries[index].module.manifest();
        if self.entries[index].profile.is_attached()
            || !manifest.supports(Profile::Scripted)
            || self.explicit.contains(MODULE_ID)
            || self.first_use_attempted.contains(MODULE_ID)
        {
            return FirstUseHookOutcome::Keep;
        }
        self.first_use_attempted.insert(MODULE_ID);
        self.clear_first_use_hook(host, MODULE_ID);
        let reason = crate::modules::auto_attach::MEDIA_FIRST_USE_AUTO.to_string();
        // Record the attempt reason before attaching so a refusal is still
        // reported as the first-use attempt; the profile stays/returns to off.
        self.entries[index].auto = Some(reason.clone());
        match self.attach_inner(
            host,
            index,
            Profile::Scripted,
            &ModuleConfig::default(),
            Some(reason),
        ) {
            Ok(()) => FirstUseHookOutcome::Handled,
            Err(error) => FirstUseHookOutcome::Failed(error),
        }
    }

    /// One-shot first-use path for `security.keystore`. The hook has already
    /// validated the exact authenticated `raydo.keystore` request; mark the
    /// attempt, attach `real` atomically with the Session-private vault path,
    /// and forward the original transaction to the newly installed owner.
    fn handle_keystore_first_use(
        &mut self,
        host: &mut ServiceHost,
        code: u32,
        data: &raydo_parcel::Parcel,
    ) -> FirstUseHookOutcome {
        use crate::modules::keystore::{
            is_first_use_op, parse_first_use_claim, MODULE_ID, VAULT_DIR_KEY,
        };
        if !is_first_use_op(code) {
            return FirstUseHookOutcome::Keep;
        }
        let Some(claimed) = parse_first_use_claim(data) else {
            return FirstUseHookOutcome::Keep;
        };
        let pid = raydo_parcel::calling_pid();
        let uid = raydo_parcel::calling_uid();
        if pid <= 0 {
            return FirstUseHookOutcome::Keep;
        }
        let Ok(uid_i32) = i32::try_from(uid) else {
            return FirstUseHookOutcome::Keep;
        };
        let Some(pms) = host.pms_state() else {
            return FirstUseHookOutcome::Keep;
        };
        let packages = pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .packages_for_uid(uid_i32);
        if packages.len() != 1 || packages[0] != claimed {
            return FirstUseHookOutcome::Keep;
        }
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.module.manifest().id == MODULE_ID)
        else {
            return FirstUseHookOutcome::Keep;
        };
        let manifest = self.entries[index].module.manifest();
        if self.entries[index].profile.is_attached()
            || !manifest.supports(Profile::Real)
            || self.explicit.contains(MODULE_ID)
            || self.first_use_attempted.contains(MODULE_ID)
        {
            return FirstUseHookOutcome::Keep;
        }
        let Some(vault) = self.keystore_vault.clone() else {
            return FirstUseHookOutcome::Keep;
        };
        self.first_use_attempted.insert(MODULE_ID);
        self.clear_first_use_hook(host, MODULE_ID);
        let reason = crate::modules::auto_attach::KEYSTORE_FIRST_USE_AUTO.to_string();
        // Record the attempt reason before attaching so a failure verdict still
        // carries the exact first-use label; the profile stays/returns to off.
        self.entries[index].auto = Some(reason.clone());
        let Some(vault_str) = vault.to_str() else {
            return FirstUseHookOutcome::Failed(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: "keystore vault path is not valid UTF-8".to_string(),
            });
        };
        let config = match ModuleConfig::from_json(
            MODULE_ID,
            &json!({ VAULT_DIR_KEY: vault_str }),
        ) {
            Ok(config) => config,
            Err(error) => return FirstUseHookOutcome::Failed(error),
        };
        match self.attach_inner(host, index, Profile::Real, &config, Some(reason)) {
            Ok(()) => FirstUseHookOutcome::Handled,
            Err(error) => FirstUseHookOutcome::Failed(error),
        }
    }

    /// The tombstone names currently registered.
    #[must_use]
    pub fn tombstoned(&self) -> &[&'static str] {
        &self.tombstoned
    }

    /// The generated capability payload: every module, every profile, what is
    /// attached, and every gap name with its AOSP decision.
    ///
    /// `raydo_capabilities` and the `raydo_help` limits section are both rendered
    /// from this (ADR-0029 item 6): one source, so the docs cannot drift.
    #[must_use]
    pub fn status_json(&self) -> Value {
        let modules: Vec<Value> = self
            .entries
            .iter()
            .map(|entry| {
                let manifest = entry.module.manifest();
                let mut value = manifest.to_json();
                if let Value::Object(map) = &mut value {
                    map.insert("profile".into(), json!(entry.profile.as_str()));
                    map.insert("attached".into(), json!(entry.profile.is_attached()));
                    map.insert(
                        "default_profile".into(),
                        json!(default_profile(manifest).as_str()),
                    );
                    map.insert(
                        "attach_call".into(),
                        json!(attach_call(manifest.id, default_profile(manifest))),
                    );
                    if let Some(auto) = &entry.auto {
                        map.insert("auto".into(), json!(auto));
                    }
                    let report = first_use_report(entry, entry.module.report());
                    if let Some(details) = report.details {
                        if entry.auto.as_deref()
                            == Some(crate::modules::auto_attach::WIFI_FIRST_USE_AUTO)
                        {
                            map.insert(
                                "fidelity_label".into(),
                                json!(crate::modules::wifi::FIRST_USE_FIDELITY_LABEL),
                            );
                        }
                        map.insert("details".into(), details);
                    }
                    if entry.auto.as_deref()
                        == Some(crate::modules::auto_attach::WIFI_FIRST_USE_AUTO)
                    {
                        if let Some(reason) = report.reason {
                            map.insert("reason".into(), json!(reason));
                        }
                    }
                }
                value
            })
            .collect();
        let gaps: Vec<Value> = TOMBSTONES
            .iter()
            .map(|tombstone| {
                let attached_owner = self
                    .entries
                    .iter()
                    .find(|entry| entry.module.manifest().id == tombstone.module)
                    .map(|entry| entry.profile.is_attached())
                    .unwrap_or(false);
                let state = if attached_owner {
                    "attached"
                } else {
                    match tombstone.reaction {
                        AospReaction::Tombstone => "tombstone",
                        AospReaction::Null => "off",
                        AospReaction::OffNode => "off_node",
                    }
                };
                json!({
                    "service": tombstone.name,
                    "descriptor": tombstone.descriptor,
                    "module": tombstone.module,
                    "state": state,
                    "reason": tombstone.reason,
                    "aosp": match tombstone.reaction {
                        AospReaction::Tombstone => "tombstone",
                        AospReaction::Null => "null",
                        AospReaction::OffNode => "no_hardware",
                    },
                    "evidence": tombstone.evidence,
                })
            })
            .collect();
        json!({
            "attached": self.attached().iter().map(|(id, profile)| json!({
                "id": id,
                "profile": profile.as_str(),
            })).collect::<Vec<_>>(),
            "modules": modules,
            "gaps": gaps,
            "auto_attach": {
                "system.permissions": "auto-attached at launch as real when the APK manifest declares a dangerous permission (including an app-declared dangerous permission) and no services spec names system.permissions; an explicit spec (including off) always wins; an auto-attached spec whose system APK is missing is skipped as off and reported via auto",
                "webview": "auto-attached at launch as real when the APK manifest declares feature android.software.webview or its DEX references android.webkit.WebView/WebViewClient/WebChromeClient/WebSettings and no services spec names webview; an explicit spec (including off) always wins; an auto-attached spec whose system APK is missing is skipped as off and reported via auto (an explicit real spec still refuses with SYSTEM_APK_MISSING)",
                "accessibility": "auto-attached at launch as real with config introspection:true when the APK bundles lib/x86_64/libflutter.so (Flutter semantics) and no services spec names accessibility; an explicit spec (including off) always wins; an auto-attached spec whose system APK is missing is skipped as off and reported via auto",
                "location": "auto-attached at launch as scripted when the APK manifest declares android.permission.ACCESS_MOCK_LOCATION or its DEX references a LocationManager test-provider method (addTestProvider, removeTestProvider, setTestProviderLocation, setTestProviderEnabled) and no services spec names location; an explicit spec (including off) always wins",
                "media.session": "auto-attached as scripted on the first valid ISessionManager.createSession transaction when the module is off and no explicit services spec or manual attach/detach names it; malformed or unrelated calls leave it off; the one-shot attach reports auto: first media.session transaction on success and never claims playback",
                "media.playback": "auto-attached as real on the first call that needs audio output, focus, a codec, an extractor or a media player when the module is off and no explicit services spec or manual detach names it; volume keys, stream volume, audio mode and capture policy never attach it; the attach reports auto: first media.playback transaction, a null audio sink records PCM and no speaker is claimed; codecs load inside the app only when the app uses one; an explicit off always wins",
                "net.wifi": "auto-attached as scripted on the first wifi or servicediscovery service lookup when the module is off and no explicit services spec or manual attach/detach names it; the attach publishes android.hardware.wifi before the binder is returned and reports auto: first wifi service lookup with fidelity_label net.wifi:simulated(first-use); an explicit off always wins",
                "security.keystore": "omitted default keeps the module off with a lightweight raydo.keystore first-use hook and zero vault/files/crypto/owner work; the first authenticated raydo.keystore transaction atomically attaches real with auto: first security.keystore transaction and reports SECURITY_LEVEL_SOFTWARE (never a Host vault path); malformed/unauthenticated calls leave it off; explicit real or inherited enabling attaches real eagerly; explicit off or inherited disabling installs no host node and keeps the honest AndroidKeyStore not found diagnostic",
                "system.launcherapps": "auto-attached as real on the first launcherapps service lookup when the module is off and no explicit services spec or manual attach/detach names it; the attach reports auto: first launcher apps service lookup; an explicit off always wins",
                "net.telephony": "auto-attached as stub with no-SIM state on the first phone, iphonesubinfo, telephony.registry or isms service lookup when the module is off and no explicit services spec or manual attach/detach names it; the attach reports auto: first telephony service lookup; an explicit off always wins",
            },
        })
    }

    /// The generated `docs/MODULES.md` body (ADR-0029 item 6, root-cause fix D).
    ///
    /// Everything here is derived from the registry: the module manifests
    /// (profiles, attach mode, budget, what each one provides, its control
    /// ops) and the `TOMBSTONES` decision table. `tests/modules_doc.rs`
    /// regenerates it and fails when the checked-in copy is stale, so the
    /// document an agent plans from cannot drift from the build.
    ///
    /// Regenerate with
    /// `cargo run -p raydo-services --example gen-modules-docs > docs/MODULES.md`.
    #[must_use]
    pub fn modules_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# Service modules (generated)\n\n");
        out.push_str(
            "Generated from `ModuleRegistry::standard()` (ADR-0029). Do not edit this \
             block by hand: `cargo run -p raydo-services --example gen-modules-docs > \
             docs/MODULES.md`, and `crates/raydo-services/tests/modules_doc.rs` fails when \
             it is stale.\n\n",
        );
        out.push_str(
            "A module is a set of Android system pieces attached to a session. `off` is \
             always available and is not listed under `profiles`; a profile that is listed \
             is an implementation, and a verdict that relies on `stub` or `scripted` says \
             so. `attach` is `at-launch` (only in `raydo_launch {services: [...]}`) or `hot` \
             (also on a live session with `raydo_services`).\n\n",
        );
        out.push_str(
            "At launch the session also auto-attaches `system.permissions` (`real`) when \
             the APK manifest declares a dangerous permission, `webview` (`real`) when \
             the manifest declares `android.software.webview` or its DEX references \
             `android.webkit.WebView`, `accessibility` (`real`, `config: \
             {introspection: true}`) when the APK bundles `lib/x86_64/libflutter.so` \
             (Flutter semantics), `location` (`scripted`) when the manifest declares \
             `android.permission.ACCESS_MOCK_LOCATION` or the DEX references a \
             `LocationManager` test-provider method (`addTestProvider`, \
             `removeTestProvider`, `setTestProviderLocation`, \
             `setTestProviderEnabled`), `system.settings` (`real`) when the DEX names a \
             handled `android.settings.*` action, `system.wallpaper` (`real`) when \
             the manifest declares `android.software.live_wallpaper` or its DEX \
             references live wallpaper APIs, `system.media-projection` (`real`) when \
             the manifest declares `android.permission.FOREGROUND_SERVICE_MEDIA_PROJECTION` \
             or its DEX references MediaProjection, `system.downloads` (`real`) when \
             the DEX references `android.app.DownloadManager`, and `network` (`real`) when the \
             manifest declares `android.permission.INTERNET` and the Host can give a \
             network; an explicit `services` spec for that module \
             (including `off`) always wins, and an auto-attached module whose \
             declared system APK is missing is skipped as `off` with the reason \
             added to `auto` so launch still succeeds; an explicit `real` spec \
             with a missing system APK still refuses with `SYSTEM_APK_MISSING`. \
             The launch reply's `modules[]` row carries `auto` with the reason \
             (for example `manifest declares android.permission.CAMERA`), and \
             `off` hardware modules answer Android's no-hardware path through \
             their off nodes. On the first valid `ISessionManager.createSession` \
             transaction, a default detached `media.session` module attaches \
             once as `scripted` with `auto: first media.session transaction`; an \
             explicit `services` spec (including `off`), manual attach or detach \
             always wins, and malformed or unrelated calls leave it off. The first \
             call that needs audio output, audio focus, a codec, an extractor or a \
             media player attaches a default detached `media.playback` once as `real` \
             with `auto: first media.playback transaction` (in-process stock software \
             codecs and a null audio sink that records PCM, never a speaker); volume \
             keys, stream volume and audio mode stay with `core`, and an explicit \
             `off` always wins. An omitted \
             `security.keystore` module stays `off` with a lightweight `raydo.keystore` \
             first-use hook and zero vault, file, crypto or owner work; the first \
             authenticated `raydo.keystore` transaction attaches it `real` once with \
             `auto: first security.keystore transaction` and reports \
             `SECURITY_LEVEL_SOFTWARE` (never a Host vault path). An explicit \
             `services` spec (`real` or `off`) or inherited `RAYDO_ART_KEYSTORE` \
             always wins; explicit `off` installs no host node and keeps the honest \
             `AndroidKeyStore not found` diagnostic. The first lookup of `wifi` or \
             `servicediscovery` auto-attaches a default detached `net.wifi` once as \
             `scripted` with `auto: first wifi service lookup` and \
             `fidelity_label: net.wifi:simulated(first-use)`; an explicit `services` \
             spec (including `off`) always wins. The first lookup of `phone`, \
             `iphonesubinfo`, `telephony.registry` or `isms` auto-attaches a default \
             detached `net.telephony` once as `stub` with no-SIM state \
             (`sim_state: absent`, `icc_present: false`, `line1: null`, \
             `network_type: unknown`) and `auto: first telephony service lookup`; \
             an explicit `services` spec (including `off`) always wins.\n\n",
        );
        out.push_str("## Modules\n\n");
        out.push_str(
            "| module | profiles | attach | security | RAM (MiB) | startup (ms) | summary | provides | controls |\n",
        );
        out.push_str("|---|---|---|---|---|---|---|---|---|\n");
        for manifest in self.manifests() {
            let provides: Vec<String> = manifest
                .services
                .iter()
                .map(|service| format!("`{}`", service.name))
                .chain(manifest.features.iter().map(|f| format!("feature `{f}`")))
                .chain(manifest.providers.iter().map(|p| format!("provider `{p}`")))
                .chain(
                    manifest
                        .broadcasts
                        .iter()
                        .map(|b| format!("broadcast `{b}`")),
                )
                .chain(manifest.windows.iter().map(|w| format!("window `{w}`")))
                .chain(manifest.system_apps.iter().map(|a| format!("app `{a}`")))
                .collect();
            let controls = if manifest.controls.is_empty() {
                "\u{2014}".to_string()
            } else {
                manifest
                    .controls
                    .iter()
                    .map(|op| format!("`{}`", op.name))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let mut profiles = manifest
                .profiles_with_off()
                .iter()
                .map(|profile| format!("`{profile}`"))
                .collect::<Vec<_>>();
            if !manifest.requires.is_empty() {
                profiles.push(format!(
                    "requires {}",
                    manifest
                        .requires
                        .iter()
                        .map(|id| format!("`{id}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if !manifest.requires_host_tools.is_empty() {
                profiles.push(format!(
                    "needs {}",
                    manifest
                        .requires_host_tools
                        .iter()
                        .map(|tool| format!("`{tool}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            out.push_str(&format!(
                "| `{}` | {} | `{}` | `{}` | {} | {} | {} | {} | {} |\n",
                manifest.id,
                profiles.join(", "),
                manifest.attach.as_str(),
                manifest.security.as_str(),
                manifest.budget.ram_mib,
                manifest.budget.startup_ms,
                manifest.summary,
                provides.join(", "),
                controls
            ));
        }
        out.push_str("\n`RAM` is the manifest's declared attach budget.\n\n");

        out.push_str("## Control operations\n\n");
        out.push_str(
            "`raydo_service_ctl {module, op, args}` (also `service_ctl:` in a scenario).\n\n",
        );
        out.push_str("| module | op | args |\n|---|---|---|\n");
        let mut any_control = false;
        for manifest in self.manifests() {
            for op in manifest.controls {
                any_control = true;
                out.push_str(&format!(
                    "| `{}` | `{}` | {} |\n",
                    manifest.id, op.name, op.args
                ));
            }
        }
        if !any_control {
            out.push_str("| \u{2014} | \u{2014} | no module declares a control op |\n");
        }
        out.push('\n');

        out.push_str("## Names with no module attached\n\n");
        out.push_str(
            "A name a phone publishes that this build does not. Each row says what the app \
             observes: a structured `UNSUPPORTED_ANDROID_API` naming the module and the attach \
             call, or Android's own missing path (`null`) where AOSP builds a working manager \
             from it.\n\n",
        );
        out.push_str("| name | module | answer | why |\n|---|---|---|---|\n");
        for tombstone in TOMBSTONES {
            out.push_str(&format!(
                "| `{}` | `{}` | {} | {} |\n",
                tombstone.name,
                tombstone.module,
                match tombstone.reaction {
                    AospReaction::Tombstone => "structured `UNSUPPORTED_ANDROID_API`",
                    AospReaction::Null => "Android's missing path (`null`)",
                    AospReaction::OffNode => {
                        "Android's no-hardware answer (off node: manager reports no hardware)"
                    }
                },
                tombstone.reason
            ));
        }
        out
    }

    /// The generated "service modules" section of the `raydo_help` limits topic.
    ///
    /// Markdown, because it is spliced into the agent guide: a table of
    /// modules and a table of names this build does not publish, each with its
    /// state and the call that changes it.
    #[must_use]
    pub fn limits_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("### Service modules (generated from the module registry)\n\n");
        out.push_str(
            "A module is attached with `raydo_launch {services: [{id, profile}]}` or the \
             `--service id[:profile]` CLI flag. `off` means the framework takes its real \
             \"missing\" path and every reply says so. `stub` and `scripted` answers are \
             never a real implementation and a verdict that relies on them says so. \
             Launch auto-attaches `system.permissions` (`real`) for an APK manifest that \
             declares a dangerous permission, `webview` (`real`) for a manifest feature \
             `android.software.webview` or DEX reference to `android.webkit.WebView`, and \
             `accessibility` (`real`, `config: {introspection: true}`) for an APK bundling \
             `lib/x86_64/libflutter.so`; an explicit `services` spec (including `off`) \
             always wins, and an auto-attached module whose system APK is missing is \
             skipped as `off` with the reason added to `auto` in the launch reply's \
             `modules[]` row (an explicit `real` spec still refuses with \
             `SYSTEM_APK_MISSING`). The first valid `ISessionManager.createSession` \
             transaction auto-attaches a default detached `media.session` once as \
             `scripted` with `auto: first media.session transaction`; an explicit \
             spec (including `off`), manual attach or detach always wins. The first \
             call that needs audio output, audio focus, a codec, an extractor or a \
             media player attaches a default detached `media.playback` once as `real` \
             with `auto: first media.playback transaction` (stock software codecs, a \
             null audio sink, never a speaker); an explicit `off` always wins. An omitted \
             `security.keystore` module stays `off` with a lightweight first-use \
             hook and zero vault, file, crypto or owner work; the first authenticated \
             `raydo.keystore` transaction attaches it `real` once with \
             `auto: first security.keystore transaction` and reports \
             `SECURITY_LEVEL_SOFTWARE` (never a Host vault path); explicit `off` \
             installs no host node and keeps the honest `AndroidKeyStore not found` \
             diagnostic. The first lookup of `wifi` or `servicediscovery` \
             auto-attaches a default detached `net.wifi` once as `scripted` with \
             `auto: first wifi service lookup`; an explicit `services` spec \
             (including `off`) always wins.\n\n",
        );
        out.push_str("| module | profiles | attach | RAM | what it provides |\n");
        out.push_str("|---|---|---|---|---|\n");
        for manifest in self.manifests() {
            let provides: Vec<String> = manifest
                .services
                .iter()
                .map(|service| format!("`{}`", service.name))
                .chain(manifest.providers.iter().map(|p| format!("provider `{p}`")))
                .chain(manifest.windows.iter().map(|w| format!("window `{w}`")))
                .chain(
                    manifest
                        .system_apps
                        .iter()
                        .map(|app| format!("app `{app}`")),
                )
                .collect();
            out.push_str(&format!(
                "| `{}` | {} | {} | \u{2264}{} MiB (estimated) | {} |\n",
                manifest.id,
                manifest
                    .profiles_with_off()
                    .iter()
                    .map(|profile| format!("`{profile}`"))
                    .collect::<Vec<_>>()
                    .join(", "),
                manifest.attach.as_str(),
                manifest.budget.ram_mib,
                provides.join(", ")
            ));
        }
        out.push('\n');
        out.push_str(
            "Names a phone publishes that this build does not (module `off`): each one \
             reports the module and the attach call, or answers Android's real missing \
             path where AOSP needs the null or the off node's no-hardware state.\n\n",
        );
        out.push_str("| name | module | answer | why |\n|---|---|---|---|\n");
        for tombstone in TOMBSTONES {
            out.push_str(&format!(
                "| `{}` | `{}` | {} | {} |\n",
                tombstone.name,
                tombstone.module,
                match tombstone.reaction {
                    AospReaction::Tombstone => "structured `UNSUPPORTED_ANDROID_API`",
                    AospReaction::Null => "Android's missing path (`null`)",
                    AospReaction::OffNode => {
                        "Android's no-hardware answer (off node: manager reports no hardware)"
                    }
                },
                tombstone.reason
            ));
        }
        out
    }
}

/// The per-session module registry: the one source of truth for which modules
/// exist, what they provide and what is attached (ADR-0029 items 1, 6).
///
/// The state lives behind an `Arc<Mutex<...>>` so the host's first-use hook can
/// call the same attach path while a transaction is in flight, without
/// recursive registry locking.
pub struct ModuleRegistry {
    state: Arc<Mutex<RegistryState>>,
}

fn lock_state(state: &Arc<Mutex<RegistryState>>) -> MutexGuard<'_, RegistryState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl ModuleRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        let state = Arc::new_cyclic(|weak| {
            Mutex::new(RegistryState::new(weak.clone()))
        });
        Self { state }
    }

    /// The standard registry: `core` (always attached) plus the modules this
    /// build ships.
    #[must_use]
    pub fn standard() -> Self {
        let mut registry = Self::new();
        for module in [
            Box::new(crate::core_module::CoreModule::new()) as Box<dyn Module>,
            Box::new(crate::modules::accessibility::AccessibilityModule::new()),
            Box::new(crate::modules::permissions::PermissionsModule::new()),
            Box::new(crate::modules::notifications::NotificationsModule::new()),
            Box::new(crate::modules::sensors::SensorsModule::new()),
            Box::new(crate::modules::vibrator::VibratorModule::new()),
            Box::new(crate::modules::location::LocationModule::new()),
            Box::new(crate::modules::telephony::TelephonyModule::new()),
            Box::new(crate::modules::bluetooth::BluetoothModule::new()),
            Box::new(crate::modules::biometric::BiometricModule::new()),
            Box::new(crate::modules::network::NetworkModule::new()),
            Box::new(crate::modules::webview::WebviewModule::new()),
            Box::new(crate::modules::wifi::WifiModule::new()),
            Box::new(crate::modules::media_playback::MediaPlaybackModule::new()),
            Box::new(crate::modules::media_session::MediaSessionModule::new()),
            Box::new(crate::modules::camera::CameraModule::new()),
            Box::new(crate::modules::multiwindow::MultiwindowModule::new()),
            Box::new(crate::modules::launcher::LauncherModule::new()),
            Box::new(crate::modules::launcher_apps::LauncherAppsModule::new()),
            Box::new(crate::modules::widgets::WidgetsModule::new()),
            Box::new(crate::modules::settings::SettingsModule::new()),
            Box::new(crate::modules::wallpaper::WallpaperModule::new()),
            Box::new(crate::modules::media_projection::MediaProjectionModule::new()),
            Box::new(crate::modules::downloads::DownloadsModule::new()),
            Box::new(crate::modules::keystore::KeystoreModule::new()),
            Box::new(crate::modules::jobs::JobsModule::new()),
            Box::new(crate::modules::battery::BatteryModule::new()),
            Box::new(crate::modules::gms::GmsModule::new()),
            Box::new(crate::modules::time::TimeModule::new()),
        ]
        .into_iter()
        .chain(crate::modules::tail_stubs::modules())
        {
            if let Err(error) = registry.add(module) {
                panic!("standard module set is invalid: {error}");
            }
        }
        registry
    }

    /// Add a module. Returns the manifest-validation error when the manifest is
    /// invalid; a module with an invalid manifest is never installed.
    pub fn add(&mut self, module: Box<dyn Module>) -> std::result::Result<(), String> {
        lock_state(&self.state).add(module)
    }

    /// Every manifest, in registration order.
    #[must_use]
    pub fn manifests(&self) -> Vec<&'static ModuleManifest> {
        lock_state(&self.state).manifests()
    }

    /// The manifest for `id`.
    #[must_use]
    pub fn manifest(&self, id: &str) -> Option<&'static ModuleManifest> {
        lock_state(&self.state).manifest(id)
    }

    /// The module id that provides a `ServiceManager` name.
    #[must_use]
    pub fn module_of_service(&self, name: &str) -> Option<&'static str> {
        lock_state(&self.state).module_of_service(name)
    }

    /// The current profile of `id` (`Off` when it does not exist).
    #[must_use]
    pub fn profile(&self, id: &str) -> Option<Profile> {
        lock_state(&self.state).profile(id)
    }

    /// True when the module exists.
    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        lock_state(&self.state).contains(id)
    }

    /// Every id, in registration order.
    #[must_use]
    pub fn ids(&self) -> Vec<&'static str> {
        lock_state(&self.state).ids()
    }

    /// Attach `id` with `profile`.
    pub fn attach(
        &mut self,
        host: &mut ServiceHost,
        id: &str,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        lock_state(&self.state).attach(host, id, profile, config)
    }

    /// Detach `id`, removing every registration it made.
    pub fn detach(&mut self, host: &mut ServiceHost, id: &str) -> Result<()> {
        lock_state(&self.state).detach(host, id)
    }

    /// Attach a module to a **live** session (`raydo_services {op: "attach"}`).
    pub fn attach_live(
        &mut self,
        host: &mut ServiceHost,
        id: &str,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        lock_state(&self.state).attach_live(host, id, profile, config)
    }

    /// Detach a module from a **live** session.
    pub fn detach_live(&mut self, host: &mut ServiceHost, id: &str) -> Result<()> {
        lock_state(&self.state).detach_live(host, id)
    }

    /// Record that a module is already installed on the host.
    pub fn adopt_attached(&mut self, id: &str, profile: Profile) -> Result<()> {
        lock_state(&self.state).adopt_attached(id, profile)
    }

    /// Attach every requested spec, in order.
    pub fn attach_session(
        &mut self,
        host: &mut ServiceHost,
        specs: &[ModuleSpec],
    ) -> Result<Vec<(&'static str, Profile)>> {
        lock_state(&self.state).attach_session(host, specs)
    }

    /// The attached modules and their profiles, in attach order.
    #[must_use]
    pub fn attached(&self) -> Vec<(&'static str, Profile)> {
        lock_state(&self.state).attached()
    }

    /// Every module's honest report, attached or not.
    #[must_use]
    pub fn reports(&self) -> Vec<ModuleReport> {
        lock_state(&self.state).reports()
    }

    /// Take the session handles a module published at attach (`core` only).
    pub fn take_session_handles(&mut self) -> Option<crate::registry::LiveHandles> {
        lock_state(&self.state).take_session_handles()
    }

    /// Every `ServiceManager` name some module in this registry can provide.
    #[must_use]
    pub fn provided_names(&self) -> Vec<&'static str> {
        lock_state(&self.state).provided_names()
    }

    /// The framework initializers the guest process must run before app boot.
    #[must_use]
    pub fn process_initializers(&self) -> Vec<ProcessInitializer> {
        lock_state(&self.state).process_initializers()
    }

    /// The attached set as the `verdict.json` / launch-reply rows.
    #[must_use]
    pub fn verdict_modules(&self) -> Vec<Value> {
        lock_state(&self.state).verdict_modules()
    }

    /// Drive scripted state on an attached module.
    pub fn control(
        &mut self,
        host: &mut ServiceHost,
        id: &str,
        op: &str,
        args: &Value,
    ) -> Result<Value> {
        lock_state(&self.state).control(host, id, op, args)
    }

    /// Run `f` with the module object for `id` (tests and the launch reply).
    pub fn with_module<R>(&mut self, id: &str, f: impl FnOnce(&mut dyn Module) -> R) -> Option<R> {
        lock_state(&self.state).with_module(id, f)
    }

    /// Register a tombstone for every gap-list name whose module is not attached.
    pub fn install_tombstones(&mut self, host: &mut ServiceHost) -> Vec<&'static str> {
        lock_state(&self.state).install_tombstones(host)
    }

    /// Install the honest "off" nodes of every module that is not attached.
    pub fn install_off_nodes(&mut self, host: &mut ServiceHost) -> Vec<&'static str> {
        lock_state(&self.state).install_off_nodes(host)
    }

    /// Set the Session-private vault path used by the omitted-default
    /// `security.keystore` first-use hook. No vault directory or file is
    /// created until a real first transaction.
    pub fn set_keystore_vault(&mut self, path: Option<std::path::PathBuf>) {
        lock_state(&self.state).set_keystore_vault(path);
    }

    /// Let `media.playback` attach on first use, with `bridge` staging the
    /// guest codec library at that moment.
    pub fn set_media_bridge(&mut self, bridge: MediaBridge) {
        lock_state(&self.state).set_media_bridge(bridge);
    }

    /// The tombstone names currently registered.
    #[must_use]
    pub fn tombstoned(&self) -> Vec<&'static str> {
        lock_state(&self.state).tombstoned().to_vec()
    }

    /// The generated capability payload.
    #[must_use]
    pub fn status_json(&self) -> Value {
        lock_state(&self.state).status_json()
    }

    /// The generated `docs/MODULES.md` body.
    #[must_use]
    pub fn modules_markdown(&self) -> String {
        lock_state(&self.state).modules_markdown()
    }

    /// The generated "service modules" section of the `raydo_help` limits topic.
    #[must_use]
    pub fn limits_markdown(&self) -> String {
        lock_state(&self.state).limits_markdown()
    }
}

impl Default for ModuleRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn first_use_report(entry: &Entry, mut report: ModuleReport) -> ModuleReport {
    if entry.auto.as_deref() != Some(crate::modules::auto_attach::WIFI_FIRST_USE_AUTO) {
        return report;
    }
    let label = crate::modules::wifi::FIRST_USE_FIDELITY_LABEL;
    report.details = Some(json!({
        "simulated": true,
        "first_use": true,
        "fidelity": label,
        "label": label,
    }));
    let base = report.reason.unwrap_or_default();
    report.reason = Some(if base.is_empty() {
        label.to_string()
    } else {
        format!("{label}: {base}")
    });
    report
}

fn id_static(module: &dyn Module) -> &'static str {
    module.manifest().id
}

/// The generated capability payload for `raydo_capabilities`.
///
/// One source (this registry), rendered by the MCP server: the module catalog
/// with every profile it implements, what the default session attaches, and
/// every gap name with its AOSP decision (ADR-0029 item 6).
#[must_use]
pub fn capabilities_json() -> Value {
    let registry = ModuleRegistry::standard();
    let mut status = registry.status_json();
    if let Value::Object(map) = &mut status {
        map.insert(
            "default_session".into(),
            json!([{"id": "core", "profile": "real"}]),
        );
        map.insert("core_attached".into(), json!(true));
    }
    status
}

/// Install the standard module set on `host`: attach `core` and tombstone every
/// gap name no module serves.
///
/// This is the one call a session makes before the guest starts. `core` is
/// always attached at `real`, so an existing session's service table is exactly
/// what it was before modules existed (ADR-0029 item 1) plus the tombstones.
pub fn install_standard(host: &mut ServiceHost) -> ModuleRegistry {
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(host, "core", Profile::Real, &ModuleConfig::default())
        .expect("core module attach cannot fail");
    registry.install_tombstones(host);
    registry
}

/// One live session's module set: the host plus the registry attached to it.
///
/// This is the object the launch paths use (ADR-0029 item 4). It owns both
/// halves so a caller can never attach a module to one host and report it on
/// another:
///
/// ```ignore
/// let mut session = SessionModules::new();
/// session.attach(&specs)?;              // core + specs + tombstones
/// let handles = session.take_session_handles();
/// let (host, registry) = session.into_parts();
/// ```
///
/// The Rust VM launch keeps the object; the ART launcher takes the host out
/// after attaching so the peer thread can serve it.
pub struct SessionModules {
    host: ServiceHost,
    registry: ModuleRegistry,
    /// Handles a host that was installed before this object existed (the
    /// zygote host template) published. Taken before any module's own.
    adopted_handles: Option<crate::registry::LiveHandles>,
}

impl SessionModules {
    /// An empty host and the standard module set (nothing attached yet).
    #[must_use]
    pub fn new() -> Self {
        let registry = ModuleRegistry::standard();
        let mut host = ServiceHost::new();
        Self::declare_modules(&mut host, &registry);
        Self {
            host,
            registry,
            adopted_handles: None,
        }
    }

    /// A session around a host that already exists (the zygote host template).
    #[must_use]
    pub fn with_host(host: ServiceHost) -> Self {
        let registry = ModuleRegistry::standard();
        let mut host = host;
        Self::declare_modules(&mut host, &registry);
        Self {
            host,
            registry,
            adopted_handles: None,
        }
    }

    /// A session around a host that already has `core` installed and its
    /// handles published (the zygote host template).
    #[must_use]
    pub fn from_installed(host: ServiceHost, handles: crate::registry::LiveHandles) -> Self {
        let mut registry = ModuleRegistry::standard();
        registry
            .adopt_attached("core", Profile::Real)
            .expect("the standard registry contains core");
        let mut host = host;
        Self::declare_modules(&mut host, &registry);
        Self {
            host,
            registry,
            adopted_handles: Some(handles),
        }
    }

    /// Declare every module's `ServiceManager` names on the host, so a name a
    /// module owns is *declared* before the module is attached (ADR-0029 item 3:
    /// the session knows the whole module set, an agent attaches a subset).
    fn declare_modules(host: &mut ServiceHost, registry: &ModuleRegistry) {
        for name in registry.provided_names() {
            host.declare_service_name(name);
        }
    }

    /// Attach `core` (always `real`), the requested specs in order, and a
    /// tombstone for every gap name nobody serves.
    ///
    /// A refused spec leaves the host exactly as it was: `core` is attached
    /// first and every later attach rolls its own scope back on error, so the
    /// caller can report the error instead of running an app against a
    /// half-attached session.
    pub fn attach(&mut self, specs: &[ModuleSpec]) -> Result<()> {
        self.registry.attach_session(&mut self.host, specs)?;
        self.registry.install_tombstones(&mut self.host);
        Ok(())
    }

    /// Set the Session-private vault path for the omitted-default
    /// `security.keystore` first-use hook and reconcile the lightweight node.
    pub fn set_keystore_vault(&mut self, path: Option<std::path::PathBuf>) {
        self.registry.set_keystore_vault(path);
        let state = &self.registry.state;
        let mut state = lock_state(state);
        state.sync_first_use_hooks(&mut self.host);
    }

    /// Let `media.playback` attach on first use (see
    /// [`ModuleRegistry::set_media_bridge`]).
    pub fn set_media_bridge(&mut self, bridge: MediaBridge) {
        self.registry.set_media_bridge(bridge);
        lock_state(&self.registry.state).sync_first_use_hooks(&mut self.host);
    }

    /// Attach a `hot` module to the live session.
    pub fn attach_live(&mut self, id: &str, profile: Profile, config: &ModuleConfig) -> Result<()> {
        self.registry
            .attach_live(&mut self.host, id, profile, config)?;
        self.registry.install_tombstones(&mut self.host);
        Ok(())
    }

    /// Detach a `hot` module from the live session.
    pub fn detach_live(&mut self, id: &str) -> Result<()> {
        self.registry.detach_live(&mut self.host, id)
    }

    /// Drive scripted state.
    pub fn control(&mut self, id: &str, op: &str, args: &Value) -> Result<Value> {
        self.registry.control(&mut self.host, id, op, args)
    }

    /// The registry (reports, verdict rows, status).
    #[must_use]
    pub fn registry(&self) -> &ModuleRegistry {
        &self.registry
    }

    /// The host (a live session serving its own registrations).
    #[must_use]
    pub fn host(&self) -> &ServiceHost {
        &self.host
    }

    /// The host, mutably: attach/detach, `ServiceManager` lookups and the
    /// `system -> app` deliveries they queue all run against it.
    pub fn host_mut(&mut self) -> &mut ServiceHost {
        &mut self.host
    }

    /// Handles `core` published at attach (compositor/input).
    pub fn take_session_handles(&mut self) -> Option<crate::registry::LiveHandles> {
        self.adopted_handles
            .take()
            .or_else(|| self.registry.take_session_handles())
    }

    /// The registry's honest rows for this session.
    #[must_use]
    pub fn verdict_modules(&self) -> Vec<Value> {
        self.registry.verdict_modules()
    }

    /// The framework initializers this session's attached modules declare
    /// (ADR-0029 item 1); the launcher forwards them to the guest process.
    #[must_use]
    pub fn process_initializers(&self) -> Vec<ProcessInitializer> {
        self.registry.process_initializers()
    }

    /// The capability payload with this session's attached set.
    #[must_use]
    pub fn status_json(&self) -> Value {
        self.registry.status_json()
    }

    /// Split into the two halves the launch path needs.
    #[must_use]
    pub fn into_parts(self) -> (ServiceHost, ModuleRegistry) {
        (self.host, self.registry)
    }
}

impl Default for SessionModules {
    fn default() -> Self {
        Self::new()
    }
}

/// The conformance kit every module must pass (ADR-0029 item 7).
///
/// Six checks, all mechanical:
///
/// 1. **manifest** — [`ModuleManifest::validate`].
/// 2. **attach** — the module attaches at its default profile and every
///    `ServiceManager` name it provides resolves to a binder.
/// 3. **detach** — attach/detach twice returns registrations, service names,
///    threads and fds to the baseline (`/proc/self/fd` and
///    `/proc/self/task` are the process's own counters, so the test measures
///    the real cost, not a module's claim).
/// 4. **honest-report** — with the module detached, every name it provides is
///    either absent (the documented `null`) or a tombstone that answers a
///    structured `UNSUPPORTED_ANDROID_API` naming the module; none of them is
///    silently served, and `control` refuses instead of faking success.
/// 5. **negative** — an unknown profile and an unknown control op are refused.
/// 6. **budget** — the declared budget is non-zero and, for an in-process
///    module, within the framework ceiling the registry enforces.
pub mod conformance {
    use super::*;

    /// One check result.
    #[derive(Clone, Debug)]
    pub struct Check {
        /// Check name.
        pub name: &'static str,
        /// Whether it passed.
        pub pass: bool,
        /// What was measured or why it failed.
        pub detail: String,
    }

    /// The kit's report for one module.
    #[derive(Clone, Debug)]
    pub struct Report {
        /// Module id.
        pub module: &'static str,
        /// Every check, in order.
        pub checks: Vec<Check>,
    }

    impl Report {
        /// True when every check passed.
        #[must_use]
        pub fn pass(&self) -> bool {
            self.checks.iter().all(|check| check.pass)
        }

        /// The failing checks, rendered for a test assertion message.
        #[must_use]
        pub fn failures(&self) -> String {
            self.checks
                .iter()
                .filter(|check| !check.pass)
                .map(|check| format!("{}: {}", check.name, check.detail))
                .collect::<Vec<_>>()
                .join("; ")
        }
    }

    /// Process-wide baselines a detach must restore.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Baseline {
        /// Open file descriptors.
        pub fds: usize,
        /// Live threads.
        pub threads: usize,
        /// Registered binder handles.
        pub binders: usize,
        /// Registered `ServiceManager` names.
        pub names: usize,
    }

    /// Measure the process and the host.
    #[must_use]
    pub fn baseline(host: &ServiceHost) -> Baseline {
        Baseline {
            fds: count_entries("/proc/self/fd"),
            threads: count_entries("/proc/self/task"),
            binders: host.binder_registry().binders().len(),
            names: host.service_names().len(),
        }
    }

    fn count_entries(path: &str) -> usize {
        std::fs::read_dir(path)
            .map(|entries| entries.filter_map(std::result::Result::ok).count())
            .unwrap_or(0)
    }

    /// Run the kit for `module_id` on a fresh registry and host.
    ///
    /// The registry is [`ModuleRegistry::standard`] so the kit runs against the
    /// exact module the build ships.
    #[must_use]
    pub fn run(module_id: &str) -> Report {
        let mut registry = ModuleRegistry::standard();
        run_with(&mut registry, module_id)
    }

    /// Run the kit for `module_id` against an already-built registry.
    #[must_use]
    pub fn run_with(registry: &mut ModuleRegistry, module_id: &str) -> Report {
        let mut checks: Vec<Check> = Vec::new();
        let Some(manifest) = registry.manifest(module_id) else {
            return Report {
                module: "<unknown>",
                checks: vec![Check {
                    name: "manifest",
                    pass: false,
                    detail: format!("no module {module_id:?} in the registry"),
                }],
            };
        };

        // 1. manifest
        match manifest.validate() {
            Ok(()) => checks.push(Check {
                name: "manifest",
                pass: true,
                detail: format!(
                    "{} v{}: {} service(s), profiles {}",
                    manifest.id,
                    manifest.version,
                    manifest.services.len(),
                    manifest
                        .profiles_with_off()
                        .iter()
                        .map(|p| p.as_str())
                        .collect::<Vec<_>>()
                        .join("/")
                ),
            }),
            Err(error) => checks.push(Check {
                name: "manifest",
                pass: false,
                detail: error,
            }),
        }

        // A module whose manifest lists no attached profile is an honest `off`:
        // every name it owns stays on Android's missing path / the tombstone, and
        // the kit's attach half becomes "every non-off profile is refused". The
        // alternative (falling back to `Stub`) would demand a profile the
        // manifest itself says does not exist.
        let implemented: Option<Profile> = [
            Profile::Real,
            Profile::Scripted,
            Profile::Stub,
            Profile::Microg,
        ]
        .into_iter()
        .find(|profile| manifest.supports(*profile));
        let default_profile = implemented.unwrap_or(Profile::Off);
        let provides: Vec<&'static str> = manifest.services.iter().map(|s| s.name).collect();

        // 2. attach (twice, so check 3 has a second cycle). The tombstones a
        // session installs are part of the baseline: a detached module must come
        // back to "its name answers a tombstone", not to "its name is null".
        //
        // A session always has `core`, and a module may legitimately fill a node
        // `core` publishes (`sensors` fills `sensorservice`, so a hot attach does
        // not invalidate the proxy an app already holds). The kit therefore runs
        // against a real session host for every module but `core` itself, and
        // records what each of the module's names answers *before* the attach:
        // detach must restore that exact answer.
        let mut host = ServiceHost::new();
        if module_id != "core" {
            if let Err(error) =
                registry.attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
            {
                return Report {
                    module: manifest.id,
                    checks: vec![Check {
                        name: "attach",
                        pass: false,
                        detail: format!("the session host could not attach core: {error}"),
                    }],
                };
            }
        }
        registry.install_tombstones(&mut host);
        let before = baseline(&host);
        let before_answers: Vec<(&'static str, String)> = provides
            .iter()
            .map(|name| {
                let answer = if host.has_service_lookup_hook(name) {
                    "null".to_string()
                } else {
                    answer_tag(&mut host, name)
                };
                (*name, answer)
            })
            .collect();
        let mut attach_ok = true;
        let mut attach_detail = String::new();
        if implemented.is_some() {
            for cycle in 0..2 {
                if let Err(error) = registry.attach(
                    &mut host,
                    module_id,
                    default_profile,
                    &ModuleConfig::default(),
                ) {
                    attach_ok = false;
                    attach_detail = format!("attach #{cycle} failed: {error}");
                    break;
                }
                for name in &provides {
                    if host.check_service(name).ok().flatten().is_none() {
                        attach_ok = false;
                        attach_detail = format!(
                            "attach #{cycle}: module provides {name:?} but checkService answers null"
                        );
                    }
                }
                let report = registry
                    .reports()
                    .into_iter()
                    .find(|report| report.id == module_id)
                    .expect("report for a known module");
                if !report.attached || report.profile != Some(default_profile) {
                    attach_ok = false;
                    attach_detail = format!(
                        "attach #{cycle}: report says {report:?} after a successful attach"
                    );
                }
                if let Err(error) = registry.detach(&mut host, module_id) {
                    attach_ok = false;
                    attach_detail = format!("detach #{cycle} failed: {error}");
                    break;
                }
            }
        } else {
            // `off`-only module: attaching it at any profile must be refused by
            // name (never a silent success), a detach is a no-op, and the
            // report says why the module exists at all.
            for profile in [
                Profile::Stub,
                Profile::Scripted,
                Profile::Real,
                Profile::Microg,
            ] {
                match registry.attach(&mut host, module_id, profile, &ModuleConfig::default()) {
                    Err(ServiceError::ModuleRejected { .. }) => {}
                    other => {
                        attach_ok = false;
                        attach_detail =
                            format!("an off-only module accepted profile {profile}: {other:?}");
                    }
                }
            }
            if attach_ok {
                if let Err(error) = registry.detach(&mut host, module_id) {
                    attach_ok = false;
                    attach_detail = format!("detach of an off-only module failed: {error}");
                }
            }
            let report = registry
                .reports()
                .into_iter()
                .find(|report| report.id == module_id)
                .expect("report for a known module");
            if report.attached || report.profile.is_some() {
                attach_ok = false;
                attach_detail = format!("an off-only module's report claims an attach: {report:?}");
            }
        }
        checks.push(Check {
            name: "attach",
            pass: attach_ok,
            detail: if !attach_ok {
                attach_detail
            } else if implemented.is_some() {
                format!(
                    "attached at {default_profile} twice; {} name(s) resolved",
                    provides.len()
                )
            } else {
                format!(
                    "off-only: every non-off profile refused; {} name(s) keep their answer",
                    provides.len()
                )
            },
        });

        // 3. detach restores the process and the host
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        let mut after = baseline(&host);
        while after != before && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            after = baseline(&host);
        }
        let restored = after == before;
        checks.push(Check {
            name: "detach-restores",
            pass: restored,
            detail: format!("baseline {before:?} after {after:?}"),
        });

        // 4. honest report: nothing of the module is served, nothing fakes
        // success. Each name must answer exactly what it answered before the
        // attach: `null`, a tombstone, a `core` placeholder reply/error, or an
        // error — but not the module's own answer.
        let mut honest = true;
        let mut honest_detail = String::new();
        for (name, before_answer) in &before_answers {
            let after = answer_tag(&mut host, name);
            if after != *before_answer {
                honest = false;
                honest_detail = format!(
                    "detached module still answers {name:?} differently: {after} (before the attach it was {before_answer})"
                );
            }
        }
        if honest {
            match registry.control(&mut host, module_id, "no-such-op", &Value::Null) {
                Err(ServiceError::ModuleRejected { .. }) => {}
                other => {
                    honest = false;
                    honest_detail = format!(
                        "control on a detached module answered {other:?} instead of a refusal"
                    );
                }
            }
        }
        if honest {
            let report = registry
                .reports()
                .into_iter()
                .find(|report| report.id == module_id)
                .expect("report for a known module");
            if report.attached || report.profile.is_some() || report.reason.is_none() {
                honest = false;
                honest_detail = format!(
                    "detached module's report is not honest: attached={} profile={:?} reason={:?}",
                    report.attached, report.profile, report.reason
                );
            }
        }
        checks.push(Check {
            name: "honest-report",
            pass: honest,
            detail: if honest {
                format!(
                    "{} name(s) answer null or a tombstone; control refuses; report says off",
                    provides.len()
                )
            } else {
                honest_detail
            },
        });

        // 5. negative: a profile the module does not implement and an unknown op
        let mut negative = true;
        let mut negative_detail = String::new();
        let unimplemented = Profile::ALL
            .into_iter()
            .find(|profile| !manifest.supports(*profile));
        if let Some(profile) = unimplemented {
            match registry.attach(&mut host, module_id, profile, &ModuleConfig::default()) {
                Err(ServiceError::ModuleRejected { .. }) => {}
                other => {
                    negative = false;
                    negative_detail =
                        format!("attaching unimplemented profile {profile} answered {other:?}");
                }
            }
        }
        if negative {
            if registry
                .attach(
                    &mut host,
                    module_id,
                    default_profile,
                    &ModuleConfig::default(),
                )
                .is_ok()
            {
                match registry.control(&mut host, module_id, "no-such-op", &Value::Null) {
                    Err(ServiceError::ModuleRejected { .. }) => {}
                    other => {
                        negative = false;
                        negative_detail =
                            format!("unknown control op answered {other:?} instead of a refusal");
                    }
                }
                let _ = registry.detach(&mut host, module_id);
            }
        }
        if negative {
            match registry.attach(
                &mut host,
                "definitely.not.a.module",
                Profile::Stub,
                &ModuleConfig::default(),
            ) {
                Err(ServiceError::ModuleRejected { .. }) => {}
                other => {
                    negative = false;
                    negative_detail = format!("unknown module id answered {other:?}");
                }
            }
        }
        checks.push(Check {
            name: "negative",
            pass: negative,
            detail: if negative {
                "unimplemented profile, unknown control op and unknown module id all refused"
                    .to_string()
            } else {
                negative_detail
            },
        });

        // 6. budget
        let budget_ok = manifest.budget.ram_mib > 0 && manifest.budget.startup_ms > 0;
        checks.push(Check {
            name: "budget",
            pass: budget_ok,
            detail: format!(
                "{} MiB / {} ms declared",
                manifest.budget.ram_mib, manifest.budget.startup_ms
            ),
        });

        Report {
            module: manifest.id,
            checks,
        }
    }

    /// What a `ServiceManager` name answers right now, as a comparable tag.
    ///
    /// `null` (Android's own missing path), `tombstone:<module>` (a structured
    /// `ModuleUnavailable`), `error:<code>` (any other structured refusal, e.g.
    /// the stock `sensorservice` answering a truncated request) or `reply` (the
    /// name served something). A module that changes the answer of a name it
    /// provides and does not restore it on detach fails the kit.
    fn answer_tag(host: &mut ServiceHost, name: &str) -> String {
        match host.check_service(name) {
            Ok(None) => "null".to_string(),
            Ok(Some(binder)) => match transact_once(host, binder) {
                Ok(_) => "reply".to_string(),
                Err(ServiceError::ModuleUnavailable { module, .. }) => {
                    format!("tombstone:{module}")
                }
                Err(error) => format!("error:{}", error.code()),
            },
            Err(error) => format!("error:{}", error.code()),
        }
    }

    /// One transaction on `binder` with the descriptor's interface token, so a
    /// tombstone is exercised exactly as a framework proxy would exercise it.
    fn transact_once(
        host: &mut ServiceHost,
        binder: raydo_parcel::BinderId,
    ) -> Result<Vec<crate::value::Value>> {
        let descriptor = host
            .descriptor_of(binder)
            .unwrap_or("<unknown>")
            .to_string();
        let mut data = raydo_parcel::Parcel::new();
        data.write_interface_token(&descriptor)?;
        data.set_data_position(0);
        let mut reply = raydo_parcel::Parcel::new();
        host.transact(binder, 1, &mut data, &mut reply, 0)?;
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_round_trip() {
        for profile in Profile::ALL {
            assert_eq!(Profile::parse(profile.as_str()), Some(profile));
        }
        assert_eq!(Profile::parse("REAL"), None);
        assert!(!Profile::Off.is_attached());
        assert!(Profile::Stub.is_attached());
    }

    #[test]
    fn a_spec_parses_the_cli_spelling_and_refuses_a_typo() {
        let spec = ModuleSpec::parse("feedback.vibrator:stub").expect("valid spec");
        assert_eq!(spec.id, "feedback.vibrator");
        assert_eq!(spec.profile, Profile::Stub);
        assert_eq!(ModuleSpec::parse("core").unwrap().profile, Profile::Real);
        let error = ModuleSpec::parse("core:rela").expect_err("typo must fail");
        assert!(matches!(error, ServiceError::ModuleRejected { .. }));
        assert!(ModuleSpec::parse(":stub").is_err());
    }

    #[test]
    fn a_spec_parses_the_object_and_config_spellings() {
        // `id[:profile][,config]` (CLI) and `{id, profile, config}` (JSON) name
        // the same module; a config that is not an object is refused.
        let cli = ModuleSpec::parse("feedback.vibrator:scripted,{\"enable\":[\"a\"]}")
            .expect("valid spec with config");
        assert_eq!(cli.profile, Profile::Scripted);
        assert_eq!(cli.config.string_array("enable"), vec!["a".to_string()]);
        let json = ModuleSpec::from_json(&json!({
            "id": "feedback.vibrator",
            "profile": "scripted",
            "config": {"enable": ["a"]},
        }))
        .expect("valid object spec");
        assert_eq!(json, cli);
        assert!(ModuleSpec::parse("feedback.vibrator:stub,enable").is_err());
        assert!(ModuleSpec::from_json(&json!({"id": "x", "profile": "rela"})).is_err());
        assert!(ModuleSpec::from_json(&json!({"id": "x", "extra": 1})).is_err());
    }

    #[test]
    fn a_session_modules_object_attaches_and_reports_the_verdict_rows() {
        // ADR-0029 item 4: one object owns the host and the registry, so the
        // reported set cannot belong to a different host than the one attached.
        let mut session = SessionModules::new();
        session
            .attach(&[
                ModuleSpec::parse("feedback.vibrator:stub").unwrap(),
                ModuleSpec::parse("feedback.vibrator:stub")
                    .unwrap_or_else(|_| ModuleSpec::new("feedback.vibrator", Profile::Stub)),
            ])
            .expect("the standard modules attach");
        let rows = session.verdict_modules();
        let core = rows
            .iter()
            .find(|row| row["id"] == "core")
            .expect("core is always a row");
        assert_eq!(core["state"], "attached");
        assert_eq!(core["fidelity"], "real");
        let vibrator = rows
            .iter()
            .find(|row| row["id"] == "feedback.vibrator")
            .expect("the requested module is a row");
        assert_eq!(vibrator["state"], "attached");
        assert_eq!(vibrator["fidelity"], "stub");
        assert_eq!(vibrator["attach"], "hot");
        // `off` is a detach, and the row says so instead of pretending.
        session
            .attach(&[ModuleSpec::parse("feedback.vibrator:off").unwrap()])
            .expect("off detaches");
        let rows = session.verdict_modules();
        let vibrator = rows
            .iter()
            .find(|row| row["id"] == "feedback.vibrator")
            .expect("row stays");
        assert_eq!(vibrator["state"], "off");
        assert_eq!(vibrator["fidelity"], "off");
        assert!(vibrator["reason"].as_str().unwrap().contains("attach"));
        // A live attach/detach is the same path `raydo_services` uses, and an
        // `at-launch` module refuses instead of pretending to change.
        session
            .attach_live("feedback.vibrator", Profile::Stub, &ModuleConfig::default())
            .expect("hot module attaches live");
        let error = session
            .attach_live("core", Profile::Real, &ModuleConfig::default())
            .expect_err("at-launch module refuses a live attach");
        assert!(error.to_string().contains("at-launch"));
        session
            .detach_live("feedback.vibrator")
            .expect("hot detach");
        assert!(session.detach_live("feedback.vibrator").is_ok());
        assert!(
            session.take_session_handles().is_some(),
            "core published handles"
        );
    }

    #[test]
    fn the_standard_registry_manifests_are_valid_and_unique() {
        let registry = ModuleRegistry::standard();
        assert!(registry.contains("core"));
        for manifest in registry.manifests() {
            manifest.validate().expect("standard manifests are valid");
        }
        // Two modules cannot provide the same name.
        let mut registry = ModuleRegistry::standard();
        let duplicate = Box::new(crate::modules::vibrator::VibratorModule::new());
        let error = registry.add(duplicate).expect_err("duplicate provides");
        assert!(error.contains("vibrator_manager"), "{error}");
    }

    #[test]
    fn every_gap_name_has_a_decision_and_a_reason() {
        for tombstone in TOMBSTONES {
            assert!(!tombstone.reason.is_empty(), "{}", tombstone.name);
            assert!(!tombstone.evidence.is_empty(), "{}", tombstone.name);
            assert!(!tombstone.module.is_empty(), "{}", tombstone.name);
            assert!(!tombstone.descriptor.is_empty(), "{}", tombstone.name);
        }
    }
}
