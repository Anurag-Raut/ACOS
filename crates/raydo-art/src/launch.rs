//! `raydo-art launch` — the real framework startup path on ART (P4a).
//!
//! Unlike `render-app` (which builds a `PhoneWindow` by hand), this command
//! runs `ActivityThread`'s own startup: `Looper.prepareMainLooper()`, a real
//! `new ActivityThread()`, `attach(false, startSeq)` (i.e.
//! `IActivityManager.attachApplication(IApplicationThread, long)`), then
//! `Looper.loop()`. The Rust `ServiceHost` behind `raydo-binder-peer` answers
//! the attach and delivers the real `IApplicationThread.bindApplication`
//! transaction to the framework's `ApplicationThread` binder; the framework
//! builds `LoadedApk`, instantiates the APK's `Application` and runs
//! `Application.onCreate`.
//!
//! The marshalled `bindApplication` request is produced by the guest with the
//! framework's own `writeToParcel` methods and pushed to the peer-owned
//! `raydo.launch` binder before `attach`; the peer replays those exact bytes as
//! a `BR_TRANSACTION` (P2f reverse delivery). No hand-written parcel codec.
//!
//! Two stop points (`--until`):
//!
//! * `application-created` — stop after the real `Application.onCreate`
//!   (the framework's own `new Instrumentation()`, `instrumentationName == null`);
//! * `activity-resumed` — then deliver one framework-marshalled
//!   `ClientTransaction` (`LaunchActivityItem` + `ResumeActivityItem`) as
//!   `IApplicationThread.scheduleTransaction`, so the real
//!   `ActivityThread` runs `Activity.onCreate`/`onResume`.

use crate::capture::{stream_cap_from_env, TailBuffer};
use crate::launcher::Outcome;
use crate::logd::Logd;
use crate::watchdog::{MemoryWatchdog, HOST_MEMORY_LIMIT};
use crate::{ArtRoot, Error, Result};
use raydo_binder_peer::{close_frame_fds, listen, write_frame, Frame, Peer};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::RawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The guest class that performs the framework startup.
pub const GUEST_CLASS: &str = "dev.acos.art.LaunchMain";

/// P12: the agent's choice for framework animation scales (launch-time).
///
/// `On` is the default and keeps real Android behaviour. `Off` installs the
/// standard CI setting (the three global animation scales at `0`), which makes
/// `ValueAnimator`/`ObjectAnimator`/`StateListAnimator`, the native
/// `RenderNodeAnimator` (ripple) and the framework's press/elevation animators
/// finish without their duration. It is for functional checks, never for
/// animation/transition testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Animations {
    /// Real framework animation behaviour (scale 1.0).
    #[default]
    On,
    /// All animation scales 0 (standard CI setting).
    Off,
}

impl Animations {
    /// Parse `on`/`off` (case-insensitive).
    pub fn parse(value: &str) -> std::result::Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "on" => Ok(Self::On),
            "off" => Ok(Self::Off),
            other => Err(format!(
                "animations must be \"on\" or \"off\" (got {other:?})"
            )),
        }
    }

    /// The stable wire/label string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
        }
    }

    /// `true` when real animation durations are requested.
    #[must_use]
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }
}

/// Everything `launch` needs.
#[derive(Debug, Clone)]
pub struct LaunchOpts {
    /// Host path of the APK.
    pub apk: PathBuf,
    /// Host paths of split APKs belonging to the primary package.
    pub split_apks: Vec<PathBuf>,
    /// Stop point: `application-created`, `activity-resumed`, or
    /// `instrumentation` (with [`Self::instrumentation`]).
    pub until: String,
    /// Output directory for the result + marker.
    pub out: Option<PathBuf>,
    /// Wall-clock budget for the guest.
    pub timeout: Duration,
    /// Panel width in pixels (the launch display).
    pub width: u32,
    /// Panel height in pixels.
    pub panel_height: u32,
    /// Density in dpi.
    pub density_dpi: u32,
    /// Status-bar top inset in pixels (the window's top inset).
    pub status_inset: u32,
    /// Navigation-bar bottom inset in pixels.
    pub nav_inset: u32,
    /// W7: app-window inset model (`carve` = pre-W7 carved frame,
    /// `report` = AOSP full-display frame plus reported insets).
    pub insets: String,
    /// P12: per-session framework animation scales.
    pub animations: Animations,
    pub theme: String,
    /// ADR-0029 item 4: the `services:` specs this session attaches
    /// (`[{id, profile, config}]`). Empty means `core` only (today's service
    /// table plus tombstones).
    pub services: Vec<serde_json::Value>,
    /// MPROC1: extra APKs installed into this session beside the launched one
    /// (repeatable `--extra-apk`). Each is staged into this run's private tree,
    /// bound read-only at `/data/app/<name>`, installed into the session's
    /// package manager at its own uid and seeded into the activity manager's
    /// manifest table, exactly as the launched APK is. Empty (and then free)
    /// for every single-package launch: nothing is staged, bound or installed.
    pub extra_apks: Vec<PathBuf>,
    /// LAUNCHEXTRAS: the launch `Intent` the caller declared (action, data URI
    /// and typed extras). The host encodes it with the exact
    /// `Intent.writeToParcel` bytes and the guest's first launch transaction
    /// carries that Intent, so `Activity.getIntent()` observes it unchanged.
    /// Empty (the default) keeps the guest-built `ACTION_MAIN` Intent.
    pub intent: raydo_protocol::LaunchIntent,
    /// MPROC5c: idle kill. A **lazily spawned** secondary process that has held
    /// nothing for this long — no started activity, no started/bound service,
    /// no visible window — is killed (stock
    /// `ActivityManagerConstants.MAX_CACHED_PROCESSES` / `CachedAppOptimizer`),
    /// its `ProcessRecord` and window sessions go, and the next intent spawns it
    /// again. `0` disables it. `--idle-kill-seconds`, default 30.
    pub idle_kill_secs: u64,
    /// The `am instrument` run this launch serves (`until` is
    /// `instrumentation`). `None` creates no node and no guest class.
    pub instrumentation: Option<InstrumentationLaunch>,
    /// The runner that serves `UiAutomation.executeShellCommand` for this
    /// instrumentation run.
    pub shell_runner: Option<raydo_services::shell::ShellRunnerHandle>,
}

/// What [`crate::instrument`] gives to the launch of an instrumented process.
#[derive(Debug, Clone)]
pub struct InstrumentationLaunch {
    /// `package/class` of the runner.
    pub component: String,
    /// The `-e KEY VALUE` pairs.
    pub args: Vec<(String, String)>,
    /// The shared run state: the watcher writes it, the launch loop reads it.
    pub run: raydo_services::instrumentation::Instrumentation,
}

impl Default for LaunchOpts {
    fn default() -> Self {
        Self {
            apk: PathBuf::new(),
            split_apks: Vec::new(),
            until: "application-created".into(),
            out: None,
            timeout: Duration::from_secs(120),
            width: 1080,
            panel_height: 2400,
            density_dpi: 420,
            status_inset: 128,
            nav_inset: 63,
            insets: raydo_services::wms::DEFAULT_INSETS_MODE.as_str().to_string(),
            animations: Animations::On,
            theme: "light".to_string(),
            services: Vec::new(),
            extra_apks: Vec::new(),
            intent: raydo_protocol::LaunchIntent::default(),
            idle_kill_secs: 30,
            instrumentation: None,
            shell_runner: None,
        }
    }
}

/// One forwarded service transaction.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServiceCall {
    /// AIDL descriptor.
    pub descriptor: String,
    /// Transaction code.
    pub code: u32,
    /// Method name.
    pub method: String,
}

/// Structured outcome of one launch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchResult {
    /// `ok` only when Application.onCreate ran without a crash.
    pub outcome: Outcome,
    /// Stable failure code, if any.
    pub code: Option<String>,
    pub apk: String,
    pub package: String,
    pub until: String,
    pub application_created: bool,
    pub activity_launched: bool,
    /// Guest exit code, when the guest (or its bwrap wrapper) exited normally.
    /// `None` when it was killed by a signal or is still running (timeout).
    pub guest_exit: Option<i32>,
    /// Signal that terminated the guest, when it was killed. bwrap's
    /// `128+signal` exit-code remap is undone here, so a SIGSYS kill reads as
    /// `31`, not as an exit code of `159`.
    pub guest_signal: Option<i32>,
    /// Wall time from spawning the guest to observing its end (or timeout).
    pub wall_ms: u64,
    /// The APK's launcher component (`PackageParser` rules: `<activity>` or
    /// `<activity-alias>` with MAIN/LAUNCHER), the component the
    /// `LaunchActivityItem` intent names.
    pub activity: Option<String>,
    /// `ActivityInfo.targetActivity` when the launcher entry is an alias (the
    /// class the framework actually instantiates). `None` for a plain activity.
    pub activity_target: Option<String>,
    /// Effective `Activity.mResumed` wait the guest used (W27).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// The `application-created` marker, verbatim (real framework state).
    pub application_marker: Option<String>,
    /// The activity lifecycle marker, verbatim.
    pub activity_marker: Option<String>,
    /// The framework's own main-looper trace (`Looper.setMessageLogging`),
    /// filtered to the two messages this path dispatches.
    pub looper_trace: Vec<String>,
    /// `bindApplication` transport facts.
    pub bind_application: BindDelivery,
    /// Every service transaction forwarded while the launch ran.
    pub service_calls: Vec<ServiceCall>,
    /// Structured `UNSUPPORTED_ANDROID_API` records (never a fake success).
    pub unsupported: Vec<UnsupportedCall>,
    /// Guest stdout tail (markers).
    pub stdout: String,
    /// Guest stderr tail.
    pub stderr: String,
    /// ART/logd entries (exceptions, CHECKs) from the run.
    pub logs: Vec<crate::LogEntry>,
    /// Host-side notes: cgroup accounting, the guest guard/Landlock evidence,
    /// and any fail-closed reason (a dead guest is still a structured result,
    /// never a hang).
    pub notes: Vec<String>,
    /// W48: the `dalvik.vm.heap*` values this launch actually served (the
    /// `RAYDO_ART_HEAP*` seam resolved and validated), so a benchmark row names
    /// the heap configuration that produced it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heap: Option<serde_json::Value>,
    /// MPROC1: every extra package this session installed beside the launched
    /// one — `{package, uid, apk, native_library_dir}` with the **guest** paths
    /// the package manager published. Empty for a single-package launch, so a
    /// launch reply only carries the field when extras were asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_packages: Option<Vec<serde_json::Value>>,
    /// MPROC4 step 3b: the session's app processes. The activity manager's own
    /// records (one per process tag: `tag`, `package`, `uid`, `pid`,
    /// `app_thread`, `attached`) plus the launcher's spawn evidence (which
    /// component resolved, why, which pid answered). Absent when the session
    /// never had more than the primary process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<serde_json::Value>,
    /// H13b: `{mode, cache: hit|built|fallback|external|none, reason}` — which
    /// boot image this launch used and whether the shared-image cache hit, so a
    /// caller (and a benchmark row) can tell a warm serve from a cold one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_image: Option<crate::boot_image::BootImageReport>,
    /// ABIGATE: the package-level ABI gate's own evidence when the launch was
    /// refused before any guest existed (`code: UNSUPPORTED_ABI`):
    /// `{apk_abis: [...], host_abi: "x86_64", libs_sample: [...]}`. Absent on
    /// every launch that reached the guest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abi: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translated: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_apk: Option<serde_json::Value>,
    pub marker: Option<String>,
}

/// The reverse-delivery facts for `bindApplication`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BindDelivery {
    pub request_bytes: Option<usize>,
    pub delivered: bool,
    pub app_thread_wire: Option<u32>,
    pub code: u32,
}

/// A structured unsupported transaction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnsupportedCall {
    pub descriptor: String,
    pub code: u32,
    pub method: String,
    pub error: String,
}

/// H13: the boot-image source selector (`lz4`, `shared-fixed`, `shared-aslr`).
/// See [`crate::boot_image`] for the full contract. Unset = `lz4`, the product
/// default; anything else is resolved before the sandbox is wired and fails the
/// launch if unusable.
pub const ENV_ART_BOOT_IMAGE: &str = crate::boot_image::ENV_BOOT_IMAGE;

/// B3's explicit shared-image directory, now the `shared-fixed` input. Kept for
/// compatibility: with `RAYDO_ART_BOOT_IMAGE` unset it still selects the fixed
/// image it always did.
pub const ENV_SHARED_BOOT_IMAGE: &str = crate::boot_image::ENV_SHARED_BOOT_IMAGE;

/// Reject a hot-attached APK whose staged file name is already used by the
/// launched APK or an existing session extra (same rule as initial staging):
/// `stage_apk` would otherwise overwrite that APK's staged bytes.
fn hot_apk_name_collision(
    session_apks: &[(PathBuf, String)],
    apk: &Path,
    name: &str,
) -> Result<()> {
    let guest = format!("/data/app/{name}");
    if let Some((staged, _)) = session_apks.iter().find(|(_, g)| *g == guest) {
        return Err(Error::Layout(format!(
            "hot system APK {}: file name {name} collides with an APK already staged in this session ({})",
            apk.display(),
            staged.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "hot_apk_collision_tests.rs"]
mod hot_apk_collision_tests;

/// Validate `RAYDO_SHARED_BOOT_IMAGE` for the B3 compatibility tests (the launch
/// path now goes through [`crate::boot_image::resolve`]).
#[cfg(test)]
fn resolve_shared_boot_image(raw: Option<std::ffi::OsString>) -> Result<Option<PathBuf>> {
    let Some(raw) = raw else { return Ok(None) };
    let dir = PathBuf::from(raw);
    if dir.join("x86_64/boot.art").is_file() {
        Ok(Some(dir))
    } else {
        Err(Error::Layout(format!(
            "{ENV_SHARED_BOOT_IMAGE}={}: no x86_64/boot.art (unset it for the default LZ4 image)",
            dir.display()
        )))
    }
}

/// Z7 (research seam, all OFF by default): real ART heap options, plumbed into
/// the `dalvikvm64` argv instead of only the served `dalvik.vm.*` property table.
///
/// W48's `RAYDO_ART_HEAP*` seam changes what the guest *reads* as a property;
/// `dalvikvm64` never turns those properties into runtime options (Z6 §5.6), so
/// they cannot change the heap. These three variables are the argv form ART
/// actually parses at startup (`dalvikvm` main -> `Runtime::ParseOptions`), and
/// unset means the argv is byte-for-byte what it was before this seam.
pub const ENV_ART_XMS: &str = "RAYDO_ART_XMS";
pub const ENV_ART_XMX: &str = "RAYDO_ART_XMX";
pub const ENV_ART_HEAP_TARGET_UTILIZATION: &str = "RAYDO_ART_HEAP_TARGET_UTILIZATION";

/// H2: the guest-side post-first-frame release hook, now **on by default**.
/// Right after its first live frame the guest asks ART for one background CC
/// collection (`VMRuntime.requestConcurrentGC()`), instead of waiting for the
/// post-fork `ReduceTargetFootprintTask` schedule (+2 s/+10 s). Z7 measured
/// `System.gc()` inert on this image, so H2 removed it; the request is made
/// once. `RAYDO_ART_EARLY_GC=0` is the escape hatch / A-B off arm;
/// `RAYDO_ART_GC_DELAY_MS` delays the request (research knob, 0 = at the first
/// frame). Both are forwarded to the cleared guest environment.
pub const ENV_ART_EARLY_GC: &str = "RAYDO_ART_EARLY_GC";
pub const ENV_ART_GC_DELAY_MS: &str = "RAYDO_ART_GC_DELAY_MS";

/// MPROC1: the env spelling of [`LaunchOpts::extra_apks`] a frozen host-template
/// child reads (see `host_zygote.rs`). The direct path uses the repeatable
/// `--extra-apk` flags instead; both name the same list.
pub const ENV_EXTRA_APKS: &str = "RAYDOLAUNCH_EXTRA_APKS";
pub const ENV_APP_DATA_DIR: &str = "RAYDO_ART_APP_DATA_DIR";
const GUEST_MEDIA_BRIDGE: &str = "/data/media-bridge";
pub const ENV_ZYGOTE_SESSION_DATA_DIR: &str = "RAYDO_ZYGOTE_SESSION_DATA_DIR";

fn valid_heap_size(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || !t.as_bytes()[0].is_ascii_digit() {
        return false;
    }
    t.bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'k' | b'K' | b'm' | b'M' | b'g' | b'G'))
}

fn heap_size_argv(var: &str, raw: Option<std::ffi::OsString>) -> Result<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    let value = raw.to_string_lossy().to_string();
    if valid_heap_size(&value) {
        Ok(Some(value.trim().to_string()))
    } else {
        Err(Error::Layout(format!(
            "{var}={value}: expected a size like 8m or 512m (unset it for the default heap)"
        )))
    }
}

/// Z7: the argv form of the three heap knobs (`-Xms`, `-Xmx`,
/// `-XX:HeapTargetUtilization=`). Empty unless the caller sets a variable.
fn resolve_heap_argv() -> Result<Vec<String>> {
    let mut out = Vec::new();
    if let Some(v) = heap_size_argv(ENV_ART_XMS, std::env::var_os(ENV_ART_XMS))? {
        out.push(format!("-Xms{v}"));
    }
    if let Some(v) = heap_size_argv(ENV_ART_XMX, std::env::var_os(ENV_ART_XMX))? {
        out.push(format!("-Xmx{v}"));
    }
    if let Some(raw) = std::env::var_os(ENV_ART_HEAP_TARGET_UTILIZATION) {
        let value = raw.to_string_lossy().to_string();
        let parsed = value.trim().parse::<f64>().ok();
        match parsed {
            Some(u) if u > 0.0 && u <= 1.0 => {
                out.push(format!("-XX:HeapTargetUtilization={}", value.trim()))
            }
            _ => {
                return Err(Error::Layout(format!(
                    "{ENV_ART_HEAP_TARGET_UTILIZATION}={value}: expected a ratio in (0, 1]"
                )))
            }
        }
    }
    Ok(out)
}

/// The session-independent paths built once by the ZM2 host template.
///
/// With `RAYDO_HOST_ZYGOTE_PLAN` unset these are local values, so the production
/// path is unchanged; the struct only exists to hand the same paths to fork
/// children of [`crate::host_zygote`].
pub struct SessionShims {
    pub substrate: PathBuf,
    pub art_shim: PathBuf,
    pub driver: PathBuf,
    pub guest_dex: PathBuf,
    /// The software gralloc interposer this binary was built with
    /// ([`crate::gralloc_shim`]): the sysroot's copy when it matches the
    /// embedded source, else a cached build of it.
    pub gralloc: PathBuf,
}

/// A service graph built before the fork (ZM2 prototype C).
pub type PrebuiltHost = (
    raydo_services::ServiceHost,
    raydo_services::registry::LiveHandles,
);

/// W1: the launcher's frame-sized capture buffers go through `mmap`, so a
/// free returns them to the OS instead of leaving them committed in a glibc
/// worker-thread arena. glibc's dynamic threshold otherwise grows past a
/// 9.9 MiB capture buffer, and its top-trim never runs in those arenas; ZM2
/// measured that as 16.29 MiB of a 20.48 MiB launcher at N=5, still resident
/// long after the buffers were dropped. 128 KiB is the value ZM2 measured
/// (``RAYDO_ART_MALLOC_MMAP_THRESHOLD_KB=128``): launcher 20.48 -> 4.01 MiB at
/// N=5 with identical PNGs and no latency cost.
const DEFAULT_MMAP_THRESHOLD_KB: i32 = 128;

/// Install the launcher's allocator defaults, then apply the ZM2 test knobs.
///
/// The default (`M_MMAP_THRESHOLD = 128 KiB`) is **always** applied, before any
/// thread is spawned, so the production path needs no environment variable.
///
/// * `RAYDO_ART_MALLOC_ARENA_MAX=N` -> `mallopt(M_ARENA_MAX, N)` (1 = every
///   thread allocates from the main arena, so `malloc_trim` can reach it).
/// * `RAYDO_ART_MALLOC_MMAP_THRESHOLD_KB=N` -> `mallopt(M_MMAP_THRESHOLD, N*1024)`
///   (overrides the default: 128 = frame buffers are mmap'd and returned on
///   free).
/// * `RAYDO_ART_MALLOC_TRIM_THRESHOLD_KB=N` -> `mallopt(M_TRIM_THRESHOLD, N*1024)`.
///
/// `RAYDO_ART_TRIM_AFTER_CAPTURE=1` (in `capture_c1`) still calls
/// `malloc_trim(0)`; it is not needed with the threshold above.
fn apply_malloc_controls() {
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::mallopt(
            libc::M_MMAP_THRESHOLD,
            DEFAULT_MMAP_THRESHOLD_KB.saturating_mul(1024),
        );
        let int_env = |name: &str| -> Option<i32> {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<i32>().ok())
                .filter(|v| *v >= 0)
        };
        if let Some(n) = int_env("RAYDO_ART_MALLOC_ARENA_MAX") {
            libc::mallopt(libc::M_ARENA_MAX, n);
        }
        if let Some(kb) = int_env("RAYDO_ART_MALLOC_MMAP_THRESHOLD_KB") {
            libc::mallopt(libc::M_MMAP_THRESHOLD, kb.saturating_mul(1024));
        }
        if let Some(kb) = int_env("RAYDO_ART_MALLOC_TRIM_THRESHOLD_KB") {
            libc::mallopt(libc::M_TRIM_THRESHOLD, kb.saturating_mul(1024));
        }
    }
}

pub const ZYGOTE_NETWORK_REFUSAL_MESSAGE: &str =
    "`network: real` is not supported under the persistent Host Zygote (`RAYDO_ART_ZYGOTE=on`); run without the zygote";

pub fn zygote_network_refusal(zygote_seam: bool, network_enabled: bool) -> bool {
    zygote_seam && network_enabled
}

/// True when the session asks for a real network: the `network` module is
/// attached `real`, or the standalone spike override is set.
fn network_real_requested(specs: &[raydo_services::module::ModuleSpec]) -> bool {
    specs.iter().any(|spec| {
        spec.id == raydo_services::modules::network::MODULE_ID
            && spec.profile == raydo_services::module::Profile::Real
    }) || raydo_services::network::spike_override()
}

/// The `network` module of a launch whose request does not name it: `real` when
/// the app declares `INTERNET`, as on a phone. When this Host cannot give a
/// network, the module stays `off` with the reason, and the app still starts.
fn auto_network_spec(
    permissions: &[raydo_apk::manifest::UsesPermission],
    existing: &[raydo_services::module::ModuleSpec],
    unavailable: impl FnOnce() -> Option<String>,
) -> Option<raydo_services::module::ModuleSpec> {
    use raydo_services::module::{ModuleSpec, Profile};
    use raydo_services::modules::{gms, network};
    if existing.iter().any(|spec| spec.id == network::MODULE_ID)
        || !permissions.iter().any(|used| {
            used.name == "android.permission.INTERNET" && used.max_sdk.is_none_or(|max| max >= 34)
        })
    {
        return None;
    }
    let microg = existing
        .iter()
        .any(|spec| spec.id == gms::MODULE_ID && spec.profile == Profile::Microg);
    let blocked = if microg {
        Some("gms:microg needs an offline Session".to_string())
    } else {
        unavailable()
    };
    let reason = "manifest declares android.permission.INTERNET";
    let mut spec = ModuleSpec::new(
        network::MODULE_ID,
        if blocked.is_some() { Profile::Off } else { Profile::Real },
    );
    spec.auto = Some(match blocked {
        Some(why) => format!("{reason}; auto-attach skipped: {why}"),
        None => reason.to_string(),
    });
    Some(spec)
}

fn apk_resource_locales(paths: &[PathBuf]) -> Vec<String> {
    let mut locales = Vec::new();
    for path in paths {
        let Ok(apk) = raydo_apk::Apk::open(path) else {
            continue;
        };
        let Ok(Some(table)) = apk.resources() else {
            continue;
        };
        for tag in table.locale_tags() {
            if !locales.contains(&tag) {
                locales.push(tag);
            }
        }
    }
    locales
}

fn webview_network_policy(
    specs: &[raydo_services::module::ModuleSpec],
) -> raydo_webview::NetworkPolicy {
    use raydo_webview::{NetworkMode, NetworkPolicy};
    let mode = if network_real_requested(specs) {
        NetworkMode::Real
    } else {
        NetworkMode::Off
    };
    let mut block = Vec::new();
    for spec in specs {
        if spec.id != raydo_services::modules::network::MODULE_ID {
            continue;
        }
        if let Ok(rules) = raydo_services::modules::network::parse_config(&spec.config) {
            for rule in rules {
                if !block.contains(&rule) {
                    block.push(rule);
                }
            }
        }
    }
    NetworkPolicy {
        mode,
        block,
        egress: None,
        netd_socket: None,
        session: None,
        dns: None,
        guest_pid: None,
        egress_bin: None,
    }
}

fn network_unavailable_reason(zygote: bool) -> Option<String> {
    if zygote {
        return Some("the persistent Host Zygote has no network".to_string());
    }
    if std::env::var_os(crate::spike_net::SESSION_ID_ENV).is_none_or(|id| id.is_empty()) {
        return Some("a launch without a session id has no network".to_string());
    }
    if let Err(error) = crate::spike_net::netd_bin_resolved() {
        return Some(error);
    }
    if raydo_netd::pasta::resolved_path().is_none() {
        return Some("`pasta` is not installed on the Host".to_string());
    }
    (!Path::new("/dev/net/tun").exists()).then(|| "the Host has no /dev/net/tun".to_string())
}

/// Run the real `ActivityThread.main`-style startup until `Application.onCreate`.
pub fn launch(root: &ArtRoot, opts: &LaunchOpts) -> Result<LaunchResult> {
    // W7: the in-process peer's `WmsState` is built from this process's env, so
    // install the selected inset model before the peer host exists. The guest
    // also receives `RAYDOLAUNCH_WM_INSETS` below so its DisplayInfo/Configuration
    // agree with the WMS frame it is about to be given.
    std::env::set_var("RAYDO_WM_INSETS", &opts.insets);
    // W39 (flagged call-site edit in the W36-owned launch.rs): stage markers for
    // the exec -> activity-resumed wall. Inert unless RAYDO_ART_STAGE_TIMING=1.
    crate::stage("launch-entry");
    // W1: frame-sized capture buffers must be mmap-backed (and the ZM2 knobs
    // still apply on top). This runs before any thread or allocation below, so
    // every later capture buffer is covered. See results/art-runtime/ZM2.md
    // §4.1 for the retention this removes.
    apply_malloc_controls();
    // W16: the synthetic `IInputManager` devices carry the image's native
    // `KeyCharacterMap` payload built from the stock `/system/usr/keychars/*.kcm`
    // files. `raydo-services` resolves them from `RAYDO_KEYCHARS_DIR`; publish the
    // sysroot this launch actually uses (an explicit `--sysroot` need not match
    // the productised `.cache/art/sysroot`).
    std::env::set_var(
        "RAYDO_KEYCHARS_DIR",
        root.sysroot.join("system/usr/keychars"),
    );
    std::env::set_var(
        raydo_services::shared_libraries::SHARED_LIBRARY_SYSROOT_ENV,
        &root.sysroot,
    );
    if !opts.apk.is_file() {
        return Err(Error::Layout(format!("no APK at {}", opts.apk.display())));
    }
    for split in &opts.split_apks {
        if !split.is_file() {
            return Err(Error::Layout(format!(
                "no split APK at {}",
                split.display()
            )));
        }
    }
    let instrumented = opts.until == "instrumentation";
    if instrumented != opts.instrumentation.is_some() {
        return Err(Error::Layout(
            "launch --until instrumentation needs an instrumentation run: use `raydo-art instrument`"
                .into(),
        ));
    }
    if !instrumented && opts.until != "application-created" && opts.until != "activity-resumed" {
        return Err(Error::Layout(format!(
            "launch --until {} is not implemented (application-created, activity-resumed)",
            opts.until
        )));
    }
    root.ensure_data()?;
    // H15: the host's cgroup-scope capability is a per-boot constant; the cache
    // stamp lives in this shared data root, so a relaunch (`reset`) does not pay
    // the two `systemd-run` capability probes again.
    crate::cgroup::set_capability_root(&root.data);
    root.ensure_linkerconfig(false)?;
    crate::stage("linkerconfig");
    root.ensure_classpath_env(false)?;
    crate::stage("classpath");
    // Guest dex (contains AppMain and LaunchMain), the
    // substrate JNI shim and the mini-root shim.
    let guest_dex = build_launch_guest(root)?;
    crate::stage("guest-dex");
    let substrate = crate::app::build_render_shim(root)?;
    crate::stage("render-shim");
    let art_shim = crate::build_shim(&root.data.join("shim"))?;
    crate::stage("art-shim");
    let driver = build_driver(root)?;
    crate::stage("binder-driver");
    let gralloc = crate::gralloc_shim(root)?;
    crate::stage("gralloc-shim");
    let shims = SessionShims {
        substrate,
        art_shim,
        driver,
        guest_dex,
        gralloc,
    };
    // ZM2 prototype C (research seam, off by default): with a plan, this
    // process is the warm host template that forks one launcher per session.
    // Unset => the exact production path below.
    if let Some(plan) = std::env::var_os(crate::host_zygote::ENV_PLAN) {
        return crate::host_zygote::run_template(root, Path::new(&plan), shims);
    }
    launch_session(root, opts, None, &shims)
}

fn arm64_hwcaps(sysroot: &Path) -> Result<(u64, u64)> {
    let text = fs::read_to_string(sysroot.join("system/etc/cpuinfo.arm64.txt"))?;
    let mut hwcap = 0u64;
    let mut hwcap2 = 0u64;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim() != "Features" {
            continue;
        }
        for feature in value.split_whitespace() {
            match feature {
                "fp" => hwcap |= 1 << 0,
                "asimd" => hwcap |= 1 << 1,
                "evtstrm" => hwcap |= 1 << 2,
                "aes" => hwcap |= 1 << 3,
                "pmull" => hwcap |= 1 << 4,
                "sha1" => hwcap |= 1 << 5,
                "sha2" => hwcap |= 1 << 6,
                "crc32" => hwcap |= 1 << 7,
                "atomics" => hwcap |= 1 << 8,
                "fphp" => hwcap |= 1 << 9,
                "asimdhp" => hwcap |= 1 << 10,
                "cpuid" => hwcap |= 1 << 11,
                "asimdrdm" => hwcap |= 1 << 12,
                "jscvt" => hwcap |= 1 << 13,
                "fcma" => hwcap |= 1 << 14,
                "lrcpc" => hwcap |= 1 << 15,
                "dcpop" => hwcap |= 1 << 16,
                "sha3" => hwcap |= 1 << 17,
                "sm3" => hwcap |= 1 << 18,
                "sm4" => hwcap |= 1 << 19,
                "asimddp" => hwcap |= 1 << 20,
                "sha512" => hwcap |= 1 << 21,
                "sve" => hwcap |= 1 << 22,
                "asimdfhm" => hwcap |= 1 << 23,
                "dit" => hwcap |= 1 << 24,
                "uscat" => hwcap |= 1 << 25,
                "ilrcpc" => hwcap |= 1 << 26,
                "flagm" => hwcap |= 1 << 27,
                "ssbs" => hwcap |= 1 << 28,
                "sb" => hwcap |= 1 << 29,
                "paca" => hwcap |= 1 << 30,
                "pacg" => hwcap |= 1 << 31,
                "dcpd" => hwcap2 |= 1 << 0,
                "sve2" => hwcap2 |= 1 << 1,
                "sveaes" => hwcap2 |= 1 << 2,
                "svepmull" => hwcap2 |= 1 << 3,
                "svebitperm" => hwcap2 |= 1 << 4,
                "svesha3" => hwcap2 |= 1 << 5,
                "svesm4" => hwcap2 |= 1 << 6,
                "flagm2" => hwcap2 |= 1 << 7,
                "frint" => hwcap2 |= 1 << 8,
                "svei8mm" => hwcap2 |= 1 << 9,
                "svef32mm" => hwcap2 |= 1 << 10,
                "svef64mm" => hwcap2 |= 1 << 11,
                "svebf16" => hwcap2 |= 1 << 12,
                "i8mm" => hwcap2 |= 1 << 13,
                "bf16" => hwcap2 |= 1 << 14,
                _ => {}
            }
        }
    }
    Ok((hwcap, hwcap2))
}

fn write_arm64_auxv(sysroot: &Path, dir: &Path) -> Result<PathBuf> {
    let (hwcap, hwcap2) = arm64_hwcaps(sysroot)?;
    fs::create_dir_all(dir)?;
    let path = dir.join("arm64.auxv");
    let mut data = Vec::with_capacity(5 * 16);
    for (kind, value) in [(6u64, 4096u64), (16, hwcap), (17, 100), (26, hwcap2), (0, 0)] {
        data.extend_from_slice(&kind.to_ne_bytes());
        data.extend_from_slice(&value.to_ne_bytes());
    }
    let tmp = dir.join(format!(".arm64.auxv-{}", std::process::id()));
    fs::write(&tmp, &data)?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}

/// MPROC1: one extra APK staged and installed into a launch session beside the
/// launched one.
///
/// Built by [`launch_session`] before any guest exists: the staged copy is this
/// run's own (H17), the guest paths are the ones the sandbox binds, and the uid
/// is filled in when the host's package manager installs the package.
const PACKAGE_INSTALLER_PRIVILEGED_PERMISSIONS: &[&str] = &[
    "android.permission.INSTALL_PACKAGES",
    "android.permission.DELETE_PACKAGES",
    "android.permission.READ_INSTALL_SESSIONS",
    "android.permission.READ_INSTALLED_SESSION_PATHS",
    "android.permission.QUERY_ALL_PACKAGES",
    "android.permission.MANAGE_APP_OPS_MODES",
    "android.permission.UPDATE_APP_OPS_STATS",
    "android.permission.GET_APP_OPS_STATS",
    "android.permission.INTERACT_ACROSS_USERS_FULL",
    "android.permission.MANAGE_USERS",
    "android.permission.HIDE_NON_SYSTEM_OVERLAY_WINDOWS",
    "android.permission.SUBSTITUTE_NOTIFICATION_APP_NAME",
    "android.permission.PACKAGE_USAGE_STATS",
    "android.permission.POST_NOTIFICATIONS",
    "android.permission.FOREGROUND_SERVICE",
    "android.permission.FOREGROUND_SERVICE_SYSTEM_EXEMPTED",
    "android.permission.USE_RESERVED_DISK",
];

const DOWNLOAD_PROVIDER_PERMISSIONS: &[&str] = &[
    "android.permission.ACCESS_ALL_DOWNLOADS",
    "android.permission.ACCESS_CACHE_FILESYSTEM",
    "android.permission.ACCESS_DOWNLOAD_MANAGER",
    "android.permission.CONNECTIVITY_INTERNAL",
    "android.permission.CONNECTIVITY_USE_RESTRICTED_NETWORKS",
    "android.permission.MANAGE_EXTERNAL_STORAGE",
    "android.permission.POST_NOTIFICATIONS",
    "android.permission.QUERY_ALL_PACKAGES",
    "android.permission.SEND_DOWNLOAD_COMPLETED_INTENTS",
    "android.permission.UPDATE_APP_OPS_STATS",
    "android.permission.UPDATE_DEVICE_STATS",
    "android.permission.WRITE_EXTERNAL_STORAGE",
    "android.permission.WRITE_MEDIA_STORAGE",
];

fn find_stock_package_installer_apk(root: &ArtRoot) -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("RAYDO_PACKAGE_INSTALLER_APK") {
        if raw.is_empty() {
            return None;
        }
        let path = PathBuf::from(raw);
        return path.is_file().then_some(path);
    }
    let mut candidates = vec![
        root.sysroot
            .join("system/priv-app/GooglePackageInstaller/GooglePackageInstaller.apk"),
        root.sysroot
            .join("system/priv-app/PackageInstaller/PackageInstaller.apk"),
        root.data
            .join("system-apps/GooglePackageInstaller.apk"),
        root.data
            .join("system-apps/PackageInstaller.apk"),
    ];
    if let Some(rt) = std::env::var_os("RAYDO_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        let rt = PathBuf::from(rt);
        candidates.push(rt.join("system-apps/GooglePackageInstaller.apk"));
        candidates.push(rt.join("system-apps/PackageInstaller.apk"));
    }
    if let Some(p) =
        raydo_services::workspace_path(".cache/boot/android-34/system-apps/GooglePackageInstaller.apk")
    {
        candidates.push(p);
    }
    candidates.into_iter().find(|p| p.is_file())
}

#[derive(Debug, Clone)]
struct ExtraApk {
    /// This run's private copy of the APK.
    staged: PathBuf,
    /// Guest path the sandbox binds the copy at (`/data/app/<name>`).
    guest_path: String,
    /// Package name from the APK's manifest.
    package: String,
    /// Host root of this package's extracted native libraries.
    lib_root: PathBuf,
    /// Guest native-library layout (`PackageAbiHelperImpl`).
    layout: raydo_services::native_libs::NativeLibLayout,
    /// The uid the package manager assigned at install time.
    uid: Option<i32>,
    /// Staged split APKs `(host_staged_path, guest_path)` for this extra package.
    splits: Vec<(PathBuf, String)>,
}

/// MPROC8: what a lazily spawned process was started for.
///
/// AOSP distinguishes an activity launch from a component that runs without an
/// activity (`ActiveServices.realStartServiceLocked` for a started or bound
/// service, a provider publish). The guest's stop point and its launch argv
/// follow from it: an activity process marshals/wait for its launch transaction,
/// a service process attaches, stays resident and waits for the host's
/// `scheduleCreateService`/`scheduleBindService` deliveries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpawnKind {
    /// `startActivity`: the process launches the requested activity.
    Activity,
    /// `bindService`/`startService`/`getContentProvider`: no activity.
    Service,
}

impl SpawnKind {
    /// The `until` stop point the guest runs to (`LaunchMain`'s 4th argument).
    fn until(self) -> &'static str {
        match self {
            Self::Activity => "activity-resumed",
            Self::Service => "service-resident",
        }
    }
}

/// MPROC4 step 3b: one secondary app process this session can start.
///
/// Built from the session's own recipe (`launch_session`): the extra APK is
/// already staged in this run's tree and installed into the package manager, so
/// a second guest is the **same** sandbox recipe with its own run root, its own
/// tag and its own launch argv. Nothing is re-downloaded, re-installed or
/// re-invented.
#[derive(Debug, Clone)]
struct SecondarySpec {
    /// Process tag (`RAYDO_PROCESS_TAG`); `0` is the primary process.
    tag: u32,
    instance: u64,
    /// Package this process runs.
    package: String,
    process_name: String,
    isolated: bool,
    /// Host path of the staged APK (this run's private copy).
    staged: PathBuf,
    /// Guest path the APK is bound at (`/data/app/<name>`).
    guest_apk: String,
    /// Host root of the package's extracted native libraries.
    lib_root: PathBuf,
    /// Guest native-library layout (`PackageAbiHelperImpl`).
    layout: raydo_services::native_libs::NativeLibLayout,
    /// `ApplicationInfo.uid` the package manager assigned.
    uid: Option<i32>,
    internet: bool,
    /// MPROC8: what this process was started for (activity vs service-only).
    kind: SpawnKind,
    /// The service class the spawn request named (empty when the request was an
    /// activity launch). The host delivers the create/bind to the process; the
    /// guest never launches it.
    service: String,
    /// The activity this process launches (the requested component, else the
    /// APK's launcher activity).
    activity: String,
    /// Declared `<application android:name>` (empty = the framework default).
    app_class: String,
    /// Declared `<application android:theme>`.
    theme: i32,
    target_sdk: i32,
    /// Manifest-derived `ApplicationInfo.flags` (`-1` = none).
    app_flags: i64,
    /// Manifest-declared `android:networkSecurityConfig` resource id (`0` = none).
    network_security_config_res: i64,
    /// The `<activity android:configChanges>` bitmask.
    config_changes: u32,
    /// The softInputMode of the package's launcher activity.
    soft_input_mode: u32,
    /// Per-class `android:windowSoftInputMode` table (`class=mode`).
    activity_soft_input_modes: String,
    /// Per-class `android:theme` table (`class=resourceId`, comma separated).
    activity_themes: String,
    /// `ApplicationInfo.labelRes` / literal for the application.
    app_label: (u32, String),
    /// `ActivityInfo.labelRes` / literal for the launched activity.
    activity_label: (u32, String),
    /// The launcher alias's `targetActivity` (empty for a plain activity).
    activity_target: String,
    /// The process's own `out` directory (host path), copied into the session's
    /// evidence at the end.
    out_dir: PathBuf,
    /// The process's own run root (host path).
    run_root: PathBuf,
    /// Encoded `ApplicationInfo.sharedLibraryInfos` (`RAYDOLAUNCH_SHARED_LIBRARY_INFOS`).
    shared_library_infos: String,
    /// `ApplicationInfo.sharedLibraryFiles` joined by `:`.
    shared_library_files: String,
    split_names: Vec<String>,
    split_source_dirs: Vec<String>,
}

/// A running secondary process.
struct SecondaryGuest {
    spec: SecondarySpec,
    /// Keeps this process's host-only peer socket directory alive.
    _peer_sock_dir: ShortSocketDir,
    child: std::process::Child,
    cgroup: crate::cgroup::RunCgroup,
    pid: i32,
    /// U2: the secondary process's own stdin control pipe. The primary guest
    /// keeps its `guest_stdin`; a secondary owns this writer and closes it when
    /// the process is reaped, killed or shut down.
    control: Option<GuestProbeChannel>,
    stdout_eof: Arc<std::sync::atomic::AtomicBool>,
    /// Guest stderr tail (a dead process's reason is evidence).
    stderr: Arc<std::sync::Mutex<TailBuffer>>,
    /// `bwrap` argv, so the reply can state exactly how the process was started.
    argv: Vec<String>,
}

/// Host path of a secondary guest's `/data/out/launch`: the only tree its
/// result watcher reads.
fn secondary_staging(run_root: &Path) -> PathBuf {
    run_root.join("out").join("launch")
}

/// Everything a secondary guest needs from the session that is not in its
/// [`SecondarySpec`]: the shared, read-only sandbox inputs and the shared
/// sockets.
#[derive(Debug, Clone)]
struct SecondaryShared {
    root: ArtRoot,
    /// Boot image directory (bound at `/data/img`), when the session has one.
    image: Option<PathBuf>,
    art_boot: Option<PathBuf>,
    substrate: PathBuf,
    art_shim: PathBuf,
    driver: PathBuf,
    guest_dex: PathBuf,
    /// The software gralloc interposer (see [`SessionShims::gralloc`]).
    gralloc: PathBuf,
    /// Session socket directory (bound at `/dev/socket`; both guests share it,
    /// so both write to the same logd).
    sockets: PathBuf,
    /// Shared registry of per-process authorized peer listeners.
    listeners: raydo_binder_peer::AuthorizedListeners,
    /// Static-RRO idmaps (guest paths, `,`-separated; empty = none).
    overlays: String,
    /// Resume budget forwarded to the guest (W27).
    resume_ms: u64,
    /// Display geometry the guest boots at.
    geometry: [(String, u32); 5],
    /// `RAYDOLAUNCH_SCREEN_LAYOUT` (W47).
    screen_layout: u32,
    /// `RAYDO_ANIMATIONS` (P12).
    animations: &'static str,
    theme: &'static str,
    /// Run this guest's live probe (interactive sessions only).
    live_probe: bool,
    /// Primary + extra session APKs (`(staged_host_path, guest_path)`) so any
    /// secondary process (e.g. Launcher resolving `ResolveInfo.loadLabel`) can
    /// read other installed packages' resources.
    session_apks: Vec<(PathBuf, String)>,
    /// Value to forward as `RAYDO_ART_KEYSTORE` (from `security.keystore` module
    /// spec or legacy env fallback when the module spec omits it).
    keystore_env: Option<String>,
    /// U2: the session identity bound to secondary probe samples and rotate
    /// acknowledgements.
    control_session: String,
    /// U3: current display rotation a late-spawned process boots at.
    rotation: Arc<AtomicU8>,
    media_bridge: Option<PathBuf>,
    session_props: Option<PathBuf>,
    app_data: PathBuf,
    app_stage: PathBuf,
    app_installed: PathBuf,
    net_session: Option<String>,
    net_join_token_file: Option<PathBuf>,
    net_join_token_cache: Arc<Mutex<Option<String>>>,
    relay_root: PathBuf,
    /// The `storage-exec` helper and the FUSE mounts of this Session.
    shared_mounts: Option<(&'static Path, Arc<raydo_services::shared_storage::SharedMounts>)>,
    webview_dir: PathBuf,
    locale: Arc<Mutex<raydo_services::extras::LocaleState>>,
    wms: Arc<Mutex<raydo_services::wms::WmsState>>,
}

impl SecondaryShared {
    fn relay_dir(&self, tag: u32) -> PathBuf {
        self.relay_root.join(format!("tag-{tag}"))
    }

    fn load_join_token(&self) -> Result<String> {
        if let Some(token) = self
            .net_join_token_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Ok(token);
        }
        let Some(path) = self.net_join_token_file.as_deref() else {
            return Err(Error::Layout(
                "the relay join arm needs the primary join token file".into(),
            ));
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(text) = fs::read_to_string(path) {
                let token = text.trim().to_string();
                if !token.is_empty() {
                    *self
                        .net_join_token_cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(token.clone());
                    return Ok(token);
                }
            }
            if Instant::now() >= deadline {
                return Err(Error::Layout(format!(
                    "the primary join token {} is unavailable",
                    path.display()
                )));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn apply_network_join(&self, sb: &mut crate::Sandbox<'_>) -> Result<()> {
        if !crate::spike_net::enabled() {
            return Ok(());
        }
        let Some(id) = self.net_session.as_deref().filter(|id| !id.is_empty()) else {
            return Ok(());
        };
        let target = crate::spike_net::net_session_name(id);
        let _ = self.load_join_token()?;
        sb.net_join_session(Some(&target));
        sb.net_join_token_file(self.net_join_token_file.as_deref());
        Ok(())
    }

    /// The guest argv after `-cp <dex> <class>`: exactly what `LaunchMain.main`
    /// reads for the primary process, for this package.
    fn guest_args(&self, spec: &SecondarySpec) -> Vec<String> {
        vec![
            spec.guest_apk.clone(),
            spec.package.clone(),
            "/data/out/launch".to_string(),
            spec.kind.until().to_string(),
            spec.activity.clone(),
            spec.app_class.clone(),
            spec.theme.to_string(),
            self.overlays.clone(),
            spec.app_label.0.to_string(),
            spec.app_label.1.clone(),
            spec.activity_label.0.to_string(),
            spec.activity_label.1.clone(),
            spec.activity_target.clone(),
            spec.app_flags.to_string(),
            "manifest".to_string(),
        ]
    }

    /// Build one secondary guest's bwrap command + dalvik argv.
    fn command(
        &self,
        spec: &SecondarySpec,
        app_meta: &str,
        providers: &str,
        peer_sock: &Path,
    ) -> Result<std::process::Command> {
        let mut sb = self.root.sandbox();
        if let Some(image) = &self.image {
            sb.with_image(Some(image.clone()));
        }
        let translated = spec.layout.abi == raydo_apk::ARM64_ABI;
        if translated {
            if let Some(art_boot) = &self.art_boot {
                sb.with_art_boot(Some(art_boot.clone()));
            }
        }
        sb.run_root(&spec.run_root);
        sb.webview_dir(&self.webview_dir);
        let relay_dir = self.relay_dir(spec.tag);
        crate::secure_private_dir(&relay_dir).map_err(Error::Io)?;
        sb.net_pid_file(Some(&crate::spike_net::guest_pid_file(&relay_dir)));
        sb.app_data(&self.app_data);
        // UID: this process carries **its package's** uid (AOSP allocates one
        // per installed package), not the session's. A spawn whose package has
        // no allocated uid is refused instead of running as another app's uid.
        let Some(uid) = spec.uid else {
            return Err(Error::Layout(format!(
                "process tag {}: the package manager allocated no uid for {}",
                spec.tag, spec.package
            )));
        };
        sb.app_uid(uid as u32);
        if let (Some((helper, mounts)), Some(dir)) = (&self.shared_mounts, peer_sock.parent()) {
            mounts
                .expect(&dir.join(crate::shared_mount::SOCKET), &spec.package, uid as u32)
                .map_err(Error::Io)?;
            sb.shared_mount(helper, dir);
        }
        sb.seccomp_guest(true);
        sb.inet_allowed(spec.internet);
        sb.with_shim(false);
        sb.ro_bind(&self.art_shim, "/data/shim/libartshim.so");
        sb.ro_bind(&self.substrate, "/data/app/libacosart.so");
        sb.ro_bind(&self.guest_dex, "/data/app/launch-guest/classes.dex");
        if translated {
            sb.ro_bind(
                &self.root.sysroot.join("system/etc/cpuinfo.arm64.txt"),
                "/proc/cpuinfo",
            );
            sb.ro_bind(
                &self.root.sysroot.join("system/etc/cpuinfo.arm64.txt"),
                "/data/cpuinfo.arm64",
            );
            let auxv = write_arm64_auxv(&self.root.sysroot, &spec.run_root)?;
            sb.ro_bind(&auxv, "/proc/self/auxv");
            sb.ro_bind(&auxv, "/data/arm64.auxv");
        }
        sb.ro_bind(&self.app_stage, "/data/app-stage");
        sb.ro_bind(&self.app_installed, "/data/app-installed");
        if !spec.guest_apk.starts_with("/data/app-installed/") {
            sb.ro_bind(&spec.staged, &spec.guest_apk);
        }
        for (host_apk, guest_apk) in &self.session_apks {
            if guest_apk != &spec.guest_apk && !guest_apk.starts_with("/data/app-installed/") {
                sb.ro_bind(host_apk, guest_apk);
            }
        }
        if !spec.layout.root_dir.starts_with("/data/app-installed/") {
            sb.ro_bind(&spec.lib_root, &spec.layout.root_dir);
        }
        sb.ro_bind(&self.gralloc, "/data/libraydohw.so");
        sb.ro_bind(&self.driver, "/data/lib/libacos_binder_driver.so");
        sb.ro_bind(&self.root.data.join("seccomp"), "/data/seccomp");
        if let Some(ref dir) = self.media_bridge {
            sb.ro_bind(dir, GUEST_MEDIA_BRIDGE);
        }
        if let Some(ref props) = self.session_props {
            sb.ro_bind(props, "/data/raydo.properties");
        }
        // The **same** sockets directory as the primary (both guests write to
        // the session's logd) and the **same** peer socket file.
        sb.rw_bind(&self.sockets, "/dev/socket");
        sb.rw_bind(peer_sock, "/data/raydo-launch.sock");
        sb.env(
            "LD_PRELOAD",
            "/data/shim/libartshim.so:/data/app/libacosart.so:/data/libraydohw.so:/data/lib/libacos_binder_driver.so",
        );
        sb.env("RAYDOART_LOAD", "libandroid_runtime.so");
        sb.env("E3G_SOCK", "/data/raydo-launch.sock");
        // MPROC2/MPROC4: this process names itself in the driver's handshake, so
        // the peer puts its tag on every binder it imports and can address a
        // delivery to it (and only to it).
        sb.env("RAYDO_PROCESS_TAG", &spec.tag.to_string());
        sb.env("RAYDO_PROCESS_NAME", &spec.package);
        sb.env("RAYDOLAUNCH_PROCESS_NAME", &spec.process_name);
        if let Some(primary_abi) = spec.layout.primary_cpu_abi.as_deref() {
            sb.env("RAYDOLAUNCH_PRIMARY_ABI", primary_abi);
        }
        sb.env("RAYDOLAUNCH_NATIVE_LIB_DIR", &spec.layout.native_dir);
        sb.env("RAYDOLAUNCH_NATIVE_LIB_ROOT_DIR", &spec.layout.root_dir);
        sb.env(
            "RAYDOLAUNCH_NATIVE_LIB_REQUIRES_ISA",
            if spec.layout.requires_isa() { "1" } else { "0" },
        );
        sb.env(
            "RAYDOLAUNCH_TRANSLATED",
            if translated { "1" } else { "0" },
        );
        if translated {
            sb.env("RAYDOLAUNCH_INSTRUCTION_SET", "arm64");
        }
        sb.env("RAYDO_CONTROL_SESSION", &self.control_session);
        sb.env("RAYDO_CONTROL_GENERATION", &spec.instance.to_string());
        // CR1FIX2 #3: test-only seam, a splash-style fixture waits this long between
        // `super.onCreate()` and `finish()`. Unset in normal runs (no delay).
        if let Ok(v) = std::env::var("RAYDO_TEST_FINISH_DELAY_MS") {
            sb.env("RAYDO_TEST_FINISH_DELAY_MS", &v);
        }
        sb.env("RAYDOLAUNCH_RESUME_MS", &self.resume_ms.to_string());
        if std::env::var_os("RAYDOLAUNCH_WAIT_FOR_DEBUGGER").is_some() {
            sb.env("RAYDOLAUNCH_WAIT_FOR_DEBUGGER", "1");
        }
        // MPROC7 (ADR-0029 amendment): this process's first launch is a
        // host-built `ClientTransaction` (system_server owns the activity
        // token); the guest waits for it instead of marshalling its own.
        sb.env("RAYDOLAUNCH_HOST_SCHEDULES", "1");
        for (var, value) in &self.geometry {
            sb.env(var, &value.to_string());
        }
        sb.env("RAYDOLAUNCH_SCREEN_LAYOUT", &self.screen_layout.to_string());
        let app_locale = self
            .locale
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .application_locales(&spec.package, 0)
            .map(str::to_string);
        let system_locale = self
            .wms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .locale()
            .map(str::to_string);
        let effective_locale =
            raydo_wm::wms::effective_locale(app_locale.as_deref(), system_locale.as_deref())
                .unwrap_or_else(|| "en-US".to_string());
        sb.env("RAYDOLAUNCH_LOCALE", &effective_locale);
        sb.env(
            "RAYDOLAUNCH_INITIAL_ROTATION",
            &self.rotation.load(Ordering::Relaxed).to_string(),
        );
        sb.env(
            "RAYDOLAUNCH_CONFIG_CHANGES",
            &spec.config_changes.to_string(),
        );
        sb.env(
            "RAYDOLAUNCH_SOFT_INPUT_MODE",
            &spec.soft_input_mode.to_string(),
        );
        sb.env(
            "RAYDOLAUNCH_ACTIVITY_SOFT_INPUT_MODES",
            &spec.activity_soft_input_modes,
        );
        sb.env("RAYDOLAUNCH_ACTIVITY_THEMES", &spec.activity_themes);
        sb.env("RAYDO_ANIMATIONS", self.animations);
        sb.env("RAYDOLAUNCH_THEME", self.theme);
        sb.env("RAYDOLAUNCH_TARGET_SDK", &spec.target_sdk.to_string());
        if spec.network_security_config_res > 0 {
            sb.env(
                "RAYDOLAUNCH_NETWORK_SECURITY_CONFIG_RES",
                &spec.network_security_config_res.to_string(),
            );
        }
        if !spec.shared_library_infos.is_empty() {
            sb.env("RAYDOLAUNCH_SHARED_LIBRARY_INFOS", &spec.shared_library_infos);
        }
        if !spec.shared_library_files.is_empty() {
            sb.env("RAYDOLAUNCH_SHARED_LIBRARY_FILES", &spec.shared_library_files);
        }
        if !spec.split_names.is_empty() {
            sb.env("RAYDOLAUNCH_SPLIT_NAMES", &spec.split_names.join(","));
            sb.env("RAYDOLAUNCH_SPLIT_DIRS", &spec.split_source_dirs.join(":"));
        }
        if !app_meta.is_empty() {
            sb.env("RAYDOLAUNCH_APP_META", app_meta);
        }
        if !providers.is_empty() {
            sb.env("RAYDOLAUNCH_PROVIDERS", providers);
        }
        if self.live_probe {
            sb.env("RAYDOLAUNCH_LIVE_PROBE", "1");
        }
        if let Some(v) = &self.keystore_env {
            sb.env(raydo_services::modules::keystore::KEYSTORE_ENV, v);
        }
        let mut argv: Vec<String> = Vec::new();
        if self.image.is_some() {
            if translated {
                argv.push("-Ximage:/apex/com.android.art/bootimg/boot.art".into());
            } else {
                argv.push("-Ximage:/data/img/boot.art".into());
            }
            argv.push("-Xnorelocate".into());
        }
        if translated {
            argv.push("-Xzygote".into());
            argv.push("-Xhidden-api-policy:disabled".into());
            argv.push("-XX:NativeBridge=libndk_translation.so".into());
        }
        argv.push("-cp".into());
        argv.push("/data/app/launch-guest/classes.dex".into());
        argv.push(GUEST_CLASS.into());
        argv.extend(self.guest_args(spec));
        self.apply_network_join(&mut sb)?;
        sb.command("/system/apex/com.android.art/bin/dalvikvm64", &argv)
    }
}

/// Per-class `android:windowSoftInputMode` table for the guest's
/// `ActivityInfo.softInputMode`: `class=mode` pairs from the parsed manifest.
fn activity_soft_input_mode_table(
    launcher: &raydo_services::manifest_resolve::LauncherActivity,
) -> String {
    launcher
        .activity_soft_input_modes
        .iter()
        .map(|(class, mode)| format!("{class}={mode}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Per-class `android:theme` table for the guest's `ActivityInfo.theme`:
/// `class=resourceId` pairs from the parsed manifest. Declared activities with
/// no theme stay `class=0` so `ActivityInfo.getThemeResource()` falls back to
/// `ApplicationInfo.theme`; a launcher alias adds its component under the
/// target's theme.
fn activity_theme_table(
    launcher: &raydo_services::manifest_resolve::LauncherActivity,
) -> String {
    let mut entries = launcher.activity_themes.clone();
    if !entries.iter().any(|(class, _)| class == &launcher.component) {
        entries.push((launcher.component.clone(), launcher.theme));
    }
    entries
        .iter()
        .map(|(class, theme)| format!("{class}={theme}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// True when a raw `RAYDO_ART_KEYSTORE` value enables `SoftwareKeyStore` in the
/// guest (`LaunchMain.java` accepts `on`, `1`, or `software`, case-insensitive).
fn keystore_env_enables_software(raw: &str) -> bool {
    let mode = raw.trim();
    mode.eq_ignore_ascii_case("on") || mode == "1" || mode.eq_ignore_ascii_case("software")
}

/// Reconcile an inherited `RAYDO_ART_KEYSTORE` environment variable into the
/// effective module spec list before attachment and report collection.
///
/// When `specs` omits `security.keystore`, an inherited enabling value
/// (`on`, `1`, `software`) appends `Profile::Real` so the module registry,
/// launch reply, and `status` control agree with guest availability. Any other
/// non-empty inherited value (for example `off`, `0`, `false` or an unknown
/// value) appends `Profile::Off`, so the host installs no `raydo.keystore`
/// lightweight first-use node and the guest keeps the honest diagnostic-off
/// path. A blank or absent variable leaves the omitted default: the
/// lightweight first-use hook. Explicit specs always win untouched.
fn reconcile_inherited_keystore_module(
    specs: &mut Vec<raydo_services::module::ModuleSpec>,
    inherited: Option<&str>,
) {
    use raydo_services::module::{ModuleConfig, ModuleSpec, Profile};
    if raydo_services::modules::keystore::requested_profile(specs).is_some() {
        return;
    }
    let Some(value) = inherited.map(str::trim).filter(|value| !value.is_empty()) else {
        return;
    };
    let profile = if keystore_env_enables_software(value) {
        Profile::Real
    } else {
        Profile::Off
    };
    specs.push(ModuleSpec {
        id: raydo_services::modules::keystore::MODULE_ID.to_string(),
        profile,
        config: ModuleConfig::default(),
        auto: None,
    });
}

/// Resolve the guest `RAYDO_ART_KEYSTORE` env value from the session's module
/// specs: `real` -> `on` (eager provider), explicit `off` -> `off` (diagnostic
/// off provider, overriding any inherited variable), omitted default ->
/// `None` (the guest's lightweight first-use provider hook, unless an inherited
/// legacy value is forwarded).
fn resolve_keystore_env(
    specs: &[raydo_services::module::ModuleSpec],
    inherited: Option<&str>,
) -> Option<String> {
    use raydo_services::module::Profile;
    match raydo_services::modules::keystore::requested_profile(specs) {
        Some(Profile::Real) => Some("on".to_string()),
        Some(_) => Some("off".to_string()),
        None => inherited
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string),
    }
}

/// Start one secondary guest (MPROC4 step 3b).
///
/// The process is scoped like the primary (`cgroup` scope, its own process
/// group, `PDEATHSIG`), its own `out`/`dalvik-cache` live in its own run root,
/// its app-data is the session's, and its stdout/stderr are drained so nothing
/// can block it.
fn spawn_secondary(
    shared: &SecondaryShared,
    spec: &SecondarySpec,
    app_meta: &str,
    providers: &str,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    compositor: Arc<std::sync::Mutex<raydo_services::surface_client::SurfaceState>>,
    stderr_sink: Arc<std::sync::Mutex<TailBuffer>>,
) -> Result<SecondaryGuest> {
    for sub in ["out", "out/launch", "dalvik-cache", "misc", "tmp"] {
        fs::create_dir_all(spec.run_root.join(sub))?;
    }
    let app_dir = crate::session_data::create_dir_nofollow(&shared.app_data, &spec.package)?;
    let _ = crate::session_data::create_device_protected_dir(&shared.app_data, &spec.package)?;
    if spec.layout.abi == raydo_apk::ARM64_ABI {
        fs::create_dir_all(app_dir.join("code_cache"))?;
    }
    // A respawn reuses the tag's tree: a result left for the dead instance must
    // never reach the new one.
    remove_stale_results(&secondary_staging(&spec.run_root))?;
    let Some(uid) = spec.uid else {
        return Err(Error::Layout(format!(
            "process tag {}: the package manager allocated no uid for {}",
            spec.tag, spec.package
        )));
    };
    // Each process gets its own host-only listener, mounted alone at
    // `/data/raydo-launch.sock` in that process's sandbox.
    let peer_sock_dir = ShortSocketDir::new_named("peer").map_err(Error::Io)?;
    let peer_sock = peer_sock_dir
        .0
        .join(format!("peer-tag-{}.sock", spec.tag));
    let listener = listen(&peer_sock.to_string_lossy()).map_err(Error::Io)?;
    unsafe {
        let flags = libc::fcntl(listener, libc::F_GETFL);
        if flags < 0 || libc::fcntl(listener, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            let e = std::io::Error::last_os_error();
            libc::close(listener);
            return Err(Error::Io(e));
        }
    }
    let mut cmd = shared.command(spec, app_meta, providers, &peer_sock)?;
    let argv = format!("{cmd:?}");
    let relay_pid_file = crate::spike_net::relay_arm_active()
        .then(|| crate::spike_net::guest_pid_file(&shared.relay_dir(spec.tag)));
    if let Some(path) = &relay_pid_file {
        if let Err(error) = remove_stale_guest_pid(path) {
            unsafe { libc::close(listener) };
            return Err(error);
        }
    }
    let scope_info = std::fs::canonicalize(&spec.run_root)
        .unwrap_or_else(|_| spec.run_root.clone())
        .join("cgroup");
    let spawn_result = crate::cgroup::spawn_scoped(
        crate::cgroup::MemoryLimits::from_env()?,
        scope_info,
        &cmd,
        |c| {
            unsafe {
                c.pre_exec(move || {
                    libc::prctl(
                        libc::PR_SET_PDEATHSIG,
                        libc::SIGKILL as libc::c_ulong,
                        0,
                        0,
                        0,
                    );
                    let core = libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    };
                    libc::setrlimit(libc::RLIMIT_CORE, &core);
                    let nofile = libc::rlimit {
                        rlim_cur: 4096,
                        rlim_max: 4096,
                    };
                    libc::setrlimit(libc::RLIMIT_NOFILE, &nofile);
                    crate::watchdog::relax_child_limits();
                    crate::watchdog::apply_init_rlimit_nice();
                    Ok(())
                });
            }
            c.process_group(0);
            c.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
        },
    );
    let (mut child, cgroup) = match spawn_result {
        Ok(value) => value,
        Err(error) => {
            unsafe { libc::close(listener) };
            return Err(error);
        }
    };
    let listener_pid = if let Some(path) = &relay_pid_file {
        match wait_guest_pid(&mut child, path) {
            Ok(pid) => pid,
            Err(error) => {
                unsafe { libc::close(listener) };
                cgroup.kill();
                return Err(error);
            }
        }
    } else {
        child.id() as i32
    };
    let pid = child.id() as i32;
    shared.listeners.register(
        listener,
        spec.tag,
        spec.package.clone(),
        uid as u32,
        Some(listener_pid),
    );
    // U2: the secondary's stdin is its owned control channel. Keep the writer
    // here; it is closed explicitly when this process exits or is killed.
    let control = child.stdin.take().map(GuestProbeChannel::pipe);
    let stdout_eof = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Both streams are drained for the process's whole life: a guest that
    // prints must never block on a full pipe, and its probe lines
    // (`RAYDOPROBE`) feed the same tree the session serves.
    let cap = stream_cap_from_env();
    if let Some(out) = child.stdout.take() {
        // The second process's own probe lines feed the session's tree, so a
        // `tree` reply describes the window that is actually on top.
        let probe = Arc::clone(probe_state);
        let comp = compositor;
        let log = spec.out_dir.join("stdout.log");
        let tag = spec.tag;
        let instance = spec.instance;
        let eof = Arc::clone(&stdout_eof);
        std::thread::spawn(move || {
            let _ = drain_tee_lines(out, cap, &log, probe, Some(comp), tag, instance);
            eof.store(true, std::sync::atomic::Ordering::Release);
        });
    }
    if let Some(err) = child.stderr.take() {
        let sink = Arc::clone(&stderr_sink);
        let log = spec.out_dir.join("stderr.log");
        std::thread::spawn(move || {
            let buf = drain_tee(err, cap, &log);
            if let Ok(mut sink) = sink.lock() {
                *sink = buf;
            }
        });
    }
    eprintln!(
        "raydo-art: launch: started secondary process tag={} package={} activity={} pid={pid}",
        spec.tag, spec.package, spec.activity
    );
    Ok(SecondaryGuest {
        spec: spec.clone(),
        _peer_sock_dir: peer_sock_dir,
        child,
        cgroup,
        pid,
        control,
        stdout_eof,
        stderr: stderr_sink,
        argv: vec![argv],
    })
}

/// The session's secondary processes (MPROC4 step 3b).
///
/// One place that owns every process the launcher started lazily: it decides
/// whether a package already runs (the launcher is the authority on tags and
/// pids), starts the guest the first time a component of that package needs one,
/// and kills every one of them when the session ends.
struct SecondaryPool {
    specs: Vec<SecondarySpec>,
    shared: SecondaryShared,
    guests: std::collections::BTreeMap<u32, SecondaryGuest>,
    /// Spawn requests received (`package`, `component`, `reason`, `tag`,
    /// `pid`, `started`) — evidence a reply reports.
    records: Vec<serde_json::Value>,
    /// Requests refused because the package has no installed secondary spec.
    uninstalled: Vec<serde_json::Value>,
    /// Spawns that failed (`package`, `error`), never a silent drop.
    failures: Vec<serde_json::Value>,
    /// MPROC5c: processes the idle kill took (`tag`, package, pid, idle_ms).
    kills: Vec<serde_json::Value>,
    /// MPROC7: the activity manager's state. The launcher owns every process it
    /// started, so when **it** kills or reaps one (`idle_kill`'s
    /// waitpid/cgroup kill, `reap`'s `try_wait`) it removes the `ProcessRecord`
    /// itself; waiting for the peer to see the socket close made the process
    /// table depend on a transport event that may never be observed (a peer
    /// thread blocked in a service handler, a suppressed close, an immediate
    /// respawn under the same tag).
    atms: Arc<std::sync::Mutex<raydo_services::atms::AtmsState>>,
    /// The capture table: a new process instance cannot receive the answers its
    /// predecessor asked for.
    intents: Arc<std::sync::Mutex<raydo_services::intents::IntentState>>,
    /// SYSUI2: the session's **primary** package (tag 0). A spawn request for it
    /// is a start into a process that already runs, not a package to start.
    primary_package: String,
    /// SYSUI2: the session's primary package UID (tag 0), when allocated.
    primary_uid: Option<u32>,
    started: Instant,
    /// Session run root for hot-staged secondary system APKs (`system.settings`).
    run_root: PathBuf,
    /// Session output dir for per-process secondary logs/dirs.
    out_dir: PathBuf,
    /// Next secondary process tag to allocate on hot-attach.
    next_tag: u32,
    next_instance: u64,
    package_installer: Option<
        Arc<std::sync::Mutex<raydo_services::package_installer::PackageInstallerState>>,
    >,
    pending_package_cleanup: Vec<(String, PathBuf)>,
}

fn build_secondary_spec(
    tag: u32,
    extra: &ExtraApk,
    run_root_base: &Path,
    out_base: &Path,
) -> SecondarySpec {
    let facts = match extra.uid {
        Some(uid) => raydo_services::pms::PmsState::from_apk_with_uid(&extra.staged, uid).ok(),
        None => raydo_services::pms::PmsState::from_apk(&extra.staged).ok(),
    };
    let launcher = apk_launcher_activity(&extra.staged, &raydo_protocol::LaunchIntent::default()).ok();
    let labels = raydo_services::pms::manifest_labels(&extra.staged).ok();
    let shared_library_infos = facts.as_ref().map_or_else(String::new, |state| {
        raydo_services::shared_libraries::encode_shared_library_infos(
            &state.app().shared_library_infos,
        )
    });
    let shared_library_files = facts.as_ref().map_or_else(String::new, |state| {
        state.app().shared_library_files.join(":")
    });
    let mut split_names = Vec::new();
    let mut split_source_dirs = Vec::new();
    for (host_split, guest_split) in &extra.splits {
        if let Ok(apk) = raydo_apk::Apk::open(host_split) {
            if let Ok(manifest) = apk.manifest() {
                if let Some(name) = manifest.split {
                    split_names.push(name);
                    split_source_dirs.push(guest_split.clone());
                }
            }
        }
    }
    let run_root = run_root_base.join("secondary").join(format!("tag-{tag}"));
    let out_dir = out_base.join(format!("process-{tag}"));
    let _ = fs::create_dir_all(&out_dir);
    SecondarySpec {
        tag,
        instance: 0,
        package: extra.package.clone(),
        process_name: extra.package.clone(),
        isolated: false,
        staged: extra.staged.clone(),
        guest_apk: extra.guest_path.clone(),
        lib_root: extra.lib_root.clone(),
        layout: extra.layout.clone(),
        uid: extra.uid,
        internet: facts.as_ref().is_some_and(|state| {
            state.check_permission_for(Some(&extra.package), "android.permission.INTERNET")
                == raydo_services::permissions::PERMISSION_GRANTED
        }),
        kind: SpawnKind::Activity,
        service: String::new(),
        activity: launcher
            .as_ref()
            .map(|l| l.component.clone())
            .unwrap_or_default(),
        app_class: facts
            .as_ref()
            .map(|state| state.app().class_name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_default(),
        theme: facts.as_ref().map_or(0, |state| state.app().theme),
        target_sdk: facts.as_ref().map_or(34, |state| state.app().target_sdk),
        app_flags: facts
            .as_ref()
            .map(|state| ((state.app().flags & !(1 << 29)) | (1 << 23)) as u32 as i64)
            .unwrap_or(-1),
        network_security_config_res: facts
            .as_ref()
            .map_or(0, |state| i64::from(state.app().network_security_config_res)),
        config_changes: launcher
            .as_ref()
            .map_or(0, |l| l.config_changes.max(0) as u32),
        soft_input_mode: launcher
            .as_ref()
            .map_or(0, |l| l.soft_input_mode.max(0) as u32),
        activity_soft_input_modes: launcher
            .as_ref()
            .map(activity_soft_input_mode_table)
            .unwrap_or_default(),
        activity_themes: launcher
            .as_ref()
            .map(activity_theme_table)
            .unwrap_or_default(),
        app_label: labels
            .as_ref()
            .map(|l| {
                (
                    l.application.res.max(0) as u32,
                    l.application.literal.clone().unwrap_or_default(),
                )
            })
            .unwrap_or((0, String::new())),
        activity_label: launcher
            .as_ref()
            .map(|l| {
                (
                    l.label.res.max(0) as u32,
                    l.label.literal.clone().unwrap_or_default(),
                )
            })
            .unwrap_or((0, String::new())),
        activity_target: launcher
            .as_ref()
            .and_then(|l| l.target.clone())
            .unwrap_or_default(),
        out_dir,
        run_root,
        shared_library_infos,
        shared_library_files,
        split_names,
        split_source_dirs,
    }
}

/// `PROC_MASK` of the peer's binder ids has six bits.
const MAX_PROCESS_TAG: u32 = 63;

fn isolated_service_specs(
    base: &SecondarySpec,
    services: &[raydo_services::pms::ServiceInfo],
    next_tag: &mut u32,
    run_root_base: &Path,
    out_base: &Path,
) -> Vec<SecondarySpec> {
    let mut specs = Vec::new();
    for service in services {
        if service.flags & raydo_services::pms::FLAG_ISOLATED_PROCESS == 0 {
            continue;
        }
        let tag = *next_tag;
        *next_tag += 1;
        let mut spec = base.clone();
        spec.tag = tag;
        spec.instance = 0;
        spec.process_name = format!("{}:{}", service.process_name, service.name);
        spec.isolated = true;
        spec.uid = Some(99000 + tag as i32);
        spec.internet = false;
        spec.kind = SpawnKind::Service;
        spec.service = service.name.clone();
        spec.activity = String::new();
        spec.run_root = run_root_base.join("secondary").join(format!("tag-{tag}"));
        spec.out_dir = out_base.join(format!("process-{tag}"));
        let _ = fs::create_dir_all(&spec.out_dir);
        specs.push(spec);
    }
    specs
}

fn service_process_specs(
    base: &SecondarySpec,
    services: &[raydo_services::pms::ServiceInfo],
    seen: &mut Vec<String>,
    next_tag: &mut u32,
    run_root_base: &Path,
    out_base: &Path,
) -> Vec<SecondarySpec> {
    let mut specs = Vec::new();
    for service in services {
        if service.flags & raydo_services::pms::FLAG_ISOLATED_PROCESS != 0
            || service.process_name == base.package
            || seen.contains(&service.process_name)
        {
            continue;
        }
        seen.push(service.process_name.clone());
        let tag = *next_tag;
        *next_tag += 1;
        let mut spec = base.clone();
        spec.tag = tag;
        spec.instance = 0;
        spec.process_name = service.process_name.clone();
        spec.kind = SpawnKind::Service;
        spec.service = service.name.clone();
        spec.activity = String::new();
        spec.run_root = run_root_base.join("secondary").join(format!("tag-{tag}"));
        spec.out_dir = out_base.join(format!("process-{tag}"));
        let _ = fs::create_dir_all(&spec.out_dir);
        specs.push(spec);
    }
    specs
}

fn provider_process_specs(
    base: &SecondarySpec,
    providers: &[raydo_services::pms::ProviderInfo],
    seen: &mut Vec<String>,
    next_tag: &mut u32,
    run_root_base: &Path,
    out_base: &Path,
) -> Vec<SecondarySpec> {
    let mut specs = Vec::new();
    for provider in providers {
        if provider.process_name == base.package || seen.contains(&provider.process_name) {
            continue;
        }
        seen.push(provider.process_name.clone());
        let tag = *next_tag;
        *next_tag += 1;
        let mut spec = base.clone();
        spec.tag = tag;
        spec.instance = 0;
        spec.process_name = provider.process_name.clone();
        spec.kind = SpawnKind::Service;
        spec.service = String::new();
        spec.activity = String::new();
        spec.run_root = run_root_base.join("secondary").join(format!("tag-{tag}"));
        spec.out_dir = out_base.join(format!("process-{tag}"));
        let _ = fs::create_dir_all(&spec.out_dir);
        specs.push(spec);
    }
    specs
}

impl SecondaryPool {
    fn new(
        specs: Vec<SecondarySpec>,
        shared: SecondaryShared,
        atms: Arc<std::sync::Mutex<raydo_services::atms::AtmsState>>,
        intents: Arc<std::sync::Mutex<raydo_services::intents::IntentState>>,
        primary_package: String,
        primary_uid: Option<u32>,
        run_root: PathBuf,
        out_dir: PathBuf,
        package_installer: Option<
            Arc<std::sync::Mutex<raydo_services::package_installer::PackageInstallerState>>,
        >,
    ) -> Self {
        let next_tag = specs.iter().map(|s| s.tag).max().unwrap_or(0) + 1;
        Self {
            specs,
            shared,
            guests: std::collections::BTreeMap::new(),
            records: Vec::new(),
            uninstalled: Vec::new(),
            failures: Vec::new(),
            kills: Vec::new(),
            atms,
            intents,
            primary_package,
            primary_uid,
            started: Instant::now(),
            run_root,
            out_dir,
            next_tag,
            next_instance: 0,
            package_installer,
            pending_package_cleanup: Vec::new(),
        }
    }

    fn cleanup_pending_package_dirs(&mut self) {
        let pending = std::mem::take(&mut self.pending_package_cleanup);
        for (package, dir) in pending {
            if self.guests.values().any(|guest| guest.spec.package == package) {
                self.pending_package_cleanup.push((package, dir));
            } else {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }

    fn drain_package_lifecycle_events(&mut self) {
        let events = {
            let Some(pi) = self.package_installer.as_ref() else {
                return;
            };
            pi.lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain_lifecycle_events()
        };
        for event in events {
            match event {
                raydo_services::package_installer::PackageLifecycleEvent::Installed {
                    package,
                    uid,
                    base_apk,
                    guest_base_apk,
                    splits,
                    lib_root,
                    layout,
                    replacing,
                    dont_kill_app,
                    old_install_dir,
                } => {
                    if replacing && !dont_kill_app {
                        let tags: Vec<u32> = self
                            .guests
                            .iter()
                            .filter(|(_, guest)| guest.spec.package == package)
                            .map(|(tag, _)| *tag)
                            .collect();
                        for tag in tags {
                            if let Some(mut guest) = self.guests.remove(&tag) {
                                guest.cgroup.kill();
                                let _ = guest.child.kill();
                                let _ = guest.child.wait();
                                drop(guest.control.take());
                                self.atms
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .process_died(tag);
                            }
                        }
                    }
                    let extra = ExtraApk {
                        staged: base_apk.clone(),
                        guest_path: guest_base_apk,
                        package: package.clone(),
                        lib_root,
                        layout,
                        uid: Some(uid),
                        splits: splits.clone(),
                    };
                    let mut paths = vec![base_apk];
                    paths.extend(splits.iter().map(|(p, _)| p.clone()));
                    self.shared
                        .wms
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .set_app_supported_locales(&package, apk_resource_locales(&paths));
                    let tag = self
                        .specs
                        .iter()
                        .find(|s| s.package == package && !s.isolated)
                        .map(|s| s.tag)
                        .unwrap_or_else(|| {
                            let allocated = self.next_tag;
                            self.next_tag += 1;
                            allocated
                        });
                    if let Some(old_dir) = old_install_dir {
                        if self
                            .guests
                            .values()
                            .any(|guest| guest.spec.package == package)
                        {
                            self.pending_package_cleanup.push((package.clone(), old_dir));
                        } else {
                            let _ = std::fs::remove_dir_all(&old_dir);
                        }
                    }
                    self.specs.retain(|s| s.package != package);
                    let spec = build_secondary_spec(tag, &extra, &self.run_root, &self.out_dir);
                    self.specs.push(spec);
                }
                raydo_services::package_installer::PackageLifecycleEvent::Removed {
                    package, ..
                } => {
                    self.remove_package(&package);
                }
            }
        }
        self.cleanup_pending_package_dirs();
    }

    /// Whether a package already has a registered secondary spec.
    fn has_package(&self, package: &str) -> bool {
        self.specs.iter().any(|s| s.package == package)
    }

    /// Stage a hot-attached system APK (e.g. `com.android.settings`) into the
    /// session's private run tree so it can be installed into PMS/ATMS and
    /// lazily spawned by [`Self::spawn`] without restarting the primary app.
    fn stage_hot_apk(&self, apk: &Path) -> Result<ExtraApk> {
        let name = apk
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .filter(|n| !n.is_empty())
            .ok_or_else(|| {
                Error::Layout(format!(
                    "hot system APK {}: path has no file name",
                    apk.display()
                ))
            })?;
        hot_apk_name_collision(&self.shared.session_apks, apk, &name)?;
        let extra_package = crate::app::apk_package(apk)?;
        raydo_apk::validate_package_name(&extra_package).map_err(|e| {
            Error::Layout(format!(
                "hot system APK {}: Invalid manifest package: {e}",
                apk.display()
            ))
        })?;
        let hot_apk = raydo_apk::Apk::open(apk)
            .map_err(|e| Error::Layout(format!("hot system APK {}: open: {e}", apk.display())))?;
        let hot_manifest = hot_apk.manifest().map_err(|e| {
            Error::Layout(format!("hot system APK {}: manifest: {e}", apk.display()))
        })?;
        validate_manifest_names(&hot_manifest)?;
        let app_dir = self.run_root.join("app");
        fs::create_dir_all(&app_dir)?;
        let staged = app_dir.join(&name);
        crate::app::stage_apk(apk, &staged)?;
        crate::app::fill_apk_mountpoint(&self.shared.root.data, &name, apk)?;
        let lib_root = self.run_root.join("app-lib-extra").join(&extra_package);
        fs::create_dir_all(&lib_root)?;
        Ok(ExtraApk {
            staged,
            guest_path: format!("/data/app/{name}"),
            layout: raydo_services::native_libs::NativeLibLayout::extra_no_native(&extra_package),
            lib_root,
            package: extra_package,
            uid: None,
            splits: Vec::new(),
        })
    }

    /// Register a staged hot system APK into `SecondaryPool` so the next
    /// matching intent lazily spawns it.
    fn register_hot_extra(&mut self, extra: ExtraApk) {
        if self.has_package(&extra.package) {
            return;
        }
        let tag = self.next_tag;
        self.next_tag += 1;
        let spec = build_secondary_spec(tag, &extra, &self.run_root, &self.out_dir);
        self.shared
            .session_apks
            .push((extra.staged.clone(), extra.guest_path.clone()));
        self.specs.push(spec);
    }

    /// Build a `_hot_extra_apk` descriptor for a package already registered in
    /// `SecondaryPool` so a fresh `attach` can reinstall it on the peer if a
    /// prior timed-out `detach` removed it from PMS/ATMS.
    fn hot_extra_descriptor(&self, package: &str) -> Option<serde_json::Value> {
        let spec = self.specs.iter().find(|s| s.package == package)?;
        Some(serde_json::json!({
            "staged": spec.staged.to_string_lossy(),
            "guest_path": spec.guest_apk,
            "guest_lib_dir": spec.layout.native_dir,
            "package": spec.package,
            "reinstall_if_missing": true,
        }))
    }

    /// Update a registered package's UID after a peer-side reinstall (for
    /// example, after a timed-out `detach` removed it on the peer), stopping
    /// any stale running guest whose UID no longer matches.
    fn update_package_uid(&mut self, package: &str, uid: i32) {
        let changed = self
            .specs
            .iter()
            .find(|s| s.package == package && !s.isolated)
            .is_some_and(|s| s.uid != Some(uid));
        if changed {
            let tags: Vec<u32> = self
                .guests
                .iter()
                .filter(|(_, guest)| guest.spec.package == package)
                .map(|(tag, _)| *tag)
                .collect();
            for tag in tags {
                if let Some(mut guest) = self.guests.remove(&tag) {
                    guest.cgroup.kill();
                    let _ = guest.child.kill();
                    let _ = guest.child.wait();
                    drop(guest.control.take());
                    self.atms
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .process_died(tag);
                }
            }
        }
        for spec in &mut self.specs {
            if spec.package == package && !spec.isolated {
                spec.uid = Some(uid);
            }
        }
    }

    /// Tear down a hot-detached system package: kill any running secondary
    /// process and remove its spec from the pool.
    fn remove_package(&mut self, package: &str) {
        let tags: Vec<u32> = self
            .guests
            .iter()
            .filter(|(_, guest)| guest.spec.package == package)
            .map(|(tag, _)| *tag)
            .collect();
        for tag in tags {
            if let Some(mut guest) = self.guests.remove(&tag) {
                guest.cgroup.kill();
                let _ = guest.child.kill();
                let _ = guest.child.wait();
                drop(guest.control.take());
                self.atms
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .process_died(tag);
            }
        }
        let removed_paths: Vec<String> = self
            .specs
            .iter()
            .filter(|s| s.package == package)
            .map(|s| s.guest_apk.clone())
            .collect();
        self.specs.retain(|s| s.package != package);
        if !removed_paths.is_empty() {
            self.shared
                .session_apks
                .retain(|(_, guest_path)| !removed_paths.contains(guest_path));
        }
    }

    fn running_tag(&self, package: &str, process_name: &str) -> Option<u32> {
        self.guests
            .iter()
            .find(|(_, g)| g.spec.package == package && g.spec.process_name == process_name)
            .map(|(tag, _)| *tag)
    }

    /// Whether a kill request names the session's primary process (tag 0).
    fn targets_primary(&self, package: &str, uid: Option<u32>) -> bool {
        if !package.is_empty() {
            return package == self.primary_package;
        }
        uid.is_some() && self.primary_uid == uid
    }

    /// Stop every secondary guest whose package or UID matches a permission
    /// revocation. Mirrors the idle kill: the launcher owns the process, so it
    /// removes the ATMS record itself and records the kill as evidence.
    fn kill_for_permission(
        &mut self,
        package: &str,
        uid: Option<u32>,
        target_tag: Option<u32>,
        reason: &str,
    ) -> Vec<serde_json::Value> {
        let tags: Vec<u32> = self
            .guests
            .iter()
            .filter_map(|(tag, guest)| {
                let matched = if let Some(expected_tag) = target_tag {
                    *tag == expected_tag
                } else if package.is_empty() {
                    uid.is_some() && guest.spec.uid == uid.map(|value| value as i32)
                } else {
                    guest.spec.package == package
                };
                matched.then_some(*tag)
            })
            .collect();
        let mut killed = Vec::new();
        for tag in tags {
            let Some(mut guest) = self.guests.remove(&tag) else {
                continue;
            };
            let pid = guest.pid;
            let guest_package = guest.spec.package.clone();
            guest.cgroup.kill();
            let _ = guest.child.kill();
            let _ = guest.child.wait();
            drop(guest.control.take());
            self.atms
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .process_died(tag);
            let record = serde_json::json!({
                "tag": tag,
                "package": guest_package,
                "pid": pid,
                "reason": "permission-revoked",
                "kill_reason": reason,
            });
            eprintln!(
                "raydo-art: launch: permission kill tag={tag} ({guest_package}, pid {pid}): {reason}"
            );
            self.records.push(record.clone());
            self.kills.push(record.clone());
            killed.push(record);
        }
        killed
    }

    fn isolated_instance_spec(
        &mut self,
        request: &raydo_services::ams::ProcessSpawnRequest,
    ) -> Option<SecondarySpec> {
        let (declared, _) = request.process_name.rsplit_once(':')?;
        let prefix = format!("{declared}:");
        let free = self.specs.iter_mut().find(|s| {
            s.isolated
                && s.package == request.package
                && s.process_name.starts_with(&prefix)
                && !self.guests.contains_key(&s.tag)
        });
        if let Some(spec) = free {
            spec.process_name = request.process_name.clone();
            return Some(spec.clone());
        }
        let mut spec = self
            .specs
            .iter()
            .find(|s| s.isolated && s.package == request.package && s.process_name == declared)?
            .clone();
        if self.next_tag > MAX_PROCESS_TAG {
            eprintln!(
                "raydo-art: launch: no process slot is left for {}",
                request.process_name
            );
            return None;
        }
        spec.tag = self.next_tag;
        self.next_tag += 1;
        spec.instance = 0;
        spec.process_name = request.process_name.clone();
        spec.uid = Some(99000 + spec.tag as i32);
        spec.run_root = self
            .run_root
            .join("secondary")
            .join(format!("tag-{}", spec.tag));
        spec.out_dir = self.out_dir.join(format!("process-{}", spec.tag));
        let _ = fs::create_dir_all(&spec.out_dir);
        self.specs.push(spec.clone());
        Some(spec)
    }

    /// Handle one spawn request. Idempotent: a package that is already running
    /// gets no second process (the request is the *need*, not the spawn). A
    /// guest that closed its peer socket is in shutdown; wait for its child to
    /// exit so the request respawns it instead of treating it as running.
    fn spawn(
        &mut self,
        request: &raydo_services::ams::ProcessSpawnRequest,
        probe_state: &Arc<std::sync::Mutex<ProbeState>>,
        compositor: Arc<std::sync::Mutex<raydo_services::surface_client::SurfaceState>>,
    ) {
        // MPROC7: a guest that exited by itself may still sit in `guests` until
        // the main loop's next reap. A bind that arrives right after the exit
        // must respawn it, never mistake the dead child for a running process.
        for record in self.reap(probe_state) {
            self.records.push(record);
        }
        self.drain_package_lifecycle_events();
        // SYSUI2: the session's own app **is** a running process (`tag 0`). A
        // start of one of its Activities (the notification's content sender, an
        // app's own second Activity) records the launch and the peer delivers it
        // to that process (`Peer::take_host_transactions`); the launcher must not
        // try to start a package it never installed as a secondary.
        if !request.isolated
            && !self.primary_package.is_empty()
            && request.package == self.primary_package
            && request.process_name == request.package
        {
            self.records.push(serde_json::json!({
                "package": request.package,
                "component": request.component,
                "reason": request.reason,
                "tag": 0,
                "spawned": false,
                "note": "the session's primary process (tag 0); the launch goes to it",
            }));
            return;
        }
        if let Some(tag) = self.running_tag(&request.package, &request.process_name) {
            let deadline = Instant::now() + Duration::from_millis(50);
            while Instant::now() < deadline {
                let alive = self
                    .guests
                    .get_mut(&tag)
                    .is_some_and(|guest| matches!(guest.child.try_wait(), Ok(None)));
                if !alive {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            for record in self.reap(probe_state) {
                self.records.push(record);
            }
            if let Some(tag) = self.running_tag(&request.package, &request.process_name) {
                self.records.push(serde_json::json!({
                    "package": request.package,
                    "process_name": request.process_name,
                    "component": request.component,
                    "reason": request.reason,
                    "tag": tag,
                    "spawned": false,
                    "note": "process already running",
                }));
                return;
            }
        }
        let spec = self
            .specs
            .iter()
            .find(|s| s.package == request.package && s.process_name == request.process_name)
            .cloned()
            .or_else(|| self.isolated_instance_spec(request));
        let Some(mut spec) = spec else {
            // A component of a package this session never installed cannot be
            // run: say so (the resolution path recorded the need; the launcher
            // is the one that cannot satisfy it).
            self.uninstalled.push(serde_json::json!({
                "package": request.package,
                "component": request.component,
                "reason": request.reason,
                "error": "no such package was installed in this session",
            }));
            eprintln!(
                "raydo-art: launch: {} needs a process for {} but no such package is installed ",
                request.package, request.component
            );
            return;
        };
        // MPROC8: what the process is being started *for* decides its stop
        // point. AOSP's `ActivityManagerService` starts one process object for
        // both cases and hands the work to the component's own path: an
        // activity gets a launch transaction, a service gets
        // `realStartServiceLocked` after `attachApplication`. A service
        // component is never launched as an Activity, and the process does not
        // wait for a launch transaction it will never receive.
        let class = request
            .component
            .split_once('/')
            .map(|(_, class)| raydo_services::ams::declared_service_class(class))
            .unwrap_or_default();
        let fqcn = if class.is_empty() {
            String::new()
        } else if class.starts_with('.') {
            format!("{}{}", spec.package, class)
        } else {
            class.to_string()
        };
        spec.kind = match request.reason.as_str() {
            "bindService" | "startService" | "getContentProvider" | "broadcast" => {
                SpawnKind::Service
            }
            _ => SpawnKind::Activity,
        };
        match spec.kind {
            SpawnKind::Activity => {
                if !fqcn.is_empty() {
                    spec.activity = fqcn;
                }
            }
            SpawnKind::Service => {
                spec.service = fqcn;
                spec.activity = String::new();
            }
        }
        // Per-process `ProviderInfoList` + application `<meta-data>`, from this
        // package's own manifest (the same two facts the primary receives), with
        // this package's own uid.
        let (app_meta, providers) = spec
            .uid
            .and_then(|uid| raydo_services::pms::PmsState::from_apk_with_uid(&spec.staged, uid).ok())
            .map(|state| {
                let app_meta = meta_spec(&state.app().meta_data);
                let providers = provider_spec_of(&state, &spec.process_name);
                (app_meta, providers)
            })
            .unwrap_or_default();
        self.next_instance = self.next_instance.saturating_add(1);
        spec.instance = self.next_instance;
        // MPROC7: a new process instance restarts its guest probe counter. Clear
        // the dead instance's sample and give the new one a base above the
        // session's current maximum, so `strict` settle still sees a *fresh*
        // sample after an idle kill / respawn.
        {
            let mut state = probe_state.lock().unwrap_or_else(|e| e.into_inner());
            let highest = state
                .by_process
                .values()
                .map(|p| p.seq)
                .chain(state.latest.as_ref().map(|p| p.seq))
                .max()
                .unwrap_or(0);
            state.seq_offsets.insert(spec.tag, highest);
            state.by_process.remove(&spec.tag);
            state.last_raw_seq.remove(&spec.tag);
            state.guest_launch.remove(&spec.tag);
            state.process_instances.insert(spec.tag, spec.instance);
        }
        self.intents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .orphan_process(spec.tag);
        let stderr = Arc::new(std::sync::Mutex::new(TailBuffer::with_cap(1 << 16)));
        self.atms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_process_name(spec.tag, &spec.process_name);
        match spawn_secondary(
            &self.shared,
            &spec,
            &app_meta,
            &providers,
            probe_state,
            compositor,
            Arc::clone(&stderr),
        ) {
            Ok(guest) => {
                let pid = guest.pid;
                self.records.push(serde_json::json!({
                    "package": spec.package,
                    "process_name": spec.process_name,
                    "isolated": spec.isolated,
                    "component": request.component,
                    "reason": request.reason,
                    "tag": spec.tag,
                    "pid": pid,
                    "uid": spec.uid,
                    "kind": match spec.kind {
                        SpawnKind::Activity => "activity",
                        SpawnKind::Service => "service",
                    },
                    "service": spec.service,
                    "activity": spec.activity,
                    "spawned": true,
                    "since_ms": self.started.elapsed().as_millis() as u64,
                }));
                self.guests.insert(spec.tag, guest);
            }
            Err(e) => {
                eprintln!(
                    "raydo-art: launch: spawning process {} ({}) failed: {e}",
                    spec.tag, spec.package
                );
                self.failures.push(serde_json::json!({
                    "package": spec.package,
                    "tag": spec.tag,
                    "error": e.to_string(),
                }));
            }
        }
    }

    /// The result directory of the secondary process `tag`; `None` when the
    /// pool holds no process with that tag. Takes no lock, so it is safe under
    /// the capture table's: [`Self::reap`] (which locks the activity manager)
    /// runs before it.
    fn result_staging(&self, tag: u32) -> Option<PathBuf> {
        self.guests
            .get(&tag)
            .map(|guest| secondary_staging(&guest.spec.run_root))
    }

    /// MPROC5c: kill every lazily spawned process that has held nothing for
    /// `idle`.
    ///
    /// The activity manager owns the rule (no started activity, no started or
    /// bound service — [`raydo_services::atms::AtmsState::idle_processes`]); the
    /// window manager owns "no visible window" ([`WmsState::process_has_visible_window`]);
    /// the launcher owns the process, so it is the one that kills it. The
    /// process group goes (never one pid), the pool forgets it (so the next
    /// intent's spawn is a real spawn again), and the guest's socket close makes
    /// the peer drop its binder records, queue `F_DEATH` to its holders (MPROC5b's
    /// death half) and close its window sessions.
    fn idle_kill(
        &mut self,
        idle: Duration,
        atms: &Arc<std::sync::Mutex<raydo_services::atms::AtmsState>>,
        wms: &Arc<std::sync::Mutex<raydo_services::wms::WmsState>>,
    ) -> Vec<serde_json::Value> {
        if idle.is_zero() {
            return Vec::new();
        }
        let candidates = atms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .idle_processes(idle);
        let mut killed = Vec::new();
        for (tag, package, idle_ms) in candidates {
            let visible = wms
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .process_has_visible_window(tag);
            if visible {
                continue;
            }
            let Some(mut guest) = self.guests.remove(&tag) else {
                continue;
            };
            let sessions = wms
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .sessions_of_process(tag)
                .len();
            let pid = guest.pid;
            guest.cgroup.kill();
            let _ = guest.child.kill();
            let _ = guest.child.wait();
            drop(guest.control.take());
            // MPROC7: the launcher killed it, so the launcher removes the
            // activity manager's `ProcessRecord` (the peer will also observe the
            // socket close, but the table must not depend on that).
            self.atms
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .process_died(tag);
            let record = serde_json::json!({
                "tag": tag,
                "package": package,
                "pid": pid,
                "reason": "idle",
                "idle_ms": idle_ms,
                "idle_kill_secs": idle.as_secs(),
                "window_sessions": sessions,
            });
            eprintln!(
                "raydo-art: launch: idle kill tag={tag} ({package}, pid {pid}) after {idle_ms}ms \
                 idle ({} window session(s))",
                record["window_sessions"]
            );
            self.records.push(record.clone());
            self.kills.push(record.clone());
            killed.push(record);
        }
        killed
    }

    /// U4: stop a secondary guest that stayed alive at an old rotation while
    /// it had no live Activity. The next launch must boot at the restored
    /// Session rotation instead of reusing the guest's stale rotation state.
    fn kill_stale_idle_rotation(
        &mut self,
        live: &raydo_services::registry::LiveHandles,
        probe_state: &Arc<std::sync::Mutex<ProbeState>>,
        rotation: u8,
    ) -> Vec<serde_json::Value> {
        let rotation = rotation % 4;
        let stale: Vec<(u32, String, i32)> = {
            let atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
            self.guests
                .iter()
                .filter_map(|(tag, guest)| {
                    let live_activity = atms.activities.iter().any(|record| {
                        raydo_services::atms::process_tag_of(record.token) == *tag
                            && !record.finished
                            && record.lifecycle
                                != raydo_services::atms::ActivityLifecycle::Destroyed
                    });
                    if live_activity {
                        return None;
                    }
                    let guest_rotation = process_probe_sample(probe_state, *tag)
                        .and_then(|sample| sample.rotation)?;
                    (guest_rotation != rotation)
                        .then(|| (*tag, guest.spec.package.clone(), guest.pid))
                })
                .collect()
        };
        let mut killed = Vec::new();
        for (tag, package, pid) in stale {
            let Some(mut guest) = self.guests.remove(&tag) else {
                continue;
            };
            guest.cgroup.kill();
            let _ = guest.child.kill();
            let _ = guest.child.wait();
            drop(guest.control.take());
            self.atms
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .process_died(tag);
            let record = serde_json::json!({
                "tag": tag,
                "package": package,
                "pid": pid,
                "reason": "orientation-stale",
                "rotation": rotation,
            });
            eprintln!(
                "raydo-art: launch: stale rotation kill tag={tag} ({package}, pid {pid}) at rotation {rotation}"
            );
            self.records.push(record.clone());
            self.kills.push(record.clone());
            killed.push(record);
        }
        killed
    }

    /// Reap a process that ended by itself and record why (a secondary guest
    /// that crashed must be visible, never mistaken for a running one).
    fn reap(&mut self, probe_state: &Arc<std::sync::Mutex<ProbeState>>) -> Vec<serde_json::Value> {
        let mut exited = Vec::new();
        let mut gone = Vec::new();
        for (tag, guest) in &mut self.guests {
            match guest.child.try_wait() {
                Ok(Some(status)) => {
                    // U2: an exited process cannot receive control commands.
                    drop(guest.control.take());
                    let stderr = guest.stderr.lock().map(|b| b.to_text()).unwrap_or_default();
                    let deadline = Instant::now() + Duration::from_millis(500);
                    let guest_crash = loop {
                        let state = probe_state.lock().unwrap_or_else(|e| e.into_inner());
                        let record = state
                            .guest_launch
                            .get(tag)
                            .filter(|record| record.instance == guest.spec.instance)
                            .map(|record| record.line.clone());
                        if record.is_some()
                            || guest
                                .stdout_eof
                                .load(std::sync::atomic::Ordering::Acquire)
                            || Instant::now() >= deadline
                        {
                            break record;
                        }
                        drop(state);
                        std::thread::sleep(Duration::from_millis(2));
                    };
                    let guest_crash_detail = guest_crash_detail(guest_crash.as_deref());
                    let record = serde_json::json!({
                        "tag": tag,
                        "package": guest.spec.package,
                        "pid": guest.pid,
                        "status": status.to_string(),
                        "stderr_tail": tail(&stderr, 800),
                        "guest_crash": guest_crash,
                        "guest_crash_detail": guest_crash_detail,
                    });
                    eprintln!(
                        "raydo-art: launch: secondary process tag={tag} ({}) exited: {status}",
                        guest.spec.package
                    );
                    exited.push(record);
                    gone.push(*tag);
                }
                _ => {}
            }
        }
        // MPROC7: a reaped guest is gone; the launcher (which waited for it)
        // drops it and its `ProcessRecord`, so the next intent for its package
        // is a real spawn even if the peer has not seen the socket close yet.
        for tag in &gone {
            self.guests.remove(tag);
            self.atms
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .process_died(*tag);
        }
        self.cleanup_pending_package_dirs();
        exited
    }

    /// The `processes` control module's body.
    fn to_json(&mut self) -> serde_json::Value {
        let guests: Vec<serde_json::Value> = self
            .guests
            .iter_mut()
            .map(|(tag, guest)| {
                serde_json::json!({
                    "tag": tag,
                    "package": guest.spec.package,
                    "process_name": guest.spec.process_name,
                    "isolated": guest.spec.isolated,
                    "pid": guest.pid,
                    "uid": guest.spec.uid,
                    "kind": match guest.spec.kind {
                        SpawnKind::Activity => "activity",
                        SpawnKind::Service => "service",
                    },
                    "activity": guest.spec.activity,
                    "service": guest.spec.service,
                    "alive": matches!(guest.child.try_wait(), Ok(None)),
                })
            })
            .collect();
        serde_json::json!({
            "processes": guests,
            "requests": self.records,
            "uninstalled": self.uninstalled,
            "failures": self.failures,
            // MPROC5c: what the idle kill took, and the rule it applied.
            "killed": self.kills,
        })
    }

    /// Kill every secondary process (session end). The scope kill is what makes
    /// this bounded: the guest's whole group goes, never one pid.
    fn shutdown(&mut self) {
        for (tag, mut guest) in std::mem::take(&mut self.guests) {
            guest.cgroup.kill();
            let _ = guest.child.kill();
            let _ = guest.child.wait();
            drop(guest.control.take());
            eprintln!("raydo-art: launch: secondary process tag={tag} stopped (session end)");
        }
    }
}

/// The `ProviderInfoList` a bind request carries for one package (K3c), from
/// that package's own parsed manifest.
fn provider_spec_of(state: &raydo_services::pms::PmsState, process_name: &str) -> String {
    let mut seen: Vec<(&str, Vec<&str>, i32)> = Vec::new();
    for p in state.providers() {
        if p.process_name != process_name {
            continue;
        }
        match seen.iter_mut().find(|(class, _, _)| *class == p.name) {
            Some((_, authorities, _)) => authorities.push(&p.authority),
            None => seen.push((&p.name, vec![&p.authority], p.init_order)),
        }
    }
    // Descending `android:initOrder`, preserving manifest order on ties.
    seen.sort_by(|a, b| b.2.cmp(&a.2));
    seen.iter()
        .map(|(class, authorities, init_order)| {
            let declared = state.providers().iter().find(|p| p.name == *class);
            let read = declared.map_or("", |p| p.read_permission.as_str());
            let exported = declared.is_some_and(|p| p.exported);
            let grant_uri = declared.is_some_and(|p| p.grant_uri_permissions);
            let meta = declared.map_or_else(String::new, |p| meta_spec(&p.meta_data));
            format!(
                "{class}|{}|{read}|{}|{}|{meta}|{init_order}",
                authorities.join(";"),
                u8::from(exported),
                u8::from(grant_uri)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The per-session half of [`launch`].///
/// `prebuilt` is `Some` only in a child of the ZM2 host template: the child
/// installs its own APK into its private CoW copy of that empty service graph.
/// Removes a plain launch's temporary keystore vault when the launch returns,
/// including paths that retain the run tree for a guest crash.
struct KeystoreVaultGuard {
    path: Option<PathBuf>,
}

impl Drop for KeystoreVaultGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = crate::session_data::remove_tree(&path);
        }
    }
}

pub(crate) fn launch_session(
    root: &ArtRoot,
    opts: &LaunchOpts,
    prebuilt: Option<PrebuiltHost>,
    shims: &SessionShims,
) -> Result<LaunchResult> {
    // Z4 (research seam, off by default): `RAYDO_ZYGOTE_SESSION=<dir>` makes this
    // launcher a *foreign-guest* session of a shared zygote. Unset => production.
    let theme: &'static str = match opts.theme.trim().to_ascii_lowercase().as_str() {
        "light" => "light",
        "dark" => "dark",
        other => {
            return Err(Error::Layout(format!(
                "theme must be \"light\" or \"dark\" (got {other:?})"
            )))
        }
    };
    let night_mode = if theme == "dark" {
        raydo_services::declared::MODE_NIGHT_YES
    } else {
        raydo_services::declared::MODE_NIGHT_NO
    };
    let ui_mode = raydo_services::declared::ui_mode_for_night_mode(night_mode);
    let session_dir: Option<PathBuf> = std::env::var_os("RAYDO_ZYGOTE_SESSION").map(PathBuf::from);
    let zygote_app: Option<PathBuf> = std::env::var_os("RAYDO_ZYGOTE_APP").map(PathBuf::from);
    // ZPROD3b: the demand-probe channel of a zygote child. The keeper's stdin
    // is `/dev/null` (`PersistentZygote::start`), so a `PROBE` wake written to
    // this launcher's stub stdin could never reach the forked app: measured as
    // `capture: strict settle timed out (probe-floor)` right after a tap (the
    // last event-driven sample stayed the newest, `tree_age_ms` ~1.6 s). The
    // guest reads `PROBE` from fd 0, so the session publishes
    // `<session>/probe.fifo` here — before `<session>/argv`, i.e. before the
    // host can send `spawn <tag>` — and `ZygoteApp.z4ForkOne` opens it and
    // `System.setIn`s it before its namespace/fork chain. Opened read-write
    // like the keeper's `cmd` FIFO: neither side blocks on open and the child
    // never sees a spurious EOF when this launcher restarts.
    let probe_fifo = match &session_dir {
        Some(dir) => Some(open_guest_probe_fifo(dir)?),
        None => None,
    };
    // Private per-run data root (S4): app data, out staging and the importer
    // socket are this run's; everything else under /data is read-only.
    let run = match &session_dir {
        Some(d) => root.run_dir_at(&d.join("run"), "launch")?,
        None => root.new_run_dir("launch")?,
    };
    let app_data_from_env = match std::env::var_os(ENV_APP_DATA_DIR).map(PathBuf::from) {
        Some(path) if !path.as_os_str().is_empty() => Some(path),
        _ => None,
    };
    let app_data = match &app_data_from_env {
        Some(path) => {
            crate::session_data::validate_owned_private_root(path)?;
            path.clone()
        }
        None => {
            let path = run.dir("app-data");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
            crate::session_data::validate_owned_private_root(&path)?;
            path
        }
    };
    let staging = run.dir("out").join("launch");
    let out = opts.out.clone().unwrap_or_else(|| staging.clone());
    clear_stale_gms_probed(&out)?;
    // ADR-0029: the attached module set decides what this session installs and
    // which host endpoints it owns, so the specs are parsed **before** anything
    // is staged or bound. `opts.services` is the launch's `services:` block; a
    // frozen host template passes the same set in `RAYDO_ART_SERVICES`.
    let mut module_specs: Vec<raydo_services::module::ModuleSpec> =
        raydo_services::module::ModuleSpec::parse_list(&serde_json::Value::Array(
            opts.services.clone(),
        ))
        .map_err(|error| Error::Layout(format!("services: {error}")))?;
    if module_specs.is_empty() {
        if let Ok(raw) = std::env::var("RAYDO_ART_SERVICES") {
            let value: serde_json::Value = serde_json::from_str(&raw).map_err(|error| {
                Error::Layout(format!("RAYDO_ART_SERVICES is not JSON: {error}"))
            })?;
            module_specs = raydo_services::module::ModuleSpec::parse_list(&value)
                .map_err(|error| Error::Layout(format!("RAYDO_ART_SERVICES: {error}")))?;
        }
    }
    let inherited_keystore = std::env::var(raydo_services::modules::keystore::KEYSTORE_ENV).ok();
    reconcile_inherited_keystore_module(&mut module_specs, inherited_keystore.as_deref());
    let source_apk = raydo_services::apk_facts::open_shared(&opts.apk)
        .map_err(|e| Error::Layout(format!("app APK: open {}: {e}", opts.apk.display())))?;
    let source_manifest = source_apk
        .manifest()
        .map_err(|e| Error::Layout(format!("app APK: manifest {}: {e}", opts.apk.display())))?;
    validate_manifest_names(&source_manifest)?;
    let abi_policy = raydo_apk::AbiPolicy::detect(&root.sysroot);
    let mut opened_splits: Vec<(PathBuf, Arc<raydo_apk::Apk>, raydo_apk::Manifest)> =
        Vec::with_capacity(opts.split_apks.len());
    for split_path in &opts.split_apks {
        let split_apk = raydo_services::apk_facts::open_shared(split_path)
            .map_err(|e| Error::Layout(format!("split APK: open {}: {e}", split_path.display())))?;
        let split_manifest = split_apk.manifest().map_err(|e| {
            Error::Layout(format!(
                "split APK: manifest {}: {e}",
                split_path.display()
            ))
        })?;
        validate_manifest_names(&split_manifest)?;
        opened_splits.push((split_path.clone(), split_apk, split_manifest));
    }
    let needs_split_validation = !opened_splits.is_empty()
        || source_manifest.is_split_required
        || !source_manifest.required_split_types.is_empty()
        || source_manifest.split.is_some();
    if needs_split_validation {
        let mut items: Vec<(PathBuf, &raydo_apk::Apk, raydo_apk::Manifest)> =
            Vec::with_capacity(1 + opened_splits.len());
        items.push((opts.apk.clone(), source_apk.as_ref(), source_manifest.clone()));
        for (p, a, m) in &opened_splits {
            items.push((p.clone(), a.as_ref(), m.clone()));
        }
        match raydo_apk::splits::validate_opened_apks_with_policy(&items, &abi_policy) {
            Ok(resolved) => {
                let order: Vec<PathBuf> = resolved.apks.splits;
                opened_splits.sort_by_key(|(p, _, _)| {
                    order.iter().position(|o| o == p).unwrap_or(usize::MAX)
                });
            }
            Err(err) => {
                let code = err.code();
                let message = err.message().to_string();
                let result = split_refusal_result(opts, &source_manifest.package, code, &message);
                write_session_exit(&out, &result, None, None, None, None);
                if std::env::var_os("RAYDOLAUNCH_INTERACTIVE").is_some() {
                    protocol_write(&serde_json::json!({
                        "ok": false,
                        "cmd": "ready",
                        "code": code,
                        "retryable": false,
                        "error": message,
                        "package": source_manifest.package,
                    }));
                }
                return Ok(result);
            }
        }
    }
    raydo_services::modules::auto_attach::auto_attach_specs(&source_apk, &mut module_specs);
    if opts.instrumentation.is_some() {
        raydo_services::modules::auto_attach::auto_attach_instrumentation_launcher(&mut module_specs);
    }
    if !raydo_services::network::spike_override() {
        module_specs.extend(auto_network_spec(&source_manifest.uses_permissions, &module_specs, || {
            network_unavailable_reason(session_dir.is_some() || zygote_app.is_some())
        }));
    }
    // K2A/K4: `security.keystore:real` (and the omitted default's first-use
    // hook) gets a Session-private host vault outside every guest bind mount.
    // A Session-managed app-data path owns its vault through `SessionData`; a
    // plain run keeps the vault as a sibling of the run tree (never inside
    // crash retention) and removes it on every launch return. The path is
    // computed without creating anything: omitted default creates zero vault
    // work until the first real transaction. Explicit `off` gets no path and
    // no host `raydo.keystore` node. The launcher always overwrites any
    // requested path in explicit specs.
    let keystore_vault = if !raydo_services::modules::keystore::explicit_off(&module_specs) {
        let base = app_data_from_env
            .as_deref()
            .unwrap_or_else(|| run.path());
        let vault = crate::session_data::keystore_vault_root_for(base);
        raydo_services::modules::keystore::inject_vault_dir(&mut module_specs, &vault)
            .map_err(|error| Error::Layout(format!("services: {error}")))?;
        Some(vault)
    } else {
        None
    };
    let _keystore_vault_guard = KeystoreVaultGuard {
        path: if app_data_from_env.is_none() {
            keystore_vault.clone()
        } else {
            None
        },
    };
    // WV8: the `webview` module owns the session's WebView socket and the
    // provider package. With it `off` (the default) neither exists, which is
    // Android's own "no WebView provider" path: no `com.android.webview` in the
    // package table, `hasSystemFeature("android.software.webview")` false, no
    // socket a `WebView` could connect to. With it `real` the launcher stages
    // the provider APK (below) and binds this session's gate socket; the shared
    // broker still starts only on the guest's first connect.
    let webview_real = raydo_services::modules::webview::broker_requested(&module_specs);
    let media_playback_real = module_specs.iter().any(|s| {
        s.id == raydo_services::modules::media_playback::MODULE_ID
            && s.profile == raydo_services::module::Profile::Real
    });
    // WV4: this session's WebView socket directory (`wv/`, mounted at
    // `/run/raydo` by the sandbox). Resolved and length-checked before the guest
    // exists: a `sun_path` overflow must read as a launch error naming the
    // session directory, not as an unattributable `connect()` failure in the
    // WebView.
    let webview_socket_dir = crate::webview_socket::host_dir(run.path())?;
    crate::webview_socket::check_sun_path(&webview_socket_dir)?;
    // WV5b: serve this session's socket **lazily**. `start_gate` binds
    // `<dir>/webview.sock` and starts one sleeping accept thread; the shared
    // broker (and Chromium itself) exists only after the guest connects, which
    // the provider does when it creates a WebView. A session without a WebView
    // pays a socket node and a thread — measured, not assumed
    // (`results/handoff/WV5b/REPORT.md` §3). WV8: and a session without the
    // module pays nothing at all: the gate is the module's.
    let webview_network = webview_real.then(|| webview_network_policy(&module_specs));
    let webview_gate = if webview_real {
        let gate = crate::webview_socket::start_gate(
            &webview_socket_dir,
            run.path(),
            Some(out.join("unsupported.jsonl")),
        )?;
        if let (Some(gate), Some(policy)) = (&gate, &webview_network) {
            gate.set_pending_network(Some(policy.clone()));
        }
        gate
    } else {
        None
    };
    let webview_broker_socket =
        webview_real.then(|| crate::webview_socket::broker_socket(&webview_socket_dir));
    crate::stage("run-dir");

    // H17: the APK is an input every guest maps (ART mmaps the dex/resources), so
    // it is staged into this session's private run root and bound over its guest
    // path. Writing the shared `<data>/app/<name>` on every launch truncated the
    // bytes other sessions' guests held mapped (SIGBUS) and let a same-named APK
    // from one session reach another.
    let apk_name = opts
        .apk
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_else(|| "app.apk".to_string());
    let apk = run.dir("app").join(&apk_name);
    crate::app::stage_apk(&opts.apk, &apk)?;
    crate::app::ensure_apk_mountpoint(&root.data, &apk_name)?;
    // The same file as the guest sees it (H17 binds the per-run copy
    // read-only at `/data/app/<name>`).
    let guest_apk = format!("/data/app/{apk_name}");
    let package = source_manifest.package.clone();
    let mut used_guest_apk_names: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    used_guest_apk_names.insert(apk_name.clone());
    let mut staged_splits: Vec<(PathBuf, String)> = Vec::with_capacity(opened_splits.len());
    for (idx, (split_path, _, split_manifest)) in opened_splits.iter().enumerate() {
        let split_guest_name = unique_guest_apk_name(
            split_path,
            split_manifest.split.as_deref(),
            idx,
            &mut used_guest_apk_names,
        );
        let staged_split = run.dir("app").join(&split_guest_name);
        crate::app::stage_apk(split_path, &staged_split)?;
        crate::app::ensure_apk_mountpoint(&root.data, &split_guest_name)?;
        staged_splits.push((staged_split, format!("/data/app/{split_guest_name}")));
    }
    crate::stage("apk-stage");
    if let Some(missing) = raydo_services::module::missing_system_apk(&module_specs) {
        let result = system_apk_missing_result(opts, &package, &missing);
        let message = result.notes.last().cloned().unwrap_or_else(|| {
            "a real module's system APK is missing from the host".to_string()
        });
        write_session_exit(&out, &result, None, None, None, None);
        if std::env::var_os("RAYDOLAUNCH_INTERACTIVE").is_some() {
            protocol_write(&serde_json::json!({
                "ok": false,
                "cmd": "ready",
                "code": "SYSTEM_APK_MISSING",
                "retryable": false,
                "error": message,
                "module": missing.module,
                "package": missing.app,
                "missing_apk": missing.path.display().to_string(),
                "staging": missing.staging,
            }));
        }
        return Ok(result);
    }
    if zygote_network_refusal(
        session_dir.is_some() || zygote_app.is_some(),
        network_real_requested(&module_specs),
    ) {
        let result = unsupported_configuration_result(opts, &package);
        write_session_exit(&out, &result, None, None, None, None);
        if std::env::var_os("RAYDOLAUNCH_INTERACTIVE").is_some() {
            protocol_write(&serde_json::json!({
                "ok": false,
                "cmd": "ready",
                "code": "UNSUPPORTED_CONFIGURATION",
                "retryable": false,
                "error": ZYGOTE_NETWORK_REFUSAL_MESSAGE,
                "network": "real",
                "zygote": true,
            }));
        }
        return Ok(result);
    }

    // MPROC1: extra APKs (`--extra-apk`, repeatable) are installed into this
    // session beside the launched one. Each gets the same treatment the primary
    // gets: a private staged copy in this run's tree (H17: never the shared
    // `/data/app` entry), a bind over its guest path, the native-library
    // install and a structured ABI gate. The package manager and the activity
    // manager learn about them below, before any guest exists.
    let mut extras: Vec<ExtraApk> = Vec::new();
    // WV8: a module's `real` profile may install a system app the session cannot
    // work without (the `webview` provider package). The manifest names it
    // (`system_apps`) and `module::system_apks` resolves the host file, so a
    // scenario needs `services: [{id: webview, profile: real}]` and not a second
    // `extra_apks:` line that could drift from the attached set.
    let extra_splits_map: std::collections::BTreeMap<String, Vec<PathBuf>> =
        match std::env::var("RAYDO_EXTRA_PACKAGE_SPLITS") {
            Ok(raw) if !raw.trim().is_empty() => serde_json::from_str(&raw).map_err(|e| {
                Error::Layout(format!("RAYDO_EXTRA_PACKAGE_SPLITS is not valid JSON: {e}"))
            })?,
            _ => std::collections::BTreeMap::new(),
        };
    let app_stage = run.dir("app-stage");
    let app_installed = run.dir("app-installed");
    fs::create_dir_all(&app_stage)?;
    fs::create_dir_all(&app_installed)?;
    let _ = fs::create_dir_all(root.data.join("app-stage"));
    let _ = fs::create_dir_all(root.data.join("app-installed"));
    let installer_requested = source_manifest.uses_permissions.iter().any(|permission| {
        matches!(
            permission.name.as_str(),
            "android.permission.INSTALL_PACKAGES"
                | "android.permission.REQUEST_INSTALL_PACKAGES"
                | "android.permission.DELETE_PACKAGES"
                | "android.permission.REQUEST_DELETE_PACKAGES"
        )
    });
    let mut extra_apk_paths: Vec<PathBuf> = opts
        .extra_apks
        .iter()
        .cloned()
        .chain(raydo_services::module::system_apks(&module_specs))
        .collect();
    let fetch_installer =
        installer_requested || std::env::var_os("RAYDO_PACKAGE_INSTALLER_APK").is_some();
    let stock_installer_apk = fetch_installer
        .then(|| find_stock_package_installer_apk(root))
        .flatten();
    let mut stock_installer_package: Option<String> = None;
    if let Some(ref installer_apk) = stock_installer_apk {
        if let Ok(installer_pkg) = crate::app::apk_package(installer_apk) {
            if installer_pkg == package {
                stock_installer_package = Some(installer_pkg);
            } else if extra_apk_paths.iter().any(|p| {
                crate::app::apk_package(p)
                    .ok()
                    .is_some_and(|existing| existing == installer_pkg)
            }) {
                stock_installer_package = Some(installer_pkg);
            } else if installer_requested {
                extra_apk_paths.push(installer_apk.clone());
                stock_installer_package = Some(installer_pkg);
            }
        }
    }
    for extra in &extra_apk_paths {
        let name = extra
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .filter(|n| !n.is_empty())
            .ok_or_else(|| {
                Error::Layout(format!(
                    "extra APK {}: the path has no file name",
                    extra.display()
                ))
            })?;
        if used_guest_apk_names.contains(&name) {
            return Err(Error::Layout(format!(
                "extra APK {}: another APK is already staged as {name}",
                extra.display()
            )));
        }
        let extra_package = crate::app::apk_package(extra)?;
        raydo_apk::validate_package_name(&extra_package).map_err(|e| {
            Error::Layout(format!(
                "extra APK {}: Invalid manifest package: {e}",
                extra.display()
            ))
        })?;
        if extra_package == package {
            return Err(Error::Layout(format!(
                "extra APK {}: package {extra_package} is the launched package",
                extra.display()
            )));
        }
        if extras.iter().any(|e| e.package == extra_package) {
            return Err(Error::Layout(format!(
                "extra APK {}: package {extra_package} is already installed by another APK in this session",
                extra.display()
            )));
        }
        used_guest_apk_names.insert(name.clone());
        let staged = run.dir("app").join(&name);
        crate::app::stage_apk(extra, &staged)?;
        crate::app::ensure_apk_mountpoint(&root.data, &name)?;
        let mut extra_staged_splits = Vec::new();
        if let Some(split_list) = extra_splits_map.get(&extra.display().to_string()) {
            for (idx, sp) in split_list.iter().enumerate() {
                let split_apk = raydo_apk::Apk::open(sp).map_err(|e| {
                    Error::Layout(format!("extra split APK {}: open: {e}", sp.display()))
                })?;
                let split_manifest = split_apk.manifest().map_err(|e| {
                    Error::Layout(format!("extra split APK {}: manifest: {e}", sp.display()))
                })?;
                validate_manifest_names(&split_manifest)?;
                let sname = unique_guest_apk_name(sp, None, idx, &mut used_guest_apk_names);
                let staged_sp = run.dir("app").join(&sname);
                crate::app::stage_apk(sp, &staged_sp)?;
                crate::app::ensure_apk_mountpoint(&root.data, &sname)?;
                extra_staged_splits.push((staged_sp, format!("/data/app/{sname}")));
            }
        }
        let lib_root = run.dir("app-lib-extra").join(&extra_package);
        fs::create_dir_all(&lib_root)?;
        extras.push(ExtraApk {
            staged,
            guest_path: format!("/data/app/{name}"),
            layout: raydo_services::native_libs::NativeLibLayout::extra_no_native(&extra_package),
            lib_root,
            package: extra_package,
            uid: None,
            splits: extra_staged_splits,
        });
    }
    crate::stage("extra-apk-stage");

    // W17: installd's native-library step. Stock Android extracts the APK's
    // `lib/<abi>/*.so` into `ApplicationInfo.nativeLibraryDir` at install time
    // and `LoadedApk` puts that directory on the class loader's native search
    // path. Raydo stages the APK read-only and never ran that step, so
    // `dlopen` saw `library "libhellojni.so" not found`. Extract into this
    // run's own tree (bound read-only at `/data/app-lib`).
    let native_lib_root = run.dir("app-lib");
    // PERF-REL3c: the launch opens its source APK once. The native-library install,
    // the package state (`installed`) and the manifest facts (budget, launcher,
    // labels, config changes) all read that one open. The facts are cached
    // (`prime_from`). The open stays alive until the peer setup below has given
    // the same bytes to the package and activity managers, then it is dropped.
    let (native_libs, installed, primary_layout) = {
        let split_refs: Vec<(PathBuf, &raydo_apk::Apk)> = opened_splits
            .iter()
            .map(|(p, a, _)| (p.clone(), a.as_ref()))
            .collect();
        let native_libs = raydo_services::native_libs::install_package_with_policy(
            &source_apk,
            &opts.apk,
            &split_refs,
            &native_lib_root,
            &abi_policy,
        )
        .map_err(|e| Error::Layout(format!("native libs: {e}")))?;
        let layout = match &native_libs {
            raydo_services::native_libs::NativeLibInstall::Installed { abi, .. } => {
                raydo_services::native_libs::NativeLibLayout::primary(abi)
            }
            _ => raydo_services::native_libs::NativeLibLayout::primary_x86_64(),
        };
        raydo_services::apk_facts::prime_from(&opts.apk, &source_apk);
        let installed = if staged_splits.is_empty() {
            Some(
                raydo_services::pms::PmsState::from_opened_with_uid_policy(
                    &opts.apk,
                    &source_apk,
                    raydo_services::pms::FIXTURE_UID,
                    &abi_policy,
                )
                .map_err(|error| Error::Layout(error.to_string()))?,
            )
        } else {
            let pairs: Vec<(PathBuf, String)> = opened_splits
                .iter()
                .zip(staged_splits.iter())
                .map(|((orig, _, _), (_, guest))| (orig.clone(), guest.clone()))
                .collect();
            Some(
                raydo_services::pms::PmsState::from_apks_with_policy(
                    &opts.apk,
                    &pairs,
                    &abi_policy,
                )
                .map_err(|error| Error::Layout(error.to_string()))?,
            )
        };
        let mut installed = installed;
        if let Some(state) = installed.as_mut() {
            state.primary_mut().set_guest_native_layout(&layout);
        }
        (native_libs, installed, layout)
    };
    let primary_translated = primary_layout.abi == raydo_apk::ARM64_ABI;
    match &native_libs {
        raydo_services::native_libs::NativeLibInstall::Installed { libs, .. } => {
            eprintln!(
                "raydo-art: launch: native libs installed={} abi={} dir={} guest={}",
                libs.len(),
                primary_layout.abi,
                native_lib_root.display(),
                primary_layout.native_dir
            );
        }
        raydo_services::native_libs::NativeLibInstall::UnsupportedAbi {
            available,
            sample,
            message,
        } => {
            // ABIGATE/W59-A: AOSP's `PackageManager` refuses a package whose
            // native code has no directory for a device ABI
            // (`INSTALL_FAILED_NO_MATCHING_ABIS`), and so must this launcher.
            // The pre-fix path logged this and started the guest anyway, so the
            // caller saw `GUEST_EXITED` (the app's own
            // `UnsatisfiedLinkError` / a boot failure) instead of the
            // documented `UNSUPPORTED_ABI`. The gate is package-level, decided
            // before the image, the props, logd or any guest process exists.
            eprintln!("raydo-art: launch: UNSUPPORTED_ABI available={available:?}: {message}");
            let result = abi_gate_result(opts, &package, available, sample, &abi_policy);
            write_session_exit(&out, &result, None, None, None, None);
            // An interactive caller waits for a *ready line*: refusing without
            // one would look like a dead session (`INTERNAL`) to it, and the
            // code it reads is the whole point of the gate.
            if std::env::var_os("RAYDOLAUNCH_INTERACTIVE").is_some() {
                protocol_write(&serde_json::json!({
                    "ok": false,
                    "cmd": "ready",
                    "code": "UNSUPPORTED_ABI",
                    "retryable": false,
                    "error": message,
                    "apk_abis": available,
                    "host_abi": raydo_services::native_libs::HOST_ABI,
                    "supported_abis": abi_policy.supported_abis(),
                    "arm64_missing": abi_policy.arm64_missing_component(),
                    "libs_sample": sample,
                }));
            }
            return Ok(result);
        }
        raydo_services::native_libs::NativeLibInstall::None => {}
    }
    crate::stage("native-libs");
    // MPROC1: the same installd step and ABI gate for every extra APK. The
    // libraries land in a per-package tree (`/data/app-lib-extra/<package>`)
    // so two packages that ship a library of the same name can never shadow
    // each other, and the package's own `nativeLibraryDir` names it below.
    for extra in &mut extras {
        let extra_split_paths: Vec<PathBuf> = extra.splits.iter().map(|(p, _)| p.clone()).collect();
        let install = raydo_services::native_libs::install_package_paths_with_policy(
            &extra.staged,
            &extra_split_paths,
            &extra.lib_root,
            &abi_policy,
        )
        .map_err(|e| Error::Layout(format!("native libs for {}: {e}", extra.package)))?;
        extra.layout = match &install {
            raydo_services::native_libs::NativeLibInstall::Installed { abi, .. } => {
                raydo_services::native_libs::NativeLibLayout::extra(&extra.package, abi)
            }
            _ => raydo_services::native_libs::NativeLibLayout::extra_no_native(&extra.package),
        };
        match install {
            raydo_services::native_libs::NativeLibInstall::Installed { libs, .. } => {
                eprintln!(
                    "raydo-art: launch: extra {} native libs installed={} abi={} guest={}",
                    extra.package,
                    libs.len(),
                    extra.layout.abi,
                    extra.layout.native_dir
                );
            }
            raydo_services::native_libs::NativeLibInstall::UnsupportedAbi {
                available,
                sample,
                message,
            } => {
                // AOSP refuses the *package* (`INSTALL_FAILED_NO_MATCHING_ABIS`);
                // a session cannot install this one, so the launch is refused
                // before any guest exists, naming the extra APK's inventory.
                eprintln!(
                    "raydo-art: launch: UNSUPPORTED_ABI ({}): {message}",
                    extra.package
                );
                let result = abi_gate_result(opts, &extra.package, &available, &sample, &abi_policy);
                write_session_exit(&out, &result, None, None, None, None);
                if std::env::var_os("RAYDOLAUNCH_INTERACTIVE").is_some() {
                    protocol_write(&serde_json::json!({
                        "ok": false,
                        "cmd": "ready",
                        "code": "UNSUPPORTED_ABI",
                        "retryable": false,
                        "error": message,
                        "extra_apk": extra.package,
                        "apk_abis": available,
                        "host_abi": raydo_services::native_libs::HOST_ABI,
                        "supported_abis": abi_policy.supported_abis(),
                        "arm64_missing": abi_policy.arm64_missing_component(),
                        "libs_sample": sample,
                    }));
                }
                return Ok(result);
            }
            raydo_services::native_libs::NativeLibInstall::None => {}
        }
    }
    crate::stage("extra-native-libs");
    // The declared `<application android:name>` class and `android:theme`.
    // Without the class the real `LoadedApk.makeApplication` instantiates
    // `android.app.Application` instead of the APK's own (W15: RN's
    // `SoLoader.init()` lives there, and the guest ran the base class, so the
    // first React class hit `SoLoader.init() not yet called`). The theme is
    // what `PackageParser` resolves into the activity's `ActivityInfo.theme`;
    // without it an AppCompat activity aborts with "You need to use a
    // Theme.AppCompat theme" (W17: rn-hello's next wall after SoLoader).
    // `installed` was read from the launch's one open (above).
    let application_class = installed
        .as_ref()
        .map(|state| state.app().class_name.clone())
        .filter(|name| !name.is_empty());
    let application_theme = installed.as_ref().map_or(0, |state| state.app().theme);
    let target_sdk = installed
        .as_ref()
        .map_or(34, |state| state.app().target_sdk);
    let network_security_config_res = installed
        .as_ref()
        .map_or(0, |state| state.app().network_security_config_res);

    // W24: the image's **static RROs** for `framework-res`, applied through the
    // same stock path `render-app`/the session already use (P2c/W18 #2). The
    // device's `AssetManager.createSystemAssetsInZygoteLocked` loads every
    // immutable overlay idmap under `/system/framework/framework-res.apk`; the
    // base image's `framework-res.apk` alone says
    // `config_buttonTextAllCaps=true`, while the product RRO
    // (`PixelConfigOverlayCommon`) says `false`. Without this the live guest
    // renders `INCREMENT` where the phone renders `Increment`. The idmaps are
    // generated once by the image's own `/system/bin/idmap2` and land in
    // `<data>/overlay`, which a run already sees read-only at `/data/overlay`.
    let mut overlay_diags = Vec::new();
    let overlays = crate::app::provision_overlays(root, &mut overlay_diags)?;
    crate::stage("overlays");
    for d in &overlay_diags {
        eprintln!("raydo-art: launch: {d}");
    }

    fs::create_dir_all(&staging)?;
    for stale in [
        "launch.json",
        "application-created.marker",
        "activity-resumed.marker",
        "activity-not-resumed.marker",
        "unsupported.jsonl",
    ] {
        let _ = fs::remove_file(staging.join(stale));
    }
    let package_dir = crate::session_data::create_dir_nofollow(&app_data, &package)?;
    let _ = crate::session_data::create_device_protected_dir(&app_data, &package)?;
    if primary_translated {
        fs::create_dir_all(package_dir.join("code_cache"))?;
    }
    // METRO5: `RAYDO_RN_DEBUG_HTTP_HOST=localhost:<port>` points a debug React
    // Native app at its dev server through RN's own `debug_http_host`
    // preference, before the guest's `Application.onCreate` reads it. Unset is
    // the default and costs nothing.
    // Set, it is an explicit request: a refused value or failed write fails
    // the launch instead of booting an app that dials the wrong host.
    if let Some(line) = crate::rn_prefs::apply_from_env(&package_dir, &package)? {
        eprintln!("raydo-art: launch: {line}");
    }
    // MPROC1: every extra package gets the same private data root the launched
    // package gets, so its own `dataDir` exists before it runs.
    for extra in &extras {
        let extra_dir = crate::session_data::create_dir_nofollow(&app_data, &extra.package)?;
        let _ = crate::session_data::create_device_protected_dir(&app_data, &extra.package)?;
        if extra.layout.abi == raydo_apk::ARM64_ABI {
            fs::create_dir_all(extra_dir.join("code_cache"))?;
        }
    }
    fs::create_dir_all(&out)?;
    let _ = fs::remove_file(out.join("unsupported.jsonl"));
    let out_dir = open_out_dir_nofollow(&out)?;
    // W43: a full scratch disk is a host condition and a structured, retryable
    // refusal *before* any guest starts (the 2026-11-12 03:23Z ENOSPC window
    // produced `exit status: 1` guests, `INTERNAL: cannot write the C1 capture`
    // and a caller-side panic instead).
    {
        let free = disk_free_bytes(&out);
        let min = env_u64("RAYDO_ART_MIN_DISK_MB", 512) * 1024 * 1024;
        if disk_full_for_run(free, min) {
            let free = free.unwrap_or(0);
            let result = disk_full_result(opts, &package, free, min);
            write_session_exit(&out, &result, None, None, None, None);
            // An interactive caller waits for a *ready line*: refusing without
            // one would look like a dead session (`INTERNAL`) to it. Name the
            // host condition on the protocol instead.
            if std::env::var_os("RAYDOLAUNCH_INTERACTIVE").is_some() {
                protocol_write(&serde_json::json!({
                    "ok": false, "cmd": "ready", "code": "HOST_DISK_FULL",
                    "retryable": true,
                    "error": format!(
                        "the scratch filesystem has {free} bytes free, below RAYDO_ART_MIN_DISK_MB={} MiB",
                        min / 1024 / 1024
                    ),
                }));
            }
            return Ok(result);
        }
    }
    if webview_gate.is_some() {
        if let Err(error) = raydo_webview::EngineCache::default_cache().ensure() {
            let message = error.to_string();
            let result = webview_engine_unavailable_result(opts, &package, &message);
            write_session_exit(&out, &result, None, None, None, None);
            if std::env::var_os("RAYDOLAUNCH_INTERACTIVE").is_some() {
                protocol_write(&serde_json::json!({
                    "ok": false,
                    "cmd": "ready",
                    "code": "WEBVIEW_ENGINE_UNAVAILABLE",
                    "retryable": true,
                    "error": message,
                }));
            }
            return Ok(result);
        }
    }
    install_session_panic_hook(&out);

    crate::Props::for_launch_with_policy(&abi_policy)?.write(&root.data.join(crate::props::PROPS_FILE))?;
    // W-JDWP: opt-in only. A host caller sets RAYDO_JDWP_CONTROL to the JDWP
    // control socket; only a debuggable package may enable the stock ART
    // adbconnection provider. Without the variable, no JDWP flag, thread or
    // socket is created.
    const FLAG_DEBUGGABLE: i32 = 1 << 1;
    let package_debuggable = installed
        .as_ref()
        .is_some_and(|state| (state.app().flags & FLAG_DEBUGGABLE) != 0);
    let jdwp_control = std::env::var("RAYDO_JDWP_CONTROL")
        .ok()
        .filter(|path| !path.is_empty());
    let jdwp_enabled = match &jdwp_control {
        Some(path) if package_debuggable => {
            eprintln!("raydo-art: launch: JDWP enabled (adbconnection, control socket {path})");
            true
        }
        Some(path) => {
            eprintln!(
                "raydo-art: launch: JDWP refused: package {package} is not debuggable \
                 (control socket {path} ignored)"
            );
            false
        }
        None => false,
    };
    // `media.playback`: an empty read-only directory of this run. The codec
    // bridge is staged into it when the module attaches as `real` (at launch or
    // on first use), and the guest loads it from there; no other launch work.
    let media_bridge = if session_dir.is_some() || zygote_app.is_some() {
        if media_playback_real {
            return Err(Error::Layout(
                "media.playback:real needs the exec launch path: the zygote seams \
                 (RAYDO_ZYGOTE_SESSION, RAYDO_ZYGOTE_APP) do not carry the codec bridge"
                    .into(),
            ));
        }
        None
    } else {
        let dir = run.path().join("media-bridge");
        fs::create_dir_all(&dir)?;
        if media_playback_real {
            crate::app::build_media_shim(root, &dir)?;
        }
        Some(dir)
    };
    let session_props = if jdwp_enabled {
        let mut props = crate::Props::for_launch_with_policy(&abi_policy)?;
        props.set("init.svc.adbd", "running");
        let props_path = run.path().join(crate::props::PROPS_FILE);
        props.write(&props_path)?;
        Some(props_path)
    } else {
        None
    };
    // W43: sockets live in a short runtime dir, never under the caller's data
    // path (a long `--data`/task name must not turn into a bind() failure).
    let sockets = match &session_dir {
        Some(d) => ShortSocketDir::at(&d.join("sock"))?,
        None => ShortSocketDir::new().map_err(Error::Io)?,
    };
    // VIEW1c: the live-view stream socket lives in a **separate, host-only**
    // directory that is never bind-mounted into the guest (`sockets` itself is
    // mounted at `/dev/socket`, so a `view.sock` there would be reachable from
    // the APK under test). Both are 0700 and owned by this uid.
    let view_dir = ShortSocketDir::new_named("view").map_err(Error::Io)?;
    let live_logcat = (out.file_name().and_then(|n| n.to_str()) == Some("art-frames"))
        .then(|| out.parent().map(|p| p.join("logs").join("logcat.txt")))
        .flatten();
    let logd = Logd::start_with_logcat(&sockets.0, live_logcat.as_deref()).map_err(Error::Io)?;
    crate::stage("props-logd");

    // --- peer (in-process, real ServiceHost) -------------------------------
    // Direct launches use a host-only directory per process and mount only
    // that process's socket file at `/data/raydo-launch.sock`. A zygote session
    // keeps its primary listener in its own private sibling directory
    // (`<session>/peer`), never inside `sock/` which secondary processes
    // mount at `/dev/socket`.
    let direct_peer_sock_dir = if session_dir.is_some() {
        None
    } else {
        Some(ShortSocketDir::new_named("peer").map_err(Error::Io)?)
    };
    let session_peer_sock_dir = match &session_dir {
        Some(dir) => Some(
            ShortSocketDir::at(&dir.join("peer")).map_err(Error::Io)?,
        ),
        None => None,
    };
    let sock = match (&session_peer_sock_dir, &direct_peer_sock_dir) {
        (Some(dir), _) => dir.0.join("peer.sock"),
        (None, Some(dir)) => dir.0.join("peer-tag-0.sock"),
        (None, None) => return Err(Error::Layout("missing peer socket directory".into())),
    };
    let _ = fs::remove_file(&sock);
    let authorized_listeners =
        raydo_binder_peer::AuthorizedListeners::new().map_err(Error::Io)?;
    let listener = listen(&sock.to_string_lossy()).map_err(Error::Io)?;
    // A guest that dies before connecting (fail-closed guard, SIGSYS audit)
    // leaves a blocking `accept()` with no peer to finish it. Make the listener
    // pollable and give the accepted connection a receive timeout, so the peer
    // thread can always observe the guest's end; `launch` then joins it with a
    // deadline instead of waiting forever.
    unsafe {
        let flags = libc::fcntl(listener, libc::F_GETFL);
        if flags < 0 || libc::fcntl(listener, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            let e = std::io::Error::last_os_error();
            libc::close(listener);
            return Err(Error::Io(e));
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    let peer_stop = Arc::clone(&stop);
    // REL3I3: the peer sleeps in `poll(2)` until the guest speaks, a delivery is
    // due, or this wake fires. Producers that queue a `system -> app` delivery
    // outside a peer turn (the in-process IME hiding itself on a key) write to
    // it; so does `stop`, which the receive timeout used to notice after up to
    // a second. One pipe, no idle timer.
    let delivery_wake = Arc::new(raydo_services::DeliveryWake::new().map_err(Error::Io)?);
    let peer_wake_fd = delivery_wake.read_fd();
    let unsupported_log = out.join("unsupported.jsonl");
    let (tx, rx) = mpsc::channel::<PeerSummary>();
    // The peer sleeps in `poll(2)` until a guest frame or the earliest module
    // deadline; this pipe is how the launcher's stop reaches that sleep.
    let peer_wakeup = PeerWakeup::new().map_err(Error::Io)?;
    let control_wake_fd = peer_wakeup.read;
    let peer_log = unsupported_log.clone();
    let apk_for_peer = opts.apk.clone();
    // W10: the live session drives the same `InputHost` the window session
    // uses and captures C1's stored buffer, so the standard install hands both
    // back. Building the host here (instead of inside the peer thread) keeps
    // those handles in the launcher without a second install.
    // Reuse the reconciled `module_specs` parsed above (including any legacy
    // `RAYDO_ART_KEYSTORE` promotion) for attachment, reporting, and guest env.
    let mut session_modules = match prebuilt {
        Some((host, handles)) => {
            raydo_services::module::SessionModules::from_installed(host, handles)
        }
        None => raydo_services::module::SessionModules::new(),
    };
    session_modules.set_keystore_vault(keystore_vault.clone());
    if let Some(dir) = media_bridge.clone() {
        let root = root.clone();
        session_modules.set_media_bridge(Box::new(move || {
            crate::app::build_media_shim(&root, &dir)
                .map(|_| ())
                .map_err(|error| error.to_string())
        }));
    }
    session_modules
        .attach(&module_specs)
        .map_err(|error| Error::Layout(format!("services: {error}")))?;
    // WV8: publish the endpoints the launcher bound for the `webview` module.
    // The module's `status` control op answers from these instead of recomputing
    // a path the launcher already decided, so the two cannot name different
    // sockets.
    session_modules
        .host_mut()
        .set_webview_gate(raydo_services::host::WebviewGate {
            socket: webview_real
                .then(|| crate::webview_socket::host_socket_path(&webview_socket_dir)),
            broker_socket: webview_broker_socket.clone(),
        });
    // NET5: the resolver proxy is served *after* the modules attach, because the
    // `network` module is what decides whether this session has one (ADR-0030
    // item 4). `sockets.0` is what the sandbox binds at `/dev/socket` (below), so
    // it must be served here. With a session directory (ZPROD) this is exactly
    // `<plan>/<tag>/sock`, the directory the zygote child mounts; without one it
    // is this run's short socket dir. Serving any other directory leaves
    // `/dev/socket/dnsproxyd` invisible to the app and `getaddrinfo` answers
    // `EAI_NODATA` (measured).
    let _dns = crate::spike_net::serve_dnsproxyd_if_enabled(&sockets.0).map_err(Error::Io)?;
    // ADR-0029 item 4: the attached set is published on the ready line and in
    // every `raydo_services` reply, so the agent sees what the session actually
    // attached (never what it asked for).
    let session_module_rows = session_modules.verdict_modules();
    // ADR-0029 item 1: what those attached modules need this guest *process* to
    // install before any app code runs (collected before the host moves to the
    // peer thread, which owns the registry).
    let session_process_initializers = session_modules.process_initializers();
    let live_handles = {
        // ZM2 prototype C: a host-template child starts from the template's
        // empty (fully installed) service graph, which is CoW-shared until the
        // child writes it. The APK install below is per session either way.
        //
        // ADR-0029 item 4: the modules were attached above, before the guest
        // boots; the host and the registry now move to the peer thread, which
        // is the only thread that mutates the service table (live attach/detach
        // is a request to it, never a second mutation path).
        let handles = session_modules
            .take_session_handles()
            .expect("core publishes the session handles at attach");
        raydo_services::shared_storage::SharedStorage::bind(
            &handles.shared,
            &crate::session_data::storage_root_for(&app_data),
        );
        let (host, registry) = session_modules.into_parts();
        let mut host = host;
        // MPROC8: this session runs real app processes, so the host performs
        // AOSP's `ActiveServices` work for a guest `bindService` (create/bind in
        // the service's own process, answer the caller's `IServiceConnection`).
        // The in-process runtime keeps its own bind path, so the flag is a
        // property of what this session is, stated by the only component that
        // knows.
        host.set_host_side_services(true);
        // REL3I3: this session's delivery wake. The host hands it to the
        // producers it installs (the WMS's IME insets queue) and the peer's
        // idle wait polls the same pipe. A prebuilt (host-template) child
        // installed its graph before this process existed, so the state is
        // attached here as well; the receiver end is this process's, never the
        // template's.
        host.set_delivery_wake(Arc::clone(&delivery_wake));
        handles
            .wms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .attach_delivery_wake(Arc::clone(&delivery_wake));
        // SYSUI3A: name the session's primary process (tag 0) the way stock AMS
        // names it in `startProcessLocked`, before any attach. `attachApplication`
        // carries no package and the primary never sends the peer's handshake,
        // so without this `Peer::package_of(0)` had no package to ask
        // `pending_launch_for` with: a `startActivity` into the already-running
        // primary (a notification's content sender) was recorded and never
        // delivered. The launcher is the component that knows what it started.
        if !host.seed_primary_package(&package) {
            eprintln!(
                "raydo-art: launch: the activity service did not take the primary package {package}"
            );
        }
        if let Some(atms) = host.atms().filter(|_| opts.instrumentation.is_some()) {
            atms.lock()
                .unwrap_or_else(|e| e.into_inner())
                .ams
                .instrumented = true;
        }
        // An instrumented process starts with no activity: the test launches it.
        if opts.instrumentation.is_none() {
            if let Ok(l) = raydo_services::manifest_resolve::launch_activity_from_apks(
                &opts.apk,
                &opts.split_apks,
                &opts.intent,
            ) {
                let cls = l.target.unwrap_or(l.component);
                let _ = host.seed_primary_activity(&package, &cls);
                if let (Some(state), Ok(intent)) = (
                    host.atms(),
                    raydo_services::client_transaction::launch_intent(&package, &cls, &opts.intent),
                ) {
                    state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .ams
                        .primary_launch_intent =
                        Some(raydo_services::ams::IntentFacts::from_parcelable(&intent));
                }
            }
        }
        // K3d: the PMS publishes the APK path the **guest** can open
        // (`/data/app/<name>.apk`, read-only bound by the sandbox), not the host
        // file. `PackageManager.getResourcesForApplication` builds `Resources`
        // from `ApplicationInfo.sourceDir`, so a host path made
        // `PackageItemInfo.loadXmlMetaData` fail with
        // `ApkAssets.nativeLoad: Failed to load asset path <host path>` —
        // which is how FileProvider's `FILE_PROVIDER_PATHS` XML lookup died.
        host.install_package_from_apks_as_with_layout(
            &apk_for_peer,
            Some(&guest_apk),
            &staged_splits,
            &abi_policy,
            Some(&primary_layout),
        )
        .map_err(|e| Error::Layout(format!("install_package_from_apks failed: {e}")))?;
        for extra in &mut extras {
            let _extra_open = raydo_services::apk_facts::open_shared(&extra.staged)
                .map_err(|e| Error::Layout(format!("extra APK {}: open: {e}", extra.package)))?;
            let uid = host
                .install_extra_package_from_apks_as_with_layout(
                    &extra.staged,
                    Some(&extra.guest_path),
                    Some(&extra.layout.native_dir),
                    &extra.splits,
                    &abi_policy,
                    Some(&extra.layout),
                )
                .map_err(|e| {
                    Error::Layout(format!(
                        "extra APK {}: package manager install failed: {e}",
                        extra.package
                    ))
                })?;
            extra.uid = Some(uid);
            if let Ok(object) = host.ensure("android.app.IActivityTaskManager") {
                if let Some(atms) = object
                    .as_any_mut()
                    .and_then(|any| any.downcast_mut::<raydo_services::atms::AtmsService>())
                {
                    let extra_split_paths: Vec<PathBuf> =
                        extra.splits.iter().map(|(p, _)| p.clone()).collect();
                    if let Err(e) = atms.seed_manifest_from_apks_with_uid(
                        &extra.staged,
                        &extra_split_paths,
                        uid,
                    ) {
                        return Err(Error::Layout(format!(
                            "extra APK {}: seed_manifest_from_apks: {e}",
                            extra.package
                        )));
                    }
                }
            }
            eprintln!(
                "raydo-art: launch: extra package installed {} uid={uid} apk={} native={}",
                extra.package, extra.guest_path, extra.layout.native_dir
            );
        }
        if let Some(ref installer_pkg) = stock_installer_package {
            let _ = host.mark_privileged_system_package(
                installer_pkg,
                PACKAGE_INSTALLER_PRIVILEGED_PERMISSIONS,
            );
        }
        let settings_attached = module_specs.iter().any(|spec| {
            spec.id == raydo_services::modules::settings::MODULE_ID
                && spec.profile == raydo_services::module::Profile::Real
        });
        if settings_attached {
            host.mark_privileged_system_package(
                raydo_services::modules::settings::SETTINGS_PACKAGE,
                &["android.permission.WRITE_SECURE_SETTINGS"],
            )
            .map_err(|e| Error::Layout(format!("system Settings package: {e}")))?;
        }
        let downloads_attached = module_specs.iter().any(|spec| {
            spec.id == raydo_services::modules::downloads::MODULE_ID
                && spec.profile == raydo_services::module::Profile::Real
        });
        if downloads_attached {
            host.mark_privileged_system_package(
                raydo_services::modules::downloads::PACKAGE,
                DOWNLOAD_PROVIDER_PERMISSIONS,
            )
            .map_err(|e| Error::Layout(format!("download provider package: {e}")))?;
        }
        host.configure_package_installer(
            raydo_services::package_installer::PackageInstallerConfig {
                stage_root: app_stage.clone(),
                installed_root: app_installed.clone(),
                abi_policy: abi_policy.clone(),
                installer_app_package: stock_installer_package.clone(),
                app_data_root: Some(app_data.clone()),
                storage_root: Some(crate::session_data::storage_root_for(&app_data)),
                ..raydo_services::package_installer::PackageInstallerConfig::default()
            },
        );
        let gles = crate::gles::selected(root).ok().flatten();
        let gles_active = gles.is_some();
        let vulkan_active = gles
            .as_ref()
            .is_some_and(|provider| provider.vulkan_tag().is_some());
        if let Ok(object) = host.ensure("android.app.IActivityTaskManager") {
            if let Some(atms) = object
                .as_any_mut()
                .and_then(|any| any.downcast_mut::<raydo_services::atms::AtmsService>())
            {
                let staged_split_paths: Vec<PathBuf> =
                    staged_splits.iter().map(|(p, _)| p.clone()).collect();
                if let Err(e) = atms.seed_manifest_from_apks(&apk_for_peer, &staged_split_paths) {
                    eprintln!("raydo-art: launch: seed_manifest_from_apks failed: {e}");
                }
                atms.set_gl_es_version(if gles_active { 0x0003_0000 } else { 0 });
            }
        }
        for feature in [
            "android.hardware.vulkan.level",
            "android.hardware.vulkan.version",
        ] {
            if let Err(e) = host.set_system_feature(feature, vulkan_active) {
                eprintln!("raydo-art: launch: publish {feature} failed: {e}");
            }
        }
        drop(opened_splits);
        drop(source_apk);
        // UID: the uid the package manager allocated for the launched package.
        // AOSP allocates one uid per installed package, and this process must
        // run as **its** uid (a second package in the same session gets its
        // own). `None` only when the package manager never registered the
        // package (then the historical fixture uid stays the default, and a
        // guest that asks for its own `ApplicationInfo` fails loudly on its
        // own).
        let primary_uid = host.package_uid(&package).map(|uid| uid as u32);
        let primary_internet = host
            .package_permission_granted(&package, "android.permission.INTERNET")
            .unwrap_or(false);
        let has_home = host.has_home_activity();
        (host, handles, registry, primary_uid, primary_internet, has_home)
    };
    let (peer_host, live, peer_registry, primary_uid, primary_internet, session_has_home) =
        live_handles;
    {
        let mut primary_apks = vec![opts.apk.clone()];
        primary_apks.extend(opts.split_apks.iter().cloned());
        let mut wms = live.wms.lock().unwrap_or_else(|e| e.into_inner());
        wms.set_app_supported_locales(&package, apk_resource_locales(&primary_apks));
        for extra in &extras {
            let mut paths = vec![extra.staged.clone()];
            paths.extend(extra.splits.iter().map(|(path, _)| path.clone()));
            wms.set_app_supported_locales(&extra.package, apk_resource_locales(&paths));
        }
    }
    let package_installer_state = peer_host.package_installer_state();
    let permission_store = peer_host.permission_store();
    if let Some(permissions) = permission_store.as_ref() {
        if app_data_from_env.is_some() {
            permissions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .attach_state_file(app_data.join(raydo_services::permissions::STATE_FILE_NAME))
                .map_err(Error::Io)?;
        }
    }
    if app_data_from_env.is_some() {
        live.picker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .attach_state_file(app_data.join(".raydo-picker-trees.json"))
            .map_err(Error::Io)?;
        live.uri_grants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .attach_state_file(app_data.join(".raydo-uri-grants.json"))
            .map_err(Error::Io)?;
        live.account
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .attach_state_file(app_data.join(".raydo-accounts.json"))
            .map_err(Error::Io)?;
        let mut locale = live
            .locale
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        locale
            .attach_state_file(app_data.join(raydo_services::extras::LOCALE_STATE_FILE_NAME))
            .map_err(Error::Io)?;
        let mut wms = live.wms.lock().unwrap_or_else(|e| e.into_inner());
        for (package, tags) in locale.all_app_locales() {
            wms.set_app_locale(&package, Some(tags));
        }
    }
    let shared_mounts = match (crate::shared_mount::helper(), permission_store.as_ref()) {
        (Some(helper), Some(permissions)) => Some((
            helper,
            Arc::new(
                raydo_services::shared_storage::SharedMounts::new(
                    Arc::clone(&live.shared),
                    Arc::clone(permissions),
                    Arc::clone(&delivery_wake),
                )
                .map_err(Error::Io)?,
            ),
        )),
        _ => None,
    };
    {
        let wms = Arc::clone(&live.wms);
        let input = live.input.clone();
        live.atms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_process_death_hook(Arc::new(move |_tag| {
                reconcile_dead_window_input(&wms, &input);
            }));
    }
    live.wms
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .wm
        .set_ui_mode(ui_mode);
    live.uimode
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .set_night_mode(night_mode);
    let service_control = Arc::new(ServiceControl::default());
    // A live module request wakes the peer's idle wait (see `ServiceControl`).
    service_control.set_wake(peer_wakeup.write);
    let peer_control = Arc::clone(&service_control);
    // The permission store queues process stops; the peer wakes the serve loop
    // after any mutation so the launcher stops the process without a poll.
    let (ctx, crx) = mpsc::channel::<ServeEvent>();
    {
        let locale_wake = ctx.clone();
        live.locale
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_wake(Arc::new(move || {
                let _ = locale_wake.send(ServeEvent::LocaleWake);
            }));
    }
    let permission_store_for_peer = permission_store.clone();
    let kill_wake = ctx.clone();
    let interactive = std::env::var_os("RAYDOLAUNCH_INTERACTIVE").is_some();
    let shell_serve = opts.instrumentation.is_some() && opts.shell_runner.is_some();
    let _protocol_silent = if shell_serve {
        Some(ProtocolSilentGuard(PROTOCOL_SILENT.swap(true, Ordering::AcqRel)))
    } else {
        None
    };
    if shell_serve {
        if let Some(runner) = &opts.shell_runner {
            runner.attach(Arc::new(LauncherShell {
                ctx: ctx.clone(),
                timeout: Duration::from_secs(60),
            }));
        }
    }
    // MPROC4 step 3b: the peer thread owns the `ServiceHost`, so it is the one
    // that learns a component needs a process it cannot start itself. The
    // launcher (this thread) owns the processes, so the request crosses over as
    // a plain message and nothing is started from the peer thread.
    let (spawn_tx, spawn_rx) = mpsc::channel::<raydo_services::ams::ProcessSpawnRequest>();
    crate::stage("peer-setup");
    // PERF4: the session's settle/observation wake exists before the peer thread
    // because applying a guest transaction is one of the facts a settle waits
    // for: a `Surface` transaction is the C1 store, and the peer loop signals
    // this wake as soon as it has applied one, so a settle never waits for its
    // own poll tick to notice the frame it is binding.
    let settle_change = Arc::new(ProbeWake::default());
    let settle_change_for_peer = Arc::clone(&settle_change);
    let prompts_for_peer = Arc::clone(&live.prompts);
    let shared_rotation = Arc::new(AtomicU8::new(
        live.wms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .display()
            .rotation
            % 4,
    ));
    let shared_rotation_for_serve = Arc::clone(&shared_rotation);
    let orientation_queue_for_peer = {
        let atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(&atms.orientation_targets)
    };
    let pip_commands_for_peer = {
        let atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(&atms.pip.commands)
    };
    let (orientation_tx, orientation_rx) = mpsc::sync_channel::<()>(1);
    let listeners_for_peer = authorized_listeners.clone();
    let mounts_for_peer = shared_mounts.as_ref().map(|(_, mounts)| Arc::clone(mounts));
    let instrumentation_for_peer = opts
        .instrumentation
        .as_ref()
        .map(|launch| (launch.run.clone(), live.input.clone()));
    let shell_runner_for_peer = opts.shell_runner.clone();
    let peer_thread = std::thread::spawn(move || {
        let summary = (|| -> std::io::Result<PeerSummary> {
            // The real ServiceHost, with its package manager pointed at the APK
            // being launched: `handleBindApplication` asks for its
            // `getApplicationInfo` and must get the real package, not the
            // hello-views fixture (and never a fabricated null).
            let mut peer = Peer::with_host(peer_host, Some(peer_log));
            peer.set_enforce_authorized_processes(true);
            if let Some(mounts) = mounts_for_peer {
                peer.set_shared_mounts(mounts);
            }
            if let Some((run, input)) = instrumentation_for_peer {
                peer.set_instrumentation(run, input, shell_runner_for_peer);
            }
            let mut peer_registry = peer_registry;
            // MPROC2 step 3a + ADR-0029 item 4 in one loop: the session serves N
            // tagged driver connections (one per app process) and the launcher's
            // live module-control channel, both on the thread that owns the
            // service table. A spawn request crosses to the launcher, which owns
            // the processes and their tags.
            // SYSUI1: a control op can start an activity (the permission
            // dialog, the shade). Its resolution may need a process the launcher
            // owns, and no guest frame follows to drain the request, so the pump
            // hands it over the same way the serve loop does.
            let pump_spawns = spawn_tx.clone();
            let mut sink = |request: raydo_services::ams::ProcessSpawnRequest| {
                let _ = spawn_tx.send(request);
            };
            let mut pump = |peer: &mut Peer| -> Vec<(u32, Frame)> {
                let mut frames: Vec<(u32, Frame)> = Vec::new();
                while let Some((id, request)) = peer_control.take() {
                    let reply = service_request(peer, &mut peer_registry, &request);
                    let guest_commands = peer.host_mut().drain_guest_commands();
                    let job_wait = reply
                        .get("value")
                        .and_then(|v| v.get("_pending_exec_id"))
                        .and_then(|v| v.as_u64())
                        .and_then(|exec_id| peer.host_mut().job_exec_wait(exec_id));
                    let alarm_completion = peer.host_mut().take_pending_alarm_completion();
                    let debug_reply = reply.to_string();
                    // Send spawn requests before waking the launcher so a
                    // `replay_intent` or `launch_home` caller can drain them
                    // immediately without racing the peer thread.
                    for spawn in peer.take_spawn_requests() {
                        eprintln!(
                            "raydo-binder-peer: control op: {} needs a process for {} ({})",
                            spawn.package, spawn.component, spawn.reason
                        );
                        let _ = pump_spawns.send(spawn);
                    }
                    let reply_for_rollback = (request.get("op").and_then(|v| v.as_str())
                        == Some("attach")
                        && request.get("_hot_extra_apk").is_some())
                    .then(|| reply.clone());
                    if !peer_control.reply(
                        id,
                        ServiceControlReply {
                            reply,
                            guest_commands,
                            job_wait,
                            alarm_completion,
                        },
                    ) {
                        if let Some(ref reply) = reply_for_rollback {
                            rollback_timed_out_hot_attach(
                                peer,
                                &mut peer_registry,
                                &request,
                                reply,
                            );
                        }
                    }
                    // A live `ctl` op can queue `system -> app` deliveries (an
                    // SMS, a call-state event, a location fix, an auth result).
                    // No binder transaction follows to flush them, so do it here
                    // — with the **timed** drain, because a module parks its own
                    // deliveries in its own object.
                    let flushed = peer.tick();
                    if let Ok(path) = std::env::var("RAYDO_SERVICE_CTL_LOG") {
                        use std::io::Write as _;
                        if let Ok(mut file) = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&path)
                        {
                            let _ = writeln!(
                                file,
                                "ctl reply={debug_reply} flushed={} targets={:?}",
                                flushed.len(),
                                flushed
                                    .iter()
                                    .map(|(tag, f)| (tag, f.ty, f.code, f.target))
                                    .collect::<Vec<_>>()
                            );
                        }
                    }
                    frames.extend(flushed);
                }
                frames
            };
            let last_live_prompt_seq = std::sync::atomic::AtomicU64::new(0);
            let notify_settle = || {
                settle_change_for_peer.notify();
                if permission_store_for_peer.as_ref().is_some_and(|store| {
                    !store
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .pending_kills()
                        .is_empty()
                }) {
                    let _ = kill_wake.send(ServeEvent::KillWake);
                }
                let pip_pending = !pip_commands_for_peer
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty();
                if pip_pending
                    || !orientation_queue_for_peer
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_empty()
                {
                    let _ = orientation_tx.try_send(());
                }
                if let Some(view) = LIVE_VIEW.get() {
                    if view.has_subscribers() {
                        let last = last_live_prompt_seq.load(std::sync::atomic::Ordering::Relaxed);
                        let new_prompts = {
                            let guard = prompts_for_peer
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            if guard.cursor() > last {
                                guard.since(last)
                            } else {
                                Vec::new()
                            }
                        };
                        for prompt in new_prompts {
                            last_live_prompt_seq
                                .store(prompt.seq, std::sync::atomic::Ordering::Relaxed);
                            view.push_event(serde_json::json!({
                                "kind": "capability_prompt",
                                "prompt": prompt.to_json(),
                            }));
                        }
                    }
                }
            };
            let served = raydo_binder_peer::serve::serve_with_authorized_listeners(
                &mut peer,
                listeners_for_peer,
                &peer_stop,
                Some(&mut sink),
                Some(control_wake_fd),
                Some(&mut pump),
                Some(peer_wake_fd),
                Some(&notify_settle),
            );
            let outcome = served?;
            eprintln!(
                "raydo-art: peer: processes={:?} peak_connections={} accepted={} refused={} \
                 closed={} frames={}/{} unroutable={}",
                peer.tags(),
                outcome.peak_connections,
                outcome.accepted,
                outcome.refused,
                outcome.closed,
                outcome.frames_in,
                outcome.frames_out,
                outcome.unroutable
            );
            let summary = PeerSummary {
                processes: peer
                    .process_list()
                    .into_iter()
                    .map(|(tag, package, uid, pid, app_thread, attached)| {
                        serde_json::json!({
                            "tag": tag,
                            "package": package,
                            "uid": uid,
                            "pid": pid,
                            "app_thread": app_thread,
                            "attached": attached,
                        })
                    })
                    .collect(),
                spawn_requests: outcome.spawns_requested,
                calls: peer
                    .service_calls()
                    .iter()
                    .map(|c| ServiceCall {
                        descriptor: c.descriptor.clone(),
                        code: c.code,
                        method: c.method.clone(),
                    })
                    .collect(),
                unsupported: peer
                    .unsupported
                    .iter()
                    .map(|u| UnsupportedCall {
                        descriptor: u.descriptor.clone(),
                        code: u.code,
                        method: u.method.clone(),
                        error: u.error.clone(),
                    })
                    .collect(),
                bind_bytes: peer.launch_bind_len(),
                app_thread: peer.launch_app_thread(),
                delivered: peer.launch_delivered(),
                txn_bytes: peer.launch_txn_len(),
                txn_delivered: peer.launch_txn_delivered(),
                reverse_replies: peer.reverse_replies,
                reverse_failed: peer.reverse_failed,
                resource_limits: peer.resource_limits(),
            };
            Ok(summary)
        })();
        let _ = tx.send(summary.unwrap_or_default());
    });

    // --- guest -------------------------------------------------------------
    let launcher = if opts.until == "activity-resumed" {
        Some(apk_launcher_activity_with_splits(
            &opts.apk,
            &opts.split_apks,
            &opts.intent,
        )?)
    } else {
        None
    };
    let activity = launcher.as_ref().map(|l| l.component.clone());
    let activity_target = launcher
        .as_ref()
        .and_then(|l| l.target.clone())
        .unwrap_or_default();
    // W24: `PackageParser`'s label fields, which the guest copies into
    // `ApplicationInfo.labelRes`/`nonLocalizedLabel` and
    // `ActivityInfo.labelRes`/`nonLocalizedLabel`. Stock
    // `ActivityThread.performLaunchActivity` titles the window with
    // `activityInfo.loadLabel(pm)`; with both fields unset that walk ends at
    // `ActivityInfo.name` (the component FQN), which is what W18 #1 measured
    // (`dev.acos.fixtures.counter.MainActivity` instead of `Counter`).
    let labels = raydo_services::pms::manifest_labels(&opts.apk)
        .map_err(|e| Error::Layout(format!("manifest labels: {e}")))?;
    // W27 item 2: the resume budget is configurable. The default comes from the
    // APK shape (multidex / large native closure -> 45 s, ordinary app -> 12 s,
    // see `raydo_services::manifest_resolve::launch_budget`); an explicit
    // `RAYDOLAUNCH_RESUME_MS` in the caller's environment always wins.
    let budget = raydo_services::manifest_resolve::launch_budget(&opts.apk).unwrap_or(
        raydo_services::manifest_resolve::LaunchBudget {
            dex_count: 0,
            native_bytes: 0,
            resume_ms: raydo_services::manifest_resolve::RESUME_MS_BASE,
        },
    );
    let resume_ms = std::env::var("RAYDOLAUNCH_RESUME_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v >= 1000)
        .unwrap_or(budget.resume_ms);
    eprintln!(
        "raydo-art: launch: resume budget={resume_ms}ms (dex={} native_bytes={} default={}ms){}",
        budget.dex_count,
        budget.native_bytes,
        budget.resume_ms,
        if resume_ms == budget.resume_ms {
            ""
        } else {
            " (RAYDOLAUNCH_RESUME_MS)"
        }
    );
    let activity_label = launcher
        .as_ref()
        .map(|l| l.label.clone())
        .unwrap_or_default();
    // LAUNCHEXTRAS: the host builds the launch Intent (ADR-0029 amendment). The
    // bytes come from `Intent.writeToParcel` as this image writes it (the
    // parcelable codec, real-Java differential in raydo-runtime); the guest
    // unmarshals them with the framework's own `Intent.CREATOR` and hands the
    // Intent to the real `LaunchActivityItem`. A `Parcelable` extra is refused
    // by name before any guest exists.
    let launch_intent_hex = if opts.intent.is_empty() {
        None
    } else {
        if let Some(detail) = opts.intent.unsupported_detail() {
            return Err(Error::Layout(format!("UNSUPPORTED_ANDROID_API: {detail}")));
        }
        let Some(activity_class) = activity.as_deref() else {
            return Err(Error::Layout(
                "intent_action/data/extras need `--until activity-resumed`: a launch that stops \
                 before an Activity cannot carry an Intent"
                    .to_string(),
            ));
        };
        let bytes = raydo_services::client_transaction::encode_launch_intent(
            &package,
            activity_class,
            &opts.intent,
        )
        .map_err(|error| Error::Layout(format!("launch Intent: {error}")))?;
        eprintln!(
            "raydo-art: launch: host-built launch Intent action={} data={} extras={} bytes={}",
            opts.intent.action.as_deref().unwrap_or("android.intent.action.MAIN"),
            opts.intent.data.as_deref().unwrap_or("none"),
            opts.intent.extras.len(),
            bytes.len()
        );
        Some(hex_bytes(&bytes))
    };
    // W31: `ApplicationInfo.flags` from the parsed manifest. `PmsState::from_apk`
    // is the host's `PackageParser` equivalent (`raydo-apk`'s typed manifest);
    // its `AppInfo.flags` is what a package manager hands the framework, and
    // `FLAG_INSTALLED` is the post-install bit PMS sets. `FLAG_HARDWARE_ACCELERATED`
    // is cleared here, once, because the surface-less Raydo window draws through
    // the software `ViewRootImpl` path (P4b §4) and the guest must not be told
    // otherwise. No APK-specific bit is synthesised in the guest.
    const FLAG_INSTALLED: i32 = 1 << 23;
    const FLAG_HARDWARE_ACCELERATED: i32 = 1 << 29;
    let mut app_flags = installed
        .as_ref()
        .map(|state| ((state.app().flags & !FLAG_HARDWARE_ACCELERATED) | FLAG_INSTALLED) as u32 as i64)
        .unwrap_or(-1);
    // Diagnostic seam (W31): `RAYDOLAUNCH_APP_FLAGS=0x…` (or decimal) lets a run
    // prove a *future* manifest derivation end to end before the host PMS owns
    // it (`crates/raydo-apk::manifest::Manifest::application_flags` is unit
    // tested on counter + RefApp). It never invents bits: the value is logged
    // and recorded in `application-created.marker` as `app_flags=…`.
    let mut app_flags_source = if installed.is_some() {
        "manifest"
    } else {
        "default"
    };
    if let Ok(raw) = std::env::var("RAYDOLAUNCH_APP_FLAGS") {
        let text = raw.trim();
        let parsed = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"))
        {
            i64::from_str_radix(hex, 16).ok()
        } else {
            text.parse::<i64>().ok()
        };
        if let Some(value) = parsed {
            if (0..=u32::MAX as i64).contains(&value) {
                app_flags = value;
                app_flags_source = "env";
            }
        }
    }
    eprintln!(
        "raydo-art: launch: app flags=0x{:08x} (source={}; installed={})",
        app_flags.max(0),
        app_flags_source,
        installed.is_some()
    );
    // Z3 (research seam, off by default): `RAYDO_ZYGOTE_APP=<build dir>` runs the
    // guest as a pre-initialised ART zygote (`dev.acos.art.ZygoteApp`, built by
    // `research/zygote-proto/z3/build.sh`) that does the app-independent
    // framework init once, then forks one child which re-enters the *unmodified*
    // `LaunchMain.main` with the argv built here. Unset => this function's argv,
    // class path and sandbox are exactly what they were before this seam.
    // See results/art-runtime/Z3.md.
    // H13/B3: the boot-image source is resolved before the sandbox is wired so
    // a bad knob fails the launch instead of silently running another image.
    // H13b: the default (`shared-fixed`) is served from a content-addressed
    // on-disk cache; `report` is the reply field, set even when the default
    // falls back to the sysroot LZ4 image.
    let resolution = crate::boot_image::resolve(root)?;
    let boot_image = resolution.image.clone();
    let boot_image_report = resolution.report.clone();
    eprintln!("raydo-art: launch: {}", boot_image_report.line());
    let any_translated = primary_translated
        || extras
            .iter()
            .any(|extra| extra.layout.abi == raydo_apk::ARM64_ABI);
    let trusted_art_boot = any_translated.then(|| {
        boot_image
            .as_ref()
            .map(|image| image.dir.clone())
            .unwrap_or_else(|| root.sysroot.join("bootimg"))
    });
    let mut argv: Vec<String> = Vec::new();
    if let Some(image) = &boot_image {
        // `with_image` below ro-binds the prepared directory to /data/img.
        // `-Xnorelocate` keeps the file pages file-backed and shared; for
        // `shared-aslr` the recorded base was chosen per serve cohort.
        if primary_translated {
            argv.push("-Ximage:/apex/com.android.art/bootimg/boot.art".into());
        } else {
            argv.push("-Ximage:/data/img/boot.art".into());
        }
        argv.push("-Xnorelocate".into());
        eprintln!("raydo-art: launch: {}", image.note());
    } else if primary_translated {
        argv.push("-Ximage:/apex/com.android.art/bootimg/boot.art".into());
    }
    // Z7: real ART heap options (OFF by default; empty unless a knob is set).
    let heap_argv = resolve_heap_argv()?;
    if !heap_argv.is_empty() {
        eprintln!(
            "raydo-art: launch: ART heap argv {:?} (Z7 real-heap seam)",
            heap_argv
        );
        argv.extend(heap_argv.iter().cloned());
    }
    // Options before the `-cp <dex> <class>` triple (the Z3 seam keeps them).
    if jdwp_enabled {
        argv.push("-XjdwpProvider:adbconnection".into());
        argv.push("-Xcompiler-option".into());
        argv.push("--debuggable".into());
    }
    if primary_translated {
        argv.push("-Xzygote".into());
        argv.push("-Xhidden-api-policy:disabled".into());
        argv.push("-XX:NativeBridge=libndk_translation.so".into());
    }
    let image_prefix = argv.len();
    argv.extend(vec![
        "-cp".into(),
        "/data/app/launch-guest/classes.dex".into(),
        GUEST_CLASS.into(),
        format!("/data/app/{apk_name}"),
        package.clone(),
        "/data/out/launch".into(),
        opts.until.clone(),
        activity.clone().unwrap_or_default(),
        application_class.clone().unwrap_or_default(),
        application_theme.to_string(),
        // W24: static-RRO idmap paths (`,`-separated, empty = none) and the
        // manifest label fields (`res` then literal, for the application and
        // the launched activity).
        overlays.guest_arg(),
        labels.application.res.to_string(),
        labels.application.literal.clone().unwrap_or_default(),
        activity_label.res.to_string(),
        activity_label.literal.clone().unwrap_or_default(),
        // W27: the alias's targetActivity (empty for a plain activity).
        activity_target.clone(),
        // W31: manifest-derived `ApplicationInfo.flags` (`-1` = none) and the
        // source label recorded in `application-created.marker`.
        app_flags.to_string(),
        app_flags_source.to_string(),
    ]);
    // Z4: the app half of the argv, i.e. what `LaunchMain.main` receives. The
    // zygote child gets exactly these in its per-session contract.
    let guest_args: Vec<String> = argv.iter().skip(image_prefix + 3).cloned().collect();
    let argv: Vec<String> = match &zygote_app {
        None => argv,
        Some(dir) => {
            eprintln!(
                "raydo-art: launch: Z3 zygote guest {} (app child forked from a pre-initialised ART)",
                dir.display()
            );
            let mut v: Vec<String> = argv[..image_prefix].to_vec();
            v.extend(vec![
                "-Xzygote".into(),
                "-Xhidden-api-policy:disabled".into(),
                "-cp".into(),
                "/data/app/z3/classes.dex".into(),
                "dev.acos.art.ZygoteApp".into(),
            ]);
            // Drop the production `-cp <dex> <class>` triple; the guest argv
            // (`apk package out until activity …`) is passed through verbatim.
            v.extend(guest_args.iter().cloned());
            v
        }
    };
    let net_session_id =
        std::env::var(crate::spike_net::SESSION_ID_ENV).ok().filter(|id| !id.is_empty());
    // U2: every guest of this session receives the same control session id.
    // Without a published id, use a launcher-local fallback that still differs
    // across sessions.
    let control_session = net_session_id
        .clone()
        .unwrap_or_else(|| format!("launch-{}", std::process::id()));
    // Z4 research seam: publish this session's contract for the zygote. The
    // directory already exists (the driver prepared it); the guest argv is one
    // argument per line (the 15 production arguments).
    if let Some(dir) = &session_dir {
        let Some(uid) = primary_uid else {
            return Err(Error::Layout(format!(
                "session primary package {package} has no package-manager uid"
            )));
        };
        authorized_listeners.register(listener, 0, package.clone(), uid, None);
        // Host Zygote primary binding: the keeper writes the forked child PID
        // only after `spawn`; this watcher reads the private `expected_pid`
        // file, updates the listener atomically, and acknowledges before the
        // host publishes `binds` (which is what lets the child continue toward
        // its peer connection). No connection can be admitted before this.
        let expected_path = dir.join("expected_pid");
        let ack_path = dir.join("expected_pid.ack");
        let ack_tmp = dir.join("expected_pid.ack.tmp");
        let _ = fs::remove_file(&expected_path);
        let _ = fs::remove_file(&ack_path);
        let watch_listeners = authorized_listeners.clone();
        let watch_stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !watch_stop.load(Ordering::Acquire) {
                if let PrivatePid::Valid(pid) = read_private_pid_file(&expected_path) {
                    if watch_listeners.bind_expected_pid(0, pid) {
                        let tmp = ack_tmp.clone();
                        if write_private_file(&tmp, format!("{pid}\n").as_bytes()).is_ok() {
                            let _ = fs::rename(&tmp, &ack_path);
                        }
                        return;
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        write_zygote_session(
            dir,
            &run,
            &sockets.0,
            &sock,
            &staging,
            &out,
            &package,
            &guest_args,
            &control_session,
        )?;
    }
    // MPROC4 step 3b: one `SecondarySpec` per installed extra package. These
    // are the *same* session inputs the primary got (this run's staged APK, the
    // same package manager facts), so a secondary process is a second guest of
    // this session, not a second launch.
    let primary_extra = ExtraApk {
        staged: apk.clone(),
        guest_path: guest_apk.clone(),
        package: package.clone(),
        lib_root: native_lib_root.clone(),
        layout: primary_layout.clone(),
        uid: primary_uid.map(|uid| uid as i32),
        splits: staged_splits.clone(),
    };
    let primary_base = build_secondary_spec(0, &primary_extra, run.path(), &out);
    let mut secondary_specs: Vec<SecondarySpec> = Vec::new();
    let mut extra_bases: Vec<SecondarySpec> = Vec::new();
    for (index, extra) in extras.iter().enumerate() {
        let tag = (index as u32) + 1;
        let spec = build_secondary_spec(tag, extra, run.path(), &out);
        extra_bases.push(spec.clone());
        secondary_specs.push(spec);
    }
    let mut next_isolated_tag = extras.len() as u32 + 1;
    if let Some(state) = &installed {
        secondary_specs.extend(isolated_service_specs(
            &primary_base,
            &state.primary().services,
            &mut next_isolated_tag,
            run.path(),
            &out,
        ));
    }
    let mut seen_process_names: Vec<String> = Vec::new();
    if let Some(state) = &installed {
        secondary_specs.extend(service_process_specs(
            &primary_base,
            &state.primary().services,
            &mut seen_process_names,
            &mut next_isolated_tag,
            run.path(),
            &out,
        ));
        secondary_specs.extend(provider_process_specs(
            &primary_base,
            &state.primary().providers,
            &mut seen_process_names,
            &mut next_isolated_tag,
            run.path(),
            &out,
        ));
    }
    for (index, extra) in extras.iter().enumerate() {
        let facts = match extra.uid {
            Some(uid) => raydo_services::pms::PmsState::from_apk_with_uid(&extra.staged, uid).ok(),
            None => raydo_services::pms::PmsState::from_apk(&extra.staged).ok(),
        };
        if let Some(state) = facts {
            let base = &extra_bases[index];
            secondary_specs.extend(isolated_service_specs(
                base,
                &state.primary().services,
                &mut next_isolated_tag,
                run.path(),
                &out,
            ));
            secondary_specs.extend(service_process_specs(
                base,
                &state.primary().services,
                &mut seen_process_names,
                &mut next_isolated_tag,
                run.path(),
                &out,
            ));
            secondary_specs.extend(provider_process_specs(
                base,
                &state.primary().providers,
                &mut seen_process_names,
                &mut next_isolated_tag,
                run.path(),
                &out,
            ));
        }
    }
    let keystore_env = resolve_keystore_env(&module_specs, inherited_keystore.as_deref());
    let net_join_token_file = net_session_id
        .as_ref()
        .map(|_| crate::spike_net::join_token_file(run.relay_dir()));
    let secondary_shared = SecondaryShared {
        root: root.clone(),
        image: boot_image.as_ref().map(|image| image.dir.clone()),
        art_boot: trusted_art_boot.clone(),
        substrate: shims.substrate.clone(),
        art_shim: shims.art_shim.clone(),
        driver: shims.driver.clone(),
        guest_dex: shims.guest_dex.clone(),
        gralloc: shims.gralloc.clone(),
        sockets: sockets.0.clone(),
        listeners: authorized_listeners.clone(),
        overlays: overlays.guest_arg(),
        resume_ms,
        geometry: [
            ("RAYDOLAUNCH_WIDTH".to_string(), opts.width),
            ("RAYDOLAUNCH_PANEL_HEIGHT".to_string(), opts.panel_height),
            ("RAYDOLAUNCH_DENSITY".to_string(), opts.density_dpi),
            ("RAYDOLAUNCH_STATUS_INSET".to_string(), opts.status_inset),
            ("RAYDOLAUNCH_NAV_INSET".to_string(), opts.nav_inset),
        ],
        screen_layout: raydo_services::wms::REFERENCE_SCREEN_LAYOUT.max(0) as u32,
        animations: opts.animations.as_str(),
        theme,
        live_probe: interactive || opts.instrumentation.is_some(),
        session_apks: std::iter::once((apk.clone(), guest_apk.clone()))
            .chain(staged_splits.iter().cloned())
            .chain(extras.iter().flat_map(|e| {
                std::iter::once((e.staged.clone(), e.guest_path.clone()))
                    .chain(e.splits.iter().cloned())
            }))
            .collect(),
        keystore_env: keystore_env.clone(),
        control_session: control_session.clone(),
        rotation: Arc::clone(&shared_rotation),
        media_bridge: media_bridge.clone(),
        session_props: session_props.clone(),
        app_data: app_data.clone(),
        app_stage: app_stage.clone(),
        app_installed: app_installed.clone(),
        net_session: net_session_id.clone(),
        net_join_token_file: net_join_token_file.clone(),
        net_join_token_cache: Arc::new(Mutex::new(None)),
        relay_root: run.relay_dir().to_path_buf(),
        shared_mounts: shared_mounts.clone(),
        webview_dir: webview_socket_dir.clone(),
        locale: Arc::clone(&live.locale),
        wms: Arc::clone(&live.wms),
    };
    let mut secondary_pool = SecondaryPool::new(
        secondary_specs,
        secondary_shared,
        Arc::clone(&live.atms),
        Arc::clone(&live.intents),
        package.clone(),
        primary_uid,
        run.path().to_path_buf(),
        out.clone(),
        package_installer_state,
    );
    if !interactive && opts.instrumentation.is_none() && !secondary_pool.specs.is_empty() {
        eprintln!(
            "raydo-art: launch: {} secondary package(s) installed; a non-interactive session has \
             no spawn loop, so no secondary process can be started in it",
            secondary_pool.specs.len()
        );
    }
    crate::seccomp::enable(root)?;
    let mut sb = root.sandbox();
    if let Some(image) = &boot_image {
        sb.with_image(Some(image.dir.clone()));
    }
    sb.run_root(run.path());
    if primary_translated {
        if let Some(art_boot) = &trusted_art_boot {
            sb.with_art_boot(Some(art_boot.clone()));
        }
    }
    sb.net_pid_file(Some(&crate::spike_net::guest_pid_file(run.relay_dir())));
    sb.app_data(&app_data);
    // UID: this guest runs as the launched package's uid (AOSP: one uid per
    // installed package, shared by that package's processes). The secondary
    // processes below carry *their* package's uid the same way, so two processes
    // of two packages in one session have two uids — `Process.myUid()`,
    // `getPackageUid()`, `getNameForUid()` and the per-uid permission answer all
    // agree on both sides of the socket.
    match primary_uid {
        Some(uid) => {
            sb.app_uid(uid);
        }
        None => eprintln!(
            "raydo-art: launch: the package manager has no uid for {package}; the guest keeps the \
             session default (per-package identity is unavailable)"
        ),
    }
    // NET3/NET4: the relay session is named after the session id the engine
    // published (`RAYDO_ART_SESSION_ID`) — for an `raydo serve` session and for a
    // one-shot `verify` run alike — so the live session API's `raydo_net` controls
    // address the session by the id its own client holds.
    if let Some(id) = net_session_id.as_deref() {
        sb.net_session(Some(id));
        if let Some(path) = net_join_token_file.as_deref() {
            sb.net_join_token_file(Some(path));
        }
    }
    // Z4: a foreign-guest session does not spawn ART itself, so the guest
    // seccomp/Landlock guard is applied per forked child (the child loads the
    // same `libacos_seccomp_guest.so` after its bind mounts, exactly AOSP's
    // order). The production path keeps the preload-at-start ordering.
    // ZPROD1: a zygote host is a process *without* app code; the guard belongs to
    // every forked child (which loads it after its mounts — AOSP order), so the
    // zygote itself must not carry the guest seccomp/Landlock preload either: a
    // Landlock ruleset in the pre-fork process would deny the child's writes to
    // its own contract directory (`/sessions/<tag>`, measured: EACCES). With
    // the zygote seam unset this expression is exactly `session_dir.is_none()`.
    sb.seccomp_guest(session_dir.is_none() && zygote_app.is_none());
    if let (Some((helper, mounts)), Some(dir), Some(uid)) =
        (&shared_mounts, &direct_peer_sock_dir, primary_uid)
    {
        mounts
            .expect(&dir.0.join(crate::shared_mount::SOCKET), &package, uid)
            .map_err(Error::Io)?;
        sb.shared_mount(helper, &dir.0);
    }
    sb.inet_allowed(primary_internet);
    sb.with_shim(false);
    sb.ro_bind(&shims.art_shim, "/data/shim/libartshim.so");
    // The per-run extracted native libraries (`ApplicationInfo.nativeLibraryDir`).
    sb.ro_bind(&native_lib_root, &primary_layout.root_dir);
    if primary_translated {
        if zygote_app.is_none() {
            sb.ro_bind(
                &root.sysroot.join("system/etc/cpuinfo.arm64.txt"),
                "/proc/cpuinfo",
            );
        }
        sb.ro_bind(
            &root.sysroot.join("system/etc/cpuinfo.arm64.txt"),
            "/data/cpuinfo.arm64",
        );
        let auxv = write_arm64_auxv(&root.sysroot, run.path())?;
        sb.ro_bind(&auxv, "/proc/self/auxv");
        sb.ro_bind(&auxv, "/data/arm64.auxv");
    }
    sb.ro_bind(&shims.substrate, "/data/app/libacosart.so");
    sb.ro_bind(&shims.guest_dex, "/data/app/launch-guest/classes.dex");
    sb.ro_bind(&app_stage, "/data/app-stage");
    sb.ro_bind(&app_installed, "/data/app-installed");
    // H17: this session's own APK shadows the shared `/data/app` entry.
    sb.ro_bind(&apk, &format!("/data/app/{apk_name}"));
    for (staged_split, guest_split) in &staged_splits {
        sb.ro_bind(staged_split, guest_split);
    }
    for extra in &extras {
        sb.ro_bind(&extra.staged, &extra.guest_path);
        for (staged_split, guest_split) in &extra.splits {
            sb.ro_bind(staged_split, guest_split);
        }
        sb.ro_bind(&extra.lib_root, &extra.layout.root_dir);
    }
    sb.ro_bind(&shims.gralloc, "/data/libraydohw.so");
    sb.ro_bind(&shims.driver, "/data/lib/libacos_binder_driver.so");
    if let Some(dir) = &zygote_app {
        // Z3 research guest dex + the raw-syscall fork shim (Z1/Z2). bwrap
        // creates no mount point inside the read-only /data tree, so the
        // guest-visible directory is seeded in the data root (like
        // `app/launch-guest` above) and the built dex is bound over it.
        fs::create_dir_all(root.data.join("app/z3"))?;
        fs::create_dir_all(root.data.join("shim"))?;
        fs::copy(
            dir.join("lib/libz2fork.so"),
            root.data.join("shim/libz2fork.so"),
        )?;
        sb.ro_bind(&dir.join("dex"), "/data/app/z3");
        sb.ro_bind(&dir.join("lib/libz2fork.so"), "/data/shim/libz2fork.so");
    }
    sb.rw_bind(&sockets.0, "/dev/socket");
    // The importer socket is the only writable file the peer needs in /data.
    sb.rw_bind(&sock, "/data/raydo-launch.sock");
    // Z4: the plan directory (one subdirectory per session) must be visible to
    // the zygote so its children can bind each session's run root and sockets.
    if let Some(plan) = std::env::var_os("RAYDO_ZYGOTE_PLAN_DIR") {
        sb.rw_bind(PathBuf::from(plan), "/sessions");
        if let Some(data) = std::env::var_os(ENV_ZYGOTE_SESSION_DATA_DIR) {
            sb.rw_bind(PathBuf::from(data), "/session-data");
        }
        // Z4: the zygote reads the per-session contracts from `/sessions`.
        sb.env("RAYDO_ZYGOTE_SESSIONS", "/sessions");
        if let Ok(n) = std::env::var("RAYDO_ZYGOTE_N") {
            sb.env("RAYDO_ZYGOTE_N", &n);
        }
        // ZPROD1: the persistent zygote. `spawn`/`kill`/`exit` arrive on
        // `<plan>/cmd`, so the zygote outlives one session's reset instead of
        // forking a fixed cohort once (Z7 §7 item 2: the cohort restart was the
        // whole throughput loss). Off unless the caller asks for it.
        if std::env::var_os("RAYDO_ZYGOTE_PERSIST").is_some() {
            sb.env("RAYDO_ZYGOTE_PERSIST", "1");
        }
    }
    if session_dir.is_some() || zygote_app.is_some() {
        if std::env::var_os("RAYDO_ZYGOTE_PROBE").is_some() {
            sb.env("RAYDO_ZYGOTE_PROBE", "1");
        }
        bind_guest_seccomp(&mut sb, &root, primary_internet, zygote_app.as_deref());
    }
    if let Some(ref dir) = media_bridge {
        sb.ro_bind(dir, GUEST_MEDIA_BRIDGE);
    }
    if let Some(ref props) = session_props {
        sb.ro_bind(props, "/data/raydo.properties");
    }
    if jdwp_enabled {
        if let Some(path) = &jdwp_control {
            sb.rw_bind(path, "/data/jdwp-control.sock");
            sb.env("RAYDO_JDWP_SOCKET", "/data/jdwp-control.sock");
        }
    }
    sb.env(
        "LD_PRELOAD",
        "/data/shim/libartshim.so:/data/app/libacosart.so:/data/libraydohw.so:/data/lib/libacos_binder_driver.so",
    );
    sb.env("RAYDOART_LOAD", "libandroid_runtime.so");
    sb.env("E3G_SOCK", "/data/raydo-launch.sock");
    // MPROC2 step 3a: the primary app process names itself in the driver's
    // connection handshake, so the peer can put its tag on every binder handle
    // it imports. Secondary processes get their own tag from the spawn path
    // (`spawn <tag>`), never from this env.
    sb.env("RAYDO_PROCESS_TAG", "0");
    if let Some(primary_abi) = primary_layout.primary_cpu_abi.as_deref() {
        sb.env("RAYDOLAUNCH_PRIMARY_ABI", primary_abi);
    }
    sb.env("RAYDOLAUNCH_NATIVE_LIB_DIR", &primary_layout.native_dir);
    sb.env("RAYDOLAUNCH_NATIVE_LIB_ROOT_DIR", &primary_layout.root_dir);
    sb.env(
        "RAYDOLAUNCH_NATIVE_LIB_REQUIRES_ISA",
        if primary_layout.requires_isa() { "1" } else { "0" },
    );
    if primary_translated {
        sb.env("RAYDOLAUNCH_TRANSLATED", "1");
        sb.env("RAYDOLAUNCH_INSTRUCTION_SET", &primary_layout.isa);
    }
    sb.env("RAYDO_PROCESS_NAME", &package);
    sb.env("RAYDO_CONTROL_SESSION", &control_session);
    sb.env("RAYDO_CONTROL_GENERATION", "0");
    sb.env("RAYDOLAUNCH_RESUME_MS", &resume_ms.to_string());
    if std::env::var_os("RAYDOLAUNCH_WAIT_FOR_DEBUGGER").is_some() {
        sb.env("RAYDOLAUNCH_WAIT_FOR_DEBUGGER", "1");
    }
    // LAUNCHEXTRAS: the host-built Intent bytes, unmarshalled by the guest's
    // first `LaunchActivityItem` (never rebuilt there from loose fields).
    if let Some(hex) = &launch_intent_hex {
        sb.env("RAYDOLAUNCH_INTENT_BYTES", hex);
    }
    // ADR-0029 item 1: the framework initializers the attached modules declare
    // (`ModuleManifest::process_initializers`). On a device the mainline
    // module's own process installs them before any app starts; Raydo has no such
    // process, so the guest runs the same call once, before the app boots. The
    // list is the attached set's own promise (never a guess, never a per-module
    // switch here): `class#method#manager`, ';'-separated.
    if !session_process_initializers.is_empty() {
        let wire = session_process_initializers
            .iter()
            .map(raydo_services::module::ProcessInitializer::wire)
            .collect::<Vec<_>>()
            .join(";");
        sb.env("RAYDOLAUNCH_INITIALIZERS", &wire);
    }
    // Display geometry the guest boots at. Forwarded only when the caller set
    // it (`raydo-art launch --width …`, or the engine's `RAYDO_ART_*`), so the
    // default guest is unchanged and the reference-device baselines keep
    // their exact numbers. `RAYDOLAUNCH_SCREEN_LAYOUT` below stays the host's
    // WMS value.
    let geometry = [
        ("RAYDOLAUNCH_WIDTH", opts.width),
        ("RAYDOLAUNCH_PANEL_HEIGHT", opts.panel_height),
        ("RAYDOLAUNCH_DENSITY", opts.density_dpi),
        ("RAYDOLAUNCH_STATUS_INSET", opts.status_inset),
        ("RAYDOLAUNCH_NAV_INSET", opts.nav_inset),
    ];
    sb.env("RAYDOLAUNCH_WM_INSETS", &opts.insets);
    let defaults = (1080u32, 2400u32, 420u32, 128u32, 63u32);
    let current = (
        opts.width,
        opts.panel_height,
        opts.density_dpi,
        opts.status_inset,
        opts.nav_inset,
    );
    if current != defaults {
        eprintln!(
            "raydo-art: launch: display {}x{}@{} status={} nav={} (caller geometry)",
            opts.width, opts.panel_height, opts.density_dpi, opts.status_inset, opts.nav_inset
        );
    }
    for (var, value) in geometry {
        sb.env(var, &value.to_string());
    }
    // W47: the guest's bind/launch Configuration must carry the same
    // screen-layout size/long bits as the WMS `MergedConfiguration`.
    // Without them (`screenLayout` left at 0) `ResTable_config` selected the
    // `values-xlarge` dimens (dialog_min_width_minor 72% instead of 95%), so a
    // WRAP_CONTENT dialog measured 776 px instead of the stock 1024 px.
    sb.env(
        "RAYDOLAUNCH_SCREEN_LAYOUT",
        &raydo_services::wms::REFERENCE_SCREEN_LAYOUT.to_string(),
    );
    let app_locale = live
        .locale
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .application_locales(&package, 0)
        .map(str::to_string);
    let system_locale = live
        .wms
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .locale()
        .map(str::to_string);
    let effective_locale =
        raydo_wm::wms::effective_locale(app_locale.as_deref(), system_locale.as_deref())
            .unwrap_or_else(|| "en-US".to_string());
    sb.env("RAYDOLAUNCH_LOCALE", &effective_locale);
    sb.env("RAYDOLAUNCH_FONT_SCALE", &system_font_scale(&live).to_string());
    sb.env(
        "RAYDOLAUNCH_INITIAL_ROTATION",
        &shared_rotation.load(Ordering::Relaxed).to_string(),
    );
    // ROT2: the Activity's `android:configChanges` bitmask, resolved from the
    // binary manifest the way `PackageParser.getActivityConfigChanges` builds it
    // (declared bits + the forced `CONFIG_MCC|CONFIG_MNC`). `LaunchMain` puts it
    // on the `ActivityInfo` it hands `Activity.attach`, so
    // `ActivityInfo.configChanges` is the manifest's value instead of a
    // hardcoded 0 — that field is what `ActivityRecord
    // .getRealConfigChanged()` compares when a rotation has to decide between a
    // re-create (`ActivityRelaunchItem`) and `onConfigurationChanged`.
    // PERF-REL3c: read from the source APK (`opts.apk`), not the staged copy
    // above. The staged file is a byte copy of it made earlier in this launch, so
    // the facts are the same, and the cached facts answer without another open of
    // a fresh per-run path (a cache miss that opened the APK on every launch).
    let launcher =
        raydo_services::manifest_resolve::launch_activity(&opts.apk, &opts.intent).ok();
    let config_changes = launcher.as_ref().map_or(0, |l| l.config_changes);
    sb.env("RAYDOLAUNCH_CONFIG_CHANGES", &config_changes.to_string());
    let soft_input_mode = launcher.as_ref().map_or(0, |l| l.soft_input_mode);
    sb.env("RAYDOLAUNCH_SOFT_INPUT_MODE", &soft_input_mode.to_string());
    let activity_soft_input_modes = launcher
        .as_ref()
        .map(activity_soft_input_mode_table)
        .unwrap_or_default();
    sb.env(
        "RAYDOLAUNCH_ACTIVITY_SOFT_INPUT_MODES",
        &activity_soft_input_modes,
    );
    let activity_config_changes = launcher
        .as_ref()
        .map(|l| {
            l.activity_config_changes
                .iter()
                .map(|(class, bits)| format!("{class}={bits}"))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    sb.env("RAYDOLAUNCH_ACTIVITY_CONFIG_CHANGES", &activity_config_changes);
    let activity_themes = launcher
        .as_ref()
        .map(activity_theme_table)
        .unwrap_or_default();
    sb.env("RAYDOLAUNCH_ACTIVITY_THEMES", &activity_themes);
    if std::env::var_os("E3G_DEBUG").is_some() {
        sb.env("E3G_DEBUG", "1");
    }
    // K3c: the app's own `<provider>` declarations for the bind request's
    // `ProviderInfoList`. A real `AMS.generateApplicationProvidersLocked`
    // queries `queryContentProviders(processName, uid, …)`, so a provider whose
    // `android:process` names another process is *not* in this process's list;
    // the same filter is applied here from the APK's parsed manifest (the host
    // `PackageParser` equivalent, `pms::PmsState`). The framework's
    // `ActivityThread.installContentProviders` then creates them, which is the
    // stock order (after `attachBaseContext`, before `Application.onCreate`).
    //
    // K3d: the last field is the provider's own `<meta-data>`, so the
    // `ProviderInfo` the framework hands to `ContentProvider.attachInfo` carries
    // the `Bundle` its manifest declares (the same values PMS answers with
    // `GET_META_DATA`). Format: `name=type+value` entries joined with `;`,
    // `|`, `;`, `=` and newlines escaped by [`meta_spec_escape`]; types are
    // `s`tring, `i`nt (also a resource reference id), `b`ool, `f`loat.
    //
    // Fidelity note: AMS builds this list with
    // `queryContentProviders(process, uid, STOCK_PM_FLAGS | GET_PROVIDERS)`,
    // which does *not* ask for metadata, so a device's bind `ProviderInfo` has
    // `metaData == null` and providers read their metadata back through
    // `Context.getPackageManager()` (which is what `FileProvider`,
    // `androidx.startup` and Sentry do, and what PMS served above). Raydo sends
    // the declared entries here as well: it only ever exposes what the app's own
    // manifest says, and it keeps `ProviderInfo.metaData` truthful for a
    // provider that reads it from `attachInfo`.
    let provider_spec = installed.as_ref().map_or_else(String::new, |state| {
        provider_spec_of(state, &state.app().process_name)
    });
    // K3 shipped this OFF because two gaps downstream of the delivery made it a
    // net regression. Both are fixed, so delivery is the default (K4
    // results/compat/K4.md):
    //   1. K3d (E5.8): manifest `<meta-data>` is parsed and served as the
    //      `PackageItemInfo.metaData` Bundle under `GET_META_DATA`
    //      (`FileProvider`'s `android.support.FILE_PROVIDER_PATHS`,
    //      androidx.startup's initializer list, Sentry's `io.sentry.*`), and the
    //      PMS publishes the APK path the guest can open so
    //      `getResourcesForApplication`/`loadXmlMetaData` work;
    //   2. K3e (E5.9): the userspace binder driver no longer splits a `BR_*`
    //      command when it crosses libbinder's 256-byte read buffer, which is
    //      what made `publishContentProviders` with >=7 provider binders die
    //      with `BinderProxy.transactNative` "Unknown error".
    // Measured on the 42-app corpus: ON is >= OFF at every rung with zero
    // per-app regressions (first frame 17 vs 14, tap 9 vs 8).
    // `RAYDO_ART_APP_PROVIDERS=off` restores K3's behaviour for A/B.
    let app_providers_on = std::env::var("RAYDO_ART_APP_PROVIDERS")
        .map(|v| !matches!(v.trim(), "0" | "off" | "false" | "no"))
        .unwrap_or(true);
    if !provider_spec.is_empty() {
        if app_providers_on {
            eprintln!(
                "raydo-art: launch: app providers {} (bind ProviderInfoList; framework installContentProviders)",
                provider_spec.lines().count()
            );
            sb.env("RAYDOLAUNCH_PROVIDERS", &provider_spec);
        } else {
            eprintln!(
                "raydo-art: launch: app providers {} NOT delivered (RAYDO_ART_APP_PROVIDERS is off; K3 §2)",
                provider_spec.lines().count()
            );
        }
    }
    // K3d: the `<application>`'s own `<meta-data>`, delivered on the bind
    // request's `ApplicationInfo` (`LoadedApk.makeApplication` hands that object
    // to the app, and `context.getApplicationInfo().metaData` reads it).
    if let Some(state) = &installed {
        if !state.app().meta_data.is_empty() {
            eprintln!(
                "raydo-art: launch: application meta-data {} (bind ApplicationInfo.metaData)",
                state.app().meta_data.len()
            );
            sb.env("RAYDOLAUNCH_APP_META", &meta_spec(&state.app().meta_data));
        }
        if !state.app().split_names.is_empty() {
            sb.env("RAYDOLAUNCH_SPLIT_NAMES", &state.app().split_names.join(","));
            sb.env(
                "RAYDOLAUNCH_SPLIT_DIRS",
                &state.app().split_source_dirs.join(":"),
            );
            if let Some(loaders) = &state.app().split_class_loader_names {
                let encoded: Vec<&str> = loaders
                    .iter()
                    .map(|l| l.as_deref().unwrap_or(""))
                    .collect();
                sb.env("RAYDOLAUNCH_SPLIT_CLASSLOADERS", &encoded.join(","));
            }
            if state.app().private_flags
                & raydo_apk::manifest::PRIVATE_FLAG_ISOLATED_SPLIT_LOADING
                != 0
            {
                sb.env("RAYDOLAUNCH_ISOLATED_SPLITS", "1");
                if let Some(deps) = &state.app().split_dependencies {
                    let encoded = deps
                        .iter()
                        .map(|(k, vals)| {
                            let rhs = vals
                                .iter()
                                .map(i32::to_string)
                                .collect::<Vec<_>>()
                                .join(",");
                            format!("{k}={rhs}")
                        })
                        .collect::<Vec<_>>()
                        .join(";");
                    sb.env("RAYDOLAUNCH_SPLIT_DEPS", &encoded);
                }
            }
            let comp_splits = state
                .primary()
                .manifest
                .component_splits
                .iter()
                .map(|(cls, split)| format!("{cls}={split}"))
                .collect::<Vec<_>>()
                .join(";");
            if !comp_splits.is_empty() {
                sb.env("RAYDOLAUNCH_COMPONENT_SPLITS", &comp_splits);
            }
        }
        if !state.app().shared_library_infos.is_empty() {
            sb.env(
                "RAYDOLAUNCH_SHARED_LIBRARY_INFOS",
                &raydo_services::shared_libraries::encode_shared_library_infos(
                    &state.app().shared_library_infos,
                ),
            );
        }
        if !state.app().shared_library_files.is_empty() {
            sb.env(
                "RAYDOLAUNCH_SHARED_LIBRARY_FILES",
                &state.app().shared_library_files.join(":"),
            );
        }
    }
    if std::env::var_os("RAYDOLAUNCH_PROBE").is_some() {
        sb.env("RAYDOLAUNCH_PROBE", "1");
    }
    // R2 W6: forward the geometry trace switch (DisplayMetrics, Configuration,
    // WindowMetrics, decor size, ViewRootImpl frame) to the guest. Read-only;
    // the guest writes `<run>/geometry-trace.txt` and prints `RAYDOGEO` lines.
    if std::env::var_os("RAYDOLAUNCH_GEOM_TRACE").is_some() {
        sb.env("RAYDOLAUNCH_GEOM_TRACE", "1");
    }
    // R3: the deliberate-crash seam (`segv`/`abort`/`thread`) and the crash
    // dump's off switch. Diagnostic only; nothing else reads either name.
    if let Ok(mode) = std::env::var("RAYDOLAUNCH_CRASH_TEST") {
        sb.env("RAYDOLAUNCH_CRASH_TEST", &mode);
    }
    // CR1FIX2 #1: diagnostic seam, the decor reports no attached root.
    if std::env::var_os("RAYDOLAUNCH_TEST_WINDOW_NO_ROOT").is_some() {
        sb.env("RAYDOLAUNCH_TEST_WINDOW_NO_ROOT", "1");
    }
    // CR1FIX2 #3: test-only seam, a splash-style fixture waits this long between
    // `super.onCreate()` and `finish()`. Unset in normal runs (no delay).
    if let Ok(v) = std::env::var("RAYDO_TEST_FINISH_DELAY_MS") {
        sb.env("RAYDO_TEST_FINISH_DELAY_MS", &v);
    }
    if let Ok(v) = std::env::var("RAYDOART_CRASH_DUMP") {
        sb.env("RAYDOART_CRASH_DUMP", &v);
    }
    // G3d: libc's GWP-ASan sampling allocator is off for guests by default. Its
    // sampled backtrace goes through bionic's `android_unsafe_frame_pointer_chase`,
    // which reads past the top stack page on a frame-pointer-free guest stack
    // (SIGSEGV SEGV_ACCERR inside libc, R3/G3d). Off unless asked; see
    // `gwp_asan_guest_env`.
    for (key, value) in crate::gwp_asan_guest_env(
        |k| std::env::var(k).ok(),
        std::env::var("RAYDO_ART_GWP_ASAN").ok().as_deref(),
    ) {
        sb.env(&key, &value);
    }
    // H2: the guest-side post-first-frame release hook (ON by default; the
    // guest treats `RAYDO_ART_EARLY_GC=0` as off). Forward only the host value
    // so an unset variable means "default".
    for knob in [ENV_ART_EARLY_GC, ENV_ART_GC_DELAY_MS] {
        if let Ok(v) = std::env::var(knob) {
            sb.env(knob, &v);
        }
    }
    // H15 diagnostic: name the ANIMATION-queue callbacks that keep drawing after
    // the first frame (`RAYDOLAUNCH TRACE` cannot show them: they run inside
    // Choreographer.doFrame, not as handler messages). Forwarded only when the
    // caller set it, so the default guest payload is unchanged.
    if std::env::var_os("P10_PROBE_ANIM_TRACE").is_some() {
        sb.env("P10_PROBE_ANIM_TRACE", "1");
    }
    // W5: keep the guest's main looper alive for N ms after `activity-resumed`
    // so the first traversal's draw (lockCanvas -> queueBuffer -> BLAST) can be
    // observed. Diagnostic only; the stop point is unchanged.
    if std::env::var_os("RAYDOLAUNCH_HOLD_MS").is_none() {
        // Interactive sessions keep the real looper alive and publish a live
        // view-tree sample instead of quitting after `activity-resumed`.
        if interactive || shell_serve {
            sb.env("RAYDOLAUNCH_LIVE_PROBE", "1");
        }
    }
    if let Ok(hold) = std::env::var("RAYDOLAUNCH_HOLD_MS") {
        sb.env("RAYDOLAUNCH_HOLD_MS", &hold);
        // A hold is the one-shot diagnostic mode; the live probe is the
        // interactive one. The guest checks the probe first, so they cannot
        // conflict even if both are set.
        if interactive || shell_serve {
            sb.env("RAYDOLAUNCH_LIVE_PROBE", "1");
        }
    }
    // W9: forward the guest-HW diagnostic switch so the gralloc shim's
    // `allocate`/`lock` line reaches the launch log (W7 could not see it because
    // the guest env is cleared and the launcher did not forward the variable).
    if std::env::var_os("RAYDOART_HW_VERBOSE").is_some() {
        sb.env("RAYDOART_HW_VERBOSE", "1");
    }
    // P12 (owner decision 2026-11-12): strict settle is **event-only**. The
    // P11 `RAYDO_STRICT_SETTLE=quiet` escape hatch is deleted, so the variable is
    // not forwarded and has no effect; a caller that still sets it is told once.
    if std::env::var_os("RAYDO_STRICT_SETTLE").is_some() {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            eprintln!(
                "raydo-art: RAYDO_STRICT_SETTLE is ignored: strict settle is event-only since P12"
            );
        });
    }
    if let Ok(value) = std::env::var("RAYDO_STRICT_SETTLE_HORIZON_MS") {
        sb.env("RAYDO_STRICT_SETTLE_HORIZON_MS", &value);
    }
    // P12: the per-session animation choice is a launch-time property. The
    // guest applies it with `ValueAnimator.setDurationScale` and the host WMS
    // reports the same value from `getCurrentAnimatorScale`; both are the real
    // framework's own two delivery points for `animator_duration_scale`.
    // `transition_animation_scale`/`window_animation_scale` are WMS-side on a
    // device; Raydo's WMS runs no transition animations, so there is nothing to
    // scale beyond the app-side animator scale.
    sb.env("RAYDO_ANIMATIONS", opts.animations.as_str());
    if let Some(launch) = &opts.instrumentation {
        let args: Vec<String> = launch
            .args
            .iter()
            .map(|(key, value)| format!("{}=s{}", meta_spec_escape(key), meta_spec_escape(value)))
            .collect();
        sb.env("RAYDOLAUNCH_INSTRUMENTATION", &launch.component);
        sb.env("RAYDOLAUNCH_INSTRUMENTATION_ARGS", &args.join(";"));
    }
    sb.env("RAYDOLAUNCH_THEME", theme);
    sb.env("RAYDOLAUNCH_TARGET_SDK", &target_sdk.to_string());
    if network_security_config_res > 0 {
        sb.env(
            "RAYDOLAUNCH_NETWORK_SECURITY_CONFIG_RES",
            &network_security_config_res.to_string(),
        );
    }
    // K5 / K4 / ADR-0029 `security.keystore`: `real` enables the software
    // AndroidKeyStore JCA provider eagerly (`RAYDO_ART_KEYSTORE=on`); explicit
    // `off` forwards `off` (diagnostic-off provider) and suppresses inherited
    // host env; omitting the module leaves the variable unset so the guest
    // installs only the lightweight first-use provider hook (honest
    // `AndroidKeyStore not found` until a real authenticated use attaches the
    // module). An inherited legacy non-empty value is forwarded as before.
    if let Some(v) = &keystore_env {
        sb.env(raydo_services::modules::keystore::KEYSTORE_ENV, v);
    }
    // K5b: the keystore probe's mode and its list of paths to reach for
    // (`fixtures/apps/keystore-probe`). Test-only names: nothing else reads
    // them, and an unset variable leaves the guest environment unchanged.
    for knob in ["RAYDO_ART_KEYPROBE_MODE", "RAYDO_ART_KEYPROBE_TARGETS"] {
        if let Ok(v) = std::env::var(knob) {
            sb.env(knob, &v);
        }
    }
    raydo_services::animation::set_enabled(opts.animations.is_on());
    set_animations_state(opts.animations.is_on());
    crate::watchdog::note_guest_priority_gap("launch");
    // Z4 (research seam): each forked guest writes its stdout/stderr to its own
    // session FIFO, so the per-session probe parser sees only that child's
    // lines (`RAYDOPROBE`, markers) — the zygote's stdout is launcher 0's.
    let guest_fifo = session_dir.as_ref().map(|d| d.join("guest.fifo"));
    if let Some(fifo) = &guest_fifo {
        let _ = fs::remove_file(fifo);
        let c = std::ffi::CString::new(fifo.to_string_lossy().to_string())
            .map_err(|e| Error::Layout(e.to_string()))?;
        if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
    }
    let dalvik = "/system/apex/com.android.art/bin/dalvikvm64";
    // Z4 (research seam): a foreign-guest session starts a tombstone process
    // inside its own cgroup/namespaces and waits for the zygote child that
    // connects to its sockets. `/system/bin/sleep` is the sysroot's own toybox
    // applet, so nothing is downloaded or fabricated.
    // Z5 (research seam, `RAYDO_ZYGOTE_NO_STUB=1`, OFF by default): the same
    // foreign-guest session with **no guest-side tombstone at all** — the
    // per-session liveness token is a bare host `sleep` that carries no bwrap,
    // no mount view and no `LD_PRELOAD` (Z4 §6.1: the 9.4 MiB/session stub is a
    // research artefact, a product would wait on an `Option<Child>` plus a
    // session-owned liveness source). Only meaningful together with
    // `RAYDO_ZYGOTE_SESSION`, so the production path cannot reach it.
    let no_stub = session_dir.is_some()
        && zygote_app.is_none()
        && std::env::var_os("RAYDO_ZYGOTE_NO_STUB").is_some();
    let cmd = match (&session_dir, &zygote_app) {
        (Some(_), None) if no_stub => {
            let mut c = Command::new("/bin/sleep");
            c.arg("1800");
            c
        }
        (Some(_), None) => sb.command("/system/bin/sleep", &["1800".to_string()])?,
        _ => sb.command(dalvik, &argv)?,
    };
    let relay_pid_file = crate::spike_net::relay_arm_active()
        .then(|| crate::spike_net::guest_pid_file(run.relay_dir()));
    if let Some(path) = &relay_pid_file {
        remove_stale_guest_pid(path)?;
    }
    crate::stage("guest-exec");
    let started = Instant::now();
    // S5: a proven memory/pids cgroup scope, and the guest seccomp filter
    // (fail-closed, exactly as on the `run`/`verify` route).
    let scope_info = std::fs::canonicalize(run.path())
        .unwrap_or_else(|_| run.path().to_path_buf())
        .join("cgroup");
    let (mut child, mut cgroup) = crate::cgroup::spawn_scoped(
        crate::cgroup::MemoryLimits::from_env()?,
        scope_info,
        &cmd,
        |c| {
            unsafe {
                c.pre_exec(move || {
                    libc::prctl(
                        libc::PR_SET_PDEATHSIG,
                        libc::SIGKILL as libc::c_ulong,
                        0,
                        0,
                        0,
                    );
                    let core = libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    };
                    libc::setrlimit(libc::RLIMIT_CORE, &core);
                    let nofile = libc::rlimit {
                        rlim_cur: 4096,
                        rlim_max: 4096,
                    };
                    libc::setrlimit(libc::RLIMIT_NOFILE, &nofile);
                    // The launcher's memory backstops bound raydo-art, never ART.
                    crate::watchdog::relax_child_limits();
                    // init.rc: setrlimit nice 40 40 (host best-effort; see watchdog).
                    crate::watchdog::apply_init_rlimit_nice();
                    Ok(())
                });
            }
            c.process_group(0);
            if std::env::var_os("RAYDOLAUNCH_INTERACTIVE").is_some() || shell_serve {
                c.stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
            } else {
                c.stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
            }
        },
    )?;
    let pid = child.id() as i32;
    // On the relay arm the launcher's child is the `raydo-netd run` proxy; the
    // guest session (bwrap + dalvikvm) is the supervisor's child. Report and
    // monitor the real guest group so `pidof`/JDWP and teardown see the guest.
    let guest_pid = if session_dir.is_none() {
        let Some(uid) = primary_uid else {
            return Err(Error::Layout(format!(
                "primary package {package} has no package-manager uid"
            )));
        };
        let listener_pid = if let Some(path) = &relay_pid_file {
            match wait_guest_pid(&mut child, path) {
                Ok(pid) => pid,
                Err(error) => {
                    cgroup.kill();
                    return Err(error);
                }
            }
        } else {
            pid
        };
        authorized_listeners.register(listener, 0, package.clone(), uid, Some(listener_pid));
        listener_pid
    } else {
        pid
    };
    crate::stage("guest-spawned");
    if let (Some(gate), Some(policy)) = (&webview_gate, &webview_network) {
        let mut policy = policy.clone();
        policy.netd_socket = Some(raydo_netd::client::socket_path());
        policy.session = net_session_id
            .as_deref()
            .map(crate::spike_net::net_session_name);
        policy.dns = Some(sockets.0.join("dnsproxyd"));
        policy.guest_pid = u32::try_from(guest_pid).ok();
        policy.egress_bin = Some(PathBuf::from(crate::spike_net::netd_bin()));
        gate.set_network(Some(policy));
    }
    // Bounded capture (R1): a guest that loops on printf costs at most the cap.
    let cap = stream_cap_from_env();
    let (otx, orx) = mpsc::channel::<(u8, TailBuffer)>();
    // MERGEFIX: one construction, and it is wired to ATMS's `top_process`.
    // The merge of main (PERF4's probe state + wake) into modules (MPROC5's
    // per-process samples) kept **both** declarations: the wired one was
    // immediately shadowed by `ProbeState::default()`, whose own
    // `top_process` Arc nothing ever writes. Every session then served the
    // primary process's sample, so a cross-process launch (`mproc3`) never saw
    // the second process's window and its log/probe lines looked absent.
    let probe_state = Arc::new(std::sync::Mutex::new(ProbeState::for_session_with_id(
        Arc::clone(&live.top_process),
        control_session.clone(),
    )));
    // PERF4: the probe state uses the wake the peer thread already signals, so
    // one condvar covers both fact sources (a parsed guest sample and an applied
    // transaction). Nothing has subscribed to `ProbeState::default()`'s own wake
    // yet, so replacing it here cannot strand a waiter.
    {
        let mut guard = probe_state.lock().unwrap_or_else(|e| e.into_inner());
        guard.wake = Arc::clone(&settle_change);
        guard.prompts = Some(Arc::clone(&live.prompts));
    }
    // W59: one trace sink for the whole interactive session. The guest's looper
    // lines and the host's tap markers share `started`, so the two clocks are
    // directly comparable (both are the same CLOCK_MONOTONIC on this host).
    if interactive {
        if let Some(path) = std::env::var_os("RAYDO_ART_INPUT_TRACE") {
            let path = PathBuf::from(path);
            if let Some(sink) = TraceSink::open(&path, started) {
                probe_state.lock().unwrap_or_else(|e| e.into_inner()).trace = Some(sink);
            }
        }
    }
    // Z4: launcher 0's spawned process is the zygote; its own stdout (the
    // pre-fork log) is not the guest's channel any more, so drain it to a file
    // and parse probes from the session FIFO instead.
    if guest_fifo.is_some() && zygote_app.is_some() {
        if let Some(mut pipe) = child.stdout.take() {
            std::thread::spawn(move || {
                let _ = crate::capture::drain_to_tail(&mut pipe, 1 << 20);
            });
        }
    }
    let out_tee = std::env::var_os("RAYDOLAUNCH_GUEST_STDOUT_FILE").map(PathBuf::from);
    let out_pipe: Box<dyn std::io::Read + Send> = match &guest_fifo {
        Some(fifo) => Box::new(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(fifo)
                .map_err(Error::Io)?,
        ),
        None => Box::new(child.stdout.take().expect("piped stdout")),
    };
    let otx2 = otx.clone();
    let probe_for_out = Arc::clone(&probe_state);
    let compositor_for_probe = Arc::clone(&live.compositor);
    let stdout_eof = {
        let state = probe_state.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(&state.stdout_eof)
    };
    let out_thread = std::thread::spawn(move || {
        let buf = if interactive || shell_serve {
            match out_tee {
                Some(path) => drain_tee_lines(
                    out_pipe,
                    cap,
                    &path,
                    probe_for_out,
                    Some(compositor_for_probe),
                    0,
                    0,
                ),
                None => {
                    drain_stdout_lines(out_pipe, cap, probe_for_out, Some(compositor_for_probe), 0)
                }
            }
        } else {
            // Diagnostic: keep the whole stream on disk (`RAYDOLAUNCH_GUEST_STDOUT_FILE`)
            // as well as the bounded tail, so a large guest dump survives.
            match out_tee {
                Some(path) => drain_tee(out_pipe, cap, &path),
                None => crate::capture::drain_to_tail(out_pipe, cap),
            }
        };
        stdout_eof.store(true, std::sync::atomic::Ordering::Release);
        let _ = otx2.send((0, buf));
    });
    let err_pipe = child.stderr.take().expect("piped stderr");
    let err_tee = std::env::var_os("RAYDOLAUNCH_GUEST_STDERR_FILE").map(PathBuf::from);
    let probe_for_err = Arc::clone(&probe_state);
    let stderr_eof = Arc::clone(
        &probe_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stderr_eof,
    );
    let err_thread = std::thread::spawn(move || {
        let buf = drain_stderr_lines(err_pipe, cap, err_tee.as_deref(), probe_for_err);
        stderr_eof.store(true, std::sync::atomic::Ordering::Release);
        let _ = otx.send((1, buf));
    });

    // The launcher's own ceiling (RAYDO_ART_RSS_MAX, default 2 GiB).
    let dog = MemoryWatchdog::from_env();
    if let Some(d) = &dog {
        d.arm_process_group(guest_pid);
    }

    let mut timed_out = false;
    // W10: the interactive session replaces the one-shot wait loop. The guest
    // is already spawned with the live probe; `interactive_serve` waits for the
    // Activity + first C1 buffer, prints the ready line on the launcher's
    // stdout, then serves `tree` / `screenshot` / `tap` / `key` / `logs` /
    // `close` (line-JSON, one reply per command) until the caller closes it.
    let mut interactive_clean = false;
    let mut interactive_timed_out = false;
    let status = if interactive || shell_serve {
        let frames_dir = out.join("live-frames");
        let shell_apks: Vec<PathBuf> = std::iter::once(opts.apk.clone())
            .chain(opts.extra_apks.iter().cloned())
            .collect();
        let shell_splits: Vec<PathBuf> = opts.split_apks.clone();
        let shell_instrumentation = opts
            .instrumentation
            .as_ref()
            .map(|launch| launch.run.clone());
        let dead = interactive_serve(
            opts.density_dpi,
            &boot_image_report,
            &mut child,
            guest_pid,
            &mut cgroup,
            &live,
            &probe_state,
            permission_store.clone(),
            ctx.clone(),
            crx,
            probe_fifo,
            started,
            opts.timeout,
            &frames_dir,
            &staging,
            &out,
            &package,
            activity.as_deref(),
            dog.as_ref(),
            // W22: a live snapshot of the logd sink, so `assert_log` can read
            // the guest's own log while the session is running.
            &logd,
            // VIEW1a: where the live-view stream socket is bound (VIEW1c: its
            // own host-only directory, never mounted into the guest).
            &view_dir.0,
            // ADR-0029 item 4: the attached set and the live-op channel.
            &session_module_rows,
            session_has_home,
            theme,
            webview_real,
            &service_control,
            // MPROC4 step 3b: the session's secondary processes.
            &mut secondary_pool,
            spawn_rx,
            // U3: the shared display rotation and orientation request wake.
            shared_rotation_for_serve,
            orientation_rx,
            // MPROC5c: the idle kill's timeout (`0` disables it).
            Duration::from_secs(opts.idle_kill_secs),
            &primary_layout.abi,
            primary_translated,
            &app_data,
            shell_apks,
            shell_splits,
            control_session.clone(),
            opts.animations.as_str(),
            shell_instrumentation,
            shell_serve,
            &mut crate::hot_reload::Reloader::new(
                root.clone(),
                apk.clone(),
                package_dir.clone(),
                package.clone(),
            ),
        );
        // The session is over however it ended: nothing serves the viewer's
        // staged uploads any more.
        live.picker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .release_staged();
        match dead {
            Ok(end) => {
                interactive_clean = end.clean;
                interactive_timed_out = end.timed_out;
                if interactive_timed_out {
                    timed_out = true;
                }
                end.status
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Io(e));
            }
        }
    } else {
        loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) => {}
                Err(e) => {
                    let _ = child.kill();
                    return Err(Error::Io(e));
                }
            }
            if let Some(launch) = &opts.instrumentation {
                // The test APK's own activities (ActivityScenario's
                // `EmptyActivity`) run in that package's process.
                while let Ok(request) = spawn_rx.try_recv() {
                    secondary_pool.spawn(&request, &probe_state, Arc::clone(&live.compositor));
                }
                for record in secondary_pool.reap(&probe_state) {
                    eprintln!("raydo-art: launch: secondary process ended: {record}");
                }
                // AOSP: `finishInstrumentationLocked` force-stops the target.
                if launch.run.finished() {
                    unsafe {
                        libc::kill(-pid, libc::SIGKILL);
                        libc::kill(pid, libc::SIGKILL);
                    }
                    cgroup.kill();
                    interactive_clean = true;
                    break child.wait().ok();
                }
            }
            if let Some(d) = &dog {
                if d.trip().is_some() {
                    let _ = child.wait();
                    break None;
                }
            }
            if started.elapsed() >= opts.timeout {
                timed_out = true;
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                    libc::kill(pid, libc::SIGKILL);
                }
                cgroup.kill();
                let _ = child.wait();
                break None;
            }
            cgroup.sample();
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    // The guest has ended (or was killed by the timeout/watchdog). Nothing
    // else may keep the peer thread alive, and nothing may outlive the guest
    // inside its scope. Both actions are idempotent and happen before any
    // capture/join, which is what bounds teardown after a guest death.
    stop.store(true, Ordering::Release);
    // Wake the peer's idle wait: an idle session may be asleep until a deadline
    // that will never come.
    peer_wakeup.wake();
    // MPROC4 step 3b: a secondary process never outlives the session (its whole
    // cgroup scope goes, exactly like the primary's).
    secondary_pool.shutdown();
    // The peer is asleep in `poll(2)`: an idle session has no timer to notice
    // `stop`, so wake it (the byte is the edge, the flag is the decision).
    delivery_wake.wake();
    cgroup.sample();
    if status.is_some() {
        cgroup.kill();
    }
    let wall_ms = started.elapsed().as_millis() as u64;
    note_stage("guest-exit");

    let mut stdout_buf = TailBuffer::with_cap(cap);
    let mut stderr_buf = TailBuffer::with_cap(cap);
    for _ in 0..2 {
        match orx.recv_timeout(Duration::from_secs(3)) {
            Ok((0, b)) => stdout_buf = b,
            Ok((_, b)) => stderr_buf = b,
            Err(_) => break,
        }
    }
    let _ = out_thread.join();
    let _ = err_thread.join();
    note_stage("teardown-streams");
    let batch = logd.finish_capped();
    note_stage("teardown-logd");
    let log_stats = batch.stats;
    let log_first_dropped = batch.first_dropped.clone();
    let logs = batch.entries;
    let stdout = stdout_buf.to_text();
    let stderr = stderr_buf.to_text();
    // Bound the peer join: `stop` alone is enough unless the peer is wedged in
    // a service handler. A missing summary becomes the default (no delivered
    // bind), never a blocked `launch`.
    let summary = match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(s) => {
            let _ = peer_thread.join();
            note_stage("teardown-peer");
            s
        }
        Err(_) => {
            drop(peer_thread);
            PeerSummary::default()
        }
    };

    let marker_path = staging.join("application-created.marker");
    crate::stage("teardown");
    let marker = fs::read_to_string(&marker_path).ok();
    let activity_marker = fs::read_to_string(staging.join("activity-resumed.marker")).ok();
    let activity_failed_marker =
        fs::read_to_string(staging.join("activity-not-resumed.marker")).ok();
    // The framework's own main-thread trace, paired: a `>>>>> Dispatching`
    // line for 110 (BIND_APPLICATION) or 159 (EXECUTE_TRANSACTION) followed by
    // its `<<<<< Finished` line — i.e. the real handler ran to completion.
    let mut looper_trace: Vec<String> = Vec::new();
    let mut pending = false;
    for line in stdout.lines() {
        let Some(line) = line.strip_prefix("RAYDOLAUNCH TRACE ") else {
            continue;
        };
        if line.starts_with(">>>>> Dispatching") && line.contains("android.app.ActivityThread") {
            pending = line.ends_with(": 110") || line.ends_with(": 159");
            if pending {
                looper_trace.push(line.to_string());
            }
        } else if pending && line.starts_with("<<<<< Finished") {
            looper_trace.push(line.to_string());
            pending = false;
        }
    }
    // Copy staging artefacts to --out when they differ.
    for name in [
        "launch.json",
        "application-created.marker",
        "activity-resumed.marker",
        "activity-not-resumed.marker",
        "unsupported.jsonl",
    ] {
        let from = staging.join(name);
        let to = out.join(name);
        if from.is_file() && from != to {
            let _ = fs::copy(&from, &to);
        }
    }
    let guest_ok = status.map(|s| s.success()).unwrap_or(false);
    // bwrap re-exits with 128+signal when the guest died from a signal; undo
    // that remap so the structured outcome names the guest's real signal.
    let (mut guest_exit, mut guest_signal) = split_exit_status(status);
    // The interactive session ends by killing its guest (the host owns the
    // lifetime, exactly as AMS does): that SIGKILL is not a guest crash.
    if interactive_clean && !interactive_timed_out {
        guest_exit = Some(0);
        guest_signal = None;
    }
    let application_created = marker.is_some() && summary.delivered;
    let activity_resumed = activity_marker.is_some();
    let activity_wanted = opts.until == "activity-resumed";
    // A watchdog kill is a host resource outcome, not a guest crash.
    let host_over_limit = dog.as_ref().and_then(|d| d.trip());
    let (mut outcome, mut code) =
        if application_created && guest_ok && (!activity_wanted || activity_resumed) {
            (Outcome::Ok, None)
        } else if timed_out {
            // The guest never reached its milestone within the budget: a distinct
            // outcome, not "still running".
            (Outcome::Timeout, Some("TIMEOUT".to_string()))
        } else if guest_signal.is_some() {
            // A guest killed by the guard/Landlock (fail closed), the audit filter
            // or the kernel is reported by signal, even when a milestone marker
            // was already written.
            (Outcome::Crash, Some("GUEST_KILLED_BY_SIGNAL".to_string()))
        } else if guest_exit.is_some()
            && application_created
            && activity_resumed
            && (activity_wanted || !guest_ok)
        {
            // The requested lifecycle milestone was reached (the marker is written
            // from `Activity.mResumed`), but the guest then failed: the *next*
            // blocker, reported rather than folded into "not resumed".
            (Outcome::Crash, Some("GUEST_EXIT_AFTER_RESUME".to_string()))
        } else if guest_exit.is_some()
            && application_created
            && activity_wanted
            && summary.txn_bytes.is_some()
        {
            // Application.onCreate ran; the activity step did not reach onResume.
            (Outcome::Crash, Some("NO_ACTIVITY_RESUMED".to_string()))
        } else if guest_exit.is_some() {
            // The guest ended before the requested milestone. `guest_exit` carries
            // the code; this is the distinct "guest exited early" outcome.
            (Outcome::Crash, Some("GUEST_EXITED".to_string()))
        } else if application_created {
            (Outcome::Crash, Some("GUEST_EXIT".to_string()))
        } else {
            (
                Outcome::Crash,
                Some(
                    if summary.delivered {
                        "NO_APPLICATION"
                    } else if summary.bind_bytes.is_none() {
                        "NO_BIND_REQUEST"
                    } else {
                        "BIND_NOT_DELIVERED"
                    }
                    .to_string(),
                ),
            )
        };
    // A session that reached `ready` and was closed by its caller has done what
    // it was asked: the process ending there is the session's own teardown.
    if interactive_clean && !interactive_timed_out && (activity_resumed || opts.instrumentation.is_some()) {
        outcome = Outcome::Ok;
        code = None;
    }
    if let Some(t) = host_over_limit {
        outcome = Outcome::Unsupported;
        code = Some(HOST_MEMORY_LIMIT.to_string());
        eprintln!(
            "raydo-art: launch: {HOST_MEMORY_LIMIT}: launcher RSS {} MiB exceeded the {} MiB ceiling",
            t.rss_bytes / 1024 / 1024,
            t.limit_bytes / 1024 / 1024
        );
    }
    // W27: the guest writes the effective budget into its not-resumed marker.
    // Surface it only on the outcome that waited for it.
    let result_timeout = if code.as_deref() == Some("NO_ACTIVITY_RESUMED") {
        activity_failed_marker
            .as_deref()
            .and_then(|m| marker_u64(m, "timeout_ms"))
            .or(Some(resume_ms))
    } else {
        None
    };
    // S5: memcg OOM and the seccomp proof, same contract as the `run` route.
    if cgroup.oom_kills() > 0 {
        outcome = Outcome::Unsupported;
        code = Some(HOST_MEMORY_LIMIT.to_string());
    }
    let mut unsupported_notes: Vec<String> = Vec::new();
    if let Some(image) = &boot_image {
        unsupported_notes.push(image.note());
    }
    unsupported_notes.push(boot_image_report.line());
    unsupported_notes.push(cgroup.summary());
    if cgroup.oom_kills() > 0 {
        unsupported_notes.push(format!(
            "{HOST_MEMORY_LIMIT}: memcg OOM-killed the launch ({} kill(s) in {})",
            cgroup.oom_kills(),
            cgroup.path().display()
        ));
    } else if dog.as_ref().and_then(|d| d.trip()).is_none() {
        // The guard is still fail-closed, but a refusal is a *structured*
        // outcome carrying the guest's exit/signal and the guard's own ERR
        // line: a dead guest must never turn into a blocked or opaque launch.
        let guard_log = fs::read_to_string(run.path().join("out/seccomp.log")).unwrap_or_default();
        for line in guard_log.lines().filter(|l| !l.trim().is_empty()) {
            if line.starts_with("ERR ") || line.starts_with("DENY ") {
                unsupported_notes.push(format!("seccomp: {line}"));
            }
        }
        match crate::seccomp::require_guard(run.path()) {
            Ok(line) => unsupported_notes.push(format!("seccomp: {line}")),
            Err(e) => {
                unsupported_notes.push(e.to_string());
                if outcome == Outcome::Ok {
                    outcome = Outcome::Unsupported;
                    code = Some("SECCOMP_UNAVAILABLE".to_string());
                }
            }
        }
    }
    unsupported_notes.push(log_stats.summary());
    if let Some(e) = &log_first_dropped {
        unsupported_notes.push(format!(
            "logd oldest entry dropped: [{}] {}: {}",
            e.priority_name(),
            e.tag,
            crate::capture::head(&e.message, 200)
        ));
    }
    if summary.resource_limits > 0 {
        unsupported_notes.push(format!(
            "raydo-binder-peer: ART_RESOURCE_LIMIT x{} (bounded peer queue/log overflow)",
            summary.resource_limits
        ));
    }
    // WV4/WV5b: publish where this session's WebView socket lives on the host,
    // and whether the lazy gate is listening on it. The guest side is fixed
    // (`/run/raydo/webview.sock`, WIRE.md §0). With the gate up, the client's
    // connect succeeds and the *first* connect wakes the shared broker
    // (`raydo-webview --shared`, one per host); with `RAYDO_WEBVIEW_GATE=0` there
    // is no listener and the connect fails with the kernel's real ENOENT.
    match (&webview_gate, &webview_broker_socket) {
        (Some(_), Some(broker)) => unsupported_notes.push(format!(
            "webview socket: {} -> guest {} (module `webview` real: lazy gate listening; the \
             first connect starts the shared broker at {})",
            crate::webview_socket::host_socket_path(&webview_socket_dir).display(),
            crate::webview_socket::GUEST_SOCKET_PATH,
            broker.display()
        )),
        (None, _) => unsupported_notes.push(
            "webview: module `webview` is off (no `com.android.webview` provider package, no \
             gate socket): `WebView` takes Android's own no-provider path. Attach it with \
             `services: [{id: webview, profile: real}]`."
                .to_string(),
        ),
        (Some(_), None) => unsupported_notes.push(format!(
            "webview socket: {} -> guest {} (lazy gate listening; no shared broker endpoint \
             named for this session)",
            crate::webview_socket::host_socket_path(&webview_socket_dir).display(),
            crate::webview_socket::GUEST_SOCKET_PATH
        )),
    }
    // The gate (its listener thread and the session directory) is dropped after
    // `result` is built and before the run dir is removed.
    let webview_gate = webview_gate;
    let mut result = LaunchResult {
        outcome,
        code,
        boot_image: Some(boot_image_report),
        // ABI gate: `None` on every launch that reached the guest (the gate
        // returns before this builder).
        abi: Some(serde_json::json!(primary_layout.abi)),
        translated: Some(primary_translated),
        system_apk: None,
        apk: opts.apk.display().to_string(),
        package,
        until: opts.until.clone(),
        application_created,
        activity_launched: activity_resumed,
        guest_exit,
        guest_signal,
        wall_ms,
        activity: activity.clone(),
        activity_target: if activity_target.is_empty() {
            None
        } else {
            Some(activity_target.clone())
        },
        timeout_ms: result_timeout,
        application_marker: marker.clone(),
        activity_marker: activity_marker
            .clone()
            .or_else(|| activity_failed_marker.clone()),
        looper_trace,
        bind_application: BindDelivery {
            request_bytes: summary.bind_bytes,
            delivered: summary.delivered,
            app_thread_wire: summary.app_thread,
            code: raydo_binder_peer::peer::BIND_APPLICATION_CODE,
        },
        service_calls: summary.calls,
        unsupported: summary.unsupported,
        stdout: crate::capture::tail_text(&stdout, 4096),
        stderr: crate::capture::tail_text(&stderr, 4096),
        logs,
        notes: unsupported_notes,
        marker,
        heap: Some(crate::props::effective_heap_json()),
        extra_packages: Some(
            extras
                .iter()
                .map(|extra| {
                    serde_json::json!({
                        "package": extra.package,
                        "uid": extra.uid,
                        "apk": extra.guest_path,
                        "native_library_dir": extra.layout.native_dir,
                    })
                })
                .collect(),
        ),
        processes: {
            // MPROC4 step 3b: the activity manager's per-tag `ProcessRecord`s
            // and the launcher's spawn table. A single-process session keeps the
            // field absent (nothing to report, nothing invented).
            let mut launcher = secondary_pool.to_json();
            launcher["requests"] = secondary_pool.records.clone().into();
            let processes = serde_json::json!({
                "activity_manager": summary.processes,
                "launcher": launcher,
            });
            let multi = summary.processes.len() > 1
                || !secondary_pool.records.is_empty()
                || !secondary_pool.failures.is_empty()
                || !secondary_pool.uninstalled.is_empty();
            multi.then_some(processes)
        },
    };
    eprintln!(
        "raydo-art: launch wall={wall_ms}ms until={} application_created={} activity_resumed={} \
         txn={:?}/{} reverse_replies={} reverse_failed={} logd={} ({}) peer_resource_limits={}",
        opts.until,
        result.application_created,
        activity_resumed,
        summary.txn_bytes,
        summary.txn_delivered,
        summary.reverse_replies,
        summary.reverse_failed,
        result.logs.len(),
        log_stats.summary(),
        summary.resource_limits
    );
    // W43: the guest's own structured crash line (`RAYDOLAUNCH {"outcome":"crash",…}`)
    // is the first error of a guest that died before/after its first frame. It
    // used to be lost with the caller's 4 KiB stderr tail.
    let guest_crash = probe_state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .guest_launch
        .get(&0)
        .filter(|record| record.instance == 0)
        .map(|record| record.line.clone());
    if let Some(crash) = &guest_crash {
        result.notes.push(format!("guest: {crash}"));
    }
    for note in &result.notes {
        eprintln!("raydo-art: {note}");
    }
    note_stage("teardown-evidence");
    // R3: a guest killed by a signal gets its own crash record (fault address,
    // si_code, thread, native backtrace) next to the exit record, and the raw
    // ART dump is kept verbatim. A crash also keeps the per-run tree: the
    // evidence a debugger needs (`/proc` maps, loaders, sockets) is only in
    // there, and "the run directory was deleted by teardown" was exactly how
    // R2 lost its stack.
    let native_crash = if result.guest_signal.is_some() {
        crate::crash::analyze(&result.stdout, &result.stderr, &result.logs)
    } else {
        None
    };
    if let Some(sig) = native_crash
        .as_ref()
        .and_then(|c| c.signal)
        .and_then(|s| i32::try_from(s).ok())
    {
        if crate::is_guest_crash_signal(sig)
            && !result.guest_signal.is_some_and(crate::is_guest_crash_signal)
        {
            result.guest_signal = Some(sig);
        }
    }
    let crash_path = native_crash
        .as_ref()
        .map(|crash| write_native_crash(&out, crash))
        .transpose()?;
    if let Some(crash) = &native_crash {
        eprintln!(
            "raydo-art: native crash: {} (raw dump: {})",
            crash.summary(),
            crash_path
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(not written)".to_string())
        );
    }
    // Keep the per-run tree only for a crash the *guest* raised itself and whose
    // evidence was actually captured, under a retention cap: a SIGKILL/SIGTERM
    // from the host (bounded destroy, watchdog, timeout) is a teardown decision
    // and never keeps anything, and a crash loop must not fill the disk
    // (`RAYDO_ART_KEEP_CRASH_MAX`, default 8; 0 = keep none). Every other outcome
    // is still removed by `RunDir::drop` (S4).
    let kept_run_dir =
        if crate::keeps_run_tree_for_crash(result.guest_signal, native_crash.is_some()) {
            let detail = serde_json::json!({
                "utc_ms": host_ms(),
                "route": "launch",
                "code": result.code,
                "guest_signal": result.guest_signal,
                "native_crash": native_crash.as_ref().map(crate::crash::NativeCrash::summary),
            });
            crate::keep_run_for_guest_crash(run, detail)
        } else {
            None
        };
    let probe_write = write_gms_probed_at(&out_dir, &live.prompts);
    write_session_exit(
        &out,
        &result,
        guest_crash.as_deref(),
        native_crash.as_ref(),
        crash_path.as_deref(),
        kept_run_dir.as_deref(),
    );
    probe_write?;
    Ok(result)
}

/// Name of the Google Play services probe record next to `session-exit.json`.
/// Written only when the app probed GMS / the Play Store / the GSF and Raydo
/// answered "absent" (`docs/PLAY_SERVICES_PLAN.md` S3); a run that never
/// probed leaves no file, so the verdict carries no extra field.
pub const GMS_PROBED_FILE: &str = "gms-probed.json";

fn open_out_dir_nofollow(out: &Path) -> Result<std::os::fd::OwnedFd> {
    use std::ffi::CString;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(out.as_os_str().as_bytes())
        .map_err(|_| Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, "nul in out path")))?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(Error::Io(std::io::Error::last_os_error()));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn unlink_at_ignore_missing(dir: &std::os::fd::OwnedFd, name: &str) -> Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;

    let c_name = CString::new(name)
        .map_err(|_| Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, "nul in file name")))?;
    let rc = unsafe { libc::unlinkat(dir.as_raw_fd(), c_name.as_ptr(), 0) };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::NotFound {
            return Err(Error::Io(err));
        }
    }
    Ok(())
}

fn clear_stale_gms_probed(out: &Path) -> Result<()> {
    let dir = match open_out_dir_nofollow(out) {
        Ok(dir) => dir,
        Err(Error::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    unlink_at_ignore_missing(&dir, GMS_PROBED_FILE)
}

fn write_gms_probed_at(
    dir: &std::os::fd::OwnedFd,
    prompts: &Arc<std::sync::Mutex<raydo_services::capability_prompts::CapabilityPromptState>>,
) -> Result<()> {
    use std::ffi::CString;
    use std::io::Write as _;
    use std::os::fd::{AsRawFd, FromRawFd};

    let log = prompts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .gms_probes()
        .clone();
    let Some(mut doc) = log.to_json() else {
        return unlink_at_ignore_missing(dir, GMS_PROBED_FILE);
    };
    if let (Some(object), Some(note)) = (doc.as_object_mut(), log.verdict_note()) {
        object.insert("note".into(), serde_json::json!(note));
    }
    let bytes = serde_json::to_vec_pretty(&doc)
        .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
    let dest_c = CString::new(GMS_PROBED_FILE)
        .map_err(|_| Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, "nul in file name")))?;
    let pid = std::process::id();
    let mut created: Option<(String, CString, fs::File)> = None;
    for attempt in 0u32..64 {
        let tmp_name = format!(".{GMS_PROBED_FILE}.tmp.{pid}.{attempt}");
        let tmp_c = CString::new(tmp_name.as_str()).map_err(|_| {
            Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "nul in tmp name",
            ))
        })?;
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                tmp_c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd >= 0 {
            created = Some((tmp_name, tmp_c, unsafe { fs::File::from_raw_fd(fd) }));
            break;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            continue;
        }
        return Err(Error::Io(err));
    }
    let Some((tmp_name, tmp_c, mut file)) = created else {
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "exhausted temporary names for gms-probed.json",
        )));
    };
    if let Err(err) = file.write_all(&bytes) {
        drop(file);
        let _ = unlink_at_ignore_missing(dir, &tmp_name);
        return Err(Error::Io(err));
    }
    drop(file);
    let rc = unsafe { libc::renameat(dir.as_raw_fd(), tmp_c.as_ptr(), dir.as_raw_fd(), dest_c.as_ptr()) };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        let _ = unlink_at_ignore_missing(dir, &tmp_name);
        return Err(Error::Io(err));
    }
    Ok(())
}

#[cfg(test)]
fn write_gms_probed(
    out: &Path,
    prompts: &Arc<std::sync::Mutex<raydo_services::capability_prompts::CapabilityPromptState>>,
) -> Result<()> {
    let dir = open_out_dir_nofollow(out)?;
    write_gms_probed_at(&dir, prompts)
}

/// Write the native-crash record next to the session exit record.
///
/// Two files: `native-crash.json` (the structured fields an agent reads) and
/// `native-crash.txt` (ART's own dump, verbatim, so a parser gap never destroys
/// the evidence).
fn write_native_crash(out: &Path, crash: &crate::crash::NativeCrash) -> Result<PathBuf> {
    fs::create_dir_all(out)?;
    let txt = out.join("native-crash.txt");
    let mut body = String::new();
    if let Some(shim) = &crash.shim {
        body.push_str(&format!("{}{}\n", crate::crash::CRASH_MARKER, shim));
    }
    if let Some(message) = &crash.abort_message {
        body.push_str(&format!("{}{}\n", crate::crash::ABORT_MARKER, message));
    }
    if !crash.raw.is_empty() {
        body.push_str(&crash.raw);
        if !body.ends_with('\n') {
            body.push('\n');
        }
    }
    fs::write(&txt, body)?;
    fs::write(
        out.join("native-crash.json"),
        serde_json::to_vec_pretty(&crash.to_json()).unwrap_or_default(),
    )?;
    Ok(txt)
}

// ------------------------------------------------------------ W10 live session
//
// One real `counter.apk` guest, driven by the CLI engine over the launcher's
// own stdin/stdout (line-JSON, one reply per command):
//
//   {"cmd":"tree"}       -> live tree sample (in-guest probe) + a fresh C1 capture
//   {"cmd":"screenshot"} -> the newest C1 buffer as PNG (labelled capture source)
//   {"cmd":"tap","x":..,"y":..} -> real InputChannel tap, then a *new* C1 frame
//                           and a *new* probe sample, or a structured failure
//   {"cmd":"close"}      -> stop the guest and exit
//
// The pixels are C1's stored `GraphicBuffer` (read through C1's own dup of the
// guest's memfd), never a device capture and never the preview renderer. The
// tree is the guest's own read-only view walk (`LaunchMain` live probe), not an
// offline render. `frame_seq` is this session's capture sequence (one per
// capture command, so a reply can never re-label an older capture as fresh);
// the underlying C1 `buffer_generation` and producer `frame_number` are
// reported next to it for the honest cross-check.

const LIVE_PROBE_PREFIX: &str = "RAYDOPROBE ";
/// W27 item 3: the guest's guest-side `startActivity` guard marker.
const UNSUPPORTED_PREFIX: &str = "RAYDOUNSUPPORTED ";
/// Largest live-probe line accepted (a whole window forest fits: two 2000-node
/// windows are ≈ 1-2 MiB; W27's 128 KiB cap silently froze the tree at the
/// first dialog window).
const LIVE_PROBE_LINE_CAP: usize = 8 * 1024 * 1024;
/// W36: the guest probe reports a swallowed exception as this marker.
const PROBE_ERROR_PREFIX: &str = "RAYDOPROBE-ERROR ";
/// Guest `InputConnection.commitText` outcome emitted on the main looper.
const COMMIT_TEXT_PREFIX: &str = "RAYDOCOMMITTEXT ";
const CLEAR_TEXT_PREFIX: &str = "RAYDOCLEARTEXT ";
const CAPTURE_SOURCE: &str = "raydo-c1-buffer";

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommitTextOutcome {
    ok: bool,
    handled: bool,
    no_focused_editor: bool,
    commit_attempted: bool,
    focus_class: Option<String>,
    error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ClearTextOutcome {
    ok: bool,
    handled: bool,
    no_focused_editor: bool,
    clear_attempted: bool,
    selected: bool,
    empty: bool,
    focus_class: Option<String>,
    error: Option<String>,
}

#[derive(Clone, Debug)]
struct ProbeSample {
    seq: u64,
    tree: serde_json::Value,
    text_layouts: bool,
    /// The resumed Activity class name reported by the guest process, when non-empty.
    activity: Option<String>,
    /// Host wall clock when the line was parsed.
    at_ms: u64,
    /// C1 store counter observed when the line was parsed. A probe is usable
    /// for a fast tree only when this is at least the generation that was
    /// current when the request started (P3b invalidation rule).
    generation: u64,
    /// U2: guest-emitted process identity. `None` for legacy lines that did not
    /// carry the fields.
    session: Option<String>,
    process_tag: Option<u32>,
    process_generation: Option<u64>,
    /// P11 event mode: guest wall clock of the last draw and its ordinal. The
    /// host binds a settled sample to a draw at/after the gesture publish and
    /// requires the sample to stay on the same draw for one confirmation
    /// window, so a reply can never be bound to a pre-draw buffer.
    draw_ms: u64,
    draw_seq: u64,
    /// P11: the guest's framework-signal verdict for this sample.
    settled: bool,
    pending: Vec<String>,
    infinite_animators: Vec<String>,
    active_view_animations: Vec<String>,
    changing_regions: Vec<String>,
    /// ROT8: the guest reports the app's task finished: its last Activity is
    /// destroyed and no window root is attached (`settle.window_gone`). The
    /// tree of such a sample is an empty window forest.
    window_gone: bool,
    /// The sampled windows and their own draw state, for [`sample_bind_block`].
    /// `None` when the guest did not report them.
    windows: Option<raydo_services::window_bind::SampledWindows>,
    /// P12: the guest's applied animation state (`None` if it did not report).
    animations_on: Option<bool>,
    /// CR1FIX #20: the guest's `window_cmd` counters at the START of this
    /// sample's tree walk: host WINDOW commands it has finished processing, and
    /// how many of those failed. `None` when the guest did not report.
    window_cmd: Option<WindowCmdCounters>,
    time_cmd: Option<GuestCmdCounters>,
    /// The guest's finished/failed LOCALE, DENSITY and THEME command counters.
    locale_cmd: Option<GuestCmdCounters>,
    density_cmd: Option<GuestCmdCounters>,
    /// The RELOAD command counters and what the last one did.
    reload_cmd: Option<GuestCmdCounters>,
    reload: serde_json::Value,
    theme_cmd: Option<GuestCmdCounters>,
    /// U3: the rotation the guest had applied when it walked this sample.
    rotation: Option<u8>,
    /// U3: the guest's finished/failed ROTATE command counters at the start of
    /// this sample's tree walk, and the last failure detail.
    rotation_cmd: Option<RotationCmdCounters>,
}

/// CR1FIX #20: the guest's count of finished (and failed) WINDOW commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowCmdCounters {
    done: u64,
    failed: u64,
}

/// U3: the guest's count of finished/failed ROTATE commands.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RotationCmdCounters {
    done: u64,
    failed: u64,
    error: String,
}

/// CR1FIX #20: whether a probe sample proves the guest applied the first
/// `sent` WINDOW commands before it walked its tree. A sequence increase proves
/// nothing (an unread line the guest emitted before it saw the command is
/// published with a higher host sequence); only the guest's own command-specific
/// counter does.
#[derive(Debug, PartialEq, Eq)]
enum WindowAck {
    /// The sample predates the commands (or carries no counter): keep waiting.
    Pending,
    /// Every sent command was processed and none failed since `failed_seen`.
    Applied,
    /// The guest reports a command failed (its own `window-failed` mark).
    Failed,
}

fn window_ack(sample: &ProbeSample, sent: u64, failed_seen: u64) -> WindowAck {
    match sample.window_cmd {
        Some(c) if c.done >= sent => {
            if c.failed > failed_seen {
                WindowAck::Failed
            } else {
                WindowAck::Applied
            }
        }
        _ => WindowAck::Pending,
    }
}

/// The guest's count of finished (and failed) TIME, LOCALE or DENSITY commands.
/// `error` describes the newest finished command and is empty on success.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GuestCmdCounters {
    done: u64,
    failed: u64,
    error: String,
    layout_direction: Option<i64>,
}

impl GuestCmdCounters {
    fn parse(value: &serde_json::Value) -> Option<Self> {
        Some(Self {
            done: value.get("done")?.as_u64()?,
            failed: value.get("failed")?.as_u64()?,
            error: value
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            layout_direction: value.get("layout_direction").and_then(|v| v.as_i64()),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CmdAck {
    Pending,
    Applied,
    Failed(String),
}

fn cmd_ack(counters: Option<&GuestCmdCounters>, sent: u64, failed_seen: u64) -> CmdAck {
    match counters {
        Some(c) if c.done >= sent => {
            if c.failed > failed_seen {
                CmdAck::Failed(c.error.clone())
            } else {
                CmdAck::Applied
            }
        }
        _ => CmdAck::Pending,
    }
}

/// The guest's post-apply sample, or why a live LOCALE/DENSITY/THEME change was
/// refused: a session error code and its text.
type ConfigAck = std::result::Result<ProbeSample, (&'static str, String)>;

/// Send one LOCALE, DENSITY or THEME line to the guest and wait for *its own*
/// acknowledgement. Only the command's done/failed counter (`counters`) proves
/// the guest processed it: a newer probe from an animation or a wake does not.
/// Returns the post-apply sample, or the refusal the caller must roll back on.
fn send_config_command(
    writer: &mut dyn std::io::Write,
    line: &str,
    sent: &mut u64,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    counters: fn(&ProbeSample) -> Option<&GuestCmdCounters>,
    mut exited: impl FnMut() -> Option<std::process::ExitStatus>,
    wait: Duration,
) -> ConfigAck {
    writeln!(writer, "{line}")
        .and_then(|()| writer.flush())
        .map_err(|err| {
            (
                "NO_GUEST_CONTROL",
                format!("writing `{line}` to the guest failed: {err}"),
            )
        })?;
    *sent += 1;
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if let Some(sample) = command_ack_probe(probe_state, 0) {
            // A failure of an earlier, timed-out command must not be charged to
            // this one, so the newest command's own `error` decides.
            if let Some(c) = counters(&sample).filter(|c| c.done >= *sent) {
                if c.error.is_empty() {
                    return Ok(sample);
                }
                return Err((
                    "GUEST_CONFIG_FAILED",
                    format!("the guest failed to apply `{line}`: {}", c.error),
                ));
            }
        }
        if let Some(status) = exited() {
            return Err((
                "GUEST_EXITED",
                format!("the guest exited before it acknowledged `{line}`: {status}"),
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err((
        "NO_FRESH_TREE",
        format!("the guest published no probe sample acknowledging `{line}`"),
    ))
}

/// The refusal of a live LOCALE/DENSITY/THEME change. The Session Controller
/// restored its own state; nobody checked the guest, which may have applied part
/// of the change or may still apply it after the wait ended.
fn config_refusal(cmd: &str, code: &str, error: &str) -> serde_json::Value {
    serde_json::json!({
        "ok": false, "cmd": cmd, "code": code, "error": error,
        "rollback": {"session_controller": "restored", "guest": "unknown"},
    })
}

/// `reload`: put the APK `apk` into the running guest. A reply with
/// `mode: "restart"` changed nothing that a new process would keep: the caller
/// must start the app again with the new APK, for the given `reason`.
#[allow(clippy::too_many_arguments)]
fn reload_guest(
    request: &serde_json::Value,
    reloader: &mut crate::hot_reload::Reloader,
    writer: Option<&mut GuestProbeChannel>,
    sent: &mut u64,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    live: &raydo_services::registry::LiveHandles,
    exited: impl FnMut() -> Option<std::process::ExitStatus>,
    wait: Duration,
) -> serde_json::Value {
    let refuse = |code: &str, error: String| {
        serde_json::json!({"ok": false, "cmd": "reload", "code": code, "error": error})
    };
    let Some(apk) = request.get("apk").and_then(|v| v.as_str()).map(Path::new) else {
        return refuse("BAD_REQUEST", "reload needs the path of the new `apk`".into());
    };
    let started = Instant::now();
    let changes = match reloader.compare(apk) {
        Ok(changes) => changes,
        Err((code, error)) => return refuse(code, error),
    };
    let compare_ms = started.elapsed().as_millis() as u64;
    let mut reply = serde_json::json!({
        "ok": true, "cmd": "reload", "mode": "no_change",
        "classes_changed": changes.classes.len(),
        "classes_added": changes.classes_added,
        "resources_changed": changes.resources_changed,
        "activity_recreated": false,
        "timing_ms": {"compare": compare_ms},
    });
    if changes.is_empty() {
        return reply;
    }
    let restart = |mut reply: serde_json::Value, reason: String| {
        reply["mode"] = "restart".into();
        reply["reason"] = reason.into();
        reply
    };
    if let Some(reason) = &changes.restart {
        return restart(reply, reason.clone());
    }
    if live.top_process.load(std::sync::atomic::Ordering::Relaxed) != 0 {
        return restart(reply, "another process of the session is in the foreground".into());
    }
    let Some(writer) = writer else {
        return restart(reply, "the guest has no control pipe".into());
    };
    let staging = Instant::now();
    let dir = match reloader.stage(apk, &changes) {
        Ok(dir) => dir,
        Err(error) => return restart(reply, format!("staging the new APK failed: {error}")),
    };
    reply["timing_ms"]["stage"] = (staging.elapsed().as_millis() as u64).into();
    let swapping = Instant::now();
    let outcome = send_config_command(
        writer,
        &format!("RELOAD {dir}"),
        sent,
        probe_state,
        |sample| sample.reload_cmd.as_ref(),
        exited,
        wait,
    );
    reply["timing_ms"]["swap"] = (swapping.elapsed().as_millis() as u64).into();
    let sample = match outcome {
        Ok(sample) => sample,
        Err((_, error)) => {
            let reason = error.rsplit_once("java.lang.IllegalStateException: ").map(|(_, why)| why);
            return restart(reply, reason.unwrap_or(&error).to_string());
        }
    };
    if let Err(error) = reloader.commit(&changes) {
        eprintln!("raydo-art: launch: reload: removing the previous files failed: {error}");
    }
    reply["mode"] = "swapped".into();
    reply["classes_redefined"] = sample.reload["classes_redefined"].clone();
    reply["activity_recreated"] = (sample.reload["activities"].as_u64() > Some(0)).into();
    reply["probe_seq"] = sample.seq.into();
    reply["frame_seq"] = latest_generation(live).into();
    attach_probe_activity(&mut reply, sample.activity.as_deref());
    reply["tree"] = sample.tree;
    reply
}

/// Carry the sampled process's resumed Activity on a reply so the CLI session
/// and the live-view event feed follow task changes (Home/Back).
fn attach_probe_activity(reply: &mut serde_json::Value, activity: Option<&str>) {
    let Some(activity) = activity.filter(|a| !a.is_empty()) else {
        return;
    };
    if let Some(map) = reply.as_object_mut() {
        map.insert("activity".into(), serde_json::json!(activity));
    }
}

/// Apply a live display change to the WMS, run `send`, and restore the previous
/// WMS state when the guest did not acknowledge the change.
fn with_wms_rollback<S>(
    wms: &std::sync::Mutex<raydo_services::wms::WmsState>,
    apply: impl FnOnce(&mut raydo_services::wms::WmsState) -> S,
    restore: impl FnOnce(&mut raydo_services::wms::WmsState, S),
    send: impl FnOnce() -> ConfigAck,
) -> ConfigAck {
    let previous = apply(&mut wms.lock().unwrap_or_else(|e| e.into_inner()));
    let result = send();
    if result.is_err() {
        restore(&mut wms.lock().unwrap_or_else(|e| e.into_inner()), previous);
    }
    result
}

/// P9: the launcher's event-driven wake channel for the startup loop.
///
/// Before this the startup loop polled `activity-resumed.marker`, the newest
/// probe sample and the C1 generation every 10 ms, so a launch reply could wait
/// up to one poll quantum after its last real prerequisite landed. The
/// guest-stdout drain thread now bumps `tick` and signals `signal` whenever it
/// parses a new probe sample, and the startup loop waits on that instead of
/// sleeping. The timeout stays as the fallback for the marker file, which the
/// guest writes as a file and has no host-side event.
#[derive(Default)]
struct ProbeWake {
    tick: std::sync::Mutex<u64>,
    signal: std::sync::Condvar,
}

impl ProbeWake {
    /// A new probe sample (or any guest line the startup loop cares about) has
    /// been parsed. Never blocks on the caller's own state lock.
    fn notify(&self) {
        let mut tick = self.tick.lock().unwrap_or_else(|e| e.into_inner());
        *tick = tick.wrapping_add(1);
        self.signal.notify_all();
    }

    /// PERF4: the settle/observation loops' wait. A settle binds exactly when
    /// the *last* host-visible fact it needs has landed (the probe sample that
    /// differs from the baseline, the C1 store that commits it, the ack). This
    /// condvar is signalled by every producer of those facts — the guest-line
    /// reader for a sample, the peer loop for an applied transaction (the C1
    /// store) — so the loop wakes on the event instead of re-reading state on a
    /// fixed period.
    ///
    /// The period was not harmless: with a 15 ms sleep a tap whose commit landed
    /// 1 ms after a tick waited the whole quantum, and a sub-millisecond
    /// difference between two builds moved the metric by a full 15 ms (measured:
    /// the same build resolves `frame_ms` 16 or 29 depending on phase — v0.3.0's
    /// M8 form-fast "+8.7 ms regression" was that flip, not 8.7 ms of work).
    /// `WAKE_LIVENESS_MS` bounds only how long a *silent* guest (a dead child, a
    /// stalled probe) goes unnoticed; every real change wakes the loop at once.
    ///
    /// Wait until the tick differs from `seen`, or `timeout` elapses.
    fn wait(&self, seen: &mut u64, timeout: std::time::Duration) {
        let tick = self.tick.lock().unwrap_or_else(|e| e.into_inner());
        if *tick != *seen {
            *seen = *tick;
            return;
        }
        let (tick, _) = self
            .signal
            .wait_timeout(tick, timeout)
            .unwrap_or_else(|e| e.into_inner());
        *seen = *tick;
    }
}

/// PERF4: how long a settle/observation loop may go without re-reading host
/// state when nothing signalled [`ProbeWake`].
///
/// Every fact a settle waits for has a producer that signals the wake, so this
/// is a *liveness* bound only: it is how quickly a silent guest (a dead child, a
/// probe thread that never answers) is noticed, which the old fixed poll noticed
/// on its own period. It must stay well under the shortest useful settle budget
/// (`RAYDO_STRICT_SETTLE_CONFIRM_MS` is 24 ms) so a missed edge can never outlast
/// a rule window, and it is never the cadence a normal settle runs at.
const WAKE_LIVENESS_MS: u64 = 10;

/// The wake channel of this session's probe state (see [`ProbeWake`]).
fn settle_wake(probe_state: &Arc<std::sync::Mutex<ProbeState>>) -> Arc<ProbeWake> {
    Arc::clone(
        &probe_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .wake,
    )
}

/// Block until the session's host-visible state may have moved, or the liveness
/// bound elapses. Callers re-read their own state after every return, so a
/// spurious wake only costs one re-read; a missed one is impossible because the
/// tick is compared against the last value `wait` consumed.
fn wait_for_change(wake: &ProbeWake, seen: &mut u64) {
    wake.wait(seen, Duration::from_millis(WAKE_LIVENESS_MS));
}

#[derive(Clone)]
struct GuestLaunchRecord {
    instance: u64,
    line: String,
}

#[derive(Default)]
struct ProbeState {
    /// U2: this session's control identity. Empty in legacy unit fixtures that
    /// only parse lines without identity fields.
    session_id: String,
    latest: Option<ProbeSample>,
    /// MPROC5: one sample per app process tag. A session can run several
    /// guests, each printing its own probe lines with its own sequence counter,
    /// so a single `latest` would serve whichever process printed last — a tree
    /// from a window that is not on top. The served sample is the one from the
    /// process ATMS publishes as foreground (`top_process`).
    by_process: std::collections::BTreeMap<u32, ProbeSample>,
    /// MPROC5: the foreground process tag (`LiveHandles::top_process`), written
    /// by ATMS whenever the top-of-task moves.
    ///
    /// It is the **same** `Arc` ATMS publishes into, never a private copy: the
    /// sample that is served must be the one of the process the activity
    /// manager calls foreground (`ProbeState::for_session`).
    top_process: Arc<std::sync::atomic::AtomicU32>,
    /// MPROC7: per-process probe-sequence bases. A guest's probe counter starts
    /// at 1 in every **process**, so a respawned process's samples (1, 2, ...)
    /// are below the session's last served sequence and every later strict
    /// settle waited forever on a "fresh" sample (`probe-floor`). When a process
    /// is spawned, its entries are cleared and this base is set to the session's
    /// current maximum, so its samples continue monotonically.
    seq_offsets: std::collections::BTreeMap<u32, u64>,
    /// Last raw guest `seq` observed per process tag (so stale check stays
    /// per-process while published `seq` advances monotonically across switches).
    last_raw_seq: std::collections::BTreeMap<u32, u64>,
    /// Highest `seq` published across all processes in this session.
    highest_seq: u64,
    /// H15: the last `anim_callbacks` set traced, so the trace names each
    /// distinct animation callback once instead of once per sample.
    anim_traced: String,
    /// H15: the last `in_touch_mode` value traced (same once-only rule).
    touch_traced: Option<bool>,
    /// The newest `RAYDOUNSUPPORTED {…}` marker (guest-asserted).
    unsupported: Option<serde_json::Value>,
    /// Monotonic marker count, so a stale marker is not attributed to a later
    /// gesture.
    unsupported_seq: u64,
    /// W36: the newest guest `RAYDOPROBE-ERROR` (a probe throw is never swallowed)
    /// and its ordinal, plus lines dropped for exceeding the line cap.
    probe_error: Option<serde_json::Value>,
    probe_errors: u64,
    /// W43: the last `RAYDOLAUNCH {…}` line per process tag (its own structured
    /// outcome/crash), kept so a guest death is classified instead of opaque.
    guest_launch: std::collections::BTreeMap<u32, GuestLaunchRecord>,
    process_instances: std::collections::BTreeMap<u32, u64>,
    stdout_eof: Arc<std::sync::atomic::AtomicBool>,
    oversized_lines: u64,
    /// Probe lines that were not valid JSON; counted, never silent (W36 found
    /// the two-root separator bug this way).
    bad_probe_lines: u64,
    /// W59: optional latency trace sink (`RAYDO_ART_INPUT_TRACE=<path>`). The
    /// guest's own stdout (its `RAYDOLAUNCH TRACE` looper lines) and the host's
    /// input publish/ack markers are written here with one monotonic clock, so
    /// a slow tap can be attributed to a guest stage instead of guessed. Off
    /// unless the variable names a file; no reply changes.
    trace: Option<TraceSink>,
    /// P9: event-driven wake for the startup loop (see [`ProbeWake`]).
    wake: Arc<ProbeWake>,
    /// ROT4: the guest's own diagnostic lines (`RAYDOLAUNCH MARK …`), oldest
    /// first, so an interactive reply can carry the rungs that ran for it.
    marks: std::collections::VecDeque<String>,
    /// SETTLE5: the demand-probe channel's own health, so a `probe-floor`
    /// timeout says which side stalled instead of leaving it a mystery.
    /// `wakes_sent` counts wake lines written to the guest's stdin,
    /// `wake_failures` counts writes the channel refused (a dead reader),
    /// `stale_samples` counts guest samples the host refused to publish
    /// because their sequence was not newer (a probe-thread restart), and
    /// `stall_pending_ms` is the guest's own `probe-stalled` mark (a sample
    /// posted to the main looper that has not run for this long).
    wakes_sent: u64,
    wake_failures: u64,
    stale_samples: u64,
    /// U2: guest samples rejected because their session, process tag or
    /// process generation did not match the active process.
    identity_rejects: u64,
    stall_pending_ms: Option<u64>,
    commit_text_results: std::collections::BTreeMap<u64, CommitTextOutcome>,
    next_commit_text_seq: u64,
    clear_text_results: std::collections::BTreeMap<u64, ClearTextOutcome>,
    next_clear_text_seq: u64,
    /// Shared session capability prompts so in-guest modules (e.g.
    /// `security.keystore` off-mode diagnostic) can record `relaunch_required`
    /// prompts visible to both `raydo view` and MCP/CLI callers.
    prompts: Option<
        Arc<std::sync::Mutex<raydo_services::capability_prompts::CapabilityPromptState>>,
    >,
    stderr_eof: Arc<std::sync::atomic::AtomicBool>,
    native_crash_lines: Vec<String>,
}

impl ProbeState {
    /// The probe state a session serves its trees from.
    ///
    /// MERGEFIX: this constructor is the **only** way a session's probe state is
    /// built, so the foreground tag it reads is by construction the one ATMS
    /// writes. The merge of main into modules had two declarations (a wired one
    /// and a default one) and the second shadowed the first, which silently
    /// pinned `top_process` to 0: every tree reply described the primary
    /// process, however far the foreground had moved (`mproc3-two-process`).
    fn for_session(top_process: Arc<std::sync::atomic::AtomicU32>) -> Self {
        Self {
            top_process,
            ..Self::default()
        }
    }

    fn for_session_with_id(
        top_process: Arc<std::sync::atomic::AtomicU32>,
        session_id: String,
    ) -> Self {
        let mut state = Self::for_session(top_process);
        state.session_id = session_id;
        state.process_instances.insert(0, 0);
        state
    }

    /// The tag this state treats as foreground.
    fn published_top(&self) -> u32 {
        self.top_process.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// W59 latency trace: `elapsed_us tag text` per line, written under one lock
/// with the same `Instant` base as the session spawn.
struct TraceSink {
    file: std::fs::File,
    start: std::time::Instant,
    pid: u32,
}

impl TraceSink {
    fn open(path: &std::path::Path, start: std::time::Instant) -> Option<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()?;
        Some(TraceSink {
            file,
            start,
            pid: std::process::id(),
        })
    }

    fn line(&mut self, tag: &str, text: &str) {
        use std::io::Write;
        let _ = writeln!(
            self.file,
            "{:>9}us pid={} {} {}",
            self.start.elapsed().as_micros(),
            self.pid,
            tag,
            text
        );
    }
}

fn trace_host(state: &Arc<std::sync::Mutex<ProbeState>>, text: &str) {
    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(trace) = state.trace.as_mut() {
        trace.line("HOST", text);
    }
}

fn host_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Tell the agent that the on-screen keyboard took this touch and the app got no event.
fn note_keyboard_touch(settle: &mut serde_json::Value) {
    if let Some(settle) = settle.as_object_mut() {
        settle.insert("handled_by".into(), serde_json::json!("keyboard"));
        settle.insert(
            "warning".into(),
            serde_json::json!(
                "the touch is on the on-screen keyboard, so the app got no event; hide the \
                 keyboard with the back key or scroll the target above it, and use `text` to type"
            ),
        );
    }
}

/// SETTLE5: the demand-probe channel's own health, attached to a settle
/// timeout so it names the side that stalled. `probe-floor` used to read as
/// "no fresh sample", which is equally consistent with a dead wake channel, a
/// guest that keeps emitting samples the host refuses, and a guest main looper
/// that cannot run the posted probe; these counters separate them:
///
/// * `wake_failures` > 0 — the guest's stdin refused a wake (a dead reader /
///   control thread); the demand channel is gone and only the guest's own
///   fallback can publish.
/// * `stale_samples` > 0 — the guest emitted samples whose sequence was not
///   newer (a probe-thread restart), so the host froze on the old sample.
/// * `guest_stall_pending_ms` is the guest's own `probe-stalled` mark: a sample
///   posted to its main looper that has not run for this long (its main thread
///   is busy or blocked; the probe is starved, not silent).
fn insert_settle_diagnostics(settle: &mut serde_json::Value, sample: &ProbeSample) {
    if let Some(map) = settle.as_object_mut() {
        map.insert(
            "infinite_animators".into(),
            serde_json::json!(sample.infinite_animators),
        );
        map.insert(
            "active_view_animations".into(),
            serde_json::json!(sample.active_view_animations),
        );
        map.insert(
            "changing_regions".into(),
            serde_json::json!(sample.changing_regions),
        );
    }
}

fn probe_health_json(state: &Arc<std::sync::Mutex<ProbeState>>) -> serde_json::Value {
    let state = state.lock().unwrap_or_else(|e| e.into_inner());
    let age = state
        .latest
        .as_ref()
        .map(|sample| host_ms().saturating_sub(sample.at_ms));
    serde_json::json!({
        "wakes_sent": state.wakes_sent,
        "wake_failures": state.wake_failures,
        "stale_samples": state.stale_samples,
        "guest_stall_pending_ms": state.stall_pending_ms,
        "newest_sample_age_ms": age,
        "note": "the demand-probe channel's own counters at the timeout: wakes written, wakes the channel refused, guest samples the host refused (not newer), and the guest's own starved-probe mark",
    })
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

/// P12b: the per-request settle deadline (`settle_timeout_ms`), clamped to a
/// sane range. `None` keeps the verb's documented default, so existing callers
/// are unchanged. A deadline only bounds the wait: on expiry the reply still
/// carries the latest tree and frame identity with `settled:false`.
fn request_settle_timeout(request: &serde_json::Value, default: Duration) -> Duration {
    match request.get("settle_timeout_ms").and_then(|v| v.as_u64()) {
        Some(ms) => Duration::from_millis(ms.clamp(1, 600_000)),
        None => default,
    }
}

// ---------------------------------------------------------------- W43: exit evidence
//
// Two harness failure classes were indistinguishable from app behaviour:
//
// * a full scratch disk surfaced as `INTERNAL: raydo-art session exited` in the
//   caller (or as a caller-side Rust panic with no stderr at all), and
// * a session that ended mid-command left no record of *why* it ended.
//
// A full disk is a **host** condition: it must be a structured, retryable
// `HOST_DISK_FULL` before the guest starts (preflight) and at the capture write
// (mid-session). Every launch now also writes `session-exit.json` next to its
// frames: guest exit/signal, the last stage marker, the guest's own
// `RAYDOLAUNCH {…}` crash line, the cgroup/guard notes and the free space.

/// Free bytes on the filesystem holding `path` (`statvfs`). `None` when the
/// answer cannot be read: a missing answer must never refuse a run by itself.
pub fn disk_free_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

/// Is this `io::Error` the scratch filesystem refusing a write (ENOSPC 28,
/// EDQUOT 122)? Those are host conditions, never guest behaviour.
pub fn is_disk_full(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(28) | Some(122))
}

/// Should a run be refused for lack of scratch space? A free-space answer that
/// could not be read (`None`) never refuses a run by itself.
#[must_use]
pub fn disk_full_for_run(free: Option<u64>, min_bytes: u64) -> bool {
    matches!(free, Some(f) if f < min_bytes)
}

/// The last stage marker this process passed, so a panic or an abrupt exit names
/// the stage instead of only "session exited".
static LAST_STAGE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn note_stage(name: &str) {
    crate::stage(name);
    if let Ok(mut slot) = LAST_STAGE.lock() {
        *slot = Some(name.to_string());
    }
}

fn last_stage() -> Option<String> {
    LAST_STAGE.lock().ok().and_then(|g| g.clone())
}

/// One self-describing record per launch, written next to the frames. Never
/// fatal: the record is evidence, not a gate.
/// The structured fields of the guest's own crash line, when it printed one.
///
/// The line is `RAYDOLAUNCH {json}`; the JSON already carries `outcome`, `code`,
/// `message`, and (R4) `exception`/`stack`/`causes`. A guest from an older image
/// without those keys simply yields the smaller object.
fn guest_crash_detail(guest_crash: Option<&str>) -> Option<serde_json::Value> {
    let json = guest_crash?.strip_prefix("RAYDOLAUNCH ")?;
    serde_json::from_str::<serde_json::Value>(json).ok()
}

/// Whether the launched app process lost its Binder connection. Its windows and
/// their layers go with it, so C1 has no frame although it had one before.
fn primary_process_gone(live: &raydo_services::registry::LiveHandles) -> bool {
    let atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
    !atms.processes.iter().any(|process| process.tag == 0)
}

fn wait_for_child_exit(child: &mut std::process::Child, limit: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            status => return status.ok().flatten(),
        }
    }
}

fn guest_exit_reply(
    cmd: &str,
    error: String,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    status: Option<std::process::ExitStatus>,
    extra: serde_json::Value,
) -> serde_json::Value {
    guest_exit_reply_for(cmd, error, probe_state, 0, 0, None, status, extra)
}

/// U2: an exited process's structured failure reply. The crash record is
/// matched to this process tag and instance; a secondary uses its own stdout
/// EOF flag instead of the primary's.
fn guest_exit_reply_for(
    cmd: &str,
    error: String,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    tag: u32,
    instance: u64,
    stdout_eof: Option<&std::sync::atomic::AtomicBool>,
    status: Option<std::process::ExitStatus>,
    extra: serde_json::Value,
) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_millis(500);
    let (crash, native_crash) = loop {
        let state = probe_state.lock().unwrap_or_else(|e| e.into_inner());
        let crash = state
            .guest_launch
            .get(&tag)
            .filter(|record| record.instance == instance)
            .map(|record| record.line.clone());
        let eof = stdout_eof
            .map(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
            .unwrap_or_else(|| state.stdout_eof.load(std::sync::atomic::Ordering::Acquire));
        let err_eof = tag != 0 || state.stderr_eof.load(std::sync::atomic::Ordering::Acquire);
        let native_lines = if tag == 0 && !state.native_crash_lines.is_empty() {
            Some(state.native_crash_lines.join("\n"))
        } else {
            None
        };
        if (crash.is_some() || eof) && (native_lines.is_some() || err_eof)
            || Instant::now() >= deadline
        {
            let nc = native_lines
                .as_deref()
                .and_then(|s| crate::crash::analyze("", s, &[]));
            break (crash, nc);
        }
        drop(state);
        std::thread::sleep(Duration::from_millis(2));
    };
    let detail = guest_crash_detail(crash.as_deref());
    let (exit, mut signal) = split_exit_status(status);
    if let Some(sig) = native_crash
        .as_ref()
        .and_then(|c| c.signal)
        .and_then(|s| i32::try_from(s).ok())
    {
        if crate::is_guest_crash_signal(sig) && !signal.is_some_and(crate::is_guest_crash_signal) {
            signal = Some(sig);
        }
    }
    let mut reply = serde_json::json!({
        "ok": false,
        "cmd": cmd,
        "code": "GUEST_EXITED",
        "error": error,
        "guest_exit": exit,
        "guest_signal": signal,
        "guest_crash": crash,
        "guest_crash_detail": detail,
        "native_crash": native_crash.as_ref().map(crate::crash::NativeCrash::to_json),
    });
    if let (Some(map), serde_json::Value::Object(extra)) =
        (reply.as_object_mut(), extra)
    {
        for (key, value) in extra {
            map.insert(key, value);
        }
    }
    reply
}

/// Last `limit` logd entries, as `prio/tag/message` strings (oldest first).
fn logd_tail(logs: &[crate::LogEntry], limit: usize) -> Vec<String> {
    let start = logs.len().saturating_sub(limit);
    logs[start..]
        .iter()
        .map(|e| format!("{}/{}: {}", e.priority_name(), e.tag, e.message))
        .collect()
}

/// Last `limit` error/fatal (`E`/`F`, prio >= 6) logd entries (oldest first).
fn logd_error_tail(logs: &[crate::LogEntry], limit: usize) -> Vec<String> {
    let mut errors: Vec<String> = logs
        .iter()
        .filter(|e| e.prio >= 6)
        .map(|e| format!("{}/{}: {}", e.priority_name(), e.tag, e.message))
        .collect();
    let start = errors.len().saturating_sub(limit);
    errors.drain(..start);
    errors
}

/// Last `limit` non-empty lines of a captured stream (oldest first).
fn stdout_tail(text: &str, limit: usize) -> Vec<String> {
    let mut lines: Vec<String> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    let start = lines.len().saturating_sub(limit);
    lines.drain(..start);
    lines
}

fn write_session_exit(
    out: &Path,
    result: &LaunchResult,
    guest_crash: Option<&str>,
    native_crash: Option<&crate::crash::NativeCrash>,
    native_crash_path: Option<&Path>,
    kept_run_dir: Option<&Path>,
) {
    let retryable = matches!(
        result.code.as_deref(),
        Some("HOST_DISK_FULL" | "WEBVIEW_ENGINE_UNAVAILABLE")
    );
    let doc = serde_json::json!({
        "utc_ms": host_ms(),
        "route": "launch",
        "outcome": result.outcome,
        "code": result.code,
        "retryable": retryable,
        "guest_exit": result.guest_exit,
        "guest_signal": result.guest_signal,
        "wall_ms": result.wall_ms,
        "application_created": result.application_created,
        "activity_resumed": result.activity_launched,
        "stage": last_stage(),
        "guest_crash": guest_crash,
        // R4: the guest's crash line carries its own `exception`, `stack` and
        // `causes` (each cause with class, message and stack). Parsing it here
        // keeps `guest_crash` byte-for-byte for existing readers while the
        // structured fields are usable directly by an agent.
        "guest_crash_detail": guest_crash_detail(guest_crash),
        // R3: a guest killed by a signal carries the fault address, si_code,
        // faulting thread and the runtime's native backtrace (mapped library +
        // offset). `None` when the guest died without producing either the
        // shim line or ART's dump — the plain `guest_signal` stays the evidence.
        "native_crash": native_crash.map(crate::crash::NativeCrash::to_json),
        "native_crash_path": native_crash_path.map(|p| p.display().to_string()),
        // R3: where the crashed run's tree was kept (extracted native libs,
        // loaders, `/proc` leftovers, `out/`), when retention kept it. Absent
        // when nothing was kept (host-sent signal, no crash record, cap 0).
        "kept_run_dir": kept_run_dir.map(|p| p.display().to_string()),
        // R4: a guest that died without printing a crash line (native abort,
        // `System.exit`, a kill) still has the framework's own logd trail and
        // its last stdout/stderr lines. Bounded, newest last.
        "logd_tail": logd_tail(&result.logs, 24),
        "error_logs": logd_error_tail(&result.logs, 24),
        "unsupported_apis": result.unsupported,
        "logd_final": FINAL_LOGD_FILE,
        "stdout_tail": stdout_tail(&result.stdout, 32),
        "stderr_tail": stdout_tail(&result.stderr, 16),
        "disk_free_bytes": disk_free_bytes(out),
        // W48: which heap configuration this session ran with (the
        // `RAYDO_ART_HEAP*` seam, resolved and validated before the guest).
        "heap": crate::props::effective_heap_json(),
        // ABIGATE: the package-level ABI gate's inventory when the launch was
        // refused before the guest (`code: UNSUPPORTED_ABI`), so the CLI can
        // put `apk_abis`/`host_abi`/`libs_sample` in the error's `details`
        // without re-reading the APK.
        "abi": result.abi,
        "system_apk": result.system_apk,
        "cgroup": result.notes.iter().find(|n| n.starts_with("cgroup:")),
        "logd": result.notes.iter().find(|n| n.starts_with("logd:")),
        // H17: a guest that exits 126 before its first frame is the guard
        // failing closed, and the guard's own ERR line is the only statement of
        // *why*. Keep it (and the other host notes) in the record the caller
        // reads, instead of leaving an exit code with no cause.
        "guard": result.notes.iter().find(|n| n.starts_with("seccomp:")).cloned(),
        "notes": result.notes,
        "stdout_tail_last": result.stdout.lines().rev().find(|l| !l.trim().is_empty()),
        "stderr_tail_last": result.stderr.lines().rev().find(|l| !l.trim().is_empty()),
    });
    let _ = fs::create_dir_all(out);
    let _ = fs::write(
        out.join("session-exit.json"),
        serde_json::to_vec_pretty(&doc).unwrap_or_default(),
    );
    write_final_logd(out, &result.logs, logd_dropped(&result.notes));
}

/// Name of the full logd dump next to `session-exit.json` (JSON lines, one
/// `{seq, prio, tag, message}` per entry, `seq` = 1-based ordinal in the guest's
/// log sink). The verifier flushes the guest's log only *between steps*, so every
/// entry written after the last flush -- and, for a guest that died, the entries
/// that explain *why* (a native abort's assertion text) -- is otherwise lost
/// from `logs/logcat.txt`. `raydo verify` merges the entries it is missing.
pub const FINAL_LOGD_FILE: &str = "logd-final.jsonl";

/// Entries the sink dropped from the front (`logd: K entries kept of T (D
/// dropped, ...)`), so a dump's `seq` stays the sink's absolute ordinal.
fn logd_dropped(notes: &[String]) -> u64 {
    notes
        .iter()
        .find(|n| n.starts_with("logd: "))
        .and_then(|n| n.split('(').nth(1))
        .and_then(|n| n.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

fn write_final_logd(out: &Path, logs: &[crate::LogEntry], dropped: u64) {
    use std::io::Write as _;
    let Ok(file) = fs::File::create(out.join(FINAL_LOGD_FILE)) else {
        return;
    };
    let mut writer = std::io::BufWriter::new(file);
    for (index, entry) in logs.iter().enumerate() {
        let line = serde_json::json!({
            "seq": dropped + index as u64 + 1,
            "prio": entry.prio,
            "tag": entry.tag,
            "message": entry.message,
            "ts_ms": entry.ts_ms,
            "pid": entry.pid,
        });
        let _ = writeln!(writer, "{line}");
    }
    let _ = writer.flush();
}

/// A panic inside the launcher is a harness bug and must leave a record with the
/// stage it died in (a caller that only sees EOF otherwise reports `INTERNAL`).
fn install_session_panic_hook(out: &Path) {
    let out = out.to_path_buf();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let doc = serde_json::json!({
            "utc_ms": host_ms(),
            "route": "launch",
            "outcome": "crash",
            "code": "HOST_PANIC",
            "retryable": false,
            "stage": last_stage(),
            "panic": info.to_string(),
            "disk_free_bytes": disk_free_bytes(&out),
        });
        let _ = fs::create_dir_all(&out);
        let _ = fs::write(
            out.join("session-exit.json"),
            serde_json::to_vec_pretty(&doc).unwrap_or_default(),
        );
        // A caller blocked on a command reply must get a structured line, not
        // an EOF it can only report as `INTERNAL: session exited`.
        if std::env::var_os("RAYDOLAUNCH_INTERACTIVE").is_some() {
            protocol_write(&serde_json::json!({
                "ok": false, "cmd": "session", "code": "HOST_PANIC", "retryable": false,
                "error": format!("the launcher panicked (stage {:?}): {}", last_stage(), info),
            }));
        }
        previous(info);
    }));
}

/// W43: AF_UNIX `sun_path` is 108 bytes and every socket used to live under the
/// caller's `--data` dir, which `run-exclusive.sh` derives from the task name
/// (`data-<task>-<pid>`). A task name of 17+ characters pushed the peer socket
/// past `SUN_LEN` and `bind()` failed with `io: socket path too long` **before
/// the guest started** — the caller could only report
/// `INTERNAL: raydo-art session exited` (W41 evidence
/// `results/art-runtime/evidence/W41-socket-path-too-long.txt`).
///
/// The sockets are host-side only: the sandbox binds them to fixed guest paths
/// (`/dev/socket`, `/data/raydo-launch.sock`), so their host location is free.
/// They are bound in a short runtime dir instead, independent of the task name
/// and of the `--data` path length:
/// `/run/user/<uid>/raydo-art-<pid>-<seq>/`, falling back to
/// `<repo>/.cache/art-sock/<pid>-<seq>/`. The directory is removed on drop.
struct ShortSocketDir(PathBuf, bool);

impl ShortSocketDir {
    fn new() -> std::io::Result<Self> {
        Self::new_named("art")
    }

    /// A fresh short socket directory named `raydo-<kind>-<pid>-<seq>-<nonce>`.
    ///
    /// `kind = "art"` is the session's socket directory (bind-mounted into the
    /// guest at `/dev/socket`), `kind = "view"` is the live-view directory, which
    /// is **never** mounted anywhere and must stay host-only.
    ///
    /// The random hex nonce prevents a reconnecting live-view watcher from
    /// attaching to a different guest if the OS reuses a prior launcher PID
    /// with the same in-process sequence counter.
    ///
    /// Every candidate is created 0700 and then verified (a directory, owned by
    /// this uid, mode 0700); a candidate that cannot be made private is skipped
    /// rather than used, and `/dev/shm` — which is world-visible by default — is
    /// only ever used through the same 0700 + owner check.
    fn candidate_dirs(kind: &str) -> Vec<PathBuf> {
        use std::io::Read;
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let mut nonce_bytes = [0u8; 8];
        let got_random = fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut nonce_bytes))
            .is_ok();
        let nonce = if got_random {
            u64::from_le_bytes(nonce_bytes)
        } else {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            nanos ^ ((std::process::id() as u64) << 32) ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        };
        let id = format!("{}-{}-{:016x}", std::process::id(), seq, nonce);
        let uid = unsafe { libc::getuid() };
        let runtime = PathBuf::from(format!("/run/user/{uid}"));
        let mut candidates = Vec::new();
        if runtime.is_dir() {
            candidates.push(runtime.join(format!("raydo-{kind}-{id}")));
        }
        if let Ok(root) = crate::repo_root() {
            candidates.push(
                root.join(".cache")
                    .join(format!("raydo-{kind}-sock"))
                    .join(&id),
            );
        }
        candidates.push(PathBuf::from(format!("/dev/shm/raydo-{kind}-{id}")));
        candidates
    }

    fn new_named(kind: &str) -> std::io::Result<Self> {
        Self::select_candidate(Self::candidate_dirs(kind), kind == "view")
    }

    fn select_candidate(candidates: Vec<PathBuf>, is_view: bool) -> std::io::Result<Self> {
        let mut last = None;
        for dir in candidates {
            if !socket_dir_fits_sun_path(&dir) {
                last = Some(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "socket dir {} exceeds unix sun_path limit",
                        dir.display()
                    ),
                ));
                continue;
            }
            match private_dir(&dir) {
                Ok(()) => return Ok(Self(dir, is_view)),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no short socket dir available",
            )
        }))
    }

    /// Z4 (research seam): use an explicit directory, and leave it in place on
    /// drop (the session directory is the shared plan's, not this process's).
    fn at(dir: &Path) -> std::io::Result<Self> {
        private_dir(dir)?;
        Ok(Self(dir.to_path_buf(), false))
    }
}

/// True when `dir/<socket-leaf>` fits within the platform's `sockaddr_un::sun_path`
/// buffer (including the separating `/` and trailing NUL byte).
fn socket_dir_fits_sun_path(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    // Covers every socket leaf bound inside ShortSocketDir (`webview.sock` = 12,
    // `peer.sock` = 9, `view.sock` = 9, `dnsproxyd` = 9, `logdw` = 5) with headroom.
    const MAX_SOCKET_LEAF_BYTES: usize = 16;
    // SAFETY: zeroed `sockaddr_un` is valid; only inspecting `sun_path` array length.
    let sun_path_cap = unsafe { std::mem::zeroed::<libc::sockaddr_un>() }
        .sun_path
        .len();
    dir.as_os_str()
        .as_bytes()
        .len()
        .saturating_add(1 + MAX_SOCKET_LEAF_BYTES + 1)
        <= sun_path_cap
}

/// Create (or verify) a directory that only this uid may use: 0700 and ours.
///
/// Refuses — never silently ignores — an existing path that is not a directory,
/// is owned by another uid, or cannot be tightened to 0700. The live-view socket
/// directory must be **host-only**: it is never bind-mounted into a guest, and
/// the guest runs as this same uid, so file modes alone are not a boundary (the
/// mount namespace is).
fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let metadata = fs::symlink_metadata(dir)?;
    if !metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a directory", dir.display()),
        ));
    }
    if metadata.uid() != unsafe { libc::getuid() } {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} is owned by uid {} (expected {})",
                dir.display(),
                metadata.uid(),
                unsafe { libc::getuid() }
            ),
        ));
    }
    let mode = metadata.permissions().mode() & 0o777;
    if mode != 0o700 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        let after = fs::symlink_metadata(dir)?.permissions().mode() & 0o777;
        if after != 0o700 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "{} has mode {after:o}, could not make it 0700",
                    dir.display()
                ),
            ));
        }
    }
    Ok(())
}

impl Drop for ShortSocketDir {
    fn drop(&mut self) {
        // Z4: a foreign-guest session directory is owned by the driver. The
        // host-only live-view directory (field 1) is never the driver's: it is
        // always removed here.
        if !self.1 && std::env::var_os("RAYDO_ZYGOTE_SESSION").is_some() {
            return;
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Write one private control file (mode `0600`) with no symlink following.
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

/// Remove a stale relay guest PID file before a new proxy starts. Absence is
/// expected; any other failure fails closed so a readable stale file cannot win.
fn remove_stale_guest_pid(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::Io(error)),
    }
}

enum PrivatePid {
    Missing,
    Valid(i32),
    Invalid(String),
}

/// Read a positive PID from a private `0600` regular control file owned by
/// this uid. One no-follow open serves both the metadata check and the read,
/// so a concurrent rename cannot make a valid file look invalid.
fn read_private_pid_file(path: &Path) -> PrivatePid {
    use std::io::Read as _;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return PrivatePid::Missing;
        }
        Err(error) => {
            return PrivatePid::Invalid(format!("cannot open: {error}"));
        }
    };
    let meta = match file.metadata() {
        Ok(meta) => meta,
        Err(error) => return PrivatePid::Invalid(format!("cannot stat: {error}")),
    };
    if !meta.is_file() {
        return PrivatePid::Invalid("not a regular file".into());
    }
    if meta.uid() != unsafe { libc::getuid() } {
        return PrivatePid::Invalid("not owned by this user".into());
    }
    if meta.mode() & 0o077 != 0 {
        return PrivatePid::Invalid("file mode is not private".into());
    }
    let mut text = String::new();
    if let Err(error) = file.read_to_string(&mut text) {
        return PrivatePid::Invalid(format!("cannot read: {error}"));
    }
    match text.trim().parse::<i32>() {
        Ok(pid) if pid > 0 => PrivatePid::Valid(pid),
        _ => PrivatePid::Invalid("not a positive PID".into()),
    }
}

/// Bounded wait for the relay proxy's guest PID file. Fail closed on proxy exit,
/// timeout, or an invalid published file; kill the proxy and its cgroup on
/// failure so a session is never left half-started.
fn wait_guest_pid(child: &mut std::process::Child, path: &Path) -> Result<i32> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match read_private_pid_file(path) {
            PrivatePid::Valid(pid) => match child.try_wait() {
                Ok(None) => return Ok(pid),
                Ok(Some(status)) => {
                    return Err(Error::Layout(format!(
                        "relay proxy exited before guest pid {} was accepted: {status}",
                        path.display()
                    )));
                }
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Io(error));
                }
            },
            PrivatePid::Invalid(reason) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Layout(format!(
                    "relay proxy published an invalid guest pid file {}: {reason}",
                    path.display()
                )));
            }
            PrivatePid::Missing => {}
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut reason = String::new();
                if let Some(stderr) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(
                        &mut std::io::Read::take(stderr, 2048),
                        &mut reason,
                    );
                }
                return Err(Error::Layout(format!(
                    "the network of the session did not start ({status}): {}",
                    reason.trim()
                )));
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Io(error));
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Layout(format!(
                "relay proxy did not publish guest pid {} within 10s",
                path.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Z4 (research seam, off by default): publish this session's contract so the
/// shared zygote can fork a child that binds exactly this session's writable
/// root, sockets and importer socket. Written last, atomically: a zygote that
/// sees `argv` knows every other file it needs is already there.
#[allow(clippy::too_many_arguments)]
fn write_zygote_session(
    dir: &Path,
    run: &crate::RunDir,
    sockets: &Path,
    peer_sock: &Path,
    staging: &Path,
    out: &Path,
    package: &str,
    guest_args: &[String],
    control_session: &str,
) -> Result<()> {
    fs::create_dir_all(dir)?;
    let doc = serde_json::json!({
        "package": package,
        "pid": std::process::id(),
        "run_root": run.path().display().to_string(),
        "sockets": sockets.display().to_string(),
        "peer_sock": peer_sock.display().to_string(),
        "staging": staging.display().to_string(),
        "out": out.display().to_string(),
        "guest_args": guest_args,
    });
    let tmp = dir.join("session.json.tmp");
    fs::write(
        &tmp,
        serde_json::to_vec_pretty(&doc).map_err(|e| Error::Layout(e.to_string()))?,
    )?;
    fs::rename(&tmp, dir.join("session.json"))?;
    let mut argv = String::new();
    for a in guest_args {
        argv.push_str(a);
        argv.push('\n');
    }
    // The forked zygote child inherits the keeper's environment, so its probe
    // identity cannot come from the keeper. Carry this session's control
    // identity after the production arguments for `LaunchMain.main`.
    argv.push_str(control_session);
    argv.push('\n');
    argv.push_str("0\n");
    argv.push_str("0\n");
    let tmp = dir.join("argv.tmp");
    fs::write(&tmp, argv)?;
    fs::rename(&tmp, dir.join("argv"))?;
    Ok(())
}

/// The structured refusal for a scratch disk that cannot hold this run's frames.
/// ABIGATE: the refusal for an APK whose native code has no `lib/<host-abi>/`.
///
/// Shaped like [`disk_full_result`] — no guest ran, nothing is a pass — and it
/// carries the inventory the caller needs to act on it (`apk_abis`,
/// `host_abi`, `libs_sample`) in `abi` *and* in `code == UNSUPPORTED_ABI`, the
/// documented protocol code.
fn abi_gate_result(
    opts: &LaunchOpts,
    package: &str,
    apk_abis: &[String],
    libs_sample: &[String],
    policy: &raydo_apk::AbiPolicy,
) -> LaunchResult {
    let host_abi = raydo_services::native_libs::HOST_ABI;
    let supported = policy.supported_abis().join(", ");
    let mut note = format!(
        "UNSUPPORTED_ABI: the APK ships native code only for [{}], and supported ABIs are \
         [{supported}]; no guest was started (AOSP PackageManager refuses the same \
         package with INSTALL_FAILED_NO_MATCHING_ABIS)",
        apk_abis.join(", ")
    );
    if let Some(missing) = policy.arm64_missing_component() {
        note.push_str(&format!("; arm64 translation unavailable: missing {missing}"));
    }
    let mut abi = serde_json::json!({
        "apk_abis": apk_abis,
        "host_abi": host_abi,
        "supported_abis": policy.supported_abis(),
        "libs_sample": libs_sample,
    });
    if let Some(missing) = policy.arm64_missing_component() {
        abi["arm64_missing"] = serde_json::json!(missing);
    }
    LaunchResult {
        outcome: Outcome::Unsupported,
        code: Some("UNSUPPORTED_ABI".to_string()),
        boot_image: None,
        apk: opts.apk.display().to_string(),
        package: package.to_string(),
        until: opts.until.clone(),
        application_created: false,
        activity_launched: false,
        guest_exit: None,
        guest_signal: None,
        wall_ms: 0,
        activity: None,
        activity_target: None,
        timeout_ms: None,
        application_marker: None,
        activity_marker: None,
        looper_trace: Vec::new(),
        bind_application: BindDelivery {
            request_bytes: None,
            delivered: false,
            app_thread_wire: None,
            code: raydo_binder_peer::peer::BIND_APPLICATION_CODE,
        },
        service_calls: Vec::new(),
        unsupported: Vec::new(),
        stdout: String::new(),
        stderr: String::new(),
        logs: Vec::new(),
        heap: Some(crate::props::effective_heap_json()),
        extra_packages: None,
        processes: None,
        notes: vec![note],
        abi: Some(abi),
        translated: None,
        system_apk: None,
        marker: None,
    }
}

fn disk_full_result(opts: &LaunchOpts, package: &str, free: u64, min: u64) -> LaunchResult {
    LaunchResult {
        outcome: Outcome::Unsupported,
        code: Some("HOST_DISK_FULL".to_string()),
        // The disk-full refusal happens before the image is resolved.
        boot_image: None,
        apk: opts.apk.display().to_string(),
        package: package.to_string(),
        until: opts.until.clone(),
        application_created: false,
        activity_launched: false,
        guest_exit: None,
        guest_signal: None,
        wall_ms: 0,
        activity: None,
        activity_target: None,
        timeout_ms: None,
        application_marker: None,
        activity_marker: None,
        looper_trace: Vec::new(),
        bind_application: BindDelivery {
            request_bytes: None,
            delivered: false,
            app_thread_wire: None,
            code: raydo_binder_peer::peer::BIND_APPLICATION_CODE,
        },
        service_calls: Vec::new(),
        unsupported: Vec::new(),
        stdout: String::new(),
        stderr: String::new(),
        logs: Vec::new(),
        heap: Some(crate::props::effective_heap_json()),
        extra_packages: None,
        processes: None,
        notes: vec![format!(
            "HOST_DISK_FULL: {free} bytes free on the scratch filesystem, below \
             RAYDO_ART_MIN_DISK_MB={} MiB; refusing to start a guest whose frames cannot be \
             written (retryable=true)",
            min / 1024 / 1024
        )],
        abi: None,
        translated: None,
        system_apk: None,
        marker: None,
    }
}

fn webview_engine_unavailable_result(
    opts: &LaunchOpts,
    package: &str,
    message: &str,
) -> LaunchResult {
    LaunchResult {
        outcome: Outcome::Unsupported,
        code: Some("WEBVIEW_ENGINE_UNAVAILABLE".to_string()),
        boot_image: None,
        apk: opts.apk.display().to_string(),
        package: package.to_string(),
        until: opts.until.clone(),
        application_created: false,
        activity_launched: false,
        guest_exit: None,
        guest_signal: None,
        wall_ms: 0,
        activity: None,
        activity_target: None,
        timeout_ms: None,
        application_marker: None,
        activity_marker: None,
        looper_trace: Vec::new(),
        bind_application: BindDelivery {
            request_bytes: None,
            delivered: false,
            app_thread_wire: None,
            code: raydo_binder_peer::peer::BIND_APPLICATION_CODE,
        },
        service_calls: Vec::new(),
        unsupported: Vec::new(),
        stdout: String::new(),
        stderr: String::new(),
        logs: Vec::new(),
        heap: Some(crate::props::effective_heap_json()),
        extra_packages: None,
        processes: None,
        notes: vec![format!("WEBVIEW_ENGINE_UNAVAILABLE: {message}")],
        abi: None,
        translated: None,
        system_apk: None,
        marker: None,
    }
}

fn system_apk_missing_result(
    opts: &LaunchOpts,
    package: &str,
    missing: &raydo_services::module::MissingSystemApk,
) -> LaunchResult {
    LaunchResult {
        outcome: Outcome::Unsupported,
        code: Some("SYSTEM_APK_MISSING".to_string()),
        boot_image: None,
        apk: opts.apk.display().to_string(),
        package: package.to_string(),
        until: opts.until.clone(),
        application_created: false,
        activity_launched: false,
        guest_exit: None,
        guest_signal: None,
        wall_ms: 0,
        activity: None,
        activity_target: None,
        timeout_ms: None,
        application_marker: None,
        activity_marker: None,
        looper_trace: Vec::new(),
        bind_application: BindDelivery {
            request_bytes: None,
            delivered: false,
            app_thread_wire: None,
            code: raydo_binder_peer::peer::BIND_APPLICATION_CODE,
        },
        service_calls: Vec::new(),
        unsupported: Vec::new(),
        stdout: String::new(),
        stderr: String::new(),
        logs: Vec::new(),
        heap: Some(crate::props::effective_heap_json()),
        extra_packages: None,
        processes: None,
        notes: vec![format!(
            "SYSTEM_APK_MISSING: module {} needs system app {} at {}: {}",
            missing.module,
            missing.app,
            missing.path.display(),
            missing.staging
        )],
        abi: None,
        translated: None,
        system_apk: Some(serde_json::json!({
            "module": missing.module,
            "package": missing.app,
            "missing_apk": missing.path.display().to_string(),
            "staging": missing.staging,
        })),
        marker: None,
    }
}

fn unsupported_configuration_result(opts: &LaunchOpts, package: &str) -> LaunchResult {
    LaunchResult {
        outcome: Outcome::Unsupported,
        code: Some("UNSUPPORTED_CONFIGURATION".to_string()),
        boot_image: None,
        apk: opts.apk.display().to_string(),
        package: package.to_string(),
        until: opts.until.clone(),
        application_created: false,
        activity_launched: false,
        guest_exit: None,
        guest_signal: None,
        wall_ms: 0,
        activity: None,
        activity_target: None,
        timeout_ms: None,
        application_marker: None,
        activity_marker: None,
        looper_trace: Vec::new(),
        bind_application: BindDelivery {
            request_bytes: None,
            delivered: false,
            app_thread_wire: None,
            code: raydo_binder_peer::peer::BIND_APPLICATION_CODE,
        },
        service_calls: Vec::new(),
        unsupported: Vec::new(),
        stdout: String::new(),
        stderr: String::new(),
        logs: Vec::new(),
        heap: Some(crate::props::effective_heap_json()),
        extra_packages: None,
        processes: None,
        notes: vec![format!(
            "UNSUPPORTED_CONFIGURATION: {ZYGOTE_NETWORK_REFUSAL_MESSAGE}"
        )],
        abi: None,
        translated: None,
        system_apk: None,
        marker: None,
    }
}

/// Read the per-window draw state of one probe line. `None` when the line does
/// not carry it or an entry is malformed, so nothing binds on a guess.
fn sampled_windows(
    line: &serde_json::Value,
    process: u32,
) -> Option<raydo_services::window_bind::SampledWindows> {
    use raydo_services::window_bind::{SampledWindows, WindowContent, WindowDraw};
    let windows = line
        .get("window_draws")?
        .as_array()?
        .iter()
        .map(|window| {
            Some(WindowDraw {
                layer: i32::try_from(window.get("layer")?.as_i64()?).ok()?,
                content: match window.get("content")?.as_str()? {
                    "hidden" => WindowContent::Hidden,
                    "empty" => WindowContent::Empty,
                    "visible" => WindowContent::Visible,
                    _ => return None,
                },
                queued: window.get("queued")?.as_u64()?,
                replaced: usize::try_from(window.get("replaced")?.as_u64()?).ok()?,
                pending: window.get("pending")?.as_bool()?,
                surface_ns: window.get("surface_ns")?.as_i64()?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(SampledWindows {
        process,
        walk_ns: line.get("walk_ns")?.as_i64()?,
        windows,
    })
}

/// Why this sample's tree may not be bound to C1's current pixels, or `None`
/// when it may. This is the one freshness rule of the fast, quiet-fallback,
/// strict and observe paths; see [`raydo_services::window_bind`].
fn sample_bind_block(
    live: &raydo_services::registry::LiveHandles,
    sample: &ProbeSample,
) -> Option<&'static str> {
    read_bound(live, sample, |_| ()).0
}

/// Check `sample` with [`sample_bind_block`]'s rule and read C1 under the same
/// compositor lock. A window that closes after the check can therefore not
/// change the pixels or the metadata a reply pairs with the tree. The
/// foreground tag is read under that lock too: a process that took the
/// foreground and drew while this waited must be seen.
fn read_bound<T>(
    live: &raydo_services::registry::LiveHandles,
    sample: &ProbeSample,
    read: impl FnOnce(&raydo_services::surface_client::SurfaceState) -> T,
) -> (Option<&'static str>, T) {
    let foreground = || {
        live.top_process
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    read_bound_of(live, sample, foreground, read)
}

/// [`read_bound`] for a sample of the process that `foreground` names, which is
/// read under the locks.
fn read_bound_of<T>(
    live: &raydo_services::registry::LiveHandles,
    sample: &ProbeSample,
    foreground: impl FnOnce() -> u32,
    read: impl FnOnce(&raydo_services::surface_client::SurfaceState) -> T,
) -> (Option<&'static str>, T) {
    let wms = live.wms.lock().unwrap_or_else(|e| e.into_inner());
    let state = live.compositor.lock().unwrap_or_else(|e| e.into_inner());
    let foreground = foreground();
    let block = match &sample.windows {
        Some(windows) => {
            raydo_services::window_bind::tree_bind_block(windows, foreground, &wms, &state)
        }
        None => Some("window-draws-unreported"),
    };
    drop(wms);
    (block, read(&state))
}

fn latest_probe(state: &Arc<std::sync::Mutex<ProbeState>>) -> Option<ProbeSample> {
    let state = state.lock().unwrap_or_else(|e| e.into_inner());
    let top = state.top_process.load(std::sync::atomic::Ordering::Relaxed);
    state
        .by_process
        .get(&top)
        .cloned()
        // Before ATMS has a top (startup), the newest sample of any process is
        // the only one there is; tag 0 is the launched app.
        .or_else(|| state.latest.clone())
}

/// The newest sample, and why it may not be bound to C1's pixels. When C1 only
/// waits for the frame of this sample, wait up to 100 ms for it: a screen that
/// always draws has a newer sample than its stored frame half of the time.
fn latest_probe_with_frame(
    live: &raydo_services::registry::LiveHandles,
    state: &Arc<std::sync::Mutex<ProbeState>>,
) -> Option<(ProbeSample, Option<&'static str>)> {
    let probe = latest_probe(state)?;
    let started = Instant::now();
    loop {
        let block = sample_bind_block(live, &probe);
        if block != Some(raydo_services::window_bind::WINDOW_FRAME_BEHIND)
            || started.elapsed() >= Duration::from_millis(100)
        {
            return Some((probe, block));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Read the foreground process tag and its own newest sample sequence under one
/// lock, with no fallback to another process's sample. Pacing for a switched
/// tag must never compare against a sample that process does not own.
fn foreground_probe_seq(state: &Arc<std::sync::Mutex<ProbeState>>) -> (u32, u64) {
    let state = state.lock().unwrap_or_else(|e| e.into_inner());
    let top = state.top_process.load(std::sync::atomic::Ordering::Relaxed);
    let seq = state
        .by_process
        .get(&top)
        .map(|sample| sample.seq)
        .unwrap_or(0);
    (top, seq)
}

fn command_ack_probe(
    state: &Arc<std::sync::Mutex<ProbeState>>,
    process: u32,
) -> Option<ProbeSample> {
    let state = state.lock().unwrap_or_else(|e| e.into_inner());
    state.by_process.get(&process).cloned().or_else(|| {
        if state.by_process.is_empty() {
            state.latest.clone()
        } else {
            None
        }
    })
}

/// The recipient process's newest sample **if it proves the `sent` WINDOW
/// commands were applied** (its `window_cmd` counter, read at the start of the
/// sample's tree walk, covers them and none failed). `by_process` only moves
/// forward, so a sample read after an acknowledged one is at least as new.
fn window_reply_sample(
    state: &Arc<std::sync::Mutex<ProbeState>>,
    recipient: u32,
    sent: u64,
    failed_seen: u64,
) -> Option<ProbeSample> {
    command_ack_probe(state, recipient)
        .filter(|sample| window_ack(sample, sent, failed_seen) == WindowAck::Applied)
}

/// Bind a control reply to a post-apply sample (MULTIWINDOW_PLAN: a control
/// reply never answers with a stale tree).
///
/// `tree` and `probe_seq` always describe the **recipient** process, the only
/// process whose sample is proven to postdate the command. `tree_process`
/// names it. When the foreground process is another one, its newest sample may
/// predate the command and no counter proves otherwise, so its tree is not
/// attached; `foreground_process` names it and a later `observe` serves its
/// tree.
fn attach_window_reply_tree(
    reply: &mut serde_json::Value,
    sample: ProbeSample,
    recipient: u32,
    foreground: u32,
) {
    if let Some(obj) = reply.as_object_mut() {
        obj.insert("probe_seq".to_string(), serde_json::json!(sample.seq));
        obj.insert("tree".to_string(), sample.tree);
        obj.insert("tree_process".to_string(), serde_json::json!(recipient));
        if foreground != recipient {
            obj.insert(
                "foreground_process".to_string(),
                serde_json::json!(foreground),
            );
        }
    }
}

/// The newest guest `RAYDOUNSUPPORTED` marker and its ordinal.
fn latest_unsupported(
    state: &Arc<std::sync::Mutex<ProbeState>>,
) -> (u64, Option<serde_json::Value>) {
    let state = state.lock().unwrap_or_else(|e| e.into_inner());
    (state.unsupported_seq, state.unsupported.clone())
}

/// Diagnostic (`RAYDOLAUNCH_GUEST_STDERR_FILE`): drain a guest stream into the
/// bounded tail **and** a host file, so a large ART thread dump survives the
fn drain_stderr_lines<R: std::io::Read>(
    mut reader: R,
    cap: usize,
    tee_path: Option<&Path>,
    state: Arc<std::sync::Mutex<ProbeState>>,
) -> TailBuffer {
    let mut tail = TailBuffer::with_cap(cap);
    let mut file = tee_path.and_then(|p| fs::File::create(p).ok());
    let mut written = 0usize;
    let mut chunk = [0u8; 64 * 1024];
    let mut pending = Vec::new();
    let mut push_line = |line: &[u8]| {
        if let Ok(text) = std::str::from_utf8(line) {
            let trimmed = text.trim_end_matches(['\r', '\n']);
            if trimmed.starts_with(crate::crash::CRASH_MARKER)
                || trimmed.starts_with(crate::crash::ABORT_MARKER)
            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if guard.native_crash_lines.len() < 8 {
                    guard.native_crash_lines.push(trimmed.to_string());
                }
            }
        }
    };
    loop {
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                tail.push(&chunk[..n]);
                if let Some(f) = file.as_mut() {
                    if written < 32 * 1024 * 1024 {
                        let take = n.min(32 * 1024 * 1024 - written);
                        let _ = f.write_all(&chunk[..take]);
                        written += take;
                    }
                }
                for &b in &chunk[..n] {
                    if b == b'\n' {
                        push_line(&pending);
                        pending.clear();
                    } else if pending.len() < 4096 {
                        pending.push(b);
                    }
                }
            }
        }
    }
    if !pending.is_empty() {
        push_line(&pending);
    }
    tail
}

/// launcher's 4 KiB result tail. The file is capped at 32 MiB.
fn drain_tee<R: std::io::Read>(mut reader: R, cap: usize, path: &Path) -> TailBuffer {
    let mut tail = TailBuffer::with_cap(cap);
    let mut file = fs::File::create(path).ok();
    let mut written = 0usize;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                tail.push(&chunk[..n]);
                if let Some(f) = file.as_mut() {
                    if written < 32 * 1024 * 1024 {
                        let take = n.min(32 * 1024 * 1024 - written);
                        let _ = f.write_all(&chunk[..take]);
                        written += take;
                    }
                }
            }
        }
    }
    tail
}

/// Drain the guest's stdout into the bounded tail buffer **and** parse the live
/// probe lines as they arrive.
///
/// W36: a probe line is one JSON object and a full window forest can be large
/// (two 2000-node windows ≈ 1 MiB). W27-W32 used a 128 KiB line cap and silently
/// stopped parsing every line at/above it, so the tree froze at the last small
/// sample exactly when a dialog window appeared (W32 misread this as the guest
/// probe throwing). Lines are now read whole up to [`LIVE_PROBE_LINE_CAP`], and
/// an oversized line is counted and named on stderr instead of vanishing.
fn drain_stdout_lines<R: std::io::Read>(
    reader: R,
    cap: usize,
    state: Arc<std::sync::Mutex<ProbeState>>,
    compositor: Option<Arc<std::sync::Mutex<raydo_services::surface_client::SurfaceState>>>,
    tag: u32,
) -> TailBuffer {
    drain_tee_lines(reader, cap, &PathBuf::new(), state, compositor, tag, 0)
}

/// Read one `\n`-terminated line, bounding the bytes held in memory.
///
/// `None` = EOF before any byte; `Some(Some(line))` = a complete line (the
/// newline is kept); `Some(None)` = the line exceeded `cap` and was drained.
fn read_capped_line<R: std::io::BufRead>(reader: &mut R, cap: usize) -> Option<Option<Vec<u8>>> {
    use std::io::BufRead;
    let mut line = Vec::new();
    loop {
        let mut part = Vec::new();
        let remaining = (cap + 1).saturating_sub(line.len());
        let n = std::io::Read::take(&mut *reader, remaining as u64)
            .read_until(b'\n', &mut part)
            .ok()?;
        if n == 0 {
            return if line.is_empty() { None } else { Some(None) };
        }
        let ended = part.ends_with(b"\n");
        if !ended && line.len() + part.len() > cap {
            // Drain the rest of this line without keeping it.
            loop {
                let mut sink = Vec::new();
                match std::io::Read::take(&mut *reader, 64 * 1024).read_until(b'\n', &mut sink) {
                    Ok(0) => break,
                    Ok(_) if sink.ends_with(b"\n") => break,
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            return Some(None);
        }
        line.extend_from_slice(&part);
        if ended {
            return Some(Some(line));
        }
    }
}

/// Same parser as [`drain_stdout_lines`], plus an optional diagnostic tee of the
/// guest's stdout (`RAYDOLAUNCH_GUEST_STDOUT_FILE`), so probe errors and the
/// root-window marker survive the launcher's bounded tail.
fn drain_tee_lines<R: std::io::Read>(
    reader: R,
    cap: usize,
    tee: &Path,
    state: Arc<std::sync::Mutex<ProbeState>>,
    compositor: Option<Arc<std::sync::Mutex<raydo_services::surface_client::SurfaceState>>>,
    tag: u32,
    instance: u64,
) -> TailBuffer {
    use std::io::Write;
    let mut tee_file = if tee.as_os_str().is_empty() {
        None
    } else {
        fs::File::create(tee).ok()
    };
    let mut tee_written = 0usize;
    let mut tail = TailBuffer::with_cap(cap);
    let mut reader = std::io::BufReader::new(reader);
    while let Some(line) = read_capped_line(&mut reader, LIVE_PROBE_LINE_CAP) {
        let Some(line) = line else {
            let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
            state.oversized_lines += 1;
            if state.oversized_lines == 1 {
                eprintln!(
                    "raydo-art: live probe line exceeds {} bytes; sample dropped (never silently)",
                    LIVE_PROBE_LINE_CAP
                );
            }
            continue;
        };
        tail.push(&line);
        if let Some(f) = tee_file.as_mut() {
            if tee_written < 32 * 1024 * 1024 {
                let take = line.len().min(32 * 1024 * 1024 - tee_written);
                let _ = f.write_all(&line[..take]);
                tee_written += take;
            }
        }
        let Ok(text) = std::str::from_utf8(&line) else {
            continue;
        };
        let trimmed = text.trim_end();
        // W59: keep the guest's own timing evidence (its `RAYDOLAUNCH TRACE`
        // looper lines and stall dumps) next to the host's input markers. Only
        // small, human-readable lines go in; probe JSON is already in the tree.
        // ROT4: the guest's diagnostic lines (`RAYDOLAUNCH MARK …`, one per
        // lifecycle/config rung, and its stall dumps) are forwarded to the
        // launcher's stderr unconditionally, so the interactive session trace
        // names a failing rung instead of swallowing it (ROT3 could not tell
        // why the Activity-level rotate sequence did not run). Not env-gated:
        // a swallowed diagnostic is a correctness cost, not a debug nicety.
        if trimmed.starts_with("RAYDOLAUNCH ") || trimmed.starts_with("RAYDOPROBE-STALL") {
            eprintln!("raydo-art: guest: {trimmed}");
            let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
            // SETTLE5: the guest names its own starved probe (a sample posted
            // to the main looper that has not run). Kept as the newest mark so
            // a settle timeout can report a guest-side stall with its measured
            // age, never as a guess.
            if let Some(rest) = trimmed.strip_prefix("RAYDOLAUNCH MARK probe-stalled") {
                if let Some(ms) = rest
                    .split_whitespace()
                    .find_map(|word| word.strip_prefix("pending_ms="))
                    .and_then(|value| value.parse::<u64>().ok())
                {
                    state.stall_pending_ms = Some(ms);
                }
            }
            if let Some(module_id) = trimmed.strip_prefix("RAYDOLAUNCH CAPABILITY_PROMPT ") {
                if module_id.trim() == raydo_services::modules::keystore::MODULE_ID {
                    if let Some(prompts_arc) = state.prompts.as_ref() {
                        if let Ok(mut prompts) = prompts_arc.lock() {
                            raydo_services::modules::keystore::record_off_capability_prompt(
                                &mut prompts,
                                host_ms(),
                            );
                        }
                    }
                }
            }
            state.marks.push_back(trimmed.to_string());
            while state.marks.len() > 64 {
                state.marks.pop_front();
            }
            if let Some(trace) = state.trace.as_mut() {
                trace.line("GUEST", trimmed);
            }
        }
        if let Some(json) = trimmed.strip_prefix(LIVE_PROBE_PREFIX) {
            let parsed = serde_json::from_str::<serde_json::Value>(json);
            if let Err(e) = &parsed {
                let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                state.bad_probe_lines += 1;
                if state.bad_probe_lines == 1 {
                    eprintln!(
                        "raydo-art: live probe line is not valid JSON ({e}); sample dropped, first 160 bytes: {:.160}",
                        &json
                    );
                }
            }
            if let Ok(value) = parsed {
                let seq = value.get("seq").and_then(|v| v.as_u64());
                let tree = value.get("tree");
                if let (Some(seq), Some(tree)) = (seq, tree) {
                    // U2: optional process identity carried by the guest line.
                    // Legacy lines without these fields remain accepted; when
                    // present they must match this session and active process.
                    let session = value
                        .get("session")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    let process_tag = value
                        .get("process_tag")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as u32);
                    let process_generation =
                        value.get("generation").and_then(|v| v.as_u64());
                    let activity = value
                        .get("activity")
                        .and_then(|v| v.as_str())
                        .filter(|a| !a.is_empty())
                        .map(str::to_string);
                    // The root list (`windows`) belongs to the sample; carry it
                    // inside the tree so evidence and step replies can show the
                    // z-order without a second protocol field.
                    let mut tree = tree.clone();
                    if let Some(windows) = value.get("windows") {
                        if let Some(object) = tree.as_object_mut() {
                            object.insert("windows".into(), windows.clone());
                        }
                    }
                    let text_layouts = value
                        .get("text_layouts")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if p3_enabled() {
                        // Guest traversal + tree JSON build (`emit_us`), guest
                        // stamp at JSON build (`time`), and host receipt after
                        // the pipe write and the host's own JSON parse.
                        let emit_us = value.get("emit_us").and_then(|v| v.as_u64()).unwrap_or(0);
                        let guest_ms = value.get("time").and_then(|v| v.as_u64()).unwrap_or(0);
                        let now_us = p3_now_us();
                        let lag_us = now_us.saturating_sub(guest_ms as u128 * 1000);
                        p3_mark(
                            "art",
                            "art.probe_parse",
                            &format!(
                                "seq={seq} emit_us={emit_us} guest_ms={guest_ms} \
                                 probe_lag_us={lag_us} line_bytes={}",
                                json.len()
                            ),
                        );
                    }
                    let generation = compositor
                        .as_ref()
                        .map(|compositor| {
                            compositor
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .latest_generation()
                        })
                        .unwrap_or(0);
                    // P11: event-mode fields are absent in quiet mode, so a
                    // quiet sample parses exactly as before (settled=false,
                    // draw_ms=0 are simply unused there).
                    let event = value.get("settle");
                    if let Some(names) = event
                        .and_then(|e| e.get("anim_callbacks"))
                        .and_then(|v| v.as_array())
                        .filter(|a| !a.is_empty())
                    {
                        let names: Vec<String> = names
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect();
                        let joined = names.join(",");
                        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                        if state.anim_traced != joined {
                            state.anim_traced = joined.clone();
                            if let Some(trace) = state.trace.as_mut() {
                                trace.line("GUEST", &format!("anim_callbacks {joined}"));
                            }
                        }
                    }
                    if let Some(touch) = event
                        .and_then(|e| e.get("in_touch_mode"))
                        .and_then(|v| v.as_bool())
                    {
                        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                        if state.touch_traced != Some(touch) {
                            state.touch_traced = Some(touch);
                            if let Some(trace) = state.trace.as_mut() {
                                trace.line("GUEST", &format!("touch_mode {touch}"));
                            }
                        }
                    }
                    let draw_ms = event
                        .and_then(|v| v.get("draw_ms"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let draw_seq = event
                        .and_then(|v| v.get("draw_seq"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let settled = event
                        .and_then(|v| v.get("settled"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let pending = event
                        .and_then(|v| v.get("pending"))
                        .and_then(|v| v.as_array())
                        .map(|values| {
                            values
                                .iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let string_list = |key: &str| {
                        event
                            .and_then(|v| v.get(key))
                            .and_then(|v| v.as_array())
                            .map(|values| {
                                values
                                    .iter()
                                    .filter_map(|v| v.as_str().map(str::to_string))
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default()
                    };
                    let infinite_animators = string_list("infinite_animators");
                    let active_view_animations = string_list("active_view_animations");
                    let changing_regions = string_list("changing_regions");
                    let window_gone = event
                        .and_then(|v| v.get("window_gone"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let windows = sampled_windows(&value, process_tag.unwrap_or(tag));
                    // P12: the guest is the authority on what it applied.
                    let animations_on = value
                        .get("animations")
                        .and_then(|v| v.get("on"))
                        .and_then(|v| v.as_bool());
                    let window_cmd = value.get("window_cmd").and_then(|c| {
                        Some(WindowCmdCounters {
                            done: c.get("done")?.as_u64()?,
                            failed: c.get("failed")?.as_u64()?,
                        })
                    });
                    let time_cmd = value.get("time_cmd").and_then(GuestCmdCounters::parse);
                    let locale_cmd = value.get("locale_cmd").and_then(GuestCmdCounters::parse);
                    let density_cmd = value.get("density_cmd").and_then(GuestCmdCounters::parse);
                    let reload_cmd = value.get("reload_cmd").and_then(GuestCmdCounters::parse);
                    let reload = value.get("reload").cloned().unwrap_or_default();
                    let theme_cmd = value.get("theme_cmd").and_then(GuestCmdCounters::parse);
                    let rotation = value
                        .get("rotation")
                        .and_then(|v| v.as_u64())
                        .and_then(|r| u8::try_from(r).ok())
                        .filter(|r| *r <= 3);
                    let rotation_cmd = value.get("rotation_cmd").and_then(|c| {
                        Some(RotationCmdCounters {
                            done: c.get("done")?.as_u64()?,
                            failed: c.get("failed")?.as_u64()?,
                            error: c
                                .get("error")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                        })
                    });
                    if let Some(on) = animations_on {
                        set_animations_state(on);
                    }
                    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                    // U2: bind the sample to this Session and active process
                    // instance. A stale drain thread from a dead instance, a
                    // mismatched session or a wrong process tag is dropped.
                    let session_ok = match session.as_deref() {
                        None => true,
                        Some(s) => state.session_id.is_empty() || s == state.session_id,
                    };
                    let tag_ok = process_tag.is_none_or(|t| t == tag);
                    let active_instance = state.process_instances.get(&tag).copied();
                    let generation_ok = active_instance.is_none_or(|active| active == instance)
                        && process_generation
                            .is_none_or(|g| g == active_instance.unwrap_or(instance));
                    if !(session_ok && tag_ok && generation_ok) {
                        state.identity_rejects = state.identity_rejects.saturating_add(1);
                        continue;
                    }
                    // MPROC7: rebase a (re)spawned process's own counter so the
                    // session's probe sequence stays monotonic across a respawn.
                    let raw_seq = seq;
                    let newer = state
                        .last_raw_seq
                        .get(&tag)
                        .map(|&prev| prev < raw_seq)
                        .unwrap_or(true);
                    if newer {
                        state.last_raw_seq.insert(tag, raw_seq);
                        let seq = raw_seq
                            .saturating_add(state.seq_offsets.get(&tag).copied().unwrap_or(0))
                            .max(state.highest_seq.saturating_add(1));
                        state.highest_seq = seq;
                        let at_ms = host_ms();
                        // SETTLE5 diagnostic: the host's own receipt time and
                        // the guest's build time, so a stalled probe can be
                        // attributed to the guest (no line), the pipe (line
                        // without receipt) or the wait (receipt ignored).
                        // Trace-only: no reply changes.
                        if let Some(trace) = state.trace.as_mut() {
                            let guest_ms = value
                                .get("time")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0);
                            let cause = value
                                .get("cause")
                                .and_then(|v| v.as_str())
                                .unwrap_or("?");
                            trace.line(
                                "HOST",
                                &format!(
                                    "probe rx seq={seq} cause={cause} lag_ms={} settled={settled} \
                                     draw_seq={draw_seq} gen={generation}",
                                    at_ms.saturating_sub(guest_ms)
                                ),
                            );
                        }
                        let sample = ProbeSample {
                            seq,
                            tree,
                            text_layouts,
                            activity,
                            at_ms,
                            generation,
                            session,
                            process_tag,
                            process_generation,
                            draw_ms,
                            draw_seq,
                            settled,
                            pending,
                            infinite_animators,
                            active_view_animations,
                            changing_regions,
                            window_gone,
                            windows,
                            animations_on,
                            window_cmd,
                            time_cmd,
                            locale_cmd,
                            density_cmd,
                            reload_cmd,
                            reload,
                            theme_cmd,
                            rotation,
                            rotation_cmd,
                        };
                        state.by_process.insert(tag, sample.clone());
                        // `latest` stays the newest sample of **any** process; it
                        // is the pre-ATMS fallback and the startup loop's input.
                        let newer_any = state.latest.as_ref().map(|p| p.seq < seq).unwrap_or(true);
                        if newer_any {
                            state.latest = Some(sample);
                        }
                    } else {
                        // SETTLE5: a sample the process itself has already
                        // superseded is the evidence a `probe-floor` timeout
                        // cites (the guest sent it, the wait ignored it).
                        state.stale_samples = state.stale_samples.saturating_add(1);
                        let latest = state
                            .latest
                            .as_ref()
                            .map(|p| p.seq)
                            .unwrap_or_default();
                        if let Some(trace) = state.trace.as_mut() {
                            trace.line(
                                "HOST",
                                &format!("probe stale seq={seq} latest={latest}"),
                            );
                        }
                    }
                    // P9: wake the startup loop (and anyone else waiting on a
                    // fresh sample) instead of making it poll for this.
                    let wake = Arc::clone(&state.wake);
                    drop(state);
                    wake.notify();
                }
            }
        } else if let Some(json) = trimmed.strip_prefix(PROBE_ERROR_PREFIX) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(json) {
                let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                state.probe_errors += 1;
                if state.probe_errors == 1 {
                    eprintln!("raydo-art: guest probe error {value}");
                }
                state.probe_error = Some(value);
            }
        } else if trimmed.starts_with("RAYDOLAUNCH {") {
            let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
            let current = state
                .process_instances
                .get(&tag)
                .is_none_or(|active| *active == instance);
            if current {
                state.guest_launch.insert(
                    tag,
                    GuestLaunchRecord {
                        instance,
                        line: trimmed.chars().take(32 * 1024).collect(),
                    },
                );
            }
        } else if let Some(json) = trimmed.strip_prefix(UNSUPPORTED_PREFIX) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(json) {
                let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                state.unsupported = Some(value);
                state.unsupported_seq += 1;
            }
        } else if let Some((seq, outcome)) = parse_commit_text_line(trimmed) {
            let wake = {
                let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                state.commit_text_results.insert(seq, outcome);
                Arc::clone(&state.wake)
            };
            wake.notify();
        } else if let Some((seq, outcome)) = parse_clear_text_line(trimmed) {
            let wake = {
                let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                state.clear_text_results.insert(seq, outcome);
                Arc::clone(&state.wake)
            };
            wake.notify();
        }
    }
    tail
}

struct Capture {
    seq: u64,
    generation: u64,
    frame_number: u64,
    buffer_id: u64,
    producer_id: u32,
    layer_id: i32,
    layer_name: String,
    width: u32,
    height: u32,
    md5: String,
    pixels_fnv1a: u64,
    baseline: CaptureBaseline,
    /// The status strip is in the picture, so `md5` changes with its clock.
    strip: bool,
    non_zero_pixels: usize,
    path: PathBuf,
    bytes: usize,
}

impl Capture {
    fn fields(&self) -> serde_json::Value {
        let mut fields = serde_json::json!({
            "frame_seq": self.seq,
            "md5": self.md5,
            "png": self.path.display().to_string(),
            "capture_source": CAPTURE_SOURCE,
            "capture_label": "Raydo C1 buffer capture (compositor-client stored buffer; not a device capture)",
            "buffer_generation": self.generation,
            "frame_number": self.frame_number,
            "buffer_id": self.buffer_id,
            "producer_id": self.producer_id,
            "layer_id": self.layer_id,
            "layer_name": self.layer_name,
            "width": self.width,
            "height": self.height,
            "png_bytes": self.bytes,
            "pixels_fnv1a": format!("{:016x}", self.pixels_fnv1a),
            "non_zero_pixels": self.non_zero_pixels,
        });
        if self.strip {
            fields["app_pixels"] = serde_json::json!(format!("{:032x}", self.baseline.1));
        }
        fields
    }
}

/// Capture the newest C1 buffer as a PNG and return it with its evidence.
fn capture_c1(
    live: &raydo_services::registry::LiveHandles,
    dir: &Path,
    seq: &mut u64,
) -> std::io::Result<Option<Capture>> {
    let t_capture = m5_now_us();
    let frame = {
        let state = live.compositor.lock().unwrap_or_else(|e| e.into_inner());
        state.capture_latest()
    };
    m5_trace("art.capture_composite", t_capture, m5_now_us(), "");
    write_capture(frame, dir, seq)
}

/// Join a hash thread, or compute the hash inline when the thread could not start.
fn join_or_compute<T>(
    spawned: std::io::Result<std::thread::ScopedJoinHandle<'_, T>>,
    compute: impl FnOnce() -> T,
) -> T {
    match spawned {
        Ok(thread) => thread.join().expect("fnv1a thread"),
        Err(_) => compute(),
    }
}

/// Write an already captured C1 frame as a PNG and return it with its evidence.
fn write_capture(
    frame: Option<raydo_services::surface_client::FrameCapture>,
    dir: &Path,
    seq: &mut u64,
) -> std::io::Result<Option<Capture>> {
    let Some(frame) = frame else {
        return Ok(None);
    };
    let t_encode = m5_now_us();
    fs::create_dir_all(dir)?;
    *seq += 1;
    let path = dir.join(format!(
        "raydo-c1-layer{}-frame-{}-g{}-c{}.png",
        frame.layer_id, frame.frame_number, frame.generation, *seq
    ));
    // P2: the PNG is written once and hashed once, in the same pass, on the
    // caller's thread while a second thread encodes it. SHOTZ (ADR-0027 #6)
    // made the file ~130x smaller (real deflate instead of stored blocks), so
    // the write+MD5 that used to cost ~11 ms over 9.5 MB is now ~0.1 ms over
    // ~80 KB and the encode is the only part left to overlap. `content_hash`
    // is still the MD5 of exactly the bytes in this file.
    let (pixels_fnv1a, encoded) = std::thread::scope(|scope| {
        let fnv = std::thread::Builder::new()
            .name("raydo-fnv1a".to_string())
            .spawn_scoped(scope, || raydo_services::frame_hash::fnv1a_pixels(&frame.rgba).0);
        let encoded =
            encode_write_and_hash(frame.width, frame.height, frame.stride, &frame.rgba, &path);
        (
            join_or_compute(fnv, || raydo_services::frame_hash::fnv1a_pixels(&frame.rgba).0),
            encoded,
        )
    });
    let (bytes, md5, encode_us, write_us, hash_us) = encoded?;
    let t_end = m5_now_us();
    m5_trace(
        "art.png_encode",
        t_encode,
        t_encode + encode_us as u128,
        &format!("png_bytes={bytes} pipelined=1"),
    );
    m5_trace("art.png_write", t_encode, t_encode + write_us as u128, "");
    m5_trace(
        "art.md5_file",
        t_encode,
        t_encode + hash_us as u128,
        "in_process=1",
    );
    m5_trace("art.capture_total", t_encode, t_end, "");
    if p3_enabled() {
        p3_trace(
            "art",
            "art.md5_file",
            t_encode,
            t_encode + hash_us as u128,
            "in_process=1",
        );
        p3_trace("art", "art.capture_total", t_encode, t_end, "");
    }
    // ZM2 quick-win knob (off by default): trim after a capture. W1's default
    // mmap threshold already returns the frame buffers on free, so this is now
    // only a measurement knob, not part of the production path.
    if std::env::var_os("RAYDO_ART_TRIM_AFTER_CAPTURE").is_some() {
        #[cfg(target_env = "gnu")]
        unsafe {
            libc::malloc_trim(0);
        }
    }
    Ok(Some(Capture {
        seq: *seq,
        generation: frame.generation,
        frame_number: frame.frame_number,
        buffer_id: frame.buffer_id,
        producer_id: frame.producer_id,
        layer_id: frame.layer_id,
        layer_name: frame.layer_name,
        width: frame.width,
        height: frame.height,
        md5,
        pixels_fnv1a,
        baseline: (frame.revision, frame.change_hash),
        strip: frame.change_hash != frame.pixel_hash,
        non_zero_pixels: frame.non_zero_pixels,
        path,
        bytes,
    }))
}

/// Encode one frame to `path` and return `(bytes, md5_hex, encode_us,
/// write_us, hash_us)`.
///
/// The encoder runs on a second thread and hands over 1 MiB chunks; this thread
/// writes each chunk to the file and folds it into the MD5, so every byte is
/// traversed once by the hasher and once by the write, in cache-hot chunks, and
/// the encode's own CPU overlaps both. The file is created (truncated) before
/// encoding starts, so a failure leaves an incomplete artifact that the daemon's
/// size+hash check refuses rather than a stale frame.
fn encode_write_and_hash(
    width: u32,
    height: u32,
    stride: u32,
    rgba: &[u8],
    path: &Path,
) -> std::io::Result<(usize, String, u64, u64, u64)> {
    use std::io::Write as _;
    use std::sync::mpsc;
    const CHUNK: usize = 1 << 20;
    let mut file = fs::File::create(path)?;
    let mut hasher = raydo_render::md5::Md5::new();
    let mut total = 0usize;
    let mut write_us = 0u64;
    let mut hash_us = 0u64;
    let mut failure: Option<std::io::Error> = None;
    // A bounded channel gives backpressure: at most a few 1 MiB chunks are in
    // flight, so peak RSS does not grow with the frame size.
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(4);
    let t_encode = m5_now_us();
    std::thread::scope(|scope| {
        // The sender is *moved* into the encoder thread: the drain loop below
        // ends when that thread returns and drops it.
        let encoder = scope.spawn(move || {
            let mut chunk: Vec<u8> = Vec::with_capacity(CHUNK);
            encode_png_rgba_stream(width, height, stride, rgba, |bytes: &[u8]| {
                let mut rest = bytes;
                while !rest.is_empty() {
                    let room = CHUNK - chunk.len();
                    let take = room.min(rest.len());
                    chunk.extend_from_slice(&rest[..take]);
                    rest = &rest[take..];
                    if chunk.len() == CHUNK {
                        let full = std::mem::replace(&mut chunk, Vec::with_capacity(CHUNK));
                        if tx.send(full).is_err() {
                            return;
                        }
                    }
                }
            });
            if !chunk.is_empty() {
                let _ = tx.send(chunk);
            }
        });
        for chunk in rx {
            if failure.is_none() {
                let t0 = m5_now_us();
                if let Err(error) = file.write_all(&chunk) {
                    failure = Some(error);
                }
                write_us += (m5_now_us() - t0) as u64;
                let t1 = m5_now_us();
                hasher.update(&chunk);
                hash_us += (m5_now_us() - t1) as u64;
                total += chunk.len();
            }
        }
        encoder.join().expect("the PNG encoder thread panicked");
    });
    let encode_us = (m5_now_us() - t_encode) as u64;
    if let Some(error) = failure {
        return Err(error);
    }
    file.flush()?;
    drop(file);
    Ok((total, hasher.finish_hex(), encode_us, write_us, hash_us))
}

fn latest_generation(live: &raydo_services::registry::LiveHandles) -> u64 {
    live.compositor
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .latest_generation()
}

/// The revision and the change hash of one capture: while the revision stands,
/// the hash still describes the screen.
type CaptureBaseline = (u64, u128);

fn composite_revision(live: &raydo_services::registry::LiveHandles) -> u64 {
    live.compositor
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .composite_revision()
}

fn capture_baseline(live: &raydo_services::registry::LiveHandles) -> (u64, Option<u128>) {
    let state = live.compositor.lock().unwrap_or_else(|e| e.into_inner());
    (
        state.composite_revision(),
        state.capture_latest().map(|frame| frame.change_hash),
    )
}

/// The last capture, while it still shows what the screen shows now.
fn standing_capture(
    live: &raydo_services::registry::LiveHandles,
    last_capture: &Option<CaptureBaseline>,
) -> Option<CaptureBaseline> {
    last_capture.filter(|(revision, _)| *revision == composite_revision(live))
}

/// Whether the screen differs from the picture `previous` describes. `None`
/// when that is not measured: no earlier picture, or no picture now.
fn pixels_changed_since(
    live: &raydo_services::registry::LiveHandles,
    previous: Option<u128>,
) -> Option<bool> {
    let previous = previous?;
    let state = live.compositor.lock().unwrap_or_else(|e| e.into_inner());
    state
        .capture_latest()
        .map(|frame| frame.change_hash != previous)
}

/// The state an action starts from: the hash of the screen (strict only takes a
/// new capture when the screen moved since the last one), the newest probe, the
/// publish time and the store counter. The composite must stand still between
/// the capture and the publish, or the hash would describe an older screen.
fn action_baseline(
    live: &raydo_services::registry::LiveHandles,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    last_capture: &mut Option<CaptureBaseline>,
    mode: SettleMode,
) -> (Option<u128>, Option<ProbeSample>, u64, u64) {
    let mut captures_left = 3;
    loop {
        let standing = standing_capture(live, last_capture);
        let captured = match (standing, mode) {
            (Some((revision, hash)), _) => Some((revision, Some(hash))),
            (None, SettleMode::Strict) => Some(capture_baseline(live)),
            (None, _) => None,
        };
        captures_left -= 1;
        let baseline_probe = latest_probe(probe_state);
        let publish_epoch_ms = host_ms();
        let (g0, r0) = {
            let state = live.compositor.lock().unwrap_or_else(|e| e.into_inner());
            (state.latest_generation(), state.composite_revision())
        };
        let baseline_hash = match captured {
            None => None,
            Some((revision, hash)) if revision == r0 => {
                if let Some(hash) = hash {
                    *last_capture = Some((revision, hash));
                }
                hash
            }
            Some(_) if captures_left > 0 => continue,
            Some(_) => None,
        };
        break (baseline_hash, baseline_probe, publish_epoch_ms, g0);
    }
}

/// S3a: a bounded, self-describing snapshot of the C1 state at a startup
/// timeout. The earlier record only said `c1_generation=0`, which cannot
/// distinguish "no surface was ever created" (relayout/window path) from "the
/// surface exists and received transactions but no buffer" (draw path) from
/// "a layer was created and destroyed again". The layer list is capped; the
/// counters are exact.
fn c1_state_summary(live: &raydo_services::registry::LiveHandles) -> String {
    let state = live.compositor.lock().unwrap_or_else(|e| e.into_inner());
    let mut layers: Vec<String> = state
        .layers()
        .take(8)
        .map(|layer| {
            format!(
                "{}:id{}:tx{}:gen{}:buf{}:hidden{}:placed{}",
                layer.name,
                layer.layer_id,
                layer.transactions,
                layer.latest_generation,
                u8::from(layer.latest.is_some()),
                u8::from(layer.hidden),
                u8::from(layer.placement.is_some())
            )
        })
        .collect();
    let total = state.layers().count();
    if total > layers.len() {
        layers.push(format!("+{} more", total - layers.len()));
    }
    format!(
        "c1_layers={total} c1_transactions={} c1_retained={} c1_destroyed={} layers=[{}]",
        state.transactions_decoded,
        state.retained_buffers(),
        state.destroyed_layers(),
        layers.join(",")
    )
}

/// D-M5: microseconds since the Unix epoch (realtime), so a phase measured in
/// `raydo-art` lines up with the serve-side and client-side clocks.
fn m5_now_us() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros())
        .unwrap_or(0)
}

/// D-M5: env-gated per-phase trace for one screenshot capture.
///
/// `DM5_TRACE=<path>` appends one line per phase to that file (append-only,
/// opened once); unset means no work at all. Trace only: no behaviour change.
fn m5_trace(event: &str, t0: u128, t1: u128, extra: &str) {
    use std::io::Write;
    static SINK: std::sync::OnceLock<Option<std::sync::Mutex<std::fs::File>>> =
        std::sync::OnceLock::new();
    let sink = SINK.get_or_init(|| {
        // P2_TRACE (this task) or DM5_TRACE (the D-M5 evidence harness).
        std::env::var_os("P2_TRACE")
            .or_else(|| std::env::var_os("DM5_TRACE"))
            .and_then(|path| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .ok()
            })
            .map(std::sync::Mutex::new)
    });
    if let Some(file) = sink {
        if let Ok(mut file) = file.lock() {
            let _ = writeln!(
                file,
                "DM5TRACE proc=art ev={event} t_us={t1} dur_us={} {extra}",
                t1.saturating_sub(t0)
            );
            let _ = file.flush();
        }
    }
}

/// P3: microseconds since the Unix epoch (realtime), same clock as `m5_now_us`
/// and the serve-side trace so one request's phases line up across processes.
fn p3_now_us() -> u128 {
    m5_now_us()
}

/// P3: is the tree-diagnosis trace on? Cached once; unset means every `p3_*`
/// call is a no-op and no extra work is done.
fn p3_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("P3_TRACE").is_some())
}

/// P3: env-gated per-phase trace for one fresh tree request.
///
/// `P3_TRACE=<path>` appends one line per phase (append-only, opened once);
/// unset means no work at all. Trace only: no behaviour change.
fn p3_trace(proc_name: &str, event: &str, t0: u128, t1: u128, extra: &str) {
    use std::io::Write;
    static SINK: std::sync::OnceLock<Option<std::sync::Mutex<std::fs::File>>> =
        std::sync::OnceLock::new();
    let sink = SINK.get_or_init(|| {
        std::env::var_os("P3_TRACE")
            .and_then(|path| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .ok()
            })
            .map(std::sync::Mutex::new)
    });
    if let Some(file) = sink {
        if let Ok(mut file) = file.lock() {
            // One write per line: several host processes append to the same
            // file, so a fragmented `write!` would interleave two lines.
            let line = format!(
                "P3TRACE proc={proc_name} ev={event} t_us={t1} dur_us={} {extra}\n",
                t1.saturating_sub(t0)
            );
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }
}

/// P3: a single timestamped marker (duration 0).
fn p3_mark(proc_name: &str, event: &str, extra: &str) {
    let t = p3_now_us();
    p3_trace(proc_name, event, t, t, extra);
}

/// P12: the session's effective animation state (`0` unknown, `1` on, `2` off).
/// Set from the launch option and then corrected by the guest's own probe
/// report, so a reply never claims `animations:off` the guest did not apply.
static ANIMATIONS_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn set_animations_state(on: bool) {
    ANIMATIONS_STATE.store(if on { 1 } else { 2 }, Ordering::Release);
}

fn animations_state() -> Option<&'static str> {
    match ANIMATIONS_STATE.load(Ordering::Acquire) {
        1 => Some("on"),
        2 => Some("off"),
        _ => None,
    }
}

/// Where the answer to capture `seq` must be written: the result directory of
/// the process that made the request. `Err` is a `(code, message)` refusal for
/// an answer that cannot reach its requester; nothing has been written then.
/// An unknown `seq` goes to `primary`, where scripting it reports the error.
fn result_destination(
    state: &raydo_services::intents::IntentState,
    seq: Option<u64>,
    primary: &Path,
    secondary_staging: impl FnOnce(u32) -> Option<PathBuf>,
) -> std::result::Result<PathBuf, (&'static str, String)> {
    use raydo_services::intents::ReplyRefusal;
    let target = match seq {
        Some(seq) => state.by_seq(seq),
        None => state.last(),
    };
    let Some(target) = target else {
        return Ok(primary.to_path_buf());
    };
    let (seq, tag) = (target.seq, target.origin.process_tag);
    let gone = || {
        (
            "PICKER_REQUESTER_GONE",
            format!(
                "capture {seq} was requested by process {tag}, which is no longer running; no \
                 activity can receive its result"
            ),
        )
    };
    match state.reply_refusal(seq) {
        Some(ReplyRefusal::AlreadyAnswered) => return Err(already_answered(seq)),
        Some(ReplyRefusal::RequesterGone) => return Err(gone()),
        None => {}
    }
    if tag == raydo_services::atms::PRIMARY_PROCESS_TAG {
        return Ok(primary.to_path_buf());
    }
    secondary_staging(tag).ok_or_else(gone)
}

/// The refusal for a capture whose answer the app already received.
fn already_answered(seq: u64) -> (&'static str, String) {
    (
        "PICKER_ALREADY_ANSWERED",
        format!(
            "capture {seq} already has an answer the app acknowledged; no other answer was \
             delivered (see `last` or `list`)"
        ),
    )
}

/// Open the result directory `staging` (`<run>/out/launch`) without following
/// symlinks: the guest can write `<run>/out`, so it can plant a link there or
/// inside `launch` to redirect a Session Controller write.
fn open_staging_dir_no_follow(staging: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;

    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
    let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW;
    let (Some(parent), Some(leaf)) = (staging.parent(), staging.file_name()) else {
        return Err(invalid());
    };
    let leaf = std::ffi::CString::new(leaf.as_bytes()).map_err(|_| invalid())?;
    let parent = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(parent)?;
    openat_no_follow(&parent, &leaf, libc::O_RDONLY | flags | libc::O_CLOEXEC, 0)
}

fn openat_no_follow(
    dir: &std::fs::File,
    name: &std::ffi::CStr,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> std::io::Result<std::fs::File> {
    use std::os::unix::io::{AsRawFd, FromRawFd};
    // SAFETY: `dir` is an open directory fd and `name` is a single-component C string.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is freshly opened and owned by the returned `File`.
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

fn write_regular_file_at(
    dir: &std::fs::File,
    name: &std::ffi::CStr,
    bytes: &[u8],
) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = openat_no_follow(
        dir,
        name,
        libc::O_WRONLY | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        0o666,
    )?;
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "destination is not a regular file",
        ));
    }
    file.set_len(0)?;
    file.write_all(bytes)?;
    Ok(())
}

fn read_regular_file_at(
    dir: &std::fs::File,
    name: &std::ffi::CStr,
    max_bytes: u64,
) -> std::io::Result<String> {
    use std::io::Read as _;
    let file = openat_no_follow(
        dir,
        name,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        0,
    )?;
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "source is not a regular file",
        ));
    }
    let mut buf = String::new();
    file.take(max_bytes).read_to_string(&mut buf)?;
    Ok(buf)
}

fn unlink_at(dir: &std::fs::File, name: &std::ffi::CStr) {
    use std::os::unix::io::AsRawFd;
    // SAFETY: `dir` is an open directory fd and `name` is a single-component C string.
    let _ = unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
}

/// Remove a dead instance's result files from `staging` without following a
/// symlink the guest planted there; a `staging` that is not a real directory
/// is an error.
fn remove_stale_results(staging: &Path) -> std::io::Result<()> {
    let dir = open_staging_dir_no_follow(staging)?;
    for stale in [c"activity-result.json", c"activity-result.ack"] {
        unlink_at(&dir, stale);
    }
    Ok(())
}

/// What the guest says it did with one answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResultAck {
    /// This answer was handed to the framework.
    Delivered,
    /// Not delivered: the app had already received answer `attempt` of the same
    /// capture.
    AlreadyDelivered { attempt: u64 },
}

/// The acknowledgement in `<dir>/activity-result.ack` of answer `attempt` of
/// capture `seq`. One naming an earlier answer to that capture is not it.
fn read_result_ack(dir: &std::fs::File, seq: u64, attempt: u64) -> Option<ResultAck> {
    let text = read_regular_file_at(dir, c"activity-result.ack", 16 * 1024).ok()?;
    let ack = serde_json::from_str::<serde_json::Value>(&text).ok()?;
    let field = |name: &str| ack.get(name).and_then(serde_json::Value::as_u64);
    if field("capture_seq") != Some(seq) || field("attempt") != Some(attempt) {
        return None;
    }
    match ack.get("outcome") {
        None => Some(ResultAck::Delivered),
        Some(outcome) if outcome.as_str() == Some("already-delivered") => {
            Some(ResultAck::AlreadyDelivered {
                attempt: field("delivered_attempt")?,
            })
        }
        Some(_) => None,
    }
}

/// Record what an acknowledgement of capture `seq`'s current answer says. The
/// app never got the URIs of answers it refused: their picker entries (and
/// staged uploads) are dropped.
fn record_ack(
    state: &mut raydo_services::intents::IntentState,
    seq: u64,
    ack: ResultAck,
    picker: &Mutex<raydo_services::picker_provider::PickerRegistry>,
) {
    let now = raydo_services::intents::now_ms();
    match ack {
        ResultAck::Delivered => {
            state.mark_delivered(seq, now);
        }
        ResultAck::AlreadyDelivered { attempt } => {
            let refused = state.mark_already_delivered(seq, attempt, now);
            let mut picker = picker.lock().unwrap_or_else(|e| e.into_inner());
            for entry in refused {
                picker.unregister(entry);
            }
        }
    }
}

/// Record an acknowledgement that arrived after its delivery wait ended, before
/// another answer to the same capture (`seq`, else the newest) can replace the
/// answer the app received.
fn record_late_ack(
    state: &mut raydo_services::intents::IntentState,
    seq: Option<u64>,
    primary: &Path,
    picker: &Mutex<raydo_services::picker_provider::PickerRegistry>,
    secondary_staging: impl FnOnce(u32) -> Option<PathBuf>,
) {
    let Some(seq) = seq.or_else(|| state.last().map(|c| c.seq)) else {
        return;
    };
    let Some(attempt) = state.undelivered_result(seq).map(|r| r.attempt) else {
        return;
    };
    let Ok(staging) = result_destination(state, Some(seq), primary, secondary_staging) else {
        return;
    };
    if let Some(ack) = open_staging_dir_no_follow(&staging)
        .ok()
        .and_then(|dir| read_result_ack(&dir, seq, attempt))
    {
        record_ack(state, seq, ack, picker);
    }
}

/// Hand a scripted answer to the guest process whose result directory is
/// `staging`: its watcher delivers `<staging>/activity-result.json` as the
/// framework's own `ActivityResultItem` transaction to the requesting activity
/// and acks in `<staging>/activity-result.ack`. `Err` is the refusal for an
/// answer the guest did not deliver because the app already had one.
fn deliver_scripted_result(
    state: &mut raydo_services::intents::IntentState,
    scripted: raydo_services::intents::ScriptedResult,
    staging: &Path,
    picker: &Mutex<raydo_services::picker_provider::PickerRegistry>,
) -> std::result::Result<
    (serde_json::Value, bool, PathBuf, Option<String>),
    (&'static str, String),
> {
    // Hand it to the guest: the result file is the session's control
    // channel (the guest reads only this run's own tree).
    let path = staging.join("activity-result.json");
    let doc = serde_json::json!({
        "capture_seq": scripted.capture_seq,
        "attempt": scripted.attempt,
        "request_code": scripted.request_code,
        "result_code": scripted.result_code,
        "action": scripted.action,
        "data": scripted.data,
        "mime_type": scripted.mime_type,
        "flags": scripted.flags,
        "extras": scripted.extras,
    });
    // Bound the wait for the guest's ack: a session whose guest is not
    // running must say `delivered:false` instead of claiming a delivery.
    let bytes = serde_json::to_vec(&doc).unwrap_or_default();
    let dir_res = open_staging_dir_no_follow(staging);
    let written = match &dir_res {
        Ok(dir) => {
            unlink_at(dir, c"activity-result.ack");
            write_regular_file_at(dir, c"activity-result.json", &bytes)
        }
        Err(err) => Err(std::io::Error::new(err.kind(), err.to_string())),
    };
    let deadline = std::time::Instant::now() + Duration::from_millis(2000);
    let mut delivered = false;
    if let (Ok(dir), Ok(())) = (&dir_res, &written) {
        let mut ack = None;
        while ack.is_none() && std::time::Instant::now() < deadline {
            ack = read_result_ack(dir, scripted.capture_seq, scripted.attempt);
            if ack.is_none() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if let Some(ack) = ack {
            unlink_at(dir, c"activity-result.json");
            record_ack(state, scripted.capture_seq, ack, picker);
            if matches!(ack, ResultAck::AlreadyDelivered { .. }) {
                return Err(already_answered(scripted.capture_seq));
            }
            delivered = true;
        }
    }
    // The reply names the record *after* the delivery mark, so a caller
    // that only reads this reply sees the same `delivered`/`delivered_utc_ms`
    // as a later `op:"last"`.
    let mut result = state
        .list()
        .into_iter()
        .find(|capture| capture.seq == scripted.capture_seq)
        .and_then(|capture| capture.scripted_result.as_ref().map(|r| r.to_json()))
        .unwrap_or_else(|| scripted.to_json());
    result["delivered"] = serde_json::json!(delivered);
    Ok((result, delivered, path, written.err().map(|e| e.to_string())))
}

/// MPROC1: one session control op over a session service.
///
/// Only the `intents` module exists today (the capture target); any other
/// `module`/`op` is a structured `UNSUPPORTED_ANDROID_API`, never a silent
/// no-op. `op:"result"` and `op:"pick_file"` answer the process that made the
/// captured request (see [`result_destination`]).
#[allow(clippy::too_many_arguments)]
fn session_ctl(
    request: &serde_json::Value,
    live: &raydo_services::registry::LiveHandles,
    staging: &Path,
    secondary: &mut SecondaryPool,
    control: &ServiceControl,
    pending_spawns: &Arc<
        std::sync::Mutex<std::collections::VecDeque<raydo_services::ams::ProcessSpawnRequest>>,
    >,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    frame_wait: Duration,
) -> serde_json::Value {
    let module = request.get("module").and_then(|v| v.as_str()).unwrap_or("");
    let op = request.get("op").and_then(|v| v.as_str()).unwrap_or("");
    // MPROC4 step 3b: the launcher's own view of the session's processes (tags,
    // pids, packages, the spawn requests it served). The activity manager's
    // `ProcessRecord` list is reported by the launch result.
    if module == "processes" {
        if op != "list" {
            return serde_json::json!({
                "ok": false, "cmd": "ctl", "module": module, "op": op,
                "code": "BAD_REQUEST",
                "error": format!("processes control op {op:?} does not exist (ops: list)"),
            });
        }
        for record in secondary.reap(probe_state) {
            secondary.records.push(record);
        }
        let mut body = secondary.to_json();
        body["ok"] = serde_json::json!(true);
        body["cmd"] = serde_json::json!("ctl");
        body["module"] = serde_json::json!(module);
        body["op"] = serde_json::json!(op);
        return body;
    }
    if module != "intents" {
        return serde_json::json!({
            "ok": false, "cmd": "ctl", "code": "UNSUPPORTED_ANDROID_API",
            "module": module, "op": op,
            "error": format!(
                "no session service `{module}` is attached; the control modules this build \
                 serves are `intents` (the intent capture target) and `processes` \
                 (the launcher's process table)"
            ),
        });
    }
    let args = request
        .get("args")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if matches!(op, "open_url" | "start_activity" | "broadcast") {
        let forward = if op == "open_url" {
            let Some(url) = args
                .get("url")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|u| !u.is_empty())
            else {
                return serde_json::json!({
                    "ok": false, "cmd": "ctl", "module": module, "op": op,
                    "code": "BAD_REQUEST",
                    "error": "intents.open_url requires a non-empty string `url`",
                });
            };
            let mut forward = serde_json::json!({
                "op": "open_url",
                "url": url,
            });
            if let Some(pkg) = args.get("package").and_then(serde_json::Value::as_str) {
                forward["package"] = serde_json::json!(pkg);
            }
            if let Some(mime) = args.get("mime_type").and_then(serde_json::Value::as_str) {
                forward["mime_type"] = serde_json::json!(mime);
            }
            if let Some(flags) = args.get("flags") {
                forward["flags"] = flags.clone();
            }
            forward
        } else {
            serde_json::json!({"op": op, "intent": args.get("intent")})
        };
        let g0 = latest_generation(live);
        return match control.submit(forward, Duration::from_secs(10)) {
            Some(ServiceControlReply { mut reply, .. }) => {
                let ok = reply
                    .get("ok")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                if ok {
                    drain_pending_spawns(
                        Some((pending_spawns, secondary)),
                        probe_state,
                        &live.compositor,
                    );
                    let deadline = Instant::now() + frame_wait.min(Duration::from_secs(3));
                    let mut frame_advanced = false;
                    while op != "broadcast" && Instant::now() < deadline {
                        drain_pending_spawns(
                            Some((pending_spawns, secondary)),
                            probe_state,
                            &live.compositor,
                        );
                        if latest_generation(live) > g0 {
                            frame_advanced = true;
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    if let Some(obj) = reply.as_object_mut() {
                        obj.insert("cmd".into(), serde_json::json!("ctl"));
                        obj.insert("module".into(), serde_json::json!(module));
                        obj.insert("op".into(), serde_json::json!(op));
                        obj.insert("frame_advanced".into(), serde_json::json!(frame_advanced));
                    }
                    reply
                } else {
                    if let Some(obj) = reply.as_object_mut() {
                        obj.insert("cmd".into(), serde_json::json!("ctl"));
                        obj.insert("module".into(), serde_json::json!(module));
                        obj.insert("op".into(), serde_json::json!(op));
                    }
                    reply
                }
            }
            None => serde_json::json!({
                "ok": false, "cmd": "ctl", "module": module, "op": op,
                "code": "TIMEOUT",
                "error": format!("timed out waiting for the binder peer to run {op}"),
            }),
        };
    }

    if matches!(op, "result" | "pick_file" | "pick_tree") {
        // Forget exited processes first. The activity manager is locked before
        // the capture table (a `startActivity` captures under it), never after.
        let exited = secondary.reap(probe_state);
        secondary.records.extend(exited);
    }
    let mut state = live.intents.lock().unwrap_or_else(|e| e.into_inner());
    match op {
        "last" => serde_json::json!({
            "ok": true, "cmd": "ctl", "module": module, "op": op,
            "capture": state.last().map(|c| c.to_json()),
        }),
        "list" => serde_json::json!({
            "ok": true, "cmd": "ctl", "module": module, "op": op,
            "captures": state.list().iter().map(|c| c.to_json()).collect::<Vec<_>>(),
        }),
        "clear" => {
            let cleared = state.clear();
            serde_json::json!({
                "ok": true, "cmd": "ctl", "module": module, "op": op, "cleared": cleared,
            })
        }
        "result" => {
            let str_arg = |key: &str| {
                args.get(key)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            };
            let capture_seq = match parse_capture_seq(args.get("capture_seq")) {
                Ok(seq) => seq,
                Err(error) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "ctl", "module": module, "op": op,
                        "code": "BAD_REQUEST", "error": error,
                    });
                }
            };
            let result_code = args
                .get("result_code")
                .and_then(serde_json::Value::as_i64)
                .and_then(|v| i32::try_from(v).ok());
            let flags = args
                .get("flags")
                .and_then(serde_json::Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())
                .unwrap_or(0);
            let mut extras = std::collections::BTreeMap::new();
            if let Some(map) = args.get("extras").and_then(serde_json::Value::as_object) {
                for (key, value) in map {
                    if let Some(text) = value.as_str() {
                        extras.insert(key.clone(), text.to_string());
                    } else {
                        return serde_json::json!({
                            "ok": false, "cmd": "ctl", "module": module, "op": op,
                            "code": "BAD_REQUEST",
                            "error": format!("extras.{key} must be a string"),
                        });
                    }
                }
            }
            record_late_ack(&mut state, capture_seq, staging, &live.picker, |tag| {
                secondary.result_staging(tag)
            });
            let destination = match result_destination(&state, capture_seq, staging, |tag| {
                secondary.result_staging(tag)
            }) {
                Ok(destination) => destination,
                Err((code, error)) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "ctl", "module": module, "op": op,
                        "code": code, "error": error,
                    })
                }
            };
            let scripted = match state.script_result_with_flags(
                capture_seq,
                result_code,
                str_arg("data"),
                str_arg("mime_type"),
                str_arg("action"),
                flags,
                extras,
            ) {
                Ok(scripted) => scripted,
                Err(error) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "ctl", "module": module, "op": op,
                        "code": "BAD_REQUEST", "error": error.to_string(),
                    })
                }
            };
            let (result, delivered, path, write_error) =
                match deliver_scripted_result(&mut state, scripted, &destination, &live.picker) {
                    Ok(sent) => sent,
                    Err((code, error)) => {
                        return serde_json::json!({
                            "ok": false, "cmd": "ctl", "module": module, "op": op,
                            "code": code, "error": error,
                        })
                    }
                };
            serde_json::json!({
                "ok": true, "cmd": "ctl", "module": module, "op": op,
                "result": result,
                "delivered": delivered,
                "control_file": path.display().to_string(),
                "error": write_error,
            })
        }
        "pick_file" => {
            let capture_seq = match parse_capture_seq(args.get("capture_seq")) {
                Ok(seq) => seq,
                Err(error) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "ctl", "module": module, "op": op,
                        "code": "BAD_REQUEST", "error": error,
                    });
                }
            };
            let cancel = args
                .get("cancel")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let target = match state.picker_target(capture_seq) {
                Ok(target) => target.clone(),
                Err(error) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "ctl", "module": module, "op": op,
                        "code": "BAD_REQUEST", "error": error,
                    })
                }
            };
            if target.is_tree_document() {
                return serde_json::json!({
                    "ok": false, "cmd": "ctl", "module": module, "op": op,
                    "code": "BAD_REQUEST",
                    "error": format!("capture {} is a directory tree request; use `pick_tree`", target.seq),
                });
            }
            record_late_ack(&mut state, Some(target.seq), staging, &live.picker, |tag| {
                secondary.result_staging(tag)
            });
            // Decided before anything is registered or scripted, so a refusal
            // leaves the session untouched.
            let destination = match result_destination(&state, Some(target.seq), staging, |tag| {
                secondary.result_staging(tag)
            }) {
                Ok(destination) => destination,
                Err((code, error)) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "ctl", "module": module, "op": op,
                        "code": code, "error": error,
                    })
                }
            };
            if cancel {
                let scripted = match state.script_result_with_flags(
                    Some(target.seq),
                    Some(0), // Activity.RESULT_CANCELED
                    None,
                    None,
                    None,
                    0,
                    std::collections::BTreeMap::new(),
                ) {
                    Ok(scripted) => scripted,
                    Err(error) => {
                        return serde_json::json!({
                            "ok": false, "cmd": "ctl", "module": module, "op": op,
                            "code": "BAD_REQUEST", "error": error.to_string(),
                        })
                    }
                };
                let (result, delivered, path, write_error) =
                    match deliver_scripted_result(
                        &mut state,
                        scripted,
                        &destination,
                        &live.picker,
                    ) {
                        Ok(sent) => sent,
                        Err((code, error)) => {
                            return serde_json::json!({
                                "ok": false, "cmd": "ctl", "module": module, "op": op,
                                "code": code, "error": error,
                            })
                        }
                    };
                return serde_json::json!({
                    "ok": true, "cmd": "ctl", "module": module, "op": op,
                    "canceled": true,
                    "capture_seq": target.seq,
                    "result": result,
                    "delivered": delivered,
                    "control_file": path.display().to_string(),
                    "error": write_error,
                });
            }
            let Some(host_path) = pick_file_host_path(&args) else {
                return serde_json::json!({
                    "ok": false, "cmd": "ctl", "module": module, "op": op,
                    "code": "BAD_REQUEST",
                    "error": "intents.pick_file requires either `path` (host file path) or `cancel: true`",
                });
            };
            let display_name = args
                .get("display_name")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty());
            let mime_type = args
                .get("mime_type")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty());
            let writable = args
                .get("writable")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or_else(|| target.is_create_document());
            let entry = {
                let mut picker = live.picker.lock().unwrap_or_else(|e| e.into_inner());
                match picker.register_file(
                    Path::new(host_path),
                    display_name,
                    mime_type,
                    writable,
                ) {
                    Ok(entry) => {
                        // A browser upload `raydo view` staged for this session.
                        if args.get("staged").and_then(serde_json::Value::as_bool) == Some(true) {
                            picker.mark_staged(entry.id);
                        }
                        entry
                    }
                    Err(error) => {
                        return serde_json::json!({
                            "ok": false, "cmd": "ctl", "module": module, "op": op,
                            "code": "BAD_REQUEST", "error": error.to_string(),
                        })
                    }
                }
            };
            let mut flags = raydo_services::intents::FLAG_GRANT_READ_URI_PERMISSION;
            if entry.writable {
                flags |= raydo_services::intents::FLAG_GRANT_WRITE_URI_PERMISSION;
            }
            let scripted = match state.script_result_with_flags(
                Some(target.seq),
                Some(-1), // Activity.RESULT_OK
                Some(entry.uri.clone()),
                Some(entry.mime_type.clone()),
                None,
                flags,
                std::collections::BTreeMap::new(),
            ) {
                Ok(scripted) => scripted,
                Err(error) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "ctl", "module": module, "op": op,
                        "code": "BAD_REQUEST", "error": error.to_string(),
                    })
                }
            };
            state.bind_picker_entry(target.seq, scripted.attempt, entry.id);
            let (result, delivered, path, write_error) =
                match deliver_scripted_result(&mut state, scripted, &destination, &live.picker) {
                    Ok(sent) => sent,
                    Err((code, error)) => {
                        return serde_json::json!({
                            "ok": false, "cmd": "ctl", "module": module, "op": op,
                            "code": code, "error": error,
                        });
                    }
                };
            serde_json::json!({
                "ok": true, "cmd": "ctl", "module": module, "op": op,
                "canceled": false,
                "capture_seq": target.seq,
                "uri": entry.uri,
                "display_name": entry.display_name,
                "mime_type": entry.mime_type,
                "size": entry.size_bytes(),
                "writable": entry.writable,
                "flags": flags,
                "result": result,
                "delivered": delivered,
                "control_file": path.display().to_string(),
                "error": write_error,
            })
        }
        "pick_tree" => {
            let capture_seq = match parse_capture_seq(args.get("capture_seq")) {
                Ok(seq) => seq,
                Err(error) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "ctl", "module": module, "op": op,
                        "code": "BAD_REQUEST", "error": error,
                    });
                }
            };
            let cancel = args
                .get("cancel")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let target = match state.picker_target(capture_seq) {
                Ok(target) => target.clone(),
                Err(error) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "ctl", "module": module, "op": op,
                        "code": "BAD_REQUEST", "error": error,
                    })
                }
            };
            if !target.is_tree_document() {
                return serde_json::json!({
                    "ok": false, "cmd": "ctl", "module": module, "op": op,
                    "code": "BAD_REQUEST",
                    "error": format!(
                        "capture {} is {}; pick_tree answers only ACTION_OPEN_DOCUMENT_TREE",
                        target.seq,
                        target.effective_action()
                    ),
                });
            }
            record_late_ack(&mut state, Some(target.seq), staging, &live.picker, |tag| {
                secondary.result_staging(tag)
            });
            let destination = match result_destination(&state, Some(target.seq), staging, |tag| {
                secondary.result_staging(tag)
            }) {
                Ok(destination) => destination,
                Err((code, error)) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "ctl", "module": module, "op": op,
                        "code": code, "error": error,
                    })
                }
            };
            if cancel {
                let scripted = match state.script_result_with_flags(
                    Some(target.seq),
                    Some(0),
                    None,
                    None,
                    None,
                    0,
                    std::collections::BTreeMap::new(),
                ) {
                    Ok(scripted) => scripted,
                    Err(error) => {
                        return serde_json::json!({
                            "ok": false, "cmd": "ctl", "module": module, "op": op,
                            "code": "BAD_REQUEST", "error": error.to_string(),
                        })
                    }
                };
                let (result, delivered, path, write_error) =
                    match deliver_scripted_result(
                        &mut state,
                        scripted,
                        &destination,
                        &live.picker,
                    ) {
                        Ok(sent) => sent,
                        Err((code, error)) => {
                            return serde_json::json!({
                                "ok": false, "cmd": "ctl", "module": module, "op": op,
                                "code": code, "error": error,
                            })
                        }
                    };
                return serde_json::json!({
                    "ok": true, "cmd": "ctl", "module": module, "op": op,
                    "canceled": true,
                    "capture_seq": target.seq,
                    "result": result,
                    "delivered": delivered,
                    "control_file": path.display().to_string(),
                    "error": write_error,
                });
            }
            let relative = match tree_pick_relative(args.get("path")) {
                Ok(relative) => relative,
                Err(error) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "ctl", "module": module, "op": op,
                        "code": "BAD_REQUEST", "error": error,
                    })
                }
            };
            {
                let caller = raydo_services::shared_storage::StorageCaller::shell();
                let mut shared = live.shared.lock().unwrap_or_else(|e| e.into_inner());
                match shared.stat(&caller, &relative) {
                    Ok(stat) if stat.is_dir => {}
                    Ok(_) => {
                        return serde_json::json!({
                            "ok": false, "cmd": "ctl", "module": module, "op": op,
                            "code": "BAD_REQUEST",
                            "error": format!("shared-storage path {relative:?} is not a directory"),
                        })
                    }
                    Err(code) => {
                        return serde_json::json!({
                            "ok": false, "cmd": "ctl", "module": module, "op": op,
                            "code": "BAD_REQUEST",
                            "error": format!(
                                "shared-storage directory {relative:?} is not available: {}",
                                std::io::Error::from_raw_os_error(code)
                            ),
                        })
                    }
                }
            }
            let entry = {
                let mut picker = live.picker.lock().unwrap_or_else(|e| e.into_inner());
                match picker.register_tree(&relative) {
                    Ok(entry) => entry,
                    Err(error) => {
                        return serde_json::json!({
                            "ok": false, "cmd": "ctl", "module": module, "op": op,
                            "code": "BAD_REQUEST", "error": error.to_string(),
                        })
                    }
                }
            };
            let flags = raydo_services::intents::FLAG_GRANT_READ_URI_PERMISSION
                | raydo_services::intents::FLAG_GRANT_WRITE_URI_PERMISSION
                | raydo_services::intents::FLAG_GRANT_PERSISTABLE_URI_PERMISSION
                | raydo_services::intents::FLAG_GRANT_PREFIX_URI_PERMISSION;
            let scripted = match state.script_result_with_flags(
                Some(target.seq),
                Some(-1),
                Some(entry.uri.clone()),
                None,
                None,
                flags,
                std::collections::BTreeMap::new(),
            ) {
                Ok(scripted) => scripted,
                Err(error) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "ctl", "module": module, "op": op,
                        "code": "BAD_REQUEST", "error": error.to_string(),
                    })
                }
            };
            let granted_package = capture_requester_package(live, &target.origin);
            if let Some(package) = granted_package.as_deref() {
                live.uri_grants
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .grant(
                        entry.uri.clone(),
                        package.to_string(),
                        raydo_services::external_storage::EXTERNAL_STORAGE_PACKAGE.to_string(),
                        0,
                        raydo_services::intents::FLAG_GRANT_READ_URI_PERMISSION
                            | raydo_services::intents::FLAG_GRANT_WRITE_URI_PERMISSION
                            | raydo_services::intents::FLAG_GRANT_PERSISTABLE_URI_PERMISSION,
                    );
            }
            let (result, delivered, path, write_error) =
                match deliver_scripted_result(&mut state, scripted, &destination, &live.picker) {
                    Ok(sent) => sent,
                    Err((code, error)) => {
                        return serde_json::json!({
                            "ok": false, "cmd": "ctl", "module": module, "op": op,
                            "code": code, "error": error,
                        });
                    }
                };
            serde_json::json!({
                "ok": true, "cmd": "ctl", "module": module, "op": op,
                "canceled": false,
                "capture_seq": target.seq,
                "uri": entry.uri,
                "document_id": entry.doc_id,
                "path": entry.relative,
                "package": granted_package,
                "flags": flags,
                "result": result,
                "delivered": delivered,
                "control_file": path.display().to_string(),
                "error": write_error,
            })
        }
        other => serde_json::json!({
            "ok": false, "cmd": "ctl", "module": module, "op": other,
            "code": "BAD_REQUEST",
            "error": format!(
                "intents control op {other:?} does not exist (ops: last, list, clear, result, open_url, pick_file, pick_tree)"
            ),
        }),
    }
}

fn parse_capture_seq(value: Option<&serde_json::Value>) -> std::result::Result<Option<u64>, String> {
    match value {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("intents `capture_seq` must be an unsigned integer, got {value}")),
    }
}

fn pick_file_host_path(args: &serde_json::Value) -> Option<&str> {
    args.get("path")
        .and_then(serde_json::Value::as_str)
        .filter(|p| !p.trim().is_empty())
}

fn tree_pick_relative(
    value: Option<&serde_json::Value>,
) -> std::result::Result<String, String> {
    let Some(value) = value else {
        return Ok(String::new());
    };
    let Some(raw) = value.as_str() else {
        return Err("intents.pick_tree `path` must be a string".into());
    };
    if raw.trim().is_empty() {
        return Ok(String::new());
    }
    if raw.starts_with('/') {
        return raydo_services::shared_storage::relative(raw)
            .ok_or_else(|| format!("path {raw:?} is outside /storage/emulated/0"));
    }
    let mut parts = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                return Err(format!("path {raw:?} contains `..`"));
            }
            other if other.contains('\\') || other.contains('\0') => {
                return Err(format!("path {raw:?} contains forbidden characters"));
            }
            other => parts.push(other),
        }
    }
    Ok(parts.join("/"))
}

fn capture_requester_package(
    live: &raydo_services::registry::LiveHandles,
    origin: &raydo_services::intents::CaptureOrigin,
) -> Option<String> {
    let atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
    atms.processes
        .iter()
        .find(|process| process.tag == origin.process_tag)
        .map(|process| process.package_name.clone())
        .filter(|package| !package.is_empty())
        .or_else(|| atms.primary_package.clone().filter(|package| !package.is_empty()))
}

/// Add the pinned PiP snapshot to a tree or screenshot reply. No key is added
/// when no task is pinned, so non-PiP replies keep their exact shape.
fn attach_pip_snapshot(
    live: &raydo_services::registry::LiveHandles,
    reply: &mut serde_json::Value,
) {
    let snapshot = live
        .atms
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .picture_in_picture_snapshot();
    if let (Some(pip), Some(map)) = (snapshot, reply.as_object_mut()) {
        map.insert("pip".into(), pip);
    }
}

fn protocol_write(value: &serde_json::Value) {
    use std::io::Write;
    // P12: every reply for this session states the animation scales it ran
    // with. `animations:"off"` is evidence the functional result is not an
    // animation; `"on"` is the default real behaviour.
    let mut value = value.clone();
    let req_id = CURRENT_REQUEST_ID.swap(0, std::sync::atomic::Ordering::AcqRel);
    if req_id >= INTERNAL_REQ_BASE {
        let sender = INTERNAL_REPLIES.get().and_then(|map| {
            map.lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&req_id)
        });
        if let Some(sender) = sender {
            let _ = sender.send(value);
        }
        return;
    }
    if PROTOCOL_SILENT.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    if let Some(object) = value.as_object_mut() {
        if req_id != 0 {
            object.insert("req_id".into(), serde_json::json!(req_id));
        }
        if let Some(state) = animations_state() {
            object.insert("animations".into(), serde_json::json!(state));
        }
    }
    // VIEW1a: one place turns every reply this session writes into a live-view
    // event (action/lifecycle/activity/settle), so no command path can miss the
    // feed. `observe_reply` is a no-op with no viewer attached.
    if let Some(view) = LIVE_VIEW.get() {
        view.observe_reply(&value);
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

/// HUMANVIEW1: correlation id of the serve-loop request currently being
/// handled (`0` when idle or emitting an unsolicited session notice).
/// `protocol_write` swaps it back to `0` and echoes `"req_id"` onto the reply
/// so `ArtSession::command_raw` can discard late replies from earlier timed-out
/// requests instead of mistaking them for confirmation of a compensating cancel.
static CURRENT_REQUEST_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

const INTERNAL_REQ_BASE: u64 = 1 << 62;
static NEXT_INTERNAL_REQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(INTERNAL_REQ_BASE);
static INTERNAL_REPLIES: std::sync::OnceLock<Mutex<HashMap<u64, mpsc::Sender<serde_json::Value>>>> =
    std::sync::OnceLock::new();
static PROTOCOL_SILENT: AtomicBool = AtomicBool::new(false);

struct ProtocolSilentGuard(bool);

impl Drop for ProtocolSilentGuard {
    fn drop(&mut self) {
        PROTOCOL_SILENT.store(self.0, Ordering::Release);
    }
}

struct LauncherShell {
    ctx: mpsc::Sender<ServeEvent>,
    timeout: Duration,
}

impl std::fmt::Debug for LauncherShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LauncherShell")
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl LauncherShell {
    fn call(
        &self,
        mut request: serde_json::Value,
    ) -> std::result::Result<serde_json::Value, String> {
        let Some(object) = request.as_object_mut() else {
            return Err("an internal session request must be an object".to_string());
        };
        let req_id = NEXT_INTERNAL_REQ.fetch_add(1, Ordering::Relaxed);
        object.insert("req_id".into(), serde_json::json!(req_id));
        let (tx, rx) = mpsc::channel();
        let map = INTERNAL_REPLIES.get_or_init(|| Mutex::new(HashMap::new()));
        map.lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(req_id, tx);
        if self
            .ctx
            .send(ServeEvent::Line(Some(request.to_string())))
            .is_err()
        {
            map.lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&req_id);
            return Err("the launch session is closed".to_string());
        }
        let reply = match rx.recv_timeout(self.timeout) {
            Ok(reply) => reply,
            Err(_) => {
                map.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&req_id);
                return Err("the launch session did not answer".to_string());
            }
        };
        if reply.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
            Ok(reply)
        } else {
            Err(reply
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("the launch session refused the command")
                .to_string())
        }
    }

    fn session_guest(&self) -> std::result::Result<serde_json::Value, String> {
        self.call(serde_json::json!({"cmd": "session_guest"}))
    }
}

impl raydo_services::shell::ShellSession for LauncherShell {
    fn guest(&self) -> std::result::Result<raydo_services::shell::ShellGuest, String> {
        let reply = self.session_guest()?;
        let paths = |key: &str| -> Vec<PathBuf> {
            reply
                .get(key)
                .and_then(serde_json::Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str())
                        .map(PathBuf::from)
                        .collect()
                })
                .unwrap_or_default()
        };
        let pair = |key: &str| -> (u32, u32) {
            let items = reply.get(key).and_then(serde_json::Value::as_array);
            let first = items
                .and_then(|items| items.first())
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as u32;
            let second = items
                .and_then(|items| items.get(1))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as u32;
            (first, second)
        };
        let animations: &'static str =
            match reply.get("animations").and_then(serde_json::Value::as_str) {
                Some("off") => "off",
                _ => "on",
            };
        Ok(raydo_services::shell::ShellGuest {
            package: reply["package"].as_str().unwrap_or("").to_string(),
            apks: paths("apks"),
            splits: paths("splits"),
            natural: pair("natural"),
            display: pair("display"),
            rotation: reply["rotation"].as_u64().unwrap_or(0) as u8,
            density: reply["density"].as_u64().unwrap_or(0) as u32,
            animations,
            token: reply["token"].as_str().unwrap_or("").to_string(),
        })
    }

    fn app_pid(&self, package: &str) -> Option<u32> {
        let reply = self
            .call(serde_json::json!({"cmd": "session_app_pid", "package": package}))
            .ok()?;
        reply
            .get("pid")
            .and_then(serde_json::Value::as_u64)
            .and_then(|pid| u32::try_from(pid).ok())
    }

    fn service_op(
        &self,
        mut request: serde_json::Value,
    ) -> std::result::Result<serde_json::Value, String> {
        if request.get("op").and_then(serde_json::Value::as_str) == Some("ctl") {
            if let Some(id) = request.get("id").and_then(serde_json::Value::as_str) {
                if matches!(id, "ui" | "intents") {
                    let id = id.to_string();
                    let op = request
                        .get("ctl_op")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let args = request.get("args").cloned().unwrap_or(serde_json::Value::Null);
                    return self.ctl(&id, &op, args);
                }
            }
        }
        request["cmd"] = serde_json::json!("services");
        self.call(request)
    }

    fn ctl(
        &self,
        module: &str,
        op: &str,
        args: serde_json::Value,
    ) -> std::result::Result<serde_json::Value, String> {
        if module == "ui" {
            match op {
                "set_theme" => {
                    let theme = args
                        .get("theme")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| {
                            "ui.set_theme needs `args: {\"theme\": \"dark\"|\"light\"}`"
                                .to_string()
                        })?;
                    let mut reply = self.call(serde_json::json!({"cmd": "theme", "theme": theme}))?;
                    if let Some(object) = reply.as_object_mut() {
                        object.insert("module".into(), serde_json::json!("ui"));
                        object.insert("op".into(), serde_json::json!("set_theme"));
                        object.remove("tree");
                    }
                    return Ok(reply);
                }
                "rotate" => {
                    let degrees = args
                        .get("rotation")
                        .and_then(serde_json::Value::as_u64)
                        .ok_or_else(|| {
                            "ui.rotate needs `args: {\"rotation\": 0|90|180|270}`".to_string()
                        })?;
                    let quarter = match degrees {
                        0 => 0u64,
                        90 => 1,
                        180 => 2,
                        270 => 3,
                        other => {
                            return Err(format!(
                                "ui.rotate rotation must be 0, 90, 180 or 270 degrees (got {other})"
                            ))
                        }
                    };
                    let reply = self.call(serde_json::json!({
                        "cmd": "rotate",
                        "rotation": quarter,
                    }))?;
                    return Ok(serde_json::json!({
                        "ok": true,
                        "module": "ui",
                        "op": "rotate",
                        "rotation": degrees,
                        "width": reply.get("width").cloned().unwrap_or(serde_json::Value::Null),
                        "height": reply.get("height").cloned().unwrap_or(serde_json::Value::Null),
                    }));
                }
                "set_locale" => {
                    let locale = args
                        .get("locale")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| {
                            "ui.set_locale needs `args: {\"locale\": \"fr-FR\"}`".to_string()
                        })?;
                    let mut reply = self.call(serde_json::json!({
                        "cmd": "set_locale",
                        "locale": locale,
                    }))?;
                    if let Some(object) = reply.as_object_mut() {
                        object.insert("module".into(), serde_json::json!("ui"));
                        object.insert("op".into(), serde_json::json!("set_locale"));
                        object.remove("tree");
                    }
                    return Ok(reply);
                }
                "set_density" => {
                    let density = args
                        .get("density_dpi")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|value| u32::try_from(value).ok())
                        .ok_or_else(|| {
                            "ui.set_density needs `args: {\"density_dpi\": 72..1000}`".to_string()
                        })?;
                    let mut reply = self.call(serde_json::json!({
                        "cmd": "set_density",
                        "density_dpi": density,
                    }))?;
                    if let Some(object) = reply.as_object_mut() {
                        object.insert("module".into(), serde_json::json!("ui"));
                        object.insert("op".into(), serde_json::json!("set_density"));
                        object.remove("tree");
                    }
                    return Ok(reply);
                }
                "set_ime_mode" => {
                    let mode = args
                        .get("mode")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| {
                            "ui.set_ime_mode needs `args: {\"mode\": \"full\"|\"toolbar\"}`"
                                .to_string()
                        })?;
                    let mut reply = self.call(serde_json::json!({
                        "cmd": "set_ime_mode",
                        "mode": mode,
                    }))?;
                    if let Some(object) = reply.as_object_mut() {
                        object.insert("module".into(), serde_json::json!("ui"));
                        object.insert("op".into(), serde_json::json!("set_ime_mode"));
                        object.remove("tree");
                    }
                    return Ok(reply);
                }
                other => {
                    return Err(format!(
                        "ui control op {other:?} does not exist (ops: set_theme, rotate, set_locale, set_density, set_ime_mode)"
                    ))
                }
            }
        }
        self.call(serde_json::json!({
            "cmd": "ctl",
            "module": module,
            "op": op,
            "args": args,
        }))
    }

    fn data_dir(&self) -> std::result::Result<PathBuf, String> {
        let reply = self.session_guest()?;
        reply
            .get("app_data")
            .and_then(serde_json::Value::as_str)
            .map(PathBuf::from)
            .ok_or_else(|| "the session has no app data directory".to_string())
    }

    fn logs(&self, since: u64) -> std::result::Result<raydo_services::shell::ShellLogBatch, String> {
        let reply = self.call(serde_json::json!({"cmd": "logs", "since": since}))?;
        let entries = reply
            .get("entries")
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|entry| raydo_services::shell::ShellLogEntry {
                        prio: entry.get("prio").and_then(serde_json::Value::as_i64).unwrap_or(0)
                            as i32,
                        tag: entry
                            .get("tag")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        message: entry
                            .get("message")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        ts_ms: entry
                            .get("ts_ms")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0),
                        pid: entry.get("pid").and_then(serde_json::Value::as_i64).unwrap_or(0)
                            as i32,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let total = reply.get("total").and_then(serde_json::Value::as_u64).unwrap_or(0);
        Ok(raydo_services::shell::ShellLogBatch { entries, total })
    }

    fn panel_touch(
        &self,
        action: i32,
        down_time: i64,
        event_time: i64,
        pointers: &[(i32, f32, f32)],
        target: Option<(f32, f32)>,
        gesture: Option<&str>,
    ) -> std::result::Result<(), String> {
        let pointers: Vec<serde_json::Value> = pointers
            .iter()
            .map(|&(id, x, y)| serde_json::json!([id, x, y]))
            .collect();
        let mut request = serde_json::json!({
            "cmd": "panel_touch",
            "action": action,
            "down_time": down_time,
            "event_time": event_time,
            "pointers": pointers,
        });
        if let Some((x, y)) = target {
            request["target"] = serde_json::json!([x, y]);
        }
        if let Some(gesture) = gesture {
            request["gesture"] = serde_json::json!(gesture);
        }
        self.call(request).map(|_| ())
    }

    fn panel_key(
        &self,
        code: i32,
        event_type: &str,
        meta_state: i32,
        device_id: i32,
        _event_time: Option<i64>,
    ) -> std::result::Result<(), String> {
        self.call(serde_json::json!({
            "cmd": "panel_key",
            "code": code,
            "event_type": event_type,
            "meta_state": meta_state,
            "device_id": device_id,
        }))
        .map(|_| ())
    }

    fn panel_text(&self, text: &str) -> std::result::Result<(), String> {
        self.call(serde_json::json!({"cmd": "panel_text", "text": text}))
            .map(|_| ())
    }

    fn set_density(&self, density_dpi: u32) -> std::result::Result<(), String> {
        self.call(serde_json::json!({
            "cmd": "set_density",
            "density_dpi": density_dpi,
        }))
        .map(|_| ())
    }

    fn tree(
        &self,
        settle: &str,
        _pixels: bool,
    ) -> std::result::Result<raydo_services::shell::ShellTree, String> {
        let guest = self.session_guest()?;
        let pair = |key: &str| -> (u32, u32) {
            let items = guest.get(key).and_then(serde_json::Value::as_array);
            let first = items
                .and_then(|items| items.first())
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as u32;
            let second = items
                .and_then(|items| items.get(1))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as u32;
            (first, second)
        };
        let display = pair("display");
        let reply = self.call(serde_json::json!({
            "cmd": "tree",
            "settle": if settle == "fast" { "fast" } else { "strict" },
            "pixels": false,
        }))?;
        Ok(raydo_services::shell::ShellTree {
            package: guest["package"].as_str().unwrap_or("").to_string(),
            rotation: guest["rotation"].as_u64().unwrap_or(0) as u8,
            frame_seq: reply
                .get("frame_seq")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
            width: reply
                .get("width")
                .and_then(serde_json::Value::as_u64)
                .map(|value| value as u32)
                .unwrap_or(display.0),
            height: reply
                .get("height")
                .and_then(serde_json::Value::as_u64)
                .map(|value| value as u32)
                .unwrap_or(display.1),
            density: guest["density"].as_u64().unwrap_or(0) as u32,
            md5: reply
                .get("md5")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string(),
            tree: reply.get("tree").cloned().unwrap_or(serde_json::Value::Null),
        })
    }

    fn screenshot_png(&self) -> std::result::Result<Vec<u8>, String> {
        let reply = self.call(serde_json::json!({"cmd": "screenshot"}))?;
        let path = reply
            .get("png")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "the screenshot reply has no png path".to_string())?;
        std::fs::read(path).map_err(|error| format!("cannot read screenshot {path}: {error}"))
    }
}

/// VIEW1a: the live-view producer of this process, set once by an interactive
/// session. `None` in a one-shot launch (no viewer can attach to a session that
/// has already ended), so nothing changes there.
static LIVE_VIEW: std::sync::OnceLock<Arc<crate::live_view::LiveView>> = std::sync::OnceLock::new();

struct SessionEnd {
    status: Option<std::process::ExitStatus>,
    clean: bool,
    timed_out: bool,
}

fn kill_guest(child: &mut std::process::Child, cgroup: &mut crate::cgroup::RunCgroup) {
    let pid = child.id() as i32;
    // SAFETY: the guest was spawned with `process_group(0)`, so `-pid` names
    // its group and nothing else. Both calls are idempotent.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
        libc::kill(pid, libc::SIGKILL);
    }
    cgroup.sample();
    cgroup.kill();
    let _ = child.wait();
}

/// Stop every process named by the permission store's kill queue.
///
/// The launcher owns the guest processes: secondary processes are stopped via
/// the pool, and a request for the primary package (tag 0) kills the primary
/// guest. Returns true when the primary process was killed so the caller can
/// wait for its exit event.
fn drain_permission_kills(
    store: Option<&Arc<Mutex<raydo_services::permissions::PermissionStore>>>,
    secondary: &mut SecondaryPool,
    child: &mut std::process::Child,
    cgroup: &mut crate::cgroup::RunCgroup,
    atms: &Arc<Mutex<raydo_services::atms::AtmsState>>,
    evidence: &mut Vec<serde_json::Value>,
) -> bool {
    let Some(store) = store else {
        return false;
    };
    let kills = store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take_pending_kills();
    if kills.is_empty() {
        return false;
    }
    let mut primary_killed = false;
    for kill in kills {
        for record in secondary.kill_for_permission(
            &kill.package,
            kill.uid,
            kill.target_tag,
            &kill.reason,
        ) {
            evidence.push(record);
        }
        if !kill.background_only
            && secondary.targets_primary(&kill.package, kill.uid)
            && !primary_killed
        {
            kill_guest(child, cgroup);
            atms.lock()
                .unwrap_or_else(|e| e.into_inner())
                .process_died(0);
            let record = serde_json::json!({
                "tag": 0,
                "package": kill.package,
                "reason": "permission-revoked",
                "kill_reason": kill.reason,
            });
            eprintln!(
                "raydo-art: launch: permission kill tag=0 ({}): {}",
                record["package"], record["kill_reason"]
            );
            evidence.push(record);
            primary_killed = true;
        }
    }
    primary_killed
}

fn redact_masked_fields(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            let is_node = map.contains_key("bounds") || map.contains_key("class");
            let sensitive = map.get("focused").and_then(|value| value.as_bool()) == Some(true)
                || map.get("password").and_then(|value| value.as_bool()) == Some(true);
            if is_node && sensitive {
                for key in ["text", "content_desc", "hint"] {
                    if map.contains_key(key) {
                        map.insert(key.to_string(), serde_json::json!("[masked]"));
                    }
                }
            }
            for child in map.values_mut() {
                redact_masked_fields(child);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_masked_fields(item);
            }
        }
        _ => {}
    }
}

fn write_session_evidence(out: &Path, evidence: &[serde_json::Value]) {
    let mut doc = serde_json::json!({
        "capture_source": CAPTURE_SOURCE,
        "capture_label": "screenshots are Raydo C1 buffer captures (compositor-client stored buffers), not device captures",
        "protocol": "raydo-art launch --interactive (RAYDOLAUNCH_INTERACTIVE=1)",
        // W48: the heap configuration, recorded with the session's own evidence.
        "heap": crate::props::effective_heap_json(),
        "steps": evidence,
    });
    let masked = doc
        .get("steps")
        .and_then(|steps| steps.as_array())
        .is_some_and(|steps| {
            steps.iter().any(|step| {
                step.get("input_masked").and_then(|value| value.as_bool()) == Some(true)
            })
        });
    if masked {
        redact_masked_fields(&mut doc);
    }
    let _ = fs::create_dir_all(out);
    let _ = fs::write(
        out.join("live-session.json"),
        serde_json::to_vec_pretty(&doc).unwrap_or_default(),
    );
}

/// P1: how an input observation is settled.
///
/// `strict` is the unchanged quiet-window rule and stays the default for
/// assertions and pixel checks. `fast` is the navigation mode approved by the
/// owner: bind the newest probe tree that differs from the pre-action baseline
/// once C1 holds its windows' own frames ([`sample_bind_block`]). A fast frame may therefore
/// be mid-animation; its reply says so (`mode`, `bound`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettleMode {
    Fast,
    Strict,
}

impl SettleMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Strict => "strict",
        }
    }

    fn from_request(request: &serde_json::Value) -> std::result::Result<Self, String> {
        match request.get("settle").and_then(|v| v.as_str()) {
            None | Some("strict") => Ok(Self::Strict),
            Some("fast") => Ok(Self::Fast),
            Some(other) => Err(format!(
                "settle must be \"fast\" or \"strict\" (got {other:?})"
            )),
        }
    }
}

/// Measured settle phases, all relative to the publish of the gesture.
///
/// `state_changed` is `Some(true)` only when fast mode bound a probe sample that
/// differs from the pre-action baseline; it is `Some(false)` for a fast
/// fallback (the strict quiet rule ran but no change was proven) and `None` in
/// strict mode, where the engine's host-side pixel+tree comparison decides.
struct SettleTiming {
    mode: SettleMode,
    first_change_ms: Option<u64>,
    frame_ms: Option<u64>,
    state_changed: Option<bool>,
    bound: &'static str,
    /// P11: `Some("event")` only for the opt-in event rule. Quiet/fast leave
    /// this `None`, so their `settle` JSON is byte-identical to P10/P1.
    rule: Option<&'static str>,
    /// P11: why the event rule timed out (e.g. `anim`, `queue`, `traversal`).
    reason: Option<String>,
    /// P12b/guard: did the newest C1 capture differ from the pre-action one?
    /// Always reported for a strict input; `None` for fast/tree where there is
    /// no pre-action capture to compare with. Never a failure when the guard is
    /// off (the default since the owner decision).
    pixels_changed: Option<bool>,
    /// ROT8: the step ended with the app's task finished (`window-gone`).
    task_finished: bool,
    /// BACKSETTLE: `(window token, its stored frame number)` when the step bound
    /// on a host-recorded window-forest change (the top window became an
    /// existing window whose composited frame is complete) instead of a draw.
    window_reshown: Option<(u64, u64)>,
}

/// REL3H: the settle `reason` of an input whose every published event the app
/// window acknowledged `finishInputEvent(handled=false)`, with no draw.
///
/// Nothing consumed the input, so there is no new state to settle into; the
/// unchanged, quiet screen the gesture produced **is** the settled observation.
/// Before this the same input was a `TIMEOUT` (`reason: no-draw-after-action`),
/// which charged a delivered no-op the whole settle deadline and reported an
/// honest, stable screen as a failure (REL3E left it open for REL3A's track).
/// The wire string is shared with the verifier, which refuses to infer the end of
/// a list from a gesture nothing consumed (REL3H2): see
/// `raydo_protocol::SETTLE_UNHANDLED_INPUT_REASON`. `raydo-art` does not depend on
/// `raydo-protocol` (it is the guest side of the wire), so the two literals are
/// pinned equal by a test in `raydo-cli` (the crate that sees both).
pub const SETTLE_UNHANDLED_INPUT: &str = "unhandled_input";

/// REL3H: did the framework acknowledge **every** published event of this
/// gesture as unhandled?
///
/// The rule is only as strong as the acks behind it, so it needs all of them:
/// one `FINISHED` reply per published `InputMessage` (`acks.len() ==
/// seqs.len()`, each acknowledging a sequence this gesture published) and every
/// one of those replies `handled == false`. A short or missing ack list is
/// **unknown**, never "not handled" (REL3E's rule), and any event the app *did*
/// handle means the app consumed the gesture: both keep the pre-REL3H settle.
fn every_event_acked_unhandled(
    seqs: &[u32],
    acks: &[raydo_services::window_session::input_dispatch::InjectedAck],
) -> bool {
    !seqs.is_empty()
        && acks.len() == seqs.len()
        && acks.iter().all(|ack| !ack.handled)
        && seqs
            .iter()
            .all(|seq| acks.iter().any(|ack| ack.seq == *seq))
}

/// REL3H2: the gate that decides whether a "nothing drew" sample may settle an
/// unhandled input.
///
/// REL3H bound the shortcut to whatever the probe had seen by the time the
/// gesture's acks came back, and that sample can be older than the app's own
/// handling of the gesture: the probe is event-driven, so a sample is taken on
/// every dirty draw and on every wake, and the newest one at that moment may
/// have been taken **between the publish and the UI thread running the
/// handler** (or before the handler's posted side effect - a `post()`ed
/// `setText` - ran and drew). Binding it reported "nothing happened" for a
/// gesture that was about to change the screen, and the next assertion then
/// read a state the app had already left. The `expect_change: false`-shaped
/// pass was a false green for exactly the case the shortcut exists for.
///
/// Two rules make the bind honest, and they are the same two the normal strict
/// path already applies:
///
/// * **after the last ack** - the sample must be newer than the probe sequence
///   at the moment the gesture's own acks had all arrived (`ack_floor_seq`).
///   The handler that answered `finishInputEvent(handled=false)` had provably
///   finished before that point, so a sample after it describes the state the
///   handler left behind, not the one it was still working on.
/// * **one confirmation window** - the same `draw_seq` must stay the newest
///   draw for `confirm` (`RAYDO_STRICT_SETTLE_CONFIRM_MS`, the strict rule's own
///   window). A side effect that draws inside the window restarts the wait, so
///   the gesture falls through to the normal strict rule and captures the
///   change instead of settling on the pre-change sample.
///
/// A sample can still miss a side effect that draws later than the window; that
/// is the same limit the normal event rule has, and it is why the shortcut
/// never *claims* stillness - it reports what it measured
/// (`pixels_changed` against the caller's pre-action capture), so
/// `expect_change: true` still has to earn its pass.
#[derive(Debug)]
struct UnhandledSettleGate {
    /// The newest probe sequence when the gesture's last ack had arrived.
    ack_floor_seq: u64,
    /// How long the candidate draw must stay the newest one.
    confirm: Duration,
    /// The draw the current window is measured on, and when it started.
    candidate: Option<(u64, Instant)>,
}

/// What [`UnhandledSettleGate`] decided about one probe sample.
#[derive(Debug, PartialEq, Eq)]
enum UnhandledGateOutcome {
    /// Bind this sample: it is after the last ack and its draw stayed newest.
    Bind,
    /// Keep waiting; the string is the settle's `last_reason` (and the guest
    /// trace line), never a user-visible reason on its own.
    Wait(&'static str),
}

impl UnhandledSettleGate {
    fn new(ack_floor_seq: u64, confirm: Duration) -> Self {
        UnhandledSettleGate {
            ack_floor_seq,
            confirm,
            candidate: None,
        }
    }

    /// Forget the current window: a pending signal or a different draw means
    /// the screen is not quiet, so the timer starts again on the next sample.
    fn reset(&mut self) {
        self.candidate = None;
    }

    /// Judge one sample: `Bind` only when it is strictly newer than the last ack
    /// and its draw has stayed the newest for the confirmation window.
    fn observe(&mut self, sample_seq: u64, draw_seq: u64, now: Instant) -> UnhandledGateOutcome {
        if sample_seq <= self.ack_floor_seq {
            // Taken before (or while) the handler that acked the gesture ran:
            // it cannot describe what the handler left behind.
            self.candidate = None;
            return UnhandledGateOutcome::Wait(UNHANDLED_ACK_FLOOR_REASON);
        }
        let restart = match self.candidate {
            Some((draw, _)) => draw != draw_seq,
            None => true,
        };
        if restart {
            self.candidate = Some((draw_seq, now));
        }
        match self.candidate {
            Some((draw, since))
                if draw == draw_seq && now.saturating_duration_since(since) >= self.confirm =>
            {
                UnhandledGateOutcome::Bind
            }
            _ => UnhandledGateOutcome::Wait(UNHANDLED_CONFIRM_REASON),
        }
    }
}

/// BACKSETTLE: the LAYER1 window forest as the host observed it, plus the frame
/// the compositor holds for the top window.
///
/// `order` is the `raydo-wm` layer stack (bottom first, the same order
/// composition, input and `assert_windows` read), `top_frame` is the newest
/// buffer the C1 compositor stored for the top window's surface (the frame the
/// host composites), and `generation` is C1's own store counter at that
/// observation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct WindowForest {
    order: Vec<u64>,
    top_frame: Option<u64>,
    generation: u64,
}

impl WindowForest {
    fn top(&self) -> Option<u64> {
        self.order.last().copied()
    }
}

/// Read the host's window forest: the LAYER1 stack plus the top window's stored
/// frame.
fn window_forest(live: &raydo_services::registry::LiveHandles) -> WindowForest {
    let wms = live.wms.lock().unwrap_or_else(|e| e.into_inner());
    let order: Vec<u64> = wms
        .wm
        .layer_stack()
        .ordered()
        .iter()
        .map(|entry| entry.window)
        .collect();
    let state = live.compositor.lock().unwrap_or_else(|e| e.into_inner());
    let top_frame = order
        .last()
        .and_then(|window| wms.window_stored_frame(*window, &state));
    let generation = state.latest_generation();
    WindowForest {
        order,
        top_frame,
        generation,
    }
}

/// BACKSETTLE: settle on a host-recorded window-forest change.
///
/// Back can end in a screen transition the app does not draw: the framework
/// finishes the top Activity and the window below - which is still alive, its
/// surface still holding its last drawn frame - becomes the top window again.
/// Nothing in the guest traverses or draws, so the strict rule's
/// "a draw after the action" requirement could only time out
/// (`no-draw-after-action`) on an honest, fully composited screen.
///
/// The observable effect of that action **is** the window-forest change, and it
/// is a host fact the settle can require:
///
/// * the top window changed to a window that **already existed** when the
///   gesture's acks had all arrived (the baseline is taken at the ack, so a
///   change that landed before it can never bind: it is not this action's),
/// * that window's frame is the one the host composites - its surface stored a
///   complete buffer and the layer is visible (no placeholder binds; the
///   ADR-0032 amendment 1 rule still applies unchanged, the guest tree of the
///   now-top window is part of the bind),
/// * the change stays the newest fact for one confirmation window
///   (`RAYDO_STRICT_SETTLE_CONFIRM_MS`, the strict rule's own window) **and no
///   newer C1 store landed**: if the app does draw afterwards within the
///   settle window, that newer frame wins and the normal rule binds it,
/// * the guest sample that supplies the tree is newer than the change and is
///   not the empty `window_gone` forest.
///
/// A window this action *created* becoming top is not a re-show: it has no
/// frame yet, and its draw is what the normal strict rule waits for.
#[derive(Debug)]
struct WindowReshownGate {
    baseline: WindowForest,
    confirm: Duration,
    /// `(top window, its frame, when it was first seen)` of the candidate.
    candidate: Option<(u64, u64, Instant)>,
    /// The first host time the changed top window was observed.
    changed_at_ms: Option<u64>,
}

/// What [`WindowReshownGate`] decided about one observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReshownOutcome {
    /// Bind `(window token, its stored frame number)`.
    Bind(u64, u64),
    /// Keep waiting; the string is the settle trace's `last_reason`.
    Wait(&'static str),
}

impl WindowReshownGate {
    fn new(baseline: WindowForest, confirm: Duration) -> Self {
        WindowReshownGate {
            baseline,
            confirm,
            candidate: None,
            changed_at_ms: None,
        }
    }

    /// Judge the forest now. `None` means the caller must not bind on this
    /// observation and should let the shipped rule decide.
    fn observe(&mut self, forest: &WindowForest, now: Instant, now_ms: u64) -> ReshownOutcome {
        let Some(top) = forest.top() else {
            self.candidate = None;
            return ReshownOutcome::Wait(WINDOW_GONE_REASON);
        };
        if forest == &self.baseline {
            self.candidate = None;
            return ReshownOutcome::Wait(WINDOW_UNCHANGED_REASON);
        }
        if Some(top) == self.baseline.top() {
            // The forest changed below the top (a window was added below, or a
            // sibling went away): the top window did not change, so this is not
            // a re-show.
            self.candidate = None;
            return ReshownOutcome::Wait(WINDOW_SAME_TOP_REASON);
        }
        if !self.baseline.order.contains(&top) {
            // A window that did not exist at the ack became top: a new window,
            // whose draw the normal rule waits for.
            self.candidate = None;
            return ReshownOutcome::Wait(WINDOW_NEW_TOP_REASON);
        }
        let Some(frame) = forest.top_frame else {
            // The re-shown window has no complete stored frame: binding its
            // "frame" would be a placeholder claim.
            self.candidate = None;
            return ReshownOutcome::Wait(WINDOW_NO_FRAME_REASON);
        };
        if forest.generation != self.baseline.generation {
            // The app drew after the action: that newer frame is the settle's
            // frame (the shipped rule binds it), never the re-shown one.
            self.candidate = None;
            return ReshownOutcome::Wait(WINDOW_SUPERSEDED_REASON);
        }
        match self.candidate {
            Some((window, seen_frame, since)) if window == top && seen_frame == frame => {
                if now.saturating_duration_since(since) >= self.confirm {
                    ReshownOutcome::Bind(top, frame)
                } else {
                    ReshownOutcome::Wait(WINDOW_CONFIRM_REASON)
                }
            }
            _ => {
                self.candidate = Some((top, frame, now));
                if self.changed_at_ms.is_none() {
                    self.changed_at_ms = Some(now_ms);
                }
                ReshownOutcome::Wait(WINDOW_CONFIRM_REASON)
            }
        }
    }
}

/// BACKSETTLE: settle trace reasons (never user-visible on their own).
const WINDOW_UNCHANGED_REASON: &str = "window-unchanged";
const WINDOW_SAME_TOP_REASON: &str = "window-same-top";
const WINDOW_NEW_TOP_REASON: &str = "window-new-top";
const WINDOW_NO_FRAME_REASON: &str = "window-frame-missing";
const WINDOW_SUPERSEDED_REASON: &str = "window-reshown-superseded";
const WINDOW_CONFIRM_REASON: &str = "window-reshown-confirm";
const WINDOW_GONE_REASON: &str = "window-forest-empty";

/// REL3H2: settle trace reason - the sample predates the gesture's last ack.
const UNHANDLED_ACK_FLOOR_REASON: &str = "unhandled-ack-floor";
/// REL3H2: settle trace reason - the confirmation window has not elapsed.
const UNHANDLED_CONFIRM_REASON: &str = "unhandled-confirm";

impl SettleTiming {
    fn to_json(&self, settled: bool, ack_ms: u64) -> serde_json::Value {
        let mut value = serde_json::json!({
            "mode": self.mode.as_str(),
            "settled": settled,
            "ack_ms": ack_ms,
            "first_change_ms": self.first_change_ms,
            "frame_ms": self.frame_ms,
            "state_changed": self.state_changed,
            "pixels_changed": self.pixels_changed,
            "bound": self.bound,
            "meaning": "mode=fast frames may be mid-animation; ack_ms is publish -> the gesture's own FINISHED, first_change_ms is publish -> the probe sample that differs from the pre-action tree, frame_ms is publish -> the bound C1 store",
        });
        if self.task_finished {
            if let Some(map) = value.as_object_mut() {
                map.insert("task_finished".into(), serde_json::json!(true));
                map.insert("window_gone".into(), serde_json::json!(true));
            }
        }
        if let Some((token, frame)) = self.window_reshown {
            if let Some(map) = value.as_object_mut() {
                // The token names the window that is on top now; the frame is
                // the one C1 holds for it (the frame the host composites).
                map.insert("window_reshown".into(), serde_json::json!(format!("{token:#x}")));
                map.insert(
                    "window_reshown_frame".into(),
                    serde_json::json!(frame),
                );
            }
        }
        if let Some(rule) = self.rule {
            if let Some(map) = value.as_object_mut() {
                map.insert("strict_rule".into(), serde_json::json!(rule));
                if let Some(reason) = self.reason.as_deref() {
                    map.insert("reason".into(), serde_json::json!(reason));
                    map.insert(
                        "animating".into(),
                        serde_json::json!(reason.contains("anim") || reason.contains("frame")),
                    );
                }
            }
        }
        value
    }
}

fn mark_frame_blocked(settle: &mut serde_json::Value, reason: &str) {
    if let Some(map) = settle.as_object_mut() {
        map.insert("frame_bound".into(), serde_json::json!(false));
        map.insert("frame_block".into(), serde_json::json!(reason));
        map.insert("settled".into(), serde_json::json!(false));
        map.insert("bound".into(), serde_json::json!("timeout"));
        map.insert("reason".into(), serde_json::json!(reason));
    }
}

/// The newest probe sample plus the C1 generation it is bound to.
struct Settled {
    probe: ProbeSample,
    generation: u64,
    timing: SettleTiming,
}

enum SettleEnd {
    Settled(Settled),
    Timeout {
        generation: u64,
        probe_seq: u64,
        timing: SettleTiming,
    },
    GuestExited(std::process::ExitStatus),
    /// The guest's `startActivity` guard fired during this gesture (W27).
    Unsupported(serde_json::Value),
}

fn strict_event_timeout(
    generation: u64,
    probe_seq: u64,
    first_change_ms: Option<u64>,
    reason: String,
    pixels_changed: Option<bool>,
) -> SettleEnd {
    SettleEnd::Timeout {
        generation,
        probe_seq,
        timing: SettleTiming {
            mode: SettleMode::Strict,
            first_change_ms,
            frame_ms: None,
            state_changed: None,
            bound: "timeout",
            rule: Some("event"),
            reason: Some(reason),
            pixels_changed,
            task_finished: false,
            window_reshown: None,
        },
    }
}

/// Whether a swipe starts in the display's top gesture edge and pulls down far
/// enough to open the notification shade.
fn is_shade_pull_down(display: &raydo_wm::DisplaySpec, from: (f32, f32), to: (f32, f32)) -> bool {
    let frame = display.frame;
    let mut edge = display.bars.mandatory_system_gestures_top.height().max(0);
    let status = display.bars.status_bar;
    if status.top == frame.top && status.width() == frame.width() {
        edge = edge.max(status.height());
    }
    let edge = edge.min(frame.height());
    let dy = to.1 - from.1;
    let dx = to.0 - from.0;
    from.0 >= frame.left as f32
        && from.0 <= frame.right as f32
        && from.1 >= frame.top as f32
        && from.1 <= (frame.top + edge) as f32
        && dy >= 120.0
        && dy > dx.abs()
}

/// Wait until the newest C1 frame and the newest in-guest tree sample describe
/// the same, settled UI state.
///
/// A frame can land *before* the app's click has run (touch feedback), and the
/// tree probe can see the post-click state before the post-click frame is
/// stored. Binding those two blindly produced a reply whose tree said `0` and
/// whose pixels said `1` (W10 negative evidence).
///
/// **`strict`** (default, unchanged): the C1 generation advanced past
/// `min_generation`; the probe produced a sample **after** the last store; no
/// new store for `quiet` (150 ms); optionally the pixels differ from the
/// caller's previous capture. This is the settled-frame rule assertions and
/// pixel checks use.
///
/// **`fast`** (P1 navigation mode, approved by the owner): the baseline tree is
/// snapshotted *before* the input is published. The newest probe sample whose
/// tree differs from it is the commit sample; it binds once each of its windows
/// has its own frame in C1 ([`sample_bind_block`]). A ripple that keeps storing frames afterwards no
/// longer gates the reply (W59). If no tree change is seen within a bounded
/// window (`RAYDOLAUNCH_FAST_WINDOW_MS`, default 100 ms = two probe periods), the strict quiet rule
/// takes over and the reply reports `state_changed:false`: a fast observation
/// never claims a change it did not see. Only the newest sample can bind: a held
/// one can describe windows that are gone. While it is blocked, the wait asks
/// the guest for a sample, because a traversal without a buffer sends none.
///
/// **P10**: the guest probe is event-driven (view dirty -> one sample after the
/// frame), so an *idle* screen no longer produces a sample every 50 ms. The
/// strict rule is unchanged, but a sample must still exist after the last C1
/// store; the host asks the guest for one (the same `PROBE` wake the fast path
/// uses) at settle entry and, if the newest sample predates the last store,
/// after the quiet window has elapsed. That keeps the invariant "a probe sample
/// after the last store" without waiting for the slow fallback poll.
/// P11: the opt-in event-driven strict rule.
///
/// The guest reports, on the UI thread, whether the framework still has work:
/// pending traversals/layout/dirty draws, Choreographer frame callbacks,
/// active AnimationHandler animators / LayoutTransition / ViewPropertyAnimator,
/// a main-Looper message due inside the horizon, and unstable window/focus/IME
/// state. A sample is a candidate when all of that is clear, it was taken after
/// a draw at/after the gesture publish, and it saw the latest C1 store. The host
/// then requires the *same draw* to remain the newest draw for one confirmation
/// window (`RAYDO_STRICT_SETTLE_CONFIRM_MS`, default 24 ms), so the C1 store can
/// commit that draw before a PNG/tree is bound. A newer draw, a newer store, or
/// any newly pending signal restarts the candidate. Anything still pending at
/// the deadline returns `bound:"timeout"` with the guest's reason; it is never
/// reported as settled.
#[allow(clippy::too_many_arguments)]
fn drain_pending_spawns(
    spawner: Option<(
        &Arc<std::sync::Mutex<std::collections::VecDeque<raydo_services::ams::ProcessSpawnRequest>>>,
        &mut SecondaryPool,
    )>,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    compositor: &Arc<std::sync::Mutex<raydo_services::surface_client::SurfaceState>>,
) {
    let Some((queue, secondary)) = spawner else {
        return;
    };
    secondary.drain_package_lifecycle_events();
    loop {
        let next = queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        let Some(request) = next else {
            break;
        };
        secondary.spawn(&request, probe_state, Arc::clone(compositor));
    }
}

fn wait_for_event_settled(
    child: &mut std::process::Child,
    cgroup: &mut crate::cgroup::RunCgroup,
    live: &raydo_services::registry::LiveHandles,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    ctx: &mut SettleContext<'_>,
    deadline: Instant,
    min_generation: u64,
    min_probe_seq: u64,
    previous_hash: Option<u128>,
    publish_epoch_ms: u64,
    // G3f1: the tree the caller has already bound. When present, a sample may
    // be the settle's candidate only if the guest's tree differs from it, so
    // the reply is the app's *next* committed state and not the same skeleton
    // the caller already holds.
    await_tree: Option<&serde_json::Value>,
    // REL3H: every event of this gesture came back
    // `finishInputEvent(handled=false)` (see [`every_event_acked_unhandled`]).
    // An input nothing consumed has no state to settle into: a sample whose
    // newest draw predates the publish and that reports no pending work is the
    // settled observation "the app did not handle this", not a timeout.
    // REL3H2: the value is the newest probe sequence **when the gesture's last
    // ack had arrived**; only samples strictly newer than it may settle the
    // shortcut (see [`UnhandledSettleGate`]), so a sample taken before the UI
    // thread ran the handler can never bind. `None` = not an unhandled input.
    unhandled_ack_floor: Option<u64>,
    // REL3I3: `(delivered token, removal mark)`. A dialog's Back destroys the
    // window it was delivered to: the app never traverses (its views are
    // unchanged), so no guest draw follows the press, while the composite still
    // changes because a layer went away. The removal is that draw's cause, and
    // the host recorded it for exactly this token.
    //
    // MERGE3I3 precedence: this fact outranks `unhandled_ack_floor`. A removed
    // dialog is *handled* (`source: host_window_removed`) even when every guest
    // ack of the same gesture said `finishInputEvent(handled) = false`; the
    // window it acted on is gone, so it is never reported `INPUT_UNHANDLED`.
    window_removal: Option<(raydo_parcel::BinderId, u64)>,
    // BACKSETTLE: the host's window forest at the moment this gesture's acks had
    // all arrived. `Some` only for a strict input action; a top-window change
    // away from that baseline may settle the step as `window_reshown` (see
    // [`WindowReshownGate`]). `None` keeps every other caller byte-identical.
    window_reshown: Option<WindowForest>,
) -> SettleEnd {
    let confirm = Duration::from_millis(env_u64("RAYDO_STRICT_SETTLE_CONFIRM_MS", 24));
    // Owner decision (2026-11-12): the pixel-unchanged guard is OFF by default.
    // A strict settle already proves the frame is after the action: a probe
    // newer than the action floor, no pending framework work, a draw at/after
    // the action publish, and the 24 ms confirmation. Requiring the pixels to
    // differ only produced false timeouts for taps that change focus without an
    // IME/cursor. `RAYDO_STRICT_SETTLE_PIXEL_GUARD=on` restores P11's guard for
    // experiments; `pixels_changed` is still reported either way.
    let pixel_guard = std::env::var("RAYDO_STRICT_SETTLE_PIXEL_GUARD")
        .map(|value| value.eq_ignore_ascii_case("on"))
        .unwrap_or(false);
    if pixel_guard {
        trace_host(
            probe_state,
            "settle: RAYDO_STRICT_SETTLE_PIXEL_GUARD=on (P11 experiment; default is off)",
        );
    }
    // A tree request has no publish timestamp; it must not serve a sample that
    // was already current before the request, so the floor is the entry sample.
    let entry_floor = if publish_epoch_ms == 0 {
        latest_probe(probe_state)
            .map(|p| p.seq)
            .unwrap_or(min_probe_seq)
    } else {
        min_probe_seq
    };
    let (unsupported_baseline, _) = latest_unsupported(probe_state);
    // G3f1: when the caller supplies the tree it already holds, the wait ends on
    // the app's next **draw commit** — a probe sample whose tree differs from
    // the baseline and whose draw has been stored by C1 — instead of requiring
    // the framework to be completely idle. A forever-animating screen (RefApp's
    // welcome timeline) never reports `settled`, but it does commit draws, and a
    // launch's contract is a *fresh* frame, not a settled one (P9). The settle
    // verdict the reply reports stays the guest's own: a sample that is also
    // settled keeps `bound:"strict-event"`, a draw-commit-only sample says
    // `settled:false, bound:"change-draw"`.
    let entry_generation = latest_generation(live);
    let mut last_generation = min_generation;
    let mut last_wake = Instant::now();
    // Host wake pacing. The guest already emits a sample on every dirty draw
    // (P10), so asking it for another one every 20 ms while a screen animates
    // only floods the main Looper with full tree walks; under RefApp's endless
    // welcome timeline that is enough to starve the probe entirely (the
    // `probe-floor` + 12 s `tree_age_ms` symptom). Wake only when the newest
    // sample has not moved since the previous request, and at a lower cadence;
    // an idle screen still gets a sample, a drawing one uses its own events.
    let wake_ms = env_u64("RAYDO_STRICT_SETTLE_WAKE_MS", 50);
    let (mut last_requested_top, mut last_requested_seq) = foreground_probe_seq(probe_state);
    // ROT8b: was the window forest already empty when the request began?
    let entry_tree_empty = latest_probe(probe_state)
        .map(|sample| {
            sample
                .tree
                .get("nodes")
                .and_then(|nodes| nodes.as_array())
                .map(|nodes| nodes.is_empty())
                .unwrap_or(false)
        })
        .unwrap_or(false);
    let mut candidate: Option<ProbeSample> = None;
    let mut candidate_since = Instant::now();
    // REL3H2: the unhandled-input shortcut's own window. It is created once, at
    // entry, so the ack floor is a fixed point: samples older than it are never
    // eligible, however long the wait runs.
    let mut unhandled_gate = unhandled_ack_floor.map(|floor| UnhandledSettleGate::new(floor, confirm));
    // BACKSETTLE: the baseline is the forest at the ack, so a change that landed
    // before the action's input ack can never bind (it is not this action's).
    let mut reshown_gate = window_reshown.map(|baseline| WindowReshownGate::new(baseline, confirm));
    let mut first_change_ms: Option<u64> = None;
    let mut last_reason = String::from("no-probe");
    let mut last_pixels_changed: Option<bool> = None;
    // SETTLE5 diagnostic: trace the wait's own decisions (entry floor, every
    // wake it sends, every reason change), so a `probe-floor` timeout can be
    // attributed to a guest that never answered, a wake that never arrived, or
    // a sample the host ignored. Trace-only (`RAYDO_ART_INPUT_TRACE`); no reply
    // changes.
    let mut traced_reason = String::new();
    // BACKSETTLE: the window-forest observation's own trace line follows the same
    // rule (only when its decision changes), so a `window-reshown` bind and the
    // draw that superseded it are both readable in the session trace.
    let mut traced_forest_reason = String::new();
    trace_host(
        probe_state,
        &format!(
            "settle entry floor={entry_floor} gen={entry_generation} \
             deadline_ms={} await_tree={} pending={:?}",
            deadline.saturating_duration_since(Instant::now()).as_millis(),
            await_tree.is_some(),
            latest_probe(probe_state)
                .map(|s| s.pending.clone())
                .unwrap_or_default()
        ),
    );
    let entry_wake = ctx.request_probe(live, probe_state, true);
    trace_host(
        probe_state,
        &format!(
            "settle wake probe_seq={entry_floor} reason=entry written={entry_wake}"
        ),
    );
    loop {
        ctx.drain_spawns(probe_state, &live.compositor);
        let (unsupported_seq, marker) = latest_unsupported(probe_state);
        if unsupported_seq > unsupported_baseline {
            return SettleEnd::Unsupported(marker.unwrap_or(serde_json::Value::Null));
        }
        match child.try_wait() {
            Ok(Some(status)) => return SettleEnd::GuestExited(status),
            _ => {}
        }
        let generation = latest_generation(live);
        if generation > last_generation {
            trace_host(
                probe_state,
                &format!("settle event generation {last_generation}->{generation}"),
            );
            last_generation = generation;
        }
        let probe = latest_probe(probe_state);
        // The delivered window is gone: the removal is this step's draw (see
        // `window_removal`), so a sample drawn before the publish is still the
        // post-action state — the screen changed because a window was removed,
        // not because the app drew.
        let removal_binds = window_removal
            .is_some_and(|(token, mark)| live.input.window_removed_since(token, mark));
        // BACKSETTLE: judge the host's window forest once per observation. The
        // gate is only built for an input action whose acks had all arrived
        // before the wait began (`window_reshown`), so a tree/launch wait keeps
        // its shipped semantics exactly.
        let forest = match reshown_gate {
            Some(_) => window_forest(live),
            None => WindowForest::default(),
        };
        let reshown = reshown_gate
            .as_mut()
            .map(|gate| gate.observe(&forest, Instant::now(), host_ms()));
        let reshown_changed_at = reshown_gate
            .as_ref()
            .and_then(|gate| gate.changed_at_ms)
            .unwrap_or(u64::MAX);
        if let Some(outcome) = reshown {
            let reason = match outcome {
                ReshownOutcome::Bind(token, frame) => format!("bind {token:#x}/{frame}"),
                ReshownOutcome::Wait(reason) => reason.to_string(),
            };
            if reason != traced_forest_reason {
                traced_forest_reason = reason.clone();
                trace_host(
                    probe_state,
                    &format!(
                        "settle forest reason={reason} top={} frame={:?} gen={} base_top={} \
                         base_gen={} changed_at={}",
                        forest
                            .top()
                            .map(|token| format!("{token:#x}"))
                            .unwrap_or_else(|| "none".into()),
                        forest.top_frame,
                        forest.generation,
                        reshown_gate
                            .as_ref()
                            .and_then(|gate| gate.baseline.top())
                            .map(|token| format!("{token:#x}"))
                            .unwrap_or_else(|| "none".into()),
                        reshown_gate
                            .as_ref()
                            .map(|gate| gate.baseline.generation)
                            .unwrap_or(0),
                        reshown_changed_at,
                    ),
                );
            }
        }
        let mut valid: Option<ProbeSample> = None;
        match &probe {
            None => last_reason = "no-probe".to_string(),
            Some(sample) => {
                if sample.seq <= entry_floor {
                    last_reason = "probe-floor".to_string();
                } else if window_gone_shape(sample) && !host_confirms_task_finished(live) {
                    // ROT8b: the guest reports an empty settled forest, but the
                    // host ATMS still has a live record or a pending start (a
                    // `finish()` + `startActivity(Home)` leaves exactly this gap
                    // before Home's launch transaction runs). That is not a
                    // finished task: keep waiting (bounded by the deadline) and
                    // settle on the next Activity's draw.
                    last_reason = "window-gone-unconfirmed".to_string();
                } else if window_gone_shape(sample) {
                    // ROT8: the app's task is finished (last Activity
                    // destroyed, no window root) and the HOST ATMS agrees (no
                    // live record, no pending start). Nothing draws, so this
                    // binds on the state proof, not on a draw.
                    let timing = SettleTiming {
                        mode: SettleMode::Strict,
                        first_change_ms: Some(sample.at_ms.saturating_sub(publish_epoch_ms)),
                        frame_ms: None,
                        state_changed: Some(window_gone_state_changed(
                            await_tree,
                            entry_tree_empty,
                        )),
                        bound: "window-gone",
                        rule: Some("event"),
                        reason: None,
                        pixels_changed: pixels_changed_since(live, previous_hash),
                        task_finished: true,
                        window_reshown: None,
                    };
                    trace_host(
                        probe_state,
                        &format!(
                            "settle window-gone ready gen={generation} probe_seq={}",
                            sample.seq
                        ),
                    );
                    if Instant::now() >= deadline {
                        return strict_event_timeout(
                            generation,
                            sample.seq,
                            first_change_ms,
                            "deadline".to_string(),
                            timing.pixels_changed,
                        );
                    }
                    return SettleEnd::Settled(Settled {
                        probe: sample.clone(),
                        generation,
                        timing,
                    });
                } else if await_tree
                    .map(|baseline| &sample.tree == baseline)
                    .unwrap_or(false)
                {
                    // G3f1: the app has not committed a new tree state yet
                    // (the caller still holds exactly this tree). Keep waiting;
                    // the guest's own dirty-draw events drive the next sample.
                    last_reason = "tree-unchanged".to_string();
                } else if let Some(reason) = (sample.settled || await_tree.is_some())
                    .then(|| sample_bind_block(live, sample))
                    .flatten()
                {
                    last_reason = reason.to_string();
                } else if await_tree.is_some() {
                    // G3f1: the tree changed; it is a valid content bind once the
                    // draw behind it has been committed to C1 (a store at/after
                    // request entry). A confirmation window is deliberately NOT
                    // required here: on a screen that keeps animating (RefApp's
                    // welcome timeline) the draw changes every frame, so a
                    // "same draw stayed newest" rule can never converge — that is
                    // the settle rule, which this wait replaces by the *change*
                    // rule. The bind is labelled `change-draw` and its settle
                    // verdict stays `settled:false`, so nothing claims a quiet
                    // screen.
                    if probe_usable_for_fast_tree(&sample, entry_generation, entry_floor) {
                        let bound = if sample.settled {
                            "strict-event"
                        } else {
                            "change-draw"
                        };
                        let timing = SettleTiming {
                            mode: SettleMode::Strict,
                            first_change_ms: Some(sample.at_ms.saturating_sub(publish_epoch_ms)),
                            frame_ms: None,
                            state_changed: Some(true),
                            bound,
                            rule: Some("event"),
                            reason: None,
                            pixels_changed: None,
                            task_finished: false,
                            window_reshown: None,
                        };
                        trace_host(
                            probe_state,
                            &format!(
                                "settle change ready gen={generation} probe_seq={} draw_seq={} \
                                 bound={bound} settled={}",
                                sample.seq, sample.draw_seq, sample.settled
                            ),
                        );
                        if Instant::now() >= deadline {
                            return strict_event_timeout(
                                generation,
                                sample.seq,
                                first_change_ms,
                                "deadline".to_string(),
                                timing.pixels_changed,
                            );
                        }
                        return SettleEnd::Settled(Settled {
                            probe: sample.clone(),
                            generation,
                            timing,
                        });
                    }
                    last_reason = "no-store-after-change".to_string();
                } else if !sample.settled {
                    last_reason = sample
                        .pending
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "unsettled".to_string());
                } else if let Some((token, frame)) =
                    reshown_bind(reshown, sample, reshown_changed_at)
                {
                    // BACKSETTLE: this action's observable effect is the host's
                    // own window-forest fact (the top window became an existing
                    // window whose frame is complete), and the app has not drawn
                    // since. Bind that state, with the guest tree of the now-top
                    // window, instead of charging the action a draw it never
                    // owed. When the gate does not bind, the shipped arms below
                    // decide exactly as before.
                    //
                    // `pixels_changed` is measured against the caller's
                    // pre-action capture exactly like the shipped rule measures
                    // it, so `expect_change: true` still has to earn its pass on
                    // this bind (`false` fails it).
                    let pixels_changed = pixels_changed_since(live, previous_hash);
                    if Instant::now() >= deadline {
                        return strict_event_timeout(
                            generation,
                            sample.seq,
                            first_change_ms,
                            "deadline".to_string(),
                            pixels_changed,
                        );
                    }
                    let timing = SettleTiming {
                        mode: SettleMode::Strict,
                        first_change_ms: Some(sample.at_ms.saturating_sub(publish_epoch_ms)),
                        frame_ms: None,
                        state_changed: None,
                        bound: "window-reshown",
                        rule: Some("event"),
                        reason: None,
                        pixels_changed,
                        task_finished: false,
                        window_reshown: Some((token, frame)),
                    };
                    trace_host(
                        probe_state,
                        &format!(
                            "settle window-reshown ready gen={generation} probe_seq={} \
                             window={token:#x} frame={frame}",
                            sample.seq
                        ),
                    );
                    return SettleEnd::Settled(Settled {
                        probe: sample.clone(),
                        generation,
                        timing,
                    });
                } else if publish_epoch_ms != 0
                    && sample.draw_ms < publish_epoch_ms
                    && !removal_binds
                {
                    // MERGE3I3 precedence: `!removal_binds` is the first guard
                    // of this arm on purpose. When the host recorded the removal
                    // of the very window this input was delivered to (after the
                    // publish), that removal **is** the step's draw, so the
                    // sample falls through to the normal strict rule and binds
                    // with `bound: "host-window-removal"` below. The gesture was
                    // handled by definition (a removed dialog consumed the Back),
                    // so it can never be the `INPUT_UNHANDLED` shortcut - even
                    // when every guest ack of the same gesture said
                    // `finishInputEvent(handled) = false` because the app's
                    // `InputEventReceiver` was disposed before it could answer.
                    // REL3H: no draw landed since the action *and* the framework
                    // acknowledged every event as unhandled. Nothing consumed
                    // the input, so the app has no new state to settle into: the
                    // screen this sample describes **is** the settled outcome.
                    // Reporting this as `TIMEOUT no-draw-after-action` (the
                    // pre-REL3H rule) charged a delivered, provably-unhandled
                    // tap the whole settle deadline and called an honest, stable
                    // screen a failure.
                    // REL3H2: the shortcut binds only a sample that is newer
                    // than the gesture's last ack (so the handler had finished)
                    // and whose draw then stayed newest for one confirmation
                    // window (so a side effect that draws is caught and the
                    // gesture falls through to the normal rule below). Anything
                    // else keeps waiting and the strict rule applies.
                    let gate_outcome = unhandled_gate.as_mut().map(|gate| {
                        gate.observe(sample.seq, sample.draw_seq, Instant::now())
                    });
                    if gate_outcome == Some(UnhandledGateOutcome::Bind) {
                        // `pixels_changed` is measured exactly like the normal
                        // strict path measures it (newest C1 capture against the
                        // caller's pre-action one), never assumed: it is what
                        // `expect_change: true` judges, so an unhandled tap must
                        // fail that claim on a measured `false` rather than a
                        // hard-coded one. No pre-action capture reports `null`.
                        let pixels_changed = pixels_changed_since(live, previous_hash);
                        if Instant::now() >= deadline {
                            return strict_event_timeout(
                                generation,
                                sample.seq,
                                first_change_ms,
                                "deadline".to_string(),
                                pixels_changed,
                            );
                        }
                        let timing = SettleTiming {
                            mode: SettleMode::Strict,
                            first_change_ms: None,
                            frame_ms: None,
                            state_changed: None,
                            bound: "unhandled-input",
                            rule: Some("event"),
                            reason: Some(SETTLE_UNHANDLED_INPUT.to_string()),
                            pixels_changed,
                            task_finished: false,
                            window_reshown: None,
                        };
                        trace_host(
                            probe_state,
                            &format!(
                                "settle unhandled-input ready gen={generation} probe_seq={} \
                                 draw_seq={}",
                                sample.seq, sample.draw_seq
                            ),
                        );
                        return SettleEnd::Settled(Settled {
                            probe: sample.clone(),
                            generation,
                            timing,
                        });
                    }
                    last_reason = match gate_outcome {
                        Some(UnhandledGateOutcome::Wait(reason)) => reason.to_string(),
                        // No gate at all: this input was consumed (or its acks
                        // are incomplete), so a missing draw is a timeout.
                        _ => "no-draw-after-action".to_string(),
                    };
                } else if sample.generation < generation {
                    last_reason = "newer-store".to_string();
                } else {
                    valid = Some(sample.clone());
                }
            }
        }
        if let Some(sample) = valid {
            let guarded_change = if pixel_guard {
                let measured = pixels_changed_since(live, previous_hash);
                last_pixels_changed = measured;
                Some(previous_hash.is_none() || measured == Some(true))
            } else {
                None
            };
            if Instant::now() >= deadline {
                return strict_event_timeout(
                    generation,
                    sample.seq,
                    first_change_ms,
                    "deadline".to_string(),
                    last_pixels_changed,
                );
            }
            if pixel_guard && guarded_change == Some(false) {
                last_reason = "pixels-unchanged".to_string();
                candidate = None;
            } else {
                let restart = match &candidate {
                    None => true,
                    Some(current) => {
                        sample.draw_seq != current.draw_seq || sample.seq < current.seq
                    }
                };
                if restart {
                    candidate = Some(sample.clone());
                    candidate_since = Instant::now();
                    if first_change_ms.is_none() && publish_epoch_ms != 0 {
                        first_change_ms = Some(host_ms().saturating_sub(publish_epoch_ms));
                    }
                }
                if candidate
                    .as_ref()
                    .map(|current| sample.draw_seq == current.draw_seq)
                    .unwrap_or(false)
                    && candidate_since.elapsed() >= confirm
                    && sample.generation == generation
                {
                    if Instant::now() >= deadline {
                        return strict_event_timeout(
                            generation,
                            sample.seq,
                            first_change_ms,
                            "deadline".to_string(),
                            last_pixels_changed,
                        );
                    }
                    let bound = if removal_binds {
                        // REL3I3: the screen changed because the window this
                        // input was delivered to was removed (a dismissed
                        // dialog). Named, so no reader mistakes it for a guest
                        // draw.
                        "host-window-removal"
                    } else if sample.settled {
                        "strict-event"
                    } else {
                        "change-draw"
                    };
                    let timing = SettleTiming {
                        mode: SettleMode::Strict,
                        first_change_ms,
                        frame_ms: if publish_epoch_ms == 0 {
                            None
                        } else {
                            Some(host_ms().saturating_sub(publish_epoch_ms))
                        },
                        state_changed: None,
                        bound,
                        rule: Some("event"),
                        reason: None,
                        pixels_changed: last_pixels_changed,
                        task_finished: false,
                        window_reshown: None,
                    };
                    trace_host(
                        probe_state,
                        &format!(
                            "settle event ready gen={generation} probe_seq={} draw_seq={} draw_ms={} confirm_ms={}",
                            sample.seq,
                            sample.draw_seq,
                            sample.draw_ms,
                            confirm.as_millis()
                        ),
                    );
                    return SettleEnd::Settled(Settled {
                        probe: sample,
                        generation,
                        timing,
                    });
                }
            }
        } else if let Some(sample) = &probe {
            // A new draw or newly pending work invalidates the confirmation
            // window. A newer store for the same draw does not: the next
            // settled sample on that draw is exactly what we want to bind.
            if let Some(current) = &candidate {
                if sample.draw_seq != current.draw_seq || !sample.settled {
                    candidate = None;
                }
            }
            // REL3H2: the same for the unhandled-input shortcut: pending work
            // (a posted side effect waiting to run) or a new draw restarts it.
            if let Some(gate) = unhandled_gate.as_mut() {
                if !sample.settled || sample.draw_seq != gate.candidate.map(|(draw, _)| draw).unwrap_or(sample.draw_seq) {
                    gate.reset();
                }
            }
        }
        // An idle screen emits nothing, so a bounded wake keeps it observable;
        // a drawing screen's own dirty events are the request. Never re-ask for
        // a sample that already arrived since the last request — but *do*
        // record that it arrived: otherwise `last_requested_seq` stays stuck at
        // the pre-request sample and the host stops asking forever. The 250 ms
        // guest fallback used to hide that bug; H4's 5 s fallback exposes it
        // (a type/tap leaves the main queue pending and strict settle needs a
        // fresh sample after the queue drains).
        let (current_top, current_probe_seq) = foreground_probe_seq(probe_state);
        if current_top != last_requested_top {
            // A foreground-process switch changes which process's counter a
            // wake request must pace. The new top's newest sample can be older
            // than the previous top's sequence, so compare/pace per foreground
            // process instead of keeping the old last_requested_seq.
            last_requested_top = current_top;
            last_requested_seq = 0;
        }
        if current_probe_seq > last_requested_seq {
            last_requested_seq = current_probe_seq;
            last_wake = Instant::now();
        }
        if last_wake.elapsed() >= Duration::from_millis(wake_ms)
            && current_probe_seq == last_requested_seq
        {
            let written = ctx.request_probe(live, probe_state, false);
            trace_host(
                probe_state,
                &format!(
                    "settle wake probe_seq={current_probe_seq} reason=pacing written={written}"
                ),
            );
            last_requested_seq = current_probe_seq;
            last_wake = Instant::now();
        }
        if last_reason != traced_reason {
            traced_reason = last_reason.clone();
            let (seq, age, draw_seq, settled) = match &probe {
                Some(sample) => (
                    sample.seq,
                    host_ms().saturating_sub(sample.at_ms),
                    sample.draw_seq,
                    sample.settled,
                ),
                None => (0, 0, 0, false),
            };
            trace_host(
                probe_state,
                &format!(
                    "settle wait reason={last_reason} probe_seq={seq} age_ms={age} \
                     draw_seq={draw_seq} settled={settled} floor={entry_floor}"
                ),
            );
        }
        if Instant::now() >= deadline {
            // A timeout states the measured pixel fact when a baseline exists;
            // without a pre-action capture it reports `null`, never `true`.
            let pixels_changed = last_pixels_changed
                .or_else(|| pixels_changed_since(live, previous_hash));
            trace_host(
                probe_state,
                &format!("settle event timeout reason={last_reason} gen={generation}"),
            );
            return SettleEnd::Timeout {
                generation,
                probe_seq: probe.as_ref().map(|p| p.seq).unwrap_or(0),
                timing: SettleTiming {
                    mode: SettleMode::Strict,
                    first_change_ms,
                    frame_ms: None,
                    state_changed: None,
                    bound: "timeout",
                    rule: Some("event"),
                    reason: Some(last_reason),
                    pixels_changed,
                    task_finished: false,
                    window_reshown: None,
                },
            };
        }
        cgroup.sample();
        // PERF4: the strict rule keeps its own cadence. It binds on timestamps
        // plus a 150 ms quiet window and a 24 ms confirmation window, so a 10 ms
        // observation tick is at most 1 % of a ~950 ms strict wait (M8 strict is
        // flat: 949.3 ms vs 951.9 ms over 5 reps), while an eager wake here cost
        // 20 points of active CPU in the 20-tap charge cohort (65.8 % vs 45.0 %,
        // `04-ab/ab-compare.txt`): every binder transaction of an animating
        // screen re-reads the tree. The eager wait is used where it pays — the
        // fast rule in [`wait_for_settled_observation`].
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// P12: strict settle is the P11 event rule, with no alternative. `fast` keeps
/// its own P1 rule and its documented quiet fallback (`quiet-fallback`) when no
/// tree change is observed inside `RAYDOLAUNCH_FAST_WINDOW_MS`; that fallback is
/// part of `fast` and is not a strict mode.
#[allow(clippy::too_many_arguments)]
fn wait_for_settled_observation(
    child: &mut std::process::Child,
    cgroup: &mut crate::cgroup::RunCgroup,
    live: &raydo_services::registry::LiveHandles,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    ctx: &mut SettleContext<'_>,
    deadline: Instant,
    min_generation: u64,
    min_probe_seq: u64,
    previous_hash: Option<u128>,
    mode: SettleMode,
    baseline_probe: Option<ProbeSample>,
    publish_epoch_ms: u64,
    // G3f1: a caller holding a known tree (the launch's window skeleton) waits
    // for the *next* state instead of polling; `None` keeps every existing
    // caller byte-identical.
    await_tree: Option<&serde_json::Value>,
    // REL3H/REL3H2: the gesture's own acks said nothing consumed it (input
    // verbs only; every tree/launch caller passes `None`), with the probe
    // sequence that was current when the last ack arrived.
    unhandled_ack_floor: Option<u64>,
    // REL3I3: `(delivered token, removal mark)` for an input action. When the
    // window this input went to is removed during the wait, the removal is the
    // draw (the composite changes with no guest traversal), so the step may bind
    // it; `None` keeps the strict draw requirement for every other caller.
    // Precedence over the unhandled shortcut: see [`wait_for_event_settled`].
    window_removal: Option<(raydo_parcel::BinderId, u64)>,
    // BACKSETTLE: see [`wait_for_event_settled`].
    window_reshown: Option<WindowForest>,
) -> SettleEnd {
    if mode == SettleMode::Strict {
        return wait_for_event_settled(
            child,
            cgroup,
            live,
            probe_state,
            ctx,
            deadline,
            min_generation,
            min_probe_seq,
            previous_hash,
            publish_epoch_ms,
            await_tree,
            unhandled_ack_floor,
            window_removal,
            window_reshown,
        );
    }
    // ---- fast (P1): newest probe tree that differs from the pre-action baseline.
    // Its 150 ms fallback below only runs when the fast window expired with no
    // observed change; it is labelled `quiet-fallback`, never `strict-quiet`.
    let quiet = Duration::from_millis(150);
    let fast_window = Duration::from_millis(env_u64("RAYDOLAUNCH_FAST_WINDOW_MS", 100));
    let fast_deadline = Instant::now() + fast_window;
    let mut fast_fell_back = false;
    let mut last_generation = min_generation;
    let mut last_change = Instant::now();
    let mut last_change_ms = host_ms();
    let mut first_change_ms: Option<u64> = None;
    let mut traced_block: Option<&'static str> = None;
    let mut blocked_since: Option<(u64, Instant)> = None;
    let (unsupported_baseline, _) = latest_unsupported(probe_state);
    let mut last_wake = Instant::now();
    // PERF4: the session's own change signal (see [`wait_for_change`]) and the
    // tick this loop has already consumed. Signalled by the guest-line reader for
    // a sample and by the peer loop for every applied transaction (the C1 store).
    let wake = settle_wake(probe_state);
    let mut seen = 0u64;
    loop {
        ctx.drain_spawns(probe_state, &live.compositor);
        // A structured guest marker is more informative than the generic
        // "no fresh frame" timeout, and it is the only honest result for an
        // Android API the launcher does not implement yet.
        let (unsupported_seq, marker) = latest_unsupported(probe_state);
        if unsupported_seq > unsupported_baseline {
            return SettleEnd::Unsupported(marker.unwrap_or(serde_json::Value::Null));
        }
        match child.try_wait() {
            Ok(Some(status)) => return SettleEnd::GuestExited(status),
            _ => {}
        }
        let generation = latest_generation(live);
        if generation > last_generation {
            trace_host(
                probe_state,
                &format!("settle generation {last_generation}->{generation}"),
            );
            last_generation = generation;
            last_change = Instant::now();
            last_change_ms = host_ms();
        }
        let probe = latest_probe(probe_state);
        let probe_after = probe
            .as_ref()
            .map(|p| p.at_ms >= last_change_ms)
            .unwrap_or(false);
        // P10: the last store can land after the last event-driven sample
        // (the draw listener fires before the buffer is committed). Ask for
        // one sample now instead of waiting for the fallback poll; this keeps
        // the strict invariant "a probe sample after the last store" at the
        // same cost it had with the 50 ms poll.
        if !probe_after
            && last_change.elapsed() >= quiet
            && last_wake.elapsed() >= Duration::from_millis(20)
        {
            ctx.request_probe(live, probe_state, false);
            last_wake = Instant::now();
        }
        // Fast mode binds the guest's own post-input tree sample. The baseline
        // was taken before the gesture was published, so this can only be a
        // change the input caused.
        let tree_changed = match (&baseline_probe, &probe) {
            (Some(baseline), Some(sample)) => sample.tree != baseline.tree,
            _ => false,
        };
        if let (true, None, Some(sample)) = (tree_changed, first_change_ms, &probe) {
            first_change_ms = Some(sample.at_ms.saturating_sub(publish_epoch_ms));
        }
        let frame_ms = |store_ms: u64| store_ms.checked_sub(publish_epoch_ms);
        let block = probe
            .as_ref()
            .and_then(|sample| sample_bind_block(live, sample));
        if block != traced_block {
            traced_block = block;
            trace_host(
                probe_state,
                &format!(
                    "settle fast block={} gen={generation} probe_seq={}",
                    block.unwrap_or("none"),
                    probe.as_ref().map(|p| p.seq).unwrap_or(0)
                ),
            );
        }
        match (&probe, block) {
            (Some(sample), Some(_)) => match blocked_since {
                Some((seq, since)) if seq == sample.seq => {
                    if since.elapsed() >= Duration::from_millis(20)
                        && last_wake.elapsed() >= Duration::from_millis(20)
                    {
                        ctx.request_probe(live, probe_state, false);
                        last_wake = Instant::now();
                    }
                }
                _ => blocked_since = Some((sample.seq, Instant::now())),
            },
            _ => blocked_since = None,
        }
        let acted = generation > min_generation
            || window_removal
                .is_some_and(|(token, mark)| live.input.window_removed_since(token, mark));
        let committed_now = tree_changed
            && block.is_none()
            && acted
            && probe
                .as_ref()
                .is_some_and(|sample| sample.seq > min_probe_seq);
        if committed_now {
            let commit = probe.expect("committed without a probe");
            let timing = SettleTiming {
                mode,
                first_change_ms,
                frame_ms: frame_ms(last_change_ms),
                state_changed: Some(true),
                bound: "state-commit",
                rule: None,
                reason: None,
                pixels_changed: None,
                task_finished: false,
                window_reshown: None,
            };
            trace_host(
                probe_state,
                &format!(
                    "settle fast ready gen={generation} probe_seq={} first_change_ms={} frame_ms={} \
                     commit_gen={} draw_seq={}",
                    commit.seq,
                    first_change_ms.unwrap_or(0),
                    timing.frame_ms.unwrap_or(0),
                    commit.generation,
                    commit.draw_seq
                ),
            );
            return SettleEnd::Settled(Settled {
                probe: commit,
                generation,
                timing,
            });
        }
        let in_fast_window =
            mode == SettleMode::Fast && !fast_fell_back && Instant::now() < fast_deadline;
        if !in_fast_window {
            if mode == SettleMode::Fast && !fast_fell_back {
                fast_fell_back = true;
                trace_host(
                    probe_state,
                    &format!(
                        "settle fast window expired after_ms={} (falling back to strict quiet; no change claimed)",
                        fast_window.as_millis()
                    ),
                );
            }
            if block.is_none()
                && generation > min_generation
                && probe
                    .as_ref()
                    .map(|p| p.seq > min_probe_seq)
                    .unwrap_or(false)
                && last_change.elapsed() >= quiet
                && probe_after
            {
                let measured = pixels_changed_since(live, previous_hash);
                if previous_hash.is_none() || measured == Some(true) {
                    let timing = SettleTiming {
                        mode: SettleMode::Fast,
                        first_change_ms,
                        frame_ms: frame_ms(last_change_ms),
                        state_changed: Some(false),
                        bound: "quiet-fallback",
                        rule: None,
                        reason: None,
                        pixels_changed: None,
                        task_finished: false,
                        window_reshown: None,
                    };
                    trace_host(
                        probe_state,
                        &format!(
                            "settle ready mode={} gen={generation} probe_seq={} quiet_ms={} first_change_ms={} frame_ms={}",
                            mode.as_str(),
                            probe.as_ref().map(|p| p.seq).unwrap_or(0),
                            last_change.elapsed().as_millis(),
                            first_change_ms.unwrap_or(0),
                            timing.frame_ms.unwrap_or(0)
                        ),
                    );
                    return SettleEnd::Settled(Settled {
                        probe: probe.expect("probe checked above"),
                        generation,
                        timing,
                    });
                }
            }
        }
        if Instant::now() >= deadline {
            return SettleEnd::Timeout {
                generation,
                probe_seq: probe.as_ref().map(|p| p.seq).unwrap_or(0),
                timing: SettleTiming {
                    mode,
                    first_change_ms,
                    frame_ms: None,
                    state_changed: Some(false),
                    bound: "timeout",
                    rule: None,
                    reason: block.map(str::to_string),
                    pixels_changed: None,
                    task_finished: false,
                    window_reshown: None,
                },
            };
        }
        cgroup.sample();
        // PERF4: block on the session's own change signal instead of a 15 ms
        // sleep. The sleep quantized every fast settle to its period, so a
        // sub-millisecond difference between builds moved M8 by a whole step
        // (the same build resolved `frame_ms` 16 or 29 depending on phase).
        // Unlike the strict loop this one is on the action path the gate
        // measures, and its iterations are cheap (one probe read, one store
        // counter), so the eager wake is a win here.
        wait_for_change(&wake, &mut seen);
    }
}

/// Is this probe sample usable for a fast tree request that started when C1 was
/// at `entry_generation` and after probe sequence `min_probe_seq`?
///
/// This is P3b's whole invalidation rule. A sample is fresh when the C1 store
/// counter it was parsed at is at least the generation current when the request
/// began (so no frame landed between the sample and the request) and its guest
/// sequence is past the caller's floor. Nothing about a 150 ms quiet window is
/// involved: that is the strict rule, unchanged.
/// ROT8: a sample proves the task finished only when the guest says so AND it
/// is internally consistent: settled, with an empty window forest.
/// BACKSETTLE: `true` when the sample's tree has no node at all (an empty
/// window forest). A `window_reshown` bind needs the tree of the now-top window,
/// so an empty forest is never its evidence.
fn tree_is_empty(tree: &serde_json::Value) -> bool {
    tree.get("nodes")
        .and_then(|nodes| nodes.as_array())
        .map(|nodes| nodes.is_empty())
        .unwrap_or(true)
}

/// BACKSETTLE: may this observation bind as `window-reshown`?
///
/// The gate decides the forest fact (a stable change to an existing top window
/// with a complete composited frame); this adds the observation half: the sample
/// must be **settled** (the guest has no pending traversal, so its tree is the
/// state the screen is in), newer than the change, and its tree must be the one
/// of the now-top window (non-empty, not a finished task). Anything less keeps
/// the shipped rule in charge: an unsettled sample is a screen in motion, never
/// evidence that this action's effect is complete.
fn reshown_bind(
    outcome: Option<ReshownOutcome>,
    sample: &ProbeSample,
    changed_at_ms: u64,
) -> Option<(u64, u64)> {
    match outcome {
        Some(ReshownOutcome::Bind(token, frame))
            if sample.settled
                && sample.at_ms >= changed_at_ms
                && !sample.window_gone
                && !tree_is_empty(&sample.tree) =>
        {
            Some((token, frame))
        }
        _ => None,
    }
}

fn window_gone_shape(sample: &ProbeSample) -> bool {
    sample.window_gone
        && sample.settled
        && sample
            .tree
            .get("nodes")
            .and_then(|nodes| nodes.as_array())
            .map(|nodes| nodes.is_empty())
            .unwrap_or(false)
}

/// ROT8b: the host ATMS confirms the task is finished (no live record, no
/// pending start). The guest's own flag is only a claim until this holds.
fn host_confirms_task_finished(live: &raydo_services::registry::LiveHandles) -> bool {
    live.atms
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .task_finished_proof()
}

/// ROT8b: did the step change state? The tree the caller held before the
/// action is the baseline: an already-empty forest (`await_tree` with no
/// nodes, or no tree at all and an empty screen before the action) is NOT a
/// change; a non-empty previous tree is.
fn window_gone_state_changed(await_tree: Option<&serde_json::Value>, entry_empty: bool) -> bool {
    match await_tree {
        Some(tree) => tree
            .get("nodes")
            .and_then(|nodes| nodes.as_array())
            .map(|nodes| !nodes.is_empty())
            .unwrap_or(true),
        None => !entry_empty,
    }
}

fn probe_usable_for_fast_tree(
    probe: &ProbeSample,
    entry_generation: u64,
    min_probe_seq: u64,
) -> bool {
    probe.seq > min_probe_seq && probe.generation >= entry_generation
}

/// The demand-probe channel: the guest reads `PROBE` lines from fd 0.
///
/// * `Pipe` — the exec path: the guest process's own stdin.
/// * `Fifo` — a zygote session (Z4/ZPROD): the keeper's stdin is `/dev/null`,
///   so the forked child `System.setIn`s `<session>/probe.fifo` instead
///   (`ZygoteApp.z4ProbeStdin`), and this is the writer half.
enum GuestProbeIo {
    Pipe(std::process::ChildStdin),
    Fifo(std::fs::File),
}

pub(crate) struct GuestProbeChannel {
    io: GuestProbeIo,
    /// Set when a deadline-bounded write wrote a partial line (without its
    /// trailing `\n`). The next write prepends `!\n` so the guest terminates
    /// and rejects the incomplete frame before reading the next command.
    needs_resync: bool,
}

impl GuestProbeChannel {
    pub(crate) fn pipe(writer: std::process::ChildStdin) -> Self {
        Self {
            io: GuestProbeIo::Pipe(writer),
            needs_resync: false,
        }
    }

    pub(crate) fn fifo(writer: std::fs::File) -> Self {
        Self {
            io: GuestProbeIo::Fifo(writer),
            needs_resync: false,
        }
    }

    fn as_raw_fd(&self) -> RawFd {
        use std::os::unix::io::AsRawFd;
        match &self.io {
            GuestProbeIo::Pipe(writer) => writer.as_raw_fd(),
            GuestProbeIo::Fifo(writer) => writer.as_raw_fd(),
        }
    }

    /// Write a single `\n`-terminated control command before `deadline` using
    /// non-blocking `write(2)` + `poll(2)`. If an earlier write timed out or
    /// failed mid-line, prepends `!\n` so the guest discards the truncated
    /// line and receives this command intact.
    ///
    /// On error, returns `(payload_wrote_any, err)` where `payload_wrote_any`
    /// is true only if at least one byte of `line` itself reached the kernel
    /// pipe/FIFO buffer (excluding any leading `!\n` resync marker).
    fn write_line_until(
        &mut self,
        line: &[u8],
        deadline: Instant,
    ) -> std::result::Result<(), (bool, std::io::Error)> {
        debug_assert!(
            line.ends_with(b"\n"),
            "GuestProbeChannel::write_line_until expects a newline-terminated command"
        );
        let prefix_len = if self.needs_resync { 2 } else { 0 };
        let res = if prefix_len > 0 {
            let mut framed = Vec::with_capacity(prefix_len + line.len());
            framed.extend_from_slice(b"!\n");
            framed.extend_from_slice(line);
            write_fd_all_until(self.as_raw_fd(), &framed, deadline)
        } else {
            write_fd_all_until(self.as_raw_fd(), line, deadline)
        };
        match res {
            Ok(()) => {
                self.needs_resync = false;
                Ok(())
            }
            Err((written, err)) => {
                if written >= prefix_len {
                    let payload_written = written - prefix_len;
                    self.needs_resync = payload_written > 0;
                    Err((payload_written > 0, err))
                } else {
                    // Did not finish writing the `!\n` resync marker: keep
                    // resync pending and report 0 bytes of `line` written.
                    self.needs_resync = true;
                    Err((false, err))
                }
            }
        }
    }
}

fn write_fd_all_until(
    fd: RawFd,
    bytes: &[u8],
    deadline: Instant,
) -> std::result::Result<(), (usize, std::io::Error)> {
    let orig_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if orig_flags < 0 {
        return Err((0, std::io::Error::last_os_error()));
    }
    let added_nonblock = (orig_flags & libc::O_NONBLOCK) == 0;
    if added_nonblock
        && unsafe { libc::fcntl(fd, libc::F_SETFL, orig_flags | libc::O_NONBLOCK) } != 0
    {
        return Err((0, std::io::Error::last_os_error()));
    }
    struct RestoreFlags {
        fd: RawFd,
        orig_flags: libc::c_int,
        restore: bool,
    }
    impl Drop for RestoreFlags {
        fn drop(&mut self) {
            if self.restore {
                unsafe {
                    libc::fcntl(self.fd, libc::F_SETFL, self.orig_flags);
                }
            }
        }
    }
    let _guard = RestoreFlags {
        fd,
        orig_flags,
        restore: added_nonblock,
    };

    let mut written = 0usize;
    while written < bytes.len() {
        if Instant::now() >= deadline {
            return Err((
                written,
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out before writing to guest control channel",
                ),
            ));
        }
        let n = unsafe {
            libc::write(
                fd,
                bytes[written..].as_ptr().cast(),
                bytes.len() - written,
            )
        };
        if n > 0 {
            written += n as usize;
            continue;
        }
        if n == 0 {
            return Err((
                written,
                std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "write returned 0 bytes on guest control channel",
                ),
            ));
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if err.kind() != std::io::ErrorKind::WouldBlock {
            return Err((written, err));
        }
        let now = Instant::now();
        if now >= deadline {
            return Err((
                written,
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out writing to guest control channel",
                ),
            ));
        }
        let rem_ms = (deadline - now).as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
        if rc < 0 {
            let perr = std::io::Error::last_os_error();
            if perr.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err((written, perr));
        }
        if rc == 0 {
            return Err((
                written,
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out waiting for guest control channel writability",
                ),
            ));
        }
        if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            return Err((
                written,
                std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    format!(
                        "guest control channel closed (poll revents=0x{:x})",
                        pfd.revents
                    ),
                ),
            ));
        }
    }
    Ok(())
}

impl std::io::Write for GuestProbeChannel {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.needs_resync {
            match &mut self.io {
                GuestProbeIo::Pipe(writer) => writer.write_all(b"!\n")?,
                GuestProbeIo::Fifo(writer) => writer.write_all(b"!\n")?,
            }
            self.needs_resync = false;
        }
        match &mut self.io {
            GuestProbeIo::Pipe(writer) => writer.write(buf),
            GuestProbeIo::Fifo(writer) => writer.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match &mut self.io {
            GuestProbeIo::Pipe(writer) => writer.flush(),
            GuestProbeIo::Fifo(writer) => writer.flush(),
        }
    }
}

/// U2: one process's control identity for a rotate acknowledgement.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RotateIdentity {
    session: String,
    tag: u32,
    generation: u64,
}

/// The newest probe sample published by one process tag, if any.
fn process_probe_sample(
    state: &Arc<std::sync::Mutex<ProbeState>>,
    tag: u32,
) -> Option<ProbeSample> {
    state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .by_process
        .get(&tag)
        .cloned()
}

/// U2: true only when a guest sample proves a rotate was applied by the
/// intended active process instance after the request sequence.
fn rotate_ack_sample(
    sample: &ProbeSample,
    identity: &RotateIdentity,
    active_instance: Option<u64>,
    after_seq: u64,
) -> bool {
    sample.seq > after_seq
        && sample.session.as_deref() == Some(identity.session.as_str())
        && sample.process_tag == Some(identity.tag)
        && sample.process_generation == Some(identity.generation)
        && active_instance == Some(identity.generation)
}

/// U3: what one ROTATE acknowledgement must prove: fresh sample sequence and
/// process identity (U2), the requested rotation, an incremented guest command
/// counter, and no new guest failure.
#[derive(Clone, Debug)]
struct RotateExpectation {
    identity: RotateIdentity,
    rotation: u8,
    after_seq: u64,
    after_done: u64,
    after_failed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RotateAck {
    Pending,
    Applied,
    Failed(String),
}

/// U3: classify one process sample against the pending rotate expectation.
fn rotate_ack_result(
    sample: &ProbeSample,
    expectation: &RotateExpectation,
    active_instance: Option<u64>,
) -> RotateAck {
    if !rotate_ack_sample(
        sample,
        &expectation.identity,
        active_instance,
        expectation.after_seq,
    ) {
        return RotateAck::Pending;
    }
    let Some(cmd) = &sample.rotation_cmd else {
        return RotateAck::Pending;
    };
    if cmd.failed > expectation.after_failed {
        return RotateAck::Failed(cmd.error.clone());
    }
    if sample.rotation == Some(expectation.rotation) && cmd.done > expectation.after_done {
        RotateAck::Applied
    } else {
        RotateAck::Pending
    }
}

#[derive(Debug)]
enum RotateWait {
    Fresh(ProbeSample),
    Failed(String),
    Exited(std::process::ExitStatus),
    Timeout,
}

/// U2/U3: wait for a fresh probe sample from the target process that proves
/// the requested rotation was applied (or reports the guest's own failure).
/// A stale sample, another process's sample, an old instance's sample or a
/// sample from before the command's counter increment cannot satisfy the
/// acknowledgement. Child exit is polled through `poll_exit`, so a secondary
/// death is observed without holding a borrow on its control channel.
fn wait_for_rotate_sample<F>(
    state: &Arc<std::sync::Mutex<ProbeState>>,
    expectation: &RotateExpectation,
    deadline: Instant,
    mut poll_exit: F,
) -> RotateWait
where
    F: FnMut() -> Option<std::process::ExitStatus>,
{
    loop {
        let verdict = {
            let guard = state.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.process_instances.get(&expectation.identity.tag).copied();
            guard
                .by_process
                .get(&expectation.identity.tag)
                .map(|sample| (sample.clone(), rotate_ack_result(sample, expectation, active)))
        };
        if let Some((sample, ack)) = verdict {
            match ack {
                RotateAck::Applied => return RotateWait::Fresh(sample),
                RotateAck::Failed(error) => return RotateWait::Failed(error),
                RotateAck::Pending => {}
            }
        }
        if let Some(status) = poll_exit() {
            return RotateWait::Exited(status);
        }
        if Instant::now() >= deadline {
            return RotateWait::Timeout;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RotateControlError {
    MissingWriter,
    Closed(String),
    WriteFailed(String),
}

impl RotateControlError {
    fn detail(&self) -> String {
        match self {
            Self::MissingWriter => "the target process has no owned control writer".to_string(),
            Self::Closed(detail) => format!("the target control channel is closed: {detail}"),
            Self::WriteFailed(detail) => format!("writing ROTATE to the target failed: {detail}"),
        }
    }
}

/// U2: write one `ROTATE` line to the selected process's owned control channel.
/// A missing or closed writer is an error, never a silent drop.
fn deliver_rotate_control(
    writer: Option<&mut GuestProbeChannel>,
    rotation: u8,
    deadline: Instant,
) -> std::result::Result<(), RotateControlError> {
    let Some(writer) = writer else {
        return Err(RotateControlError::MissingWriter);
    };
    let line = format!("ROTATE {rotation}\n");
    match writer.write_line_until(line.as_bytes(), deadline) {
        Ok(()) => Ok(()),
        Err((_written, err)) if err.kind() == std::io::ErrorKind::BrokenPipe => {
            Err(RotateControlError::Closed(err.to_string()))
        }
        Err((_written, err)) => Err(RotateControlError::WriteFailed(err.to_string())),
    }
}

/// U2: apply the WMS change only after the control line reached the target.
/// Missing or closed writers therefore leave WMS untouched.
fn rotate_after_control<T, F>(
    writer: Option<&mut GuestProbeChannel>,
    rotation: u8,
    deadline: Instant,
    apply: F,
) -> std::result::Result<T, RotateControlError>
where
    F: FnOnce() -> T,
{
    deliver_rotate_control(writer, rotation, deadline)?;
    Ok(apply())
}

/// U3: whether the newest C1 frame proves a real rotation change landed: the
/// store generation advanced past the pre-change floor and the newest frame
/// layer's bounds are the rotated display frame (a stale or old-size frame is
/// not a bound rotated frame).
fn rotated_frame_bound(
    generation: u64,
    newest_dims: Option<(u32, u32)>,
    floor: u64,
    target: (u32, u32),
) -> bool {
    generation > floor && newest_dims == Some(target)
}

/// U3: the selected process's owned control writer and liveness probe for one
/// rotate. Borrowing one enum keeps the primary and secondary paths identical
/// without holding a borrow across the wait loop.
enum RotateChannel<'a> {
    Primary {
        writer: &'a mut Option<GuestProbeChannel>,
        child: &'a mut std::process::Child,
    },
    Secondary {
        guest: &'a mut SecondaryGuest,
    },
}

impl RotateChannel<'_> {
    fn writer(&mut self) -> &mut Option<GuestProbeChannel> {
        match self {
            Self::Primary { writer, .. } => writer,
            Self::Secondary { guest } => &mut guest.control,
        }
    }

    fn poll_exit(&mut self) -> Option<std::process::ExitStatus> {
        match self {
            Self::Primary { child, .. } => child.try_wait().ok().flatten(),
            Self::Secondary { guest } => guest.child.try_wait().ok().flatten(),
        }
    }
}

/// U3: the host-side geometry one rotation can change, snapshotted so a failed
/// request rolls every owner back together.
#[derive(Clone, Copy)]
struct RotateGeometry {
    display: raydo_wm::DisplaySpec,
    facts_width: i32,
    facts_height: i32,
    atms_display_rotation: u8,
    atms_user_rotation: u8,
    shared_rotation: u8,
}

fn sync_compositor_display(
    live: &raydo_services::registry::LiveHandles,
    display: raydo_wm::DisplaySpec,
) {
    let mut state = live
        .compositor
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    state.set_display_geometry(
        display.frame.width(),
        display.frame.height(),
        i32::from(display.rotation),
    );
}

fn rotate_geometry_snapshot(
    live: &raydo_services::registry::LiveHandles,
    shared_rotation: &AtomicU8,
) -> RotateGeometry {
    let (display, facts_width, facts_height) = {
        let wms = live.wms.lock().unwrap_or_else(|e| e.into_inner());
        (wms.display(), wms.facts.width, wms.facts.height)
    };
    let (atms_display_rotation, atms_user_rotation) = {
        let atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
        (atms.display_rotation, atms.user_rotation)
    };
    RotateGeometry {
        display,
        facts_width,
        facts_height,
        atms_display_rotation,
        atms_user_rotation,
        shared_rotation: shared_rotation.load(Ordering::Relaxed),
    }
}

fn restore_rotate_geometry(
    live: &raydo_services::registry::LiveHandles,
    shared_rotation: &AtomicU8,
    geometry: RotateGeometry,
) {
    {
        let mut wms = live.wms.lock().unwrap_or_else(|e| e.into_inner());
        wms.wm.display = geometry.display;
        wms.facts.width = geometry.facts_width;
        wms.facts.height = geometry.facts_height;
    }
    {
        let mut atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
        atms.display_rotation = geometry.atms_display_rotation;
        atms.user_rotation = geometry.atms_user_rotation;
    }
    shared_rotation.store(geometry.shared_rotation, Ordering::Relaxed);
    sync_compositor_display(live, geometry.display);
}

#[derive(Debug)]
struct RotateApplied {
    identity: RotateIdentity,
    rotation: u8,
    display: raydo_wm::DisplaySpec,
    sample: ProbeSample,
    frame_seq: u64,
}

#[derive(Debug)]
struct RotateApplyFailure {
    code: &'static str,
    message: String,
    guest_error: Option<String>,
    rolled_back: bool,
    identity: RotateIdentity,
    rotation: u8,
    attempted_display: raydo_wm::DisplaySpec,
    restored_display: raydo_wm::DisplaySpec,
    probe_seq: Option<u64>,
    frame_seq: Option<u64>,
    exit_status: Option<std::process::ExitStatus>,
}

/// U3: apply one rotation to the selected process and the host display.
///
/// This is the single operation shared by the CLI `rotate` control op and
/// app-originated orientation requests: refuse a missing/closed writer before
/// changing geometry, send `ROTATE`, rotate WMS/ATMS/shared rotation, wait for
/// a fresh probe sample proving the guest applied it, and require the newest
/// C1 frame to be newer than the pre-change generation and match the rotated
/// frame bounds. Any failure after the geometry changed restores every host
/// owner and reports `rolled_back` with the guest's own failure detail.
fn apply_rotate_for_process(
    live: &raydo_services::registry::LiveHandles,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    shared_rotation: &AtomicU8,
    channel: &mut RotateChannel<'_>,
    foreground: u32,
    identity: RotateIdentity,
    rotation: u8,
    frame_wait: Duration,
    host_control: bool,
) -> std::result::Result<RotateApplied, RotateApplyFailure> {
    let rotation = rotation % 4;
    let snapshot = rotate_geometry_snapshot(live, shared_rotation);
    let multiwindow = live
        .wms
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .multi_window_active();
    if multiwindow {
        return Err(RotateApplyFailure {
            code: "UNSUPPORTED_ANDROID_API",
            message: "rotate while a multiwindow split or freeform task is active is not \
                      implemented; call the multiwindow `exit` control op before rotating"
                .to_string(),
            guest_error: None,
            rolled_back: false,
            identity,
            rotation,
            attempted_display: snapshot.display,
            restored_display: snapshot.display,
            probe_seq: process_probe_sample(probe_state, foreground).map(|p| p.seq),
            frame_seq: Some(latest_generation(live)),
            exit_status: None,
        });
    }
    let before = process_probe_sample(probe_state, foreground);
    let after_seq = before.as_ref().map(|p| p.seq).unwrap_or(0);
    let after_done = before
        .as_ref()
        .and_then(|p| p.rotation_cmd.as_ref())
        .map(|c| c.done)
        .unwrap_or(0);
    let after_failed = before
        .as_ref()
        .and_then(|p| p.rotation_cmd.as_ref())
        .map(|c| c.failed)
        .unwrap_or(0);
    let frame_floor = latest_generation(live);
    let write_deadline = Instant::now() + Duration::from_millis(500);
    if let Err(error) = deliver_rotate_control(channel.writer().as_mut(), rotation, write_deadline) {
        return Err(RotateApplyFailure {
            code: "NO_GUEST_CONTROL",
            message: format!(
                "rotate for foreground process {foreground} was refused before WMS changed: {}",
                error.detail()
            ),
            guest_error: None,
            rolled_back: false,
            identity,
            rotation,
            attempted_display: snapshot.display,
            restored_display: snapshot.display,
            probe_seq: before.as_ref().map(|p| p.seq),
            frame_seq: Some(frame_floor),
            exit_status: None,
        });
    }
    let changed = snapshot.display.rotation % 4 != rotation;
    let display = {
        let mut wms = live.wms.lock().unwrap_or_else(|e| e.into_inner());
        let display = wms.rotate(rotation);
        drop(wms);
        {
            let mut atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
            atms.display_rotation = rotation;
            if host_control {
                atms.user_rotation = rotation;
            }
        }
        shared_rotation.store(rotation, Ordering::Relaxed);
        display
    };
    sync_compositor_display(live, display);
    let expectation = RotateExpectation {
        identity: identity.clone(),
        rotation,
        after_seq,
        after_done,
        after_failed,
    };
    let deadline = Instant::now() + frame_wait;
    let wait = wait_for_rotate_sample(probe_state, &expectation, deadline, || channel.poll_exit());
    match wait {
        RotateWait::Fresh(sample) => {
            if changed {
                let target_width = u32::try_from(display.frame.width().max(0)).unwrap_or(0);
                let target_height = u32::try_from(display.frame.height().max(0)).unwrap_or(0);
                loop {
                    let (generation, dims) = {
                        let state = live
                            .compositor
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        (
                            state.latest_generation(),
                            state
                                .newest_frame_layer()
                                .map(|(_, buffer)| (buffer.width, buffer.height)),
                        )
                    };
                    if rotated_frame_bound(
                        generation,
                        dims,
                        frame_floor,
                        (target_width, target_height),
                    ) {
                        return Ok(RotateApplied {
                            identity,
                            rotation,
                            display,
                            sample,
                            frame_seq: generation,
                        });
                    }
                    if let Some(status) = channel.poll_exit() {
                        restore_rotate_geometry(live, shared_rotation, snapshot);
                        return Err(RotateApplyFailure {
                            code: "GUEST_EXITED",
                            message: format!(
                                "foreground process {foreground} exited before it published a rotated frame: {status}"
                            ),
                            guest_error: None,
                            rolled_back: true,
                            identity,
                            rotation,
                            attempted_display: display,
                            restored_display: snapshot.display,
                            probe_seq: Some(sample.seq),
                            frame_seq: Some(generation),
                            exit_status: Some(status),
                        });
                    }
                    if Instant::now() >= deadline {
                        restore_rotate_geometry(live, shared_rotation, snapshot);
                        return Err(RotateApplyFailure {
                            code: "NO_FRESH_TREE",
                            message: format!(
                                "the target process published no fresh C1 frame at the rotated bounds \
                                 {target_width}x{target_height} (C1 generation {generation}, floor {frame_floor}, newest frame {dims:?})"
                            ),
                            guest_error: None,
                            rolled_back: true,
                            identity,
                            rotation,
                            attempted_display: display,
                            restored_display: snapshot.display,
                            probe_seq: Some(sample.seq),
                            frame_seq: Some(generation),
                            exit_status: None,
                        });
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            let frame_seq = latest_generation(live);
            Ok(RotateApplied {
                identity,
                rotation,
                display,
                sample,
                frame_seq,
            })
        }
        RotateWait::Failed(error) => {
            restore_rotate_geometry(live, shared_rotation, snapshot);
            Err(RotateApplyFailure {
                code: "GUEST_ROTATE_FAILED",
                message: format!("the guest failed to apply rotation {rotation}: {error}"),
                guest_error: Some(error),
                rolled_back: changed,
                identity,
                rotation,
                attempted_display: display,
                restored_display: snapshot.display,
                probe_seq: process_probe_sample(probe_state, foreground).map(|p| p.seq),
                frame_seq: Some(latest_generation(live)),
                exit_status: None,
            })
        }
        RotateWait::Exited(status) => {
            restore_rotate_geometry(live, shared_rotation, snapshot);
            Err(RotateApplyFailure {
                code: "GUEST_EXITED",
                message: format!(
                    "foreground process {foreground} exited before it published a rotated probe: {status}"
                ),
                guest_error: None,
                rolled_back: changed,
                identity,
                rotation,
                attempted_display: display,
                restored_display: snapshot.display,
                probe_seq: process_probe_sample(probe_state, foreground).map(|p| p.seq),
                frame_seq: Some(latest_generation(live)),
                exit_status: Some(status),
            })
        }
        RotateWait::Timeout => {
            restore_rotate_geometry(live, shared_rotation, snapshot);
            Err(RotateApplyFailure {
                code: "NO_FRESH_TREE",
                message: "the target process published no probe sample at the rotated size"
                    .to_string(),
                guest_error: None,
                rolled_back: changed,
                identity,
                rotation,
                attempted_display: display,
                restored_display: snapshot.display,
                probe_seq: process_probe_sample(probe_state, foreground).map(|p| p.seq),
                frame_seq: Some(latest_generation(live)),
                exit_status: None,
            })
        }
    }
}

/// U3: one app-originated orientation target waiting for its process to spawn.
struct DeferredOrientation {
    target: raydo_services::atms::OrientationTarget,
    deadline: Instant,
}

fn take_orientation_targets(live: &raydo_services::registry::LiveHandles) -> Vec<raydo_services::atms::OrientationTarget> {
    let queue = {
        let atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(&atms.orientation_targets)
    };
    let targets = queue
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..)
        .collect();
    targets
}

fn orientation_queue_pending(live: &raydo_services::registry::LiveHandles) -> bool {
    let queue = {
        let atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(&atms.orientation_targets)
    };
    let pending = !queue
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_empty();
    pending
}

/// Queue drains: app-initiated PiP entry and aspect-ratio changes leave
/// `PIPWINDOW` commands for the process whose window is now pinned.
fn pip_queue_pending(live: &raydo_services::registry::LiveHandles) -> bool {
    let queue = {
        let atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(&atms.pip.commands)
    };
    let pending = !queue
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_empty();
    pending
}

fn drain_pip_commands(
    live: &raydo_services::registry::LiveHandles,
    primary_stdin: &mut Option<GuestProbeChannel>,
    secondary: &mut SecondaryPool,
) -> bool {
    use std::io::Write as _;
    let queue = {
        let atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(&atms.pip.commands)
    };
    let commands: Vec<raydo_services::GuestCommand> = queue
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..)
        .collect();
    let mut drained = false;
    for command in commands {
        drained = true;
        let tag = command.process();
        let line = command.control_line();
        let writer = if tag == 0 {
            primary_stdin.as_mut()
        } else {
            secondary
                .guests
                .get_mut(&tag)
                .and_then(|guest| guest.control.as_mut())
        };
        let Some(writer) = writer else {
            eprintln!(
                "raydo-art: pip: process {tag} has no stdin control pipe for `{line}`"
            );
            continue;
        };
        if let Err(error) = writeln!(writer, "{line}").and_then(|()| writer.flush()) {
            eprintln!(
                "raydo-art: pip: failed writing `{line}` to process {tag}: {error}"
            );
        }
    }
    drained
}

fn orientation_token_is_live(
    live: &raydo_services::registry::LiveHandles,
    token: u64,
) -> bool {
    let atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
    atms.activities.iter().any(|record| {
        record.token == token
            && !record.finished
            && record.lifecycle != raydo_services::atms::ActivityLifecycle::Destroyed
    })
}

/// U4: a killed process's window session can close before the host input
/// dispatcher observes the removal. Drop input tokens for windows that no
/// longer exist and move focus to the surviving WMS focus before restoring an
/// orientation on that process, or publishing focus would write to the dead
/// window's closed channel.
fn reconcile_dead_window_input(
    wms: &std::sync::Arc<std::sync::Mutex<raydo_services::wms::WmsState>>,
    input: &raydo_services::window_session::input_dispatch::InputHost,
) {
    let (windows, focus) = {
        let wms = wms.lock().unwrap_or_else(|e| e.into_inner());
        (
            wms.wm
                .windows
                .keys()
                .copied()
                .collect::<std::collections::BTreeSet<u64>>(),
            wms.wm.focus,
        )
    };
    let live_tokens = input.live_tokens();
    let mut dispatch = input
        .state()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dead: Vec<raydo_parcel::BinderId> = live_tokens
        .into_iter()
        .filter_map(|text| {
            u64::from_str_radix(text.trim_start_matches("0x"), 16)
                .ok()
                .map(raydo_parcel::BinderId)
        })
        .filter(|token| !windows.contains(&token.0))
        .collect();
    for token in dead {
        dispatch.remove(token);
    }
    if let Err(error) = dispatch.set_focus(focus.map(raydo_parcel::BinderId)) {
        eprintln!("raydo-art: launch: input focus sync failed: {error}");
    }
}

fn active_orientation_process_tags(
    live: &raydo_services::registry::LiveHandles,
    secondary: &SecondaryPool,
) -> Vec<u32> {
    let mut tags = std::collections::BTreeSet::new();
    {
        let atms = live.atms.lock().unwrap_or_else(|e| e.into_inner());
        for record in &atms.activities {
            if record.finished
                || record.lifecycle == raydo_services::atms::ActivityLifecycle::Destroyed
            {
                continue;
            }
            let tag = raydo_services::atms::process_tag_of(record.token);
            if tag == 0 || secondary.guests.contains_key(&tag) {
                tags.insert(tag);
            }
        }
    }
    tags.into_iter().collect()
}

/// Reconcile newly queued orientation targets with deferred work and select the
/// effective highest-generation target.
///
/// A deferred target is reconsidered on every drain even when the queue is
/// empty, so a process that spawns later receives its rotation without another
/// `setRequestedOrientation` call. A newer published generation supersedes
/// older deferred work; released tokens are dropped silently; expired deferred
/// entries emit timeout evidence. Returns the target to apply, or `None` when
/// nothing is ready or the effective target is still waiting for its process.
fn select_orientation_target(
    queued: Vec<raydo_services::atms::OrientationTarget>,
    token_is_live: impl Fn(u64) -> bool,
    process_spawned: impl Fn(u32) -> bool,
    deferred: &mut std::collections::BTreeMap<u32, DeferredOrientation>,
    evidence: &mut Vec<serde_json::Value>,
    now: Instant,
) -> Option<raydo_services::atms::OrientationTarget> {
    // U4: a released token's deferred work is stale, not a timeout failure.
    let released: Vec<u32> = deferred
        .iter()
        .filter(|(_, item)| !token_is_live(item.target.token))
        .map(|(tag, _)| *tag)
        .collect();
    for tag in released {
        deferred.remove(&tag);
    }
    let expired: Vec<u32> = deferred
        .iter()
        .filter(|(_, item)| now >= item.deadline)
        .map(|(tag, _)| *tag)
        .collect();
    for tag in expired {
        if let Some(item) = deferred.remove(&tag) {
            let record = serde_json::json!({
                "cmd": "orientation",
                "event": "orientation",
                "ok": false,
                "code": "ORIENTATION_DEFERRED_TIMEOUT",
                "error": "the requested process did not spawn before the orientation deadline",
                "rolled_back": false,
                "process_tag": tag,
                "token": item.target.token,
                "requested_orientation": item.target.requested_orientation,
                "rotation": item.target.rotation,
                "generation": item.target.generation,
            });
            eprintln!(
                "raydo-art: orientation: process {tag} did not spawn before the deadline for token={:#x} rotation={}",
                item.target.token, item.target.rotation
            );
            evidence.push(record);
        }
    }
    let fresh: Vec<raydo_services::atms::OrientationTarget> = queued
        .into_iter()
        .filter(|target| token_is_live(target.token))
        .collect();
    let newest_fresh = fresh.iter().map(|target| target.generation).max();
    if let Some(newest) = newest_fresh {
        deferred.retain(|_, item| item.target.generation > newest);
    }
    let effective = fresh
        .into_iter()
        .chain(deferred.values().map(|item| item.target))
        .max_by_key(|target| target.generation)?;
    let target_tag = effective.process_tag;
    let deferred_match = deferred
        .get(&target_tag)
        .is_some_and(|item| item.target.generation == effective.generation);
    if target_tag != 0 && !process_spawned(target_tag) {
        if !deferred_match {
            deferred.insert(
                target_tag,
                DeferredOrientation {
                    target: effective,
                    deadline: now + Duration::from_secs(10),
                },
            );
        }
        return None;
    }
    deferred.remove(&target_tag);
    deferred.retain(|_, item| item.target.generation > effective.generation);
    Some(effective)
}

fn drain_app_night_mode(
    live: &raydo_services::registry::LiveHandles,
    guest_stdin: &mut Option<GuestProbeChannel>,
    current_theme: &mut &'static str,
    theme_cmds_sent: &mut u64,
) {
    let pending = live
        .uimode
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take_pending_app_ui_mode();
    let Some((_uid, ui_mode)) = pending else {
        return;
    };
    let next_theme = if ui_mode & raydo_services::declared::UI_MODE_NIGHT_MASK
        == raydo_services::declared::UI_MODE_NIGHT_YES
    {
        "dark"
    } else {
        "light"
    };
    if *current_theme == next_theme {
        return;
    }
    if let Some(writer) = guest_stdin.as_mut() {
        let cmd = format!("THEME {next_theme}\n");
        if writer.write_all(cmd.as_bytes()).is_ok() && writer.flush().is_ok() {
            *theme_cmds_sent += 1;
            *current_theme = next_theme;
        }
    }
}

fn drain_app_locales(
    live: &raydo_services::registry::LiveHandles,
    primary_package: &str,
    guest_stdin: &mut Option<GuestProbeChannel>,
    secondary: &mut SecondaryPool,
    locale_cmds_sent: &mut u64,
) {
    use std::io::Write as _;
    let pending = live
        .locale
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take_pending();
    if pending.is_empty() {
        return;
    }
    let system = live
        .wms
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .locale()
        .map(str::to_string);
    for package in pending {
        let app = live
            .locale
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .application_locales(&package, 0)
            .map(str::to_string);
        let effective = raydo_wm::wms::effective_locale(app.as_deref(), system.as_deref())
            .unwrap_or_else(|| "en-US".to_string());
        let line = format!("LOCALE {effective}\n");
        if package == primary_package {
            if let Some(writer) = guest_stdin.as_mut() {
                if writer.write_all(line.as_bytes()).is_ok() && writer.flush().is_ok() {
                    *locale_cmds_sent += 1;
                }
            }
        }
        for guest in secondary.guests.values_mut() {
            if guest.spec.package == package {
                if let Some(writer) = guest.control.as_mut() {
                    let _ = writer
                        .write_all(line.as_bytes())
                        .and_then(|()| writer.flush());
                }
            }
        }
    }
}

fn system_font_scale(live: &raydo_services::registry::LiveHandles) -> f32 {
    live.settings
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(raydo_services::provider::Namespace::System, "font_scale")
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(1.0)
}

/// Send a `Settings.System.FONT_SCALE` change to every guest process.
fn drain_app_font_scale(
    live: &raydo_services::registry::LiveHandles,
    guest_stdin: &mut Option<GuestProbeChannel>,
    secondary: &mut SecondaryPool,
    current_font_scale: &mut f32,
) {
    use std::io::Write as _;
    let next = system_font_scale(live);
    if (next - *current_font_scale).abs() < 0.0001 {
        return;
    }
    live.wms
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_font_scale(next);
    let line = format!("FONTSCALE {next}\n");
    if let Some(writer) = guest_stdin.as_mut() {
        if writer.write_all(line.as_bytes()).is_ok() && writer.flush().is_ok() {
            *current_font_scale = next;
        }
    }
    for guest in secondary.guests.values_mut() {
        if let Some(writer) = guest.control.as_mut() {
            let _ = writer
                .write_all(line.as_bytes())
                .and_then(|()| writer.flush());
        }
    }
}

/// U3: drain app-originated orientation requests and apply the effective
/// (highest-generation) one to every active process. Requests for a secondary
/// process that has not spawned yet are deferred up to 10 s and reported when
/// they expire. Returns whether a target was applied.
fn drain_orientation_requests(
    live: &raydo_services::registry::LiveHandles,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    shared_rotation: &AtomicU8,
    guest_stdin: &mut Option<GuestProbeChannel>,
    primary_child: &mut std::process::Child,
    secondary: &mut SecondaryPool,
    deferred: &mut std::collections::BTreeMap<u32, DeferredOrientation>,
    evidence: &mut Vec<serde_json::Value>,
    frame_wait: Duration,
) -> bool {
    reconcile_dead_window_input(&live.wms, &live.input);
    let targets = take_orientation_targets(live);
    let Some(effective) = select_orientation_target(
        targets,
        |token| orientation_token_is_live(live, token),
        |tag| tag == 0 || secondary.guests.contains_key(&tag),
        deferred,
        evidence,
        Instant::now(),
    ) else {
        return false;
    };
    let target_tag = effective.process_tag;
    let mut tags = active_orientation_process_tags(live, secondary);
    if !tags.contains(&target_tag)
        && (target_tag == 0 || secondary.guests.contains_key(&target_tag))
    {
        tags.push(target_tag);
    }
    tags.sort_by_key(|tag| (*tag != target_tag, *tag));
    for tag in tags {
        let generation = if tag == 0 {
            0
        } else {
            secondary
                .guests
                .get(&tag)
                .map(|guest| guest.spec.instance)
                .unwrap_or(0)
        };
        let session = probe_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session_id
            .clone();
        let identity = RotateIdentity {
            session,
            tag,
            generation,
        };
        let result = if tag == 0 {
            let mut channel = RotateChannel::Primary {
                writer: guest_stdin,
                child: primary_child,
            };
            apply_rotate_for_process(
                live,
                probe_state,
                shared_rotation,
                &mut channel,
                tag,
                identity,
                effective.rotation,
                frame_wait,
                false,
            )
        } else {
            let Some(guest) = secondary.guests.get_mut(&tag) else {
                continue;
            };
            let mut channel = RotateChannel::Secondary { guest };
            apply_rotate_for_process(
                live,
                probe_state,
                shared_rotation,
                &mut channel,
                tag,
                identity,
                effective.rotation,
                frame_wait,
                false,
            )
        };
        match result {
            Ok(applied) => {
                evidence.push(serde_json::json!({
                    "cmd": "orientation",
                    "event": "orientation",
                    "ok": true,
                    "process_tag": tag,
                    "requested_process_tag": target_tag,
                    "token": effective.token,
                    "requested_orientation": effective.requested_orientation,
                    "rotation": applied.rotation,
                    "generation": effective.generation,
                    "probe_seq": applied.sample.seq,
                    "frame_seq": applied.frame_seq,
                    "width": applied.display.frame.width(),
                    "height": applied.display.frame.height(),
                }));
            }
            Err(failure) => {
                let record = serde_json::json!({
                    "cmd": "orientation",
                    "event": "orientation",
                    "ok": false,
                    "code": failure.code,
                    "error": failure.message,
                    "guest_error": failure.guest_error,
                    "rolled_back": failure.rolled_back,
                    "process_tag": tag,
                    "requested_process_tag": target_tag,
                    "token": effective.token,
                    "requested_orientation": effective.requested_orientation,
                    "rotation": failure.rotation,
                    "generation": effective.generation,
                    "probe_seq": failure.probe_seq,
                    "frame_seq": failure.frame_seq,
                    "width": failure.attempted_display.frame.width(),
                    "height": failure.attempted_display.frame.height(),
                    "effective_rotation": failure.restored_display.rotation,
                });
                eprintln!(
                    "raydo-art: orientation: process {tag} request token={:#x} requested={} rotation={} failed: {} ({}, rolled_back={})",
                    effective.token,
                    effective.requested_orientation,
                    failure.rotation,
                    failure.message,
                    failure.code,
                    failure.rolled_back
                );
                evidence.push(record);
                if failure.rolled_back || tag == target_tag {
                    break;
                }
            }
        }
    }
    secondary.kill_stale_idle_rotation(live, probe_state, shared_rotation.load(Ordering::Relaxed));
    true
}

/// The FIFO name a zygote child opens for its demand-probe channel. Kept here
/// so the guest source and this writer cannot drift (`ZygoteApp.z4ProbeStdin`).
pub(crate) const GUEST_PROBE_FIFO: &str = "probe.fifo";

/// Create (or reset) and open a session's probe FIFO for the host writer.
///
/// Read+write, exactly like the keeper's `cmd` FIFO: the child's blocking
/// `open` never waits on this side, and a reader that goes away cannot turn
/// the next wake into `EPIPE` (this process is its own reader).
fn open_guest_probe_fifo(dir: &Path) -> Result<std::fs::File> {
    fs::create_dir_all(dir)?;
    let path = dir.join(GUEST_PROBE_FIFO);
    let _ = fs::remove_file(&path);
    let c = std::ffi::CString::new(path.to_string_lossy().to_string())
        .map_err(|e| Error::Layout(e.to_string()))?;
    if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
        return Err(Error::Io(std::io::Error::last_os_error()));
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .map_err(Error::Io)
}

/// Ask the guest for one probe sample on its main looper, out of its 50 ms
/// cadence. The guest reads `PROBE` lines from stdin (interactive sessions only)
/// and wakes the probe thread immediately; this never changes the view tree.
///
/// Returns whether the wake was actually written. SETTLE5: a wake that cannot
/// be written (a closed guest stdin, a dead reader) must not be silent — the
/// caller traces it, and the demand-probe channel's health is part of the
/// timeout evidence instead of a guess.
fn write_guest_channel(
    writer: &mut GuestProbeChannel,
    state: &Arc<std::sync::Mutex<ProbeState>>,
    line: &[u8],
) -> bool {
    let written = writer
        .write_line_until(line, Instant::now() + Duration::from_millis(100))
        .is_ok();
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    if written {
        guard.wakes_sent = guard.wakes_sent.saturating_add(1);
    } else {
        guard.wake_failures = guard.wake_failures.saturating_add(1);
    }
    drop(guard);
    written
}

fn write_guest_probe(
    stdin: &mut Option<GuestProbeChannel>,
    state: &Arc<std::sync::Mutex<ProbeState>>,
    line: &[u8],
) -> bool {
    let Some(writer) = stdin.as_mut() else {
        return true;
    };
    write_guest_channel(writer, state, line)
}

/// U2: the control channels an interactive settle may wake. The primary keeps
/// `guest_stdin`; when ATMS publishes a secondary foreground tag, the demand
/// probe must go to that process's owned control pipe, never the primary's.
struct SettleContext<'a> {
    guest_stdin: &'a mut Option<GuestProbeChannel>,
    secondary: &'a mut SecondaryPool,
    pending_spawns: Option<
        &'a Arc<
            std::sync::Mutex<std::collections::VecDeque<raydo_services::ams::ProcessSpawnRequest>>,
        >,
    >,
}

impl SettleContext<'_> {
    fn request_probe(
        &mut self,
        live: &raydo_services::registry::LiveHandles,
        probe_state: &Arc<std::sync::Mutex<ProbeState>>,
        reset: bool,
    ) -> bool {
        self.request_probe_with_layouts(live, probe_state, reset, false)
    }

    fn request_probe_with_layouts(
        &mut self,
        live: &raydo_services::registry::LiveHandles,
        probe_state: &Arc<std::sync::Mutex<ProbeState>>,
        reset: bool,
        layouts: bool,
    ) -> bool {
        let foreground = live
            .top_process
            .load(std::sync::atomic::Ordering::Relaxed);
        self.request_probe_of(foreground, probe_state, reset, layouts)
    }

    fn request_probe_of(
        &mut self,
        process: u32,
        probe_state: &Arc<std::sync::Mutex<ProbeState>>,
        reset: bool,
        layouts: bool,
    ) -> bool {
        let line: &[u8] = match (reset, layouts) {
            (true, true) => b"PROBE RESET LAYOUTS\n",
            (false, true) => b"PROBE LAYOUTS\n",
            (true, false) => b"PROBE RESET\n",
            (false, false) => b"PROBE\n",
        };
        if process == 0 {
            return write_guest_probe(self.guest_stdin, probe_state, line);
        }
        let Some(writer) = self
            .secondary
            .guests
            .get_mut(&process)
            .and_then(|guest| guest.control.as_mut())
        else {
            let mut state = probe_state.lock().unwrap_or_else(|e| e.into_inner());
            state.wake_failures = state.wake_failures.saturating_add(1);
            return false;
        };
        write_guest_channel(writer, probe_state, line)
    }

    fn drain_spawns(
        &mut self,
        probe_state: &Arc<std::sync::Mutex<ProbeState>>,
        compositor: &Arc<std::sync::Mutex<raydo_services::surface_client::SurfaceState>>,
    ) {
        self.secondary.drain_package_lifecycle_events();
        let Some(queue) = self.pending_spawns else {
            return;
        };
        loop {
            let next = queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front();
            let Some(request) = next else {
                break;
            };
            self.secondary
                .spawn(&request, probe_state, Arc::clone(compositor));
        }
    }
}

fn request_guest_probe(
    stdin: &mut Option<GuestProbeChannel>,
    state: &Arc<std::sync::Mutex<ProbeState>>,
) -> bool {
    write_guest_probe(stdin, state, b"PROBE\n")
}

fn request_guest_probe_reset(
    stdin: &mut Option<GuestProbeChannel>,
    state: &Arc<std::sync::Mutex<ProbeState>>,
) -> bool {
    write_guest_probe(stdin, state, b"PROBE RESET\n")
}

fn parse_commit_text_line(trimmed: &str) -> Option<(u64, CommitTextOutcome)> {
    let json = trimmed.strip_prefix(COMMIT_TEXT_PREFIX)?;
    let value = serde_json::from_str::<serde_json::Value>(json).ok()?;
    let seq = value.get("seq").and_then(|v| v.as_u64())?;
    let outcome = CommitTextOutcome {
        ok: value.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
        handled: value.get("handled").and_then(|v| v.as_bool()).unwrap_or(false),
        no_focused_editor: value
            .get("no_focused_editor")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        commit_attempted: value
            .get("commit_attempted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        focus_class: value
            .get("focus_class")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        error: value
            .get("error")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    };
    Some((seq, outcome))
}

fn parse_clear_text_line(trimmed: &str) -> Option<(u64, ClearTextOutcome)> {
    let json = trimmed.strip_prefix(CLEAR_TEXT_PREFIX)?;
    let value = serde_json::from_str::<serde_json::Value>(json).ok()?;
    let seq = value.get("seq").and_then(|v| v.as_u64())?;
    let outcome = ClearTextOutcome {
        ok: value.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
        handled: value.get("handled").and_then(|v| v.as_bool()).unwrap_or(false),
        no_focused_editor: value
            .get("no_focused_editor")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        clear_attempted: value
            .get("clear_attempted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        selected: value
            .get("selected")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        empty: value
            .get("empty")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        focus_class: value
            .get("focus_class")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        error: value
            .get("error")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    };
    Some((seq, outcome))
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
enum GuestCommitResult {
    Committed {
        seq: u64,
        handled: bool,
        latency_us: u64,
        #[allow(dead_code)]
        focus_class: Option<String>,
    },
    NoFocusedEditor {
        focus_class: Option<String>,
        error: String,
    },
    Rejected {
        focus_class: Option<String>,
        error: String,
    },
    /// Proven non-delivery before sending `COMMIT_TEXT` to the guest (safe to
    /// fall back to `live.input.type_text` for ASCII).
    Unavailable {
        reason: String,
    },
    /// `COMMIT_TEXT` was written (or partially written) to the guest, or
    /// `InputConnection.commitText` threw after entry, so delivery is
    /// uncertain. Never replay the text through `live.input.type_text`, which
    /// could double-insert into the editor.
    Uncertain {
        code: &'static str,
        reason: String,
    },
}

fn classify_commit_text_outcome(
    seq: u64,
    outcome: CommitTextOutcome,
    latency_us: u64,
) -> GuestCommitResult {
    if outcome.ok {
        return GuestCommitResult::Committed {
            seq,
            handled: outcome.handled,
            latency_us,
            focus_class: outcome.focus_class,
        };
    }
    if outcome.commit_attempted {
        return GuestCommitResult::Uncertain {
            code: "INPUT_UNAVAILABLE",
            reason: outcome.error.unwrap_or_else(|| {
                "InputConnection.commitText threw after entry (delivery uncertain; not replaying)"
                    .to_string()
            }),
        };
    }
    if outcome.no_focused_editor {
        return GuestCommitResult::NoFocusedEditor {
            focus_class: outcome.focus_class,
            error: outcome
                .error
                .unwrap_or_else(|| "no focused InputConnection".to_string()),
        };
    }
    GuestCommitResult::Rejected {
        focus_class: outcome.focus_class,
        error: outcome
            .error
            .unwrap_or_else(|| "InputConnection.commitText returned false".to_string()),
    }
}

fn format_commit_text_frame(seq: u64, text: &str) -> String {
    let encoded = base64_encode(text.as_bytes());
    format!("COMMIT_TEXT {seq} {} {encoded} END\n", encoded.len())
}

fn try_guest_commit_text(
    child: &mut std::process::Child,
    live: &raydo_services::registry::LiveHandles,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    guest_stdin: &mut Option<GuestProbeChannel>,
    text: &str,
    ack_wait: Duration,
) -> GuestCommitResult {
    let foreground = live.top_process.load(std::sync::atomic::Ordering::Relaxed);
    if foreground != 0 {
        return GuestCommitResult::Unavailable {
            reason: format!(
                "foreground secondary process {foreground} has no stdin control pipe for InputConnection.commitText"
            ),
        };
    }
    let Some(writer) = guest_stdin.as_mut() else {
        return GuestCommitResult::Unavailable {
            reason: "guest has no stdin control pipe for InputConnection.commitText".to_string(),
        };
    };
    let seq = {
        let mut state = probe_state.lock().unwrap_or_else(|e| e.into_inner());
        state.next_commit_text_seq = state.next_commit_text_seq.saturating_add(1);
        state.next_commit_text_seq
    };
    let started = Instant::now();
    let timeout = ack_wait
        .max(Duration::from_millis(2000))
        .min(Duration::from_secs(5));
    let deadline = started + timeout;
    let payload = format_commit_text_frame(seq, text);
    if let Err((wrote_any, err)) = writer.write_line_until(payload.as_bytes(), deadline) {
        if !wrote_any {
            return GuestCommitResult::Unavailable {
                reason: format!("COMMIT_TEXT not written to guest stdin: {err}"),
            };
        }
        let code = if err.kind() == std::io::ErrorKind::TimedOut {
            "TIMEOUT"
        } else {
            "INPUT_UNAVAILABLE"
        };
        return GuestCommitResult::Uncertain {
            code,
            reason: format!(
                "failed writing COMMIT_TEXT to guest (partial=true, delivery uncertain): {err}"
            ),
        };
    }
    let wake = settle_wake(probe_state);
    let mut seen = 0u64;
    loop {
        {
            let mut state = probe_state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(outcome) = state.commit_text_results.remove(&seq) {
                return classify_commit_text_outcome(
                    seq,
                    outcome,
                    started.elapsed().as_micros() as u64,
                );
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            return GuestCommitResult::Uncertain {
                code: "INPUT_UNAVAILABLE",
                reason: format!("guest exited before acknowledging COMMIT_TEXT (seq={seq}): {status}"),
            };
        }
        if Instant::now() >= deadline {
            let cancel = format!("CANCEL_COMMIT_TEXT {seq}\n");
            let _ = writer.write_line_until(
                cancel.as_bytes(),
                Instant::now() + Duration::from_millis(100),
            );
            return GuestCommitResult::Uncertain {
                code: "TIMEOUT",
                reason: format!(
                    "timed out waiting for guest InputConnection.commitText ack (seq={seq}); sent CANCEL_COMMIT_TEXT and not replaying"
                ),
            };
        }
        wait_for_change(&wake, &mut seen);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum GuestClearResult {
    Cleared {
        seq: u64,
        handled: bool,
        latency_us: u64,
    },
    NoFocusedEditor {
        focus_class: Option<String>,
        error: String,
    },
    Rejected {
        focus_class: Option<String>,
        error: String,
    },
    Unavailable {
        reason: String,
    },
    Uncertain {
        code: &'static str,
        reason: String,
    },
}

fn try_guest_clear_text(
    child: &mut std::process::Child,
    live: &raydo_services::registry::LiveHandles,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    guest_stdin: &mut Option<GuestProbeChannel>,
    ack_wait: Duration,
) -> GuestClearResult {
    let foreground = live.top_process.load(std::sync::atomic::Ordering::Relaxed);
    if foreground != 0 {
        return GuestClearResult::Unavailable {
            reason: format!(
                "foreground secondary process {foreground} has no stdin control pipe for InputConnection clear"
            ),
        };
    }
    let Some(writer) = guest_stdin.as_mut() else {
        return GuestClearResult::Unavailable {
            reason: "guest has no stdin control pipe for InputConnection clear".to_string(),
        };
    };
    let seq = {
        let mut state = probe_state.lock().unwrap_or_else(|e| e.into_inner());
        state.next_clear_text_seq = state.next_clear_text_seq.saturating_add(1);
        state.next_clear_text_seq
    };
    let started = Instant::now();
    let timeout = ack_wait
        .max(Duration::from_millis(2000))
        .min(Duration::from_secs(5));
    let deadline = started + timeout;
    let payload = format!("CLEAR_TEXT {seq} END\n");
    if let Err((wrote_any, err)) = writer.write_line_until(payload.as_bytes(), deadline) {
        if !wrote_any {
            return GuestClearResult::Unavailable {
                reason: format!("CLEAR_TEXT not written to guest stdin: {err}"),
            };
        }
        let code = if err.kind() == std::io::ErrorKind::TimedOut {
            "TIMEOUT"
        } else {
            "INPUT_UNAVAILABLE"
        };
        return GuestClearResult::Uncertain {
            code,
            reason: format!(
                "failed writing CLEAR_TEXT to guest (partial=true, delivery uncertain): {err}"
            ),
        };
    }
    let wake = settle_wake(probe_state);
    let mut seen = 0u64;
    loop {
        {
            let mut state = probe_state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(outcome) = state.clear_text_results.remove(&seq) {
                let latency_us = started.elapsed().as_micros() as u64;
                if outcome.ok && outcome.empty {
                    return GuestClearResult::Cleared {
                        seq,
                        handled: outcome.handled,
                        latency_us,
                    };
                }
                if outcome.no_focused_editor {
                    return GuestClearResult::NoFocusedEditor {
                        focus_class: outcome.focus_class,
                        error: outcome
                            .error
                            .unwrap_or_else(|| "no focused InputConnection".to_string()),
                    };
                }
                return GuestClearResult::Rejected {
                    focus_class: outcome.focus_class,
                    error: outcome.error.unwrap_or_else(|| {
                        format!(
                            "InputConnection clear did not empty the field (selected={}, empty={})",
                            outcome.selected, outcome.empty
                        )
                    }),
                };
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            return GuestClearResult::Uncertain {
                code: "INPUT_UNAVAILABLE",
                reason: format!("guest exited before acknowledging CLEAR_TEXT (seq={seq}): {status}"),
            };
        }
        if Instant::now() >= deadline {
            let cancel = format!("CANCEL_CLEAR_TEXT {seq}\n");
            let _ = writer.write_line_until(
                cancel.as_bytes(),
                Instant::now() + Duration::from_millis(100),
            );
            return GuestClearResult::Uncertain {
                code: "TIMEOUT",
                reason: format!(
                    "timed out waiting for guest InputConnection clear ack (seq={seq}); sent CANCEL_CLEAR_TEXT and not replaying"
                ),
            };
        }
        wait_for_change(&wake, &mut seen);
    }
}

/// The bind verdict of a sample and the C1 frame identity read with it.
type FrameRead = (
    Option<&'static str>,
    Option<raydo_services::surface_client::FrameMetadata>,
);

enum FastTreeEnd {
    /// The sample, and its frame when the request waited for one.
    Ready(ProbeSample, Option<FrameRead>),
    Timeout { probe_seq: u64 },
    GuestExited(std::process::ExitStatus),
    Unsupported(serde_json::Value),
}

/// P3b fast tree: return a probe sample that is bound to a frame at least as
/// new as the request's entry generation, triggering one immediate guest probe
/// if the newest sample predates it. No quiet window is waited for.
///
/// With `await_frame` (a launch or a reset) the sample must also pass the frame
/// rule of [`read_bound`]: the first draw is often still on its way to C1. Each
/// store and each sample wakes the loop. At the deadline the newest usable
/// sample is returned with the reason that still blocks it.
#[allow(clippy::too_many_arguments)]
fn wait_for_fast_tree(
    child: &mut std::process::Child,
    cgroup: &mut crate::cgroup::RunCgroup,
    live: &raydo_services::registry::LiveHandles,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    ctx: &mut SettleContext<'_>,
    deadline: Instant,
    min_probe_seq: u64,
    await_frame: bool,
    want_text_boxes: bool,
) -> FastTreeEnd {
    let entry_generation = latest_generation(live);
    let (unsupported_baseline, _) = latest_unsupported(probe_state);
    let base_seq = latest_probe(probe_state).map(|p| p.seq).unwrap_or(0);
    let mut requested = false;
    let mut blocked_ask = Instant::now();
    let mut layout_ask = Instant::now();
    let wake = settle_wake(probe_state);
    let mut seen = 0u64;
    loop {
        ctx.drain_spawns(probe_state, &live.compositor);
        let (unsupported_seq, marker) = latest_unsupported(probe_state);
        if unsupported_seq > unsupported_baseline {
            return FastTreeEnd::Unsupported(marker.unwrap_or(serde_json::Value::Null));
        }
        match child.try_wait() {
            Ok(Some(status)) => return FastTreeEnd::GuestExited(status),
            _ => {}
        }
        let probe = latest_probe(probe_state);
        if let Some(ref probe) = probe {
            if probe_usable_for_fast_tree(probe, entry_generation, min_probe_seq)
                && (!requested || probe.seq > base_seq)
                && (!want_text_boxes || probe.text_layouts)
            {
                let read = await_frame
                    .then(|| read_bound(live, probe, |state| state.latest_frame_metadata()));
                let block = read.as_ref().and_then(|(block, _)| *block);
                if block.is_some() && Instant::now() < deadline {
                    if blocked_ask.elapsed() >= Duration::from_millis(20) {
                        ctx.request_probe_with_layouts(
                            live,
                            probe_state,
                            false,
                            want_text_boxes,
                        );
                        blocked_ask = Instant::now();
                    }
                    cgroup.sample();
                    wait_for_change(&wake, &mut seen);
                    continue;
                }
                trace_host(
                    probe_state,
                    &format!(
                        "fast-tree ready probe_seq={} entry_gen={entry_generation} probe_gen={} \
                         age_ms={} requested={requested} block={}",
                        probe.seq,
                        probe.generation,
                        host_ms().saturating_sub(probe.at_ms),
                        block.unwrap_or("none")
                    ),
                );
                return FastTreeEnd::Ready(probe.clone(), read);
            }
        }
        if !requested {
            requested = true;
            ctx.request_probe_with_layouts(live, probe_state, true, want_text_boxes);
            trace_host(probe_state, "fast-tree requested an immediate guest probe");
        }
        if want_text_boxes
            && probe.as_ref().is_none_or(|p| !p.text_layouts)
            && layout_ask.elapsed() >= Duration::from_millis(20)
        {
            ctx.request_probe_with_layouts(live, probe_state, false, true);
            layout_ask = Instant::now();
        }
        if Instant::now() >= deadline {
            return FastTreeEnd::Timeout {
                probe_seq: probe.map(|p| p.seq).unwrap_or(0),
            };
        }
        cgroup.sample();
        wait_for_change(&wake, &mut seen);
    }
}

/// S3PERF: how long the startup loop waits for a live C1 frame after the guest's
/// `activity-resumed` marker reported a first traversal skipped its draw for a
/// visibility reason (`view_not_visible`).
///
/// The add reply now carries `ADD_FLAG_APP_VISIBLE`, so a visible window draws
/// on its first traversal and `view_not_visible` is no longer the normal path.
/// If it still appears (a window that is not visible to the host), fail fast
/// instead of waiting out the no-frame budget: two 60 Hz frames plus slack, and
/// never longer than the guest's own `sResumeReadyMs` (2000 ms). App-postponed
/// draws (`traversal:predraw_*`, `traversal:cancel_*`) are startup work such as
/// a splash screen; they wait for the normal no-frame startup deadline. A
/// launch still requires `c1_generation > 0`, so a skipped draw is never
/// certified ready.
const SKIPPED_TRAVERSAL_NO_FRAME_BUDGET: Duration = Duration::from_millis(2000);

/// Whether a skipped-draw reason is a visibility failure the short budget
/// bounds, not app startup work that must be allowed to finish.
fn skipped_traversal_fails_fast(skip: &str) -> bool {
    matches!(skip, "traversal:view_not_visible" | "traversal:not_visible")
}

/// S3PERF: the bounded no-frame budget for a marker that reported a skipped
/// first traversal. Factored out of the startup loop so the decision is
/// testable without a guest.
#[derive(Debug)]
struct SkippedTraversalFrameBudget {
    budget: Duration,
    since: Option<Instant>,
}

impl SkippedTraversalFrameBudget {
    fn new(budget: Duration) -> Self {
        Self {
            budget,
            since: None,
        }
    }

    /// Has the budget expired? A live C1 frame (`generation > 0`) always wins:
    /// the launch is ready. A skip that is app startup work (a pre-draw listener
    /// postponing the draw) never starts the short clock. Otherwise the clock
    /// starts at the first observation of the visibility skip and expires
    /// `budget` later.
    fn expired(&mut self, at: Instant, skip: Option<&str>, generation: u64) -> bool {
        if generation > 0 || !skip.is_some_and(skipped_traversal_fails_fast) {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(at);
        at.saturating_duration_since(since) >= self.budget
    }
}

/// S3PERF: the ready-line failure for a skipped first traversal that never
/// produced a live frame. Factored out of the loop so a test asserts the code
/// and its evidence without a guest.
fn skipped_traversal_no_frame_reply(
    reason: &str,
    first_traversal: &str,
    generation: u64,
    c1: &str,
) -> serde_json::Value {
    serde_json::json!({
        "ok": false, "cmd": "ready", "code": "POST_RESUME_NOT_READY",
        "retryable": false,
        "draw_skip": reason,
        "first_traversal": first_traversal,
        "error": format!(
            "the first traversal skipped its draw (draw_skip={reason}) and no live frame \
             arrived within {}ms: activity_resumed=true c1_generation={generation} \
             first_traversal={first_traversal} {c1}",
            SKIPPED_TRAVERSAL_NO_FRAME_BUDGET.as_millis()
        ),
        "capture_source": CAPTURE_SOURCE,
    })
}

/// H4: the interactive session's idle wake sources.
///
/// The old loop woke every 100 ms to call `try_wait`, the watchdog and the
/// session deadline. That was 10 wakeups/s per idle session for events that are
/// all observable without polling: stdin has a reader thread, child exit has a
/// `waitid(WNOWAIT)` watcher, and the watchdog kills the guest (which is the
/// child-exit event). The only genuine deadline is the 900 s session cap.
#[derive(Debug)]
enum ServeEvent {
    /// One command line from stdin (`None` = EOF).
    Line(Option<String>),
    /// The guest process has exited (it is still waitable: `WNOWAIT`).
    ChildExited,
    /// MPROC4 step 3b: the peer resolved a component of a package that needs a
    /// process. The launcher owns the processes, so the request is handled on
    /// this thread like any other session event.
    SpawnWake,
    /// U3: the peer published an app-originated orientation request.
    OrientationWake,
    /// A permission/app-op revocation queued a process stop.
    KillWake,
    /// An app changed its own locale through `LocaleManager`.
    LocaleWake,
}

/// VIEW1a: the live-view frame source.
///
/// One composite of the C1 state per call, and only when the compositor's
/// `composite_revision` advanced since the last capture: an unchanged screen
/// costs one lock and one integer compare. The capture is a **copy**, never a present —
/// `frame_seq`, `generation`, damage and the settle state are untouched
/// (ADR-0027). `LiveView` calls this only while a subscriber is attached.
/// The live-view frame source: the newest composited C1 frame, or a blank
/// placeholder while a `FLAG_SECURE` window is on screen.
///
/// VIEW1c: `FLAG_SECURE` is the window manager's flag (the guest sets
/// `LayoutParams.flags`, the host's `WmsState` publishes it on `relayout`), so the
/// compositor knows it and the stream must honour it: a secure window's pixels
/// never leave the process. The frame is still published (the viewer sees the
/// screen change and that it is secure) with **all-zero pixels** and a smaller
/// placeholder size, and the `F` header carries `"secure": true`.
fn live_view_source(
    compositor: Arc<std::sync::Mutex<raydo_services::surface_client::SurfaceState>>,
    attach_epoch: Arc<std::sync::OnceLock<Arc<std::sync::atomic::AtomicU64>>>,
) -> Arc<dyn Fn() -> Option<crate::live_view::SourceFrame> + Send + Sync> {
    let last_seq = std::sync::atomic::AtomicU64::new(0);
    let last_epoch = std::sync::atomic::AtomicU64::new(0);
    Arc::new(move || {
        let state = compositor.lock().unwrap_or_else(|e| e.into_inner());
        let seq = state.composite_revision();
        let generation = state.latest_generation();
        let previous = last_seq.load(std::sync::atomic::Ordering::Relaxed);
        let cur_epoch = attach_epoch
            .get()
            .map(|a| a.load(std::sync::atomic::Ordering::Acquire))
            .unwrap_or(0);
        let prev_epoch = last_epoch.load(std::sync::atomic::Ordering::Relaxed);
        if generation == 0 || (seq <= previous && cur_epoch == prev_epoch) {
            return None;
        }
        if state.has_secure_window() {
            // A blank frame, not the app's pixels. 1/8 of the display keeps the
            // placeholder cheap; the encoded size is what the header reports.
            let (width, height) = state
                .newest_frame_layer()
                .map(|(_, buffer)| (buffer.width / 8, buffer.height / 8))
                .unwrap_or((135, 300));
            let (width, height) = (width.max(1), height.max(1));
            last_seq.store(seq, std::sync::atomic::Ordering::Relaxed);
            last_epoch.store(cur_epoch, std::sync::atomic::Ordering::Relaxed);
            return Some(crate::live_view::SourceFrame {
                seq,
                generation,
                width,
                height,
                stride: width,
                rgba: vec![0u8; width as usize * height as usize * 4],
                secure: true,
            });
        }
        let capture = state.capture_latest()?;
        last_seq.store(seq, std::sync::atomic::Ordering::Relaxed);
        last_epoch.store(cur_epoch, std::sync::atomic::Ordering::Relaxed);
        Some(crate::live_view::SourceFrame {
            seq,
            generation,
            width: capture.width,
            height: capture.height,
            stride: capture.stride,
            rgba: capture.rgba,
            secure: false,
        })
    })
}

/// VIEW1a: the tap thread's wake, on the condvar the guest's probe samples
/// already signal. No timer of its own: an unviewed session has no tap thread at
/// all (`LiveView` starts it with the first subscriber and stops it with the
/// last), so the viewer costs the session nothing when nobody watches.
struct ProbeTapWake {
    wake: Arc<ProbeWake>,
    seen: std::sync::Mutex<u64>,
}

impl crate::live_view::FrameWake for ProbeTapWake {
    fn wait(&self, timeout: std::time::Duration) {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        self.wake.wait(&mut seen, timeout);
    }
}

/// Tracks the pinned window and active pointer wire IDs for interactive
/// `panel_touch` gestures so retried `ACTION_UP`/`ACTION_CANCEL`/`ACTION_POINTER_UP`
/// frames never re-hit-test a different window or fail with `NoTouchTarget` after
/// the gesture or pointer has already ended.
#[derive(Debug, Default)]
struct PanelTouchState {
    target: Option<(raydo_parcel::BinderId, (i32, i32))>,
    active_pointers: std::collections::HashSet<i32>,
}

#[derive(Debug, PartialEq, Eq)]
enum PanelTouchOutcome {
    Dispatched,
    TargetClosed,
    AlreadyEnded,
}

#[derive(Debug)]
struct PanelTouchError {
    err: raydo_services::input_channel::ChannelError,
    published: bool,
}

impl PanelTouchState {
    #[cfg(test)]
    fn dispatch(
        &mut self,
        input: &raydo_services::window_session::input_dispatch::InputHost,
        action: i32,
        down_time: i64,
        event_time: i64,
        pointers: &[(i32, f32, f32)],
        touch_wait: Duration,
    ) -> std::result::Result<PanelTouchOutcome, PanelTouchError> {
        self.dispatch_with_hit_point(input, action, down_time, event_time, pointers, None, touch_wait)
    }

    fn dispatch_with_hit_point(
        &mut self,
        input: &raydo_services::window_session::input_dispatch::InputHost,
        action: i32,
        down_time: i64,
        event_time: i64,
        pointers: &[(i32, f32, f32)],
        hit_point: Option<(f32, f32)>,
        touch_wait: Duration,
    ) -> std::result::Result<PanelTouchOutcome, PanelTouchError> {
        let masked_action = action & 0xff;
        let pointer_index = ((action >> 8) & 0xff) as usize;
        match masked_action {
            raydo_services::input_channel::ACTION_DOWN => {
                self.target = None;
                self.active_pointers.clear();
                match input.touch_frame_checked_with_hit_point(
                    action,
                    &mut self.target,
                    hit_point,
                    down_time,
                    event_time,
                    pointers,
                    touch_wait,
                ) {
                    Ok((token, origin, _)) => {
                        self.target = Some((token, origin));
                        for &(id, _, _) in pointers {
                            self.active_pointers.insert(id);
                        }
                        Ok(PanelTouchOutcome::Dispatched)
                    }
                    Err((err, published)) => {
                        if published && self.target.is_some() {
                            for &(id, _, _) in pointers {
                                self.active_pointers.insert(id);
                            }
                        }
                        Err(PanelTouchError { err, published })
                    }
                }
            }
            raydo_services::input_channel::ACTION_POINTER_DOWN => {
                if self.target.is_none() {
                    return Err(PanelTouchError {
                        err: raydo_services::input_channel::ChannelError::NoTouchTarget(
                            "panel_touch pointer_down without an active touch target".to_string(),
                        ),
                        published: false,
                    });
                }
                let ptr_id = pointers.get(pointer_index).map(|p| p.0);
                match input.touch_frame_checked(
                    action,
                    &mut self.target,
                    down_time,
                    event_time,
                    pointers,
                    touch_wait,
                ) {
                    Ok((token, origin, _)) => {
                        self.target = Some((token, origin));
                        if let Some(id) = ptr_id {
                            self.active_pointers.insert(id);
                        }
                        Ok(PanelTouchOutcome::Dispatched)
                    }
                    Err((err, published)) => {
                        if published && self.target.is_some() {
                            if let Some(id) = ptr_id {
                                self.active_pointers.insert(id);
                            }
                        }
                        Err(PanelTouchError { err, published })
                    }
                }
            }
            raydo_services::input_channel::ACTION_POINTER_UP => {
                let ptr_id = pointers.get(pointer_index).map(|p| p.0);
                if self.target.is_none()
                    || ptr_id.is_some_and(|id| !self.active_pointers.contains(&id))
                {
                    return Ok(PanelTouchOutcome::AlreadyEnded);
                }
                match input.touch_frame_checked(
                    action,
                    &mut self.target,
                    down_time,
                    event_time,
                    pointers,
                    touch_wait,
                ) {
                    Ok((token, origin, _)) => {
                        self.target = Some((token, origin));
                        if let Some(id) = ptr_id {
                            self.active_pointers.remove(&id);
                        }
                        Ok(PanelTouchOutcome::Dispatched)
                    }
                    Err((err, published)) => {
                        let target_dead = self.target.is_some_and(|(token, _)| {
                            matches!(
                                err,
                                raydo_services::input_channel::ChannelError::PeerClosed
                            ) || !input.has_channel(token)
                        });
                        if target_dead {
                            if let Some(id) = ptr_id {
                                self.active_pointers.remove(&id);
                            }
                            Ok(PanelTouchOutcome::TargetClosed)
                        } else {
                            Err(PanelTouchError { err, published })
                        }
                    }
                }
            }
            raydo_services::input_channel::ACTION_UP
            | raydo_services::input_channel::ACTION_CANCEL => {
                if self.target.is_none() {
                    self.active_pointers.clear();
                    return Ok(PanelTouchOutcome::AlreadyEnded);
                }
                match input.touch_frame_checked(
                    action,
                    &mut self.target,
                    down_time,
                    event_time,
                    pointers,
                    touch_wait,
                ) {
                    Ok(_) => {
                        self.target = None;
                        self.active_pointers.clear();
                        Ok(PanelTouchOutcome::Dispatched)
                    }
                    Err((err, published)) => {
                        let target_dead = self.target.is_some_and(|(token, _)| {
                            matches!(
                                err,
                                raydo_services::input_channel::ChannelError::PeerClosed
                            ) || !input.has_channel(token)
                        });
                        if target_dead {
                            self.target = None;
                            self.active_pointers.clear();
                            Ok(PanelTouchOutcome::TargetClosed)
                        } else {
                            Err(PanelTouchError { err, published })
                        }
                    }
                }
            }
            _ => {
                if self.target.is_none() {
                    return Err(PanelTouchError {
                        err: raydo_services::input_channel::ChannelError::NoTouchTarget(
                            "panel_touch frame without an active touch target".to_string(),
                        ),
                        published: false,
                    });
                }
                input
                    .touch_frame_checked(
                        action,
                        &mut self.target,
                        down_time,
                        event_time,
                        pointers,
                        touch_wait,
                    )
                    .map(|(token, origin, _)| {
                        self.target = Some((token, origin));
                        PanelTouchOutcome::Dispatched
                    })
                    .map_err(|(err, published)| PanelTouchError { err, published })
            }
        }
    }
}

fn merge_split_focus_pending(
    pending: &mut Option<(String, String)>,
    change: Option<(String, String)>,
    live: impl Fn(&str, &str) -> bool,
) {
    if pending
        .as_ref()
        .is_some_and(|(lost, gained)| !live(lost, gained))
    {
        *pending = None;
    }
    if let Some((lost, gained)) = change {
        let lost = pending
            .take()
            .map_or(lost, |(_, prior_gained)| prior_gained);
        *pending = Some((lost, gained));
    }
}

#[allow(clippy::too_many_arguments)]
fn split_focus_handoff(
    live: &raydo_services::registry::LiveHandles,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    child: &mut std::process::Child,
    guest_stdin: &mut Option<GuestProbeChannel>,
    window_cmds_sent: &mut u64,
    window_failed_seen: &mut u64,
    pending: &mut Option<(String, String)>,
    frame_wait: Duration,
    cmd: &str,
    point: (i32, i32),
) -> std::result::Result<(), serde_json::Value> {
    {
        let mut wms = live.wms.lock().unwrap_or_else(|e| e.into_inner());
        let change = wms.split_focus_change_at(point.0, point.1);
        merge_split_focus_pending(pending, change, |first, second| {
            wms.split_pair_live(first, second)
        });
    }
    let Some((lost, gained)) = pending.clone() else {
        return Ok(());
    };
    let failure = |code: &str, error: String| {
        trace_host(probe_state, &format!("{cmd} split-focus {lost} -> {gained} failed: {error}"));
        serde_json::json!({
            "ok": false,
            "cmd": cmd,
            "code": code,
            "error": error,
            "split_focus_pending": {"lost": lost, "gained": gained},
        })
    };
    let focus = live.wms.lock().unwrap_or_else(|e| e.into_inner()).wm.focus;
    let published = live
        .input
        .state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_focus(focus.map(raydo_parcel::BinderId));
    if let Err(err) = published {
        return Err(failure(
            "INPUT_UNAVAILABLE",
            format!("the split-focus handoff could not publish the input focus: {err}"),
        ));
    }
    let Some(writer) = guest_stdin.as_mut() else {
        return Err(failure(
            "NO_GUEST_CONTROL",
            "the guest has no stdin control pipe for the split-focus TOP_RESUMED commands".to_string(),
        ));
    };
    let commands = [
        raydo_services::GuestCommand::TopResumed {
            process: 0,
            activity: lost.clone(),
            on_top: false,
        },
        raydo_services::GuestCommand::TopResumed {
            process: 0,
            activity: gained.clone(),
            on_top: true,
        },
    ];
    let deadline = Instant::now() + frame_wait.min(Duration::from_secs(5));
    for command in &commands {
        let line = format!("{}\n", command.control_line());
        if let Err((_, err)) = writer.write_line_until(line.as_bytes(), deadline) {
            let code = if err.kind() == std::io::ErrorKind::TimedOut {
                "TIMEOUT"
            } else {
                "GUEST_IO"
            };
            return Err(failure(
                code,
                format!("failed writing split-focus command `{}`: {err}", command.control_line()),
            ));
        }
        *window_cmds_sent += 1;
    }
    while Instant::now() < deadline {
        if let Some(sample) = command_ack_probe(probe_state, 0) {
            match window_ack(&sample, *window_cmds_sent, *window_failed_seen) {
                WindowAck::Applied => {
                    trace_host(probe_state, &format!("{cmd} split-focus {lost} -> {gained} acked"));
                    *pending = None;
                    return Ok(());
                }
                WindowAck::Failed => {
                    *window_failed_seen = sample.window_cmd.map(|c| c.failed).unwrap_or(*window_failed_seen);
                    return Err(failure(
                        "GUEST_WINDOW_FAILED",
                        "the guest failed to apply a split-focus TOP_RESUMED command (see its `RAYDOLAUNCH MARK window-failed` line)".to_string(),
                    ));
                }
                WindowAck::Pending => {}
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(guest_exit_reply(
                cmd,
                format!("the guest exited before it acknowledged the split-focus handoff: {status}"),
                probe_state,
                Some(status),
                serde_json::json!({
                    "split_focus_pending": {"lost": lost, "gained": gained},
                }),
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(failure(
        "NO_FRESH_TREE",
        "the guest published no probe sample acknowledging the split-focus TOP_RESUMED commands".to_string(),
    ))
}


fn host_pip_error_reply(cmd: &str, code: &str, error: String) -> serde_json::Value {
    serde_json::json!({
        "ok": false,
        "cmd": cmd,
        "code": code,
        "error": error,
    })
}

/// Submit one `multiwindow` module control for a host-handled PiP gesture and
/// deliver any guest commands it queued. Expand/close queue a counted `WINDOW`
/// or `SPLITFINISH` command; this waits for the guest's own command counter to
/// prove it ran and returns the post-apply probe sample.
#[allow(clippy::too_many_arguments)]
fn submit_host_pip_control(
    control: &ServiceControl,
    ctl_op: &str,
    args: serde_json::Value,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    child: &mut std::process::Child,
    guest_stdin: &mut Option<GuestProbeChannel>,
    window_cmds_sent: &mut u64,
    window_failed_seen: &mut u64,
    frame_wait: Duration,
    cmd: &str,
) -> std::result::Result<Option<ProbeSample>, serde_json::Value> {
    let request = serde_json::json!({
        "op": "ctl",
        "id": raydo_services::modules::multiwindow::MODULE_ID,
        "ctl_op": ctl_op,
        "args": args,
    });
    let Some(answer) = control.submit(request, Duration::from_secs(10)) else {
        return Err(host_pip_error_reply(
            cmd,
            "SERVICE_CONTROL_TIMEOUT",
            format!("the peer thread did not answer multiwindow.{ctl_op} within 10 s"),
        ));
    };
    let ok = answer
        .reply
        .get("ok")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    if !ok {
        let code = answer
            .reply
            .get("code")
            .and_then(|value| value.as_str())
            .unwrap_or("PIP_CONTROL_FAILED");
        let error = answer
            .reply
            .get("error")
            .and_then(|value| value.as_str())
            .unwrap_or("the multiwindow control failed")
            .to_string();
        return Err(host_pip_error_reply(cmd, code, error));
    }
    if answer.guest_commands.is_empty() {
        return Ok(None);
    }
    let deadline = Instant::now() + frame_wait.min(Duration::from_secs(5));
    for command in &answer.guest_commands {
        let process = command.process();
        if process != 0 {
            return Err(host_pip_error_reply(
                cmd,
                "UNSUPPORTED_ANDROID_API",
                format!(
                    "guest command `{}` targets secondary process {process}; PiP gesture commands are delivered only to the primary guest process",
                    command.control_line()
                ),
            ));
        }
        let Some(writer) = guest_stdin.as_mut() else {
            return Err(host_pip_error_reply(
                cmd,
                "NO_GUEST_CONTROL",
                "the guest has no stdin control pipe for the PiP GuestCommand".to_string(),
            ));
        };
        if let Err(err) = writeln!(writer, "{}", command.control_line())
            .and_then(|()| writer.flush())
        {
            return Err(host_pip_error_reply(
                cmd,
                "GUEST_IO",
                format!("failed writing guest command: {err}"),
            ));
        }
        *window_cmds_sent += 1;
    }
    while Instant::now() < deadline {
        if let Some(sample) = command_ack_probe(probe_state, 0) {
            match window_ack(&sample, *window_cmds_sent, *window_failed_seen) {
                WindowAck::Applied => {
                    return Ok(Some(
                        window_reply_sample(probe_state, 0, *window_cmds_sent, *window_failed_seen)
                            .unwrap_or(sample),
                    ));
                }
                WindowAck::Failed => {
                    *window_failed_seen = sample
                        .window_cmd
                        .map(|c| c.failed)
                        .unwrap_or(*window_failed_seen);
                    return Err(host_pip_error_reply(
                        cmd,
                        "GUEST_WINDOW_FAILED",
                        "the guest failed to apply the PiP window command (see its `RAYDOLAUNCH MARK window-failed` line)".to_string(),
                    ));
                }
                WindowAck::Pending => {}
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(guest_exit_reply(
                cmd,
                format!("the guest exited before it acknowledged the PiP command: {status}"),
                probe_state,
                Some(status),
                serde_json::json!({}),
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(host_pip_error_reply(
        cmd,
        "NO_FRESH_TREE",
        "the guest published no probe sample acknowledging the PiP command".to_string(),
    ))
}

/// The guest applies `PIPWINDOW` without an acknowledgement, so a tree of a moved
/// window counts only when its walk began this long after the command.
const PIP_MOVE_APPLY: Duration = Duration::from_millis(24);

/// What must be on screen before a host-handled PiP gesture is answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PipGoal {
    /// The app does not take part (menu, move): its windows as they are now.
    Frame,
    /// The app got a new size: a draw after the gesture.
    Draw,
    /// The app got an action: a draw after it, or the end of the pinned task.
    Reaction,
    /// The windows of the pinned task are gone, and the app below shows.
    Removed,
}

/// How a PiP settle ended. `reason` is `None` only when it settled.
struct PipSettle {
    sample: Option<ProbeSample>,
    frame: Option<raydo_services::surface_client::FrameCapture>,
    reason: Option<String>,
    task_finished: bool,
}

/// One observation of a PiP settle: the sample it may bind, or why not.
enum PipObservation {
    Ready(ProbeSample),
    TaskFinished(ProbeSample),
    Wait(String),
}

/// The rule of a PiP settle, apart from the wait. `walk_floor_ns` and
/// `publish_ms` are the time of the gesture: a tree from before it, or a draw
/// from before it, does not show its result.
struct PipRule {
    pinned: u32,
    /// The windows of the pinned task before the gesture.
    windows: Vec<u64>,
    goal: PipGoal,
    mode: SettleMode,
    walk_floor_ns: i64,
    publish_ms: u64,
    min_seq: u64,
    removed: bool,
}

impl PipRule {
    fn process(&self, live: &raydo_services::registry::LiveHandles) -> u32 {
        match self.goal {
            PipGoal::Removed => live
                .top_process
                .load(std::sync::atomic::Ordering::Relaxed),
            _ => self.pinned,
        }
    }

    fn observe(
        &mut self,
        live: &raydo_services::registry::LiveHandles,
        probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    ) -> PipObservation {
        let wait = |reason: &str| PipObservation::Wait(reason.to_string());
        if matches!(self.goal, PipGoal::Reaction | PipGoal::Removed) && !self.removed {
            let left = live
                .wms
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .process_windows(self.pinned);
            let gone = !left.iter().any(|window| self.windows.contains(window));
            if gone {
                self.goal = PipGoal::Removed;
                self.removed = true;
                self.walk_floor_ns = raydo_services::display_events::now_ns();
            } else if self.goal == PipGoal::Removed {
                return wait("window-not-removed");
            }
        }
        let Some(sample) = command_ack_probe(probe_state, self.process(live)) else {
            return wait("no-probe");
        };
        let walked = sample
            .windows
            .as_ref()
            .is_some_and(|windows| windows.walk_ns > self.walk_floor_ns);
        if !walked || sample.seq < self.min_seq {
            return wait("probe-floor");
        }
        let strict = self.mode == SettleMode::Strict;
        if self.removed && window_gone_shape(&sample) {
            return if host_confirms_task_finished(live) {
                PipObservation::TaskFinished(sample)
            } else {
                wait("window-gone-unconfirmed")
            };
        }
        if strict && !sample.settled {
            let pending = sample.pending.first().cloned();
            return PipObservation::Wait(pending.unwrap_or_else(|| "unsettled".to_string()));
        }
        if matches!(self.goal, PipGoal::Draw | PipGoal::Reaction)
            && sample.draw_ms < self.publish_ms {
            return wait("no-draw-after-action");
        }
        PipObservation::Ready(sample)
    }
}

/// Wait until the screen shows the result of a host-handled PiP gesture, and
/// read the picture under the same locks as the bind check. Strict also asks
/// for settled framework work that stays on one draw for the confirmation
/// window. `fast` may answer mid-animation, so it does not wait long for a draw.
/// `Err` is the exit status of a guest that ended.
fn settle_host_pip(
    live: &raydo_services::registry::LiveHandles,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    child: &mut std::process::Child,
    ctx: &mut SettleContext<'_>,
    mut rule: PipRule,
    deadline: Instant,
) -> std::result::Result<PipSettle, std::process::ExitStatus> {
    let confirm = match rule.mode {
        SettleMode::Strict => Duration::from_millis(env_u64("RAYDO_STRICT_SETTLE_CONFIRM_MS", 24)),
        _ => Duration::ZERO,
    };
    let fast_draw_until = Instant::now() + Duration::from_millis(750);
    let mut asked: Option<(u32, u64, Instant)> = None;
    let mut candidate: Option<(u32, u64, Instant)> = None;
    loop {
        ctx.drain_spawns(probe_state, &live.compositor);
        if let Ok(Some(status)) = child.try_wait() {
            return Err(status);
        }
        if rule.mode != SettleMode::Strict
            && matches!(rule.goal, PipGoal::Draw | PipGoal::Reaction)
            && Instant::now() >= fast_draw_until
        {
            rule.goal = PipGoal::Frame;
        }
        let reason = match rule.observe(live, probe_state) {
            PipObservation::TaskFinished(sample) => {
                return Ok(PipSettle {
                    sample: Some(sample),
                    frame: None,
                    reason: None,
                    task_finished: true,
                });
            }
            PipObservation::Ready(sample) => {
                let process = rule.process(live);
                let (_, _, since) = candidate
                    .filter(|(tag, draw, _)| (*tag, *draw) == (process, sample.draw_seq))
                    .unwrap_or((process, sample.draw_seq, Instant::now()));
                candidate = Some((process, sample.draw_seq, since));
                if since.elapsed() < confirm {
                    "confirm".to_string()
                } else {
                    let (block, frame) = read_bound_of(
                        live,
                        &sample,
                        || rule.process(live),
                        |state| state.capture_latest(),
                    );
                    match (block, frame) {
                        (None, Some(frame)) => {
                            return Ok(PipSettle {
                                sample: Some(sample),
                                frame: Some(frame),
                                reason: None,
                                task_finished: false,
                            });
                        }
                        (None, None) => "no-frame".to_string(),
                        (Some(block), _) => block.to_string(),
                    }
                }
            }
            PipObservation::Wait(reason) => {
                candidate = None;
                reason
            }
        };
        let process = rule.process(live);
        let newest = command_ack_probe(probe_state, process);
        if Instant::now() >= deadline {
            return Ok(PipSettle {
                sample: newest.or_else(|| latest_probe(probe_state)),
                frame: live
                    .compositor
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .capture_latest(),
                reason: Some(reason),
                task_finished: false,
            });
        }
        let seq = newest.map_or(0, |sample| sample.seq);
        match asked {
            Some((tag, asked_seq, _)) if tag == process && seq != asked_seq => {
                asked = Some((process, seq, Instant::now()));
            }
            Some((tag, _, at)) if tag == process && at.elapsed() < Duration::from_millis(50) => {}
            _ => {
                ctx.request_probe_of(process, probe_state, false, false);
                asked = Some((process, seq, Instant::now()));
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Host-handled input on a pinned PiP window and its menu. Returns `None` when
/// the touch is outside the pinned window (with the menu closed) and must take
/// the normal input path. A handled touch consumes the gesture on the host:
/// no guest `InputEvent` is published, and the reply carries the picture and the
/// tree that [`settle_host_pip`] bound, or `settled: false` with the reason.
#[allow(clippy::too_many_arguments)]
fn handle_host_pip_gesture(
    live: &raydo_services::registry::LiveHandles,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    control: &ServiceControl,
    child: &mut std::process::Child,
    guest_stdin: &mut Option<GuestProbeChannel>,
    secondary: &mut SecondaryPool,
    window_cmds_sent: &mut u64,
    window_failed_seen: &mut u64,
    frames_dir: &Path,
    captures: &mut u64,
    last_capture: &mut Option<CaptureBaseline>,
    pending_spawns: &Arc<
        std::sync::Mutex<std::collections::VecDeque<raydo_services::ams::ProcessSpawnRequest>>,
    >,
    frame_wait: Duration,
    settle_timeout: Duration,
    cmd: &str,
    x: i32,
    y: i32,
    swipe: Option<((i32, i32), (i32, i32))>,
    mode: SettleMode,
) -> Option<serde_json::Value> {
    let pinned = {
        let guard = live.atms.lock().unwrap_or_else(|e| e.into_inner());
        guard.pip.pinned.clone()?
    };
    let started = Instant::now();
    let windows = {
        let wms = live.wms.lock().unwrap_or_else(|e| e.into_inner());
        let mut windows = wms.process_windows(pinned.process_tag);
        windows.retain(|window| {
            wms.wm
                .task_for_window(*window)
                .is_some_and(|task| task.task_id == pinned.task_id)
        });
        windows
    };
    let (baseline_hash, _, publish_ms, _) =
        action_baseline(live, probe_state, last_capture, mode);
    let mut walk_floor_ns = raydo_services::display_events::now_ns();
    let mut goal = PipGoal::Frame;
    let mut min_seq = 0;
    let gesture_kind;
    if cmd == "swipe" {
        let (from, to) = swipe?;
        let outcome = {
            let mut guard = live.atms.lock().unwrap_or_else(|e| e.into_inner());
            guard.host_pip_swipe(from, to)
        };
        match outcome {
            raydo_services::atms::PipSwipeOutcome::NotHandled => return None,
            raydo_services::atms::PipSwipeOutcome::DismissedMenu => {
                gesture_kind = "menu_dismissed";
            }
            raydo_services::atms::PipSwipeOutcome::Moved { changed, .. } => {
                gesture_kind = if changed { "drag" } else { "drag_snap" };
                if changed {
                    drain_pip_commands(live, guest_stdin, secondary);
                    walk_floor_ns = raydo_services::display_events::now_ns()
                        + PIP_MOVE_APPLY.as_nanos() as i64;
                }
            }
        }
    } else if cmd == "tap" {
        let outcome = {
            let mut guard = live.atms.lock().unwrap_or_else(|e| e.into_inner());
            guard.host_pip_tap(x, y)
        };
        let control_op: Option<(&str, serde_json::Value)> = match outcome {
            raydo_services::atms::PipMenuTap::NotHandled => return None,
            raydo_services::atms::PipMenuTap::Toggled { open: true } => {
                gesture_kind = "menu_open";
                None
            }
            raydo_services::atms::PipMenuTap::Toggled { open: false } => {
                gesture_kind = "menu_closed";
                None
            }
            raydo_services::atms::PipMenuTap::Dismissed => {
                gesture_kind = "menu_dismissed";
                None
            }
            raydo_services::atms::PipMenuTap::Action {
                enabled: false, ..
            } => {
                gesture_kind = "action_disabled";
                None
            }
            raydo_services::atms::PipMenuTap::Action { index, enabled: true } => {
                gesture_kind = "action";
                goal = PipGoal::Reaction;
                Some(("pip_action", serde_json::json!({"index": index})))
            }
            raydo_services::atms::PipMenuTap::Close => {
                gesture_kind = "close";
                goal = PipGoal::Removed;
                Some(("close_pip", serde_json::Value::Null))
            }
            raydo_services::atms::PipMenuTap::Expand => {
                gesture_kind = "expand";
                goal = PipGoal::Draw;
                Some(("expand_pip", serde_json::Value::Null))
            }
        };
        if let Some((ctl_op, args)) = control_op {
            match submit_host_pip_control(
                control,
                ctl_op,
                args,
                probe_state,
                child,
                guest_stdin,
                window_cmds_sent,
                window_failed_seen,
                frame_wait,
                cmd,
            ) {
                Ok(sample) => min_seq = sample.map_or(0, |sample| sample.seq),
                Err(reply) => return Some(reply),
            }
        }
    } else {
        return None;
    }
    let mut ctx = SettleContext {
        guest_stdin,
        secondary,
        pending_spawns: Some(pending_spawns),
    };
    let rule = PipRule {
        pinned: pinned.process_tag,
        windows,
        goal,
        mode,
        walk_floor_ns,
        publish_ms,
        min_seq,
        removed: false,
    };
    let deadline = Instant::now() + settle_timeout;
    let settle = match settle_host_pip(live, probe_state, child, &mut ctx, rule, deadline) {
        Ok(settle) => settle,
        Err(status) => {
            return Some(guest_exit_reply(
                cmd,
                format!("the guest ended after the PiP gesture ({status})"),
                probe_state,
                Some(status),
                serde_json::json!({}),
            ));
        }
    };
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let capture = match write_capture(settle.frame, frames_dir, captures) {
        Ok(capture) => capture,
        Err(error) => {
            let code = if is_disk_full(&error) {
                "HOST_DISK_FULL"
            } else {
                "INTERNAL"
            };
            let mut reply = host_pip_error_reply(
                cmd,
                code,
                format!("cannot write the C1 capture: {error}"),
            );
            if is_disk_full(&error) {
                if let Some(map) = reply.as_object_mut() {
                    map.insert("retryable".into(), serde_json::json!(true));
                }
            }
            return Some(reply);
        }
    };
    let window_removed = gesture_kind == "close"
        && settle.reason.as_deref() != Some("window-not-removed");
    let pixels_changed = capture
        .as_ref()
        .and_then(|capture| baseline_hash.map(|before| before != capture.baseline.1));
    let mut reply = match &capture {
        Some(capture) => {
            *last_capture = Some(capture.baseline);
            capture.fields()
        }
        // ROT8: closing the pinned window finishes its task and removes the
        // last visible layer, so C1 holds no buffer to bind. The host removal
        // is the evidence; advance the logical frame id without inventing one.
        None if settle.task_finished => {
            *captures += 1;
            serde_json::json!({
                "frame_seq": *captures,
                "pixels": false,
                "capture_source": CAPTURE_SOURCE,
                "frame_identity": "no frame: the app's task finished and no window layer remains",
                "window_gone": true,
                "task_finished": true,
            })
        }
        None => serde_json::json!({
            "frame_seq": *captures,
            "capture_source": CAPTURE_SOURCE,
            "frame_identity": "no C1 buffer has been stored yet",
        }),
    };
    let map = reply.as_object_mut().expect("host-pip reply is an object");
    map.insert("ok".into(), serde_json::json!(true));
    map.insert("cmd".into(), serde_json::json!(cmd));
    if let Some(sample) = &settle.sample {
        map.insert("tree".into(), sample.tree.clone());
        map.insert("probe_seq".into(), serde_json::json!(sample.seq));
        map.insert("probe_at_ms".into(), serde_json::json!(sample.at_ms));
    }
    let state_changed = if window_removed {
        true
    } else {
        pixels_changed.map_or(false, |changed| changed)
    };
    let mut gesture = serde_json::json!({
        "x": x,
        "y": y,
        "handled_by": "pip",
        "kind": gesture_kind,
        "seqs": [],
        "acks": [],
        "window_removed": window_removed,
    });
    if let Some((from, to)) = swipe {
        gesture["from"] = serde_json::json!([from.0, from.1]);
        gesture["to"] = serde_json::json!([to.0, to.1]);
    }
    map.insert("gesture".into(), gesture);
    let settled = settle.reason.is_none();
    let bound = if settled { "host-pip" } else { "timeout" };
    let mut settle_json = serde_json::json!({
        "mode": mode.as_str(),
        "settled": settled,
        "ack_ms": elapsed_ms,
        "first_change_ms": pixels_changed.filter(|changed| *changed).map(|_| 0u64),
        "frame_ms": elapsed_ms,
        "state_changed": state_changed,
        "pixels_changed": pixels_changed,
        "bound": bound,
        "handled_by": "pip",
        "meaning": "the host consumed this gesture on the pinned picture-in-picture window; no guest InputEvent was published",
    });
    if let Some(reason) = &settle.reason {
        settle_json["reason"] = serde_json::json!(reason);
        map.insert("settled".into(), serde_json::json!(false));
        map.insert("bound".into(), serde_json::json!("timeout"));
        map.insert(
            "warning".into(),
            serde_json::json!(format!(
                "the picture-in-picture gesture `{gesture_kind}` did not settle within {} ms \
                 (reason: {reason}); the tree and frame are the latest observed state, and this \
                 is not assertion evidence",
                settle_timeout.as_millis(),
            )),
        );
        if let Some(sample) = &settle.sample {
            insert_settle_diagnostics(&mut settle_json, sample);
        }
    }
    map.insert("settle".into(), settle_json);
    attach_pip_snapshot(live, &mut reply);
    Some(reply)
}

fn is_paired_enter_split(svc_id: &str, request: &serde_json::Value, reply: &serde_json::Value) -> bool {
    svc_id == raydo_services::modules::multiwindow::MODULE_ID
        && request.get("op").and_then(|v| v.as_str()) == Some("ctl")
        && request.get("ctl_op").and_then(|v| v.as_str()) == Some("enter_split")
        && reply
            .get("value")
            .and_then(|v| v.get("mode"))
            .and_then(|v| v.as_str())
            == Some("two_activity")
}

fn refresh_paired_resumed(
    reply: &mut serde_json::Value,
    control: &ServiceControl,
    child: &mut std::process::Child,
    frame_wait: Duration,
) {
    let deadline = Instant::now() + frame_wait.min(Duration::from_secs(5));
    let mut split = None;
    loop {
        let status = control
            .submit(
                serde_json::json!({
                    "op": "ctl",
                    "id": raydo_services::modules::multiwindow::MODULE_ID,
                    "ctl_op": "status",
                }),
                Duration::from_secs(10),
            )
            .and_then(|answer| answer.reply.get("value")?.get("split").cloned())
            .filter(|value| value.is_object());
        let settled = status.as_ref().is_some_and(|value| {
            value["top"]["resumed"] == serde_json::json!(true)
                && value["bottom"]["resumed"] == serde_json::json!(true)
        });
        if status.is_some() {
            split = status;
        }
        if settled || Instant::now() >= deadline || child.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let Some(split) = split else {
        return;
    };
    let Some(value) = reply.get_mut("value") else {
        return;
    };
    for pane in ["top", "bottom"] {
        if let Some(resumed) = split.get(pane).and_then(|p| p.get("resumed")).cloned() {
            if let Some(target) = value.get_mut(pane).and_then(|p| p.as_object_mut()) {
                target.insert("resumed".into(), resumed);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rollback_paired_enter_split(
    control: &ServiceControl,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    child: &mut std::process::Child,
    guest_stdin: &mut Option<GuestProbeChannel>,
    window_cmds_sent: &mut u64,
    window_failed_seen: &mut u64,
    frame_wait: Duration,
) -> bool {
    let Some(answer) = control.submit(
        serde_json::json!({"op": "multiwindow_rollback"}),
        Duration::from_secs(10),
    ) else {
        return false;
    };
    if answer.reply.get("restore_queued").and_then(|v| v.as_bool()) != Some(true) {
        return answer.reply.get("rolled_back").and_then(|v| v.as_bool()) == Some(true);
    }
    if child.try_wait().ok().flatten().is_some() {
        return false;
    }
    let Some(writer) = guest_stdin.as_mut() else {
        return false;
    };
    let deadline = Instant::now() + frame_wait.min(Duration::from_secs(5));
    let mut written = 0u64;
    for command in answer.guest_commands.iter().filter(|c| c.process() == 0) {
        let line = format!("{}\n", command.control_line());
        if writer.write_line_until(line.as_bytes(), deadline).is_err() {
            trace_host(probe_state, &format!("split rollback: failed writing `{}`", command.control_line()));
            return false;
        }
        *window_cmds_sent += 1;
        written += 1;
    }
    if written == 0 {
        trace_host(probe_state, "split rollback: no restore command reached the guest");
        return false;
    }
    let mut applied = false;
    while Instant::now() < deadline {
        if let Some(sample) = command_ack_probe(probe_state, 0) {
            match window_ack(&sample, *window_cmds_sent, *window_failed_seen) {
                WindowAck::Pending => {}
                ack => {
                    *window_failed_seen = sample
                        .window_cmd
                        .map(|c| c.failed)
                        .unwrap_or(*window_failed_seen);
                    applied = matches!(ack, WindowAck::Applied);
                    break;
                }
            }
        }
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if !applied {
        trace_host(probe_state, "split rollback: the guest did not acknowledge the restore");
        return false;
    }
    control
        .submit(
            serde_json::json!({"op": "multiwindow_rollback_commit"}),
            Duration::from_secs(10),
        )
        .is_some_and(|commit| {
            commit.reply.get("rolled_back").and_then(|v| v.as_bool()) == Some(true)
        })
}

#[allow(clippy::too_many_arguments)]
fn abort_pending_time(control: &ServiceControl) {
    let _ = control.submit(
        serde_json::json!({"op": "time_abort"}),
        Duration::from_secs(10),
    );
}

#[allow(clippy::too_many_arguments)]
fn handle_time_guest_commands(
    mut reply: serde_json::Value,
    guest_commands: &[raydo_services::GuestCommand],
    control: &ServiceControl,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    child: &mut std::process::Child,
    guest_stdin: &mut Option<GuestProbeChannel>,
    time_cmds_sent: &mut u64,
    time_failed_seen: &mut u64,
    frame_wait: Duration,
) -> serde_json::Value {
    use std::io::Write;
    if guest_commands.iter().any(|command| !command.is_time()) {
        abort_pending_time(control);
        return serde_json::json!({
            "ok": false,
            "cmd": "services",
            "code": "UNSUPPORTED_ANDROID_API",
            "error": "a single control reply queued both time and window GuestCommands; time controls cannot be combined with window commands",
        });
    }
    for command in guest_commands {
        let process = command.process();
        if process != 0 {
            abort_pending_time(control);
            return serde_json::json!({
                "ok": false,
                "cmd": "services",
                "code": "UNSUPPORTED_ANDROID_API",
                "error": format!(
                    "guest command `{}` targets secondary process {process}; time controls are delivered only to the primary guest process",
                    command.control_line()
                ),
            });
        }
    }
    let Some(writer) = guest_stdin.as_mut() else {
        abort_pending_time(control);
        return serde_json::json!({
            "ok": false,
            "cmd": "services",
            "code": "NO_GUEST_CONTROL",
            "error": "the guest has no stdin control pipe for time GuestCommand",
        });
    };
    for command in guest_commands {
        if let Err(err) =
            writeln!(writer, "{}", command.control_line()).and_then(|()| writer.flush())
        {
            abort_pending_time(control);
            return serde_json::json!({
                "ok": false,
                "cmd": "services",
                "code": "GUEST_IO",
                "error": format!("failed writing time guest command: {err}"),
            });
        }
        *time_cmds_sent += 1;
    }
    let deadline = Instant::now() + frame_wait;
    let mut applied = false;
    let mut exited: Option<serde_json::Value> = None;
    let mut failed: Option<String> = None;
    while Instant::now() < deadline {
        if let Some(sample) = command_ack_probe(probe_state, 0) {
            match cmd_ack(sample.time_cmd.as_ref(), *time_cmds_sent, *time_failed_seen) {
                CmdAck::Pending => {}
                CmdAck::Applied => {
                    applied = true;
                    break;
                }
                CmdAck::Failed(error) => {
                    *time_failed_seen = sample
                        .time_cmd
                        .map(|c| c.failed)
                        .unwrap_or(*time_failed_seen);
                    failed = Some(error);
                    break;
                }
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            exited = Some(guest_exit_reply(
                "services",
                format!("the guest exited before it acknowledged the time control: {status}"),
                probe_state,
                Some(status),
                serde_json::json!({}),
            ));
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if let Some(exit_reply) = exited {
        abort_pending_time(control);
        return exit_reply;
    }
    if let Some(error) = failed {
        abort_pending_time(control);
        return serde_json::json!({
            "ok": false,
            "cmd": "services",
            "code": "GUEST_TIME_FAILED",
            "error": format!("the guest failed to apply the time control: {error}"),
        });
    }
    if !applied {
        abort_pending_time(control);
        return serde_json::json!({
            "ok": false,
            "cmd": "services",
            "code": "NO_FRESH_TREE",
            "error": "the guest published no probe sample acknowledging the time control",
        });
    }
    match control.submit(
        serde_json::json!({"op": "time_commit"}),
        Duration::from_secs(10),
    ) {
        Some(ServiceControlReply {
            reply: commit, ..
        }) => {
            if commit.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                if let Some(obj) = reply.as_object_mut() {
                    if let Some(value) = commit.get("value") {
                        obj.insert("value".into(), value.clone());
                    }
                    if let Some(attached) = commit.get("attached") {
                        obj.insert("attached".into(), attached.clone());
                    }
                    if let Some(modules) = commit.get("modules") {
                        obj.insert("modules".into(), modules.clone());
                    }
                }
                reply
            } else {
                abort_pending_time(control);
                commit
            }
        }
        None => {
            abort_pending_time(control);
            serde_json::json!({
                "ok": false,
                "cmd": "services",
                "code": "SERVICE_CONTROL_TIMEOUT",
                "error": "the peer thread did not answer time_commit within 10 s",
            })
        }
    }
}

fn dalvik_pid_under(root: i32) -> Option<u32> {
    let mut children: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse::<u32>().ok());
        if let Some(parent) = parent {
            children.entry(parent).or_default().push(pid);
        }
    }
    let mut queue = std::collections::VecDeque::from([root as u32]);
    while let Some(pid) = queue.pop_front() {
        // Match the executable: the guest writes the app's process name over
        // its command line.
        let is_guest = std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|exe| {
            exe.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
                matches!(name, "dalvikvm64" | "dalvikvm" | "app_process64" | "app_process")
            })
        });
        if is_guest {
            return Some(pid);
        }
        queue.extend(children.remove(&pid).unwrap_or_default());
    }
    None
}

fn interactive_serve(
    density_dpi: u32,
    boot_image: &crate::boot_image::BootImageReport,
    child: &mut std::process::Child,
    guest_pid: i32,
    cgroup: &mut crate::cgroup::RunCgroup,
    live: &raydo_services::registry::LiveHandles,
    probe_state: &Arc<std::sync::Mutex<ProbeState>>,
    permission_store: Option<Arc<Mutex<raydo_services::permissions::PermissionStore>>>,
    ctx: mpsc::Sender<ServeEvent>,
    crx: mpsc::Receiver<ServeEvent>,
    probe_fifo: Option<std::fs::File>,
    started: Instant,
    startup_budget: Duration,
    frames_dir: &Path,
    staging: &Path,
    out: &Path,
    package: &str,
    activity: Option<&str>,
    dog: Option<&MemoryWatchdog>,
    logd: &Logd,
    // VIEW1a/VIEW1c: the **host-only** live-view directory (0700, never
    // bind-mounted into the guest, unlike the session's `/dev/socket`
    // directory); the live-view stream socket `view.sock` is bound there.
    sockets: &Path,
    // ADR-0029 item 4: the attached modules at launch (ready line), and the
    // channel to the peer thread for live attach/detach.
    modules: &[serde_json::Value],
    has_home: bool,
    theme: &'static str,
    webview_attached: bool,
    control: &ServiceControl,
    // MPROC4 step 3b: the session's secondary processes, and the spawn requests
    // the peer thread hands over.
    secondary: &mut SecondaryPool,
    spawn_rx: mpsc::Receiver<raydo_services::ams::ProcessSpawnRequest>,
    // U3: current display rotation shared with late-spawned guests, and the
    // peer's wake channel for app-originated orientation requests.
    shared_rotation: Arc<AtomicU8>,
    orientation_rx: mpsc::Receiver<()>,
    // MPROC5c: how long a lazily spawned process may hold nothing before it is
    // killed (stock cached-process policy); `0` disables the kill.
    idle_kill: Duration,
    run_abi: &str,
    translated: bool,
    app_data: &Path,
    apks: Vec<PathBuf>,
    splits: Vec<PathBuf>,
    token: String,
    animations: &'static str,
    instrumentation: Option<raydo_services::instrumentation::Instrumentation>,
    shell_serve: bool,
    reloader: &mut crate::hot_reload::Reloader,
) -> std::io::Result<SessionEnd> {
    let mut evidence: Vec<serde_json::Value> = Vec::new();
    let mut captures = 0u64;
    let mut timed_out = false;
    let mut current_theme: &'static str = theme;
    // P3b: the guest's stdin is the probe-request channel (`PROBE`), so a fast
    // tree can wake the probe thread instead of waiting for its 50 ms tick.
    // Interactive sessions are spawned with a piped stdin; non-interactive ones
    // have none and the request is a no-op.
    // ZPROD3b: a zygote session's probe channel is its own FIFO (the stub's
    // stdin is a dead end); every other session keeps the guest's own pipe.
    let mut guest_stdin = match probe_fifo {
        Some(fifo) => Some(GuestProbeChannel::fifo(fifo)),
        None => child.stdin.take().map(GuestProbeChannel::pipe),
    };
    // CR1FIX #20: WINDOW commands written to the guest so far, and the guest's
    // failed-command count already reported to the host.
    let mut window_cmds_sent: u64 = 0;
    let mut window_failed_seen: u64 = 0;
    let mut time_cmds_sent: u64 = 0;
    let mut time_failed_seen: u64 = 0;
    let mut locale_cmds_sent: u64 = 0;
    let mut density_cmds_sent: u64 = 0;
    let mut reload_cmds_sent: u64 = 0;
    let mut theme_cmds_sent: u64 = 0;
    let mut current_font_scale = system_font_scale(live);
    let mut pending_split_focus: Option<(String, String)> = None;
    let startup_deadline = started + startup_budget;
    // P9: the drain thread signals this on every parsed probe sample, so the
    // loop below is woken by the guest instead of polling on a fixed 10 ms
    // sleep. `wake_seen` is the tick this loop has already consumed.
    let wake = Arc::clone(&probe_state.lock().unwrap_or_else(|e| e.into_inner()).wake);
    let mut wake_seen = 0u64;
    // S3PERF: the marker may report a skipped first traversal. That is evidence
    // (the normal F -> F+1 path), not a gate; the budget only bounds the case
    // where no frame ever follows it.
    let mut skipped_frame = SkippedTraversalFrameBudget::new(SKIPPED_TRAVERSAL_NO_FRAME_BUDGET);
    let mut marker_text: Option<String> = None;
    let frame_wait = Duration::from_secs(env_u64("RAYDOLAUNCH_FRAME_WAIT_SECS", 15));
    // U3: app-originated orientation requests are drained during startup and
    // live use, independent of CLI input.
    let mut deferred_orientations: std::collections::BTreeMap<u32, DeferredOrientation> =
        std::collections::BTreeMap::new();
    // Startup: the real Activity is resumed, the guest probe has produced a
    // sample, and C1 has stored at least one buffer. Ready means all three.
    if !shell_serve {
    loop {
        if let Some(status) = child.try_wait()? {
            let reply = guest_exit_reply(
                "ready",
                format!("the guest ended before its first live frame (status {status})"),
                probe_state,
                Some(status),
                serde_json::json!({"capture_source": CAPTURE_SOURCE}),
            );
            protocol_write(&reply);
            evidence.push(reply);
            write_session_evidence(out, &evidence);
            return Ok(SessionEnd {
                status: Some(status),
                clean: false,
                timed_out: false,
            });
        }
        if let Some(d) = dog {
            if d.trip().is_some() {
                kill_guest(child, cgroup);
                let reply = serde_json::json!({
                    "ok": false, "cmd": "ready", "code": HOST_MEMORY_LIMIT,
                    "error": "the launcher memory watchdog tripped before the first live frame",
                });
                protocol_write(&reply);
                evidence.push(reply);
                write_session_evidence(out, &evidence);
                return Ok(SessionEnd {
                    status: None,
                    clean: false,
                    timed_out: false,
                });
            }
        }
        cgroup.sample();
        drain_orientation_requests(
            live,
            probe_state,
            shared_rotation.as_ref(),
            &mut guest_stdin,
            child,
            secondary,
            &mut deferred_orientations,
            &mut evidence,
            frame_wait,
        );
        drain_app_night_mode(live, &mut guest_stdin, &mut current_theme, &mut theme_cmds_sent);
        drain_app_locales(
            live,
            package,
            &mut guest_stdin,
            secondary,
            &mut locale_cmds_sent,
        );
        drain_app_font_scale(
            live,
            &mut guest_stdin,
            secondary,
            &mut current_font_scale,
        );
        let _ = drain_pip_commands(live, &mut guest_stdin, secondary);
        while let Ok(request) = spawn_rx.try_recv() {
            secondary.spawn(&request, probe_state, Arc::clone(&live.compositor));
        }
        let marker_path = staging.join("activity-resumed.marker");
        let marker = marker_path.is_file();
        // Read the marker once it carries the evidence field (a partial read is
        // retried next tick; the field is written last, in one file write).
        if marker && marker_text.is_none() {
            if let Ok(text) = fs::read_to_string(&marker_path) {
                if marker_field(&text, "draw_skip").is_some() {
                    marker_text = Some(text);
                }
            }
        }
        let probe = latest_probe(probe_state);
        let generation = latest_generation(live);
        if marker && probe.is_some() && generation > 0 {
            // U3: never publish ready while a startup orientation request is
            // still unread; a request published after the drain above runs now.
            if orientation_queue_pending(live) || pip_queue_pending(live) {
                continue;
            }
            break;
        }
        // S3a/S3PERF: the guest reported a skipped first traversal and no live
        // frame has arrived. A visibility skip gets the short budget and fails
        // fast with the guest's own reason; an app-postponed pre-draw (splash
        // screen, async startup) waits for the normal startup deadline instead.
        let skip = marker_text
            .as_deref()
            .and_then(|text| resumed_marker_draw_skip(text));
        if marker && skipped_frame.expired(Instant::now(), skip.as_deref(), generation) {
            let reason = skip.as_deref().unwrap_or("none");
            let first = marker_text
                .as_deref()
                .and_then(|text| marker_field(text, "first_traversal"))
                .unwrap_or("unknown");
            let c1 = c1_state_summary(live);
            kill_guest(child, cgroup);
            // A distinct reason string, not `none`: this is a skipped draw that
            // never produced a frame, so the caller can tell it from a generic
            // no-frame timeout and from a clean main-parity launch.
            let _ = fs::write(
                staging.join("activity-not-resumed.marker"),
                format!(
                    "package={package}\nreason=POST_RESUME_NOT_READY\ndraw_skip={reason}\n\
                     first_traversal={first}\ntimeout_ms={}\n",
                    SKIPPED_TRAVERSAL_NO_FRAME_BUDGET.as_millis()
                ),
            );
            let reply = skipped_traversal_no_frame_reply(reason, first, generation, &c1);
            protocol_write(&reply);
            evidence.push(reply);
            write_session_evidence(out, &evidence);
            return Ok(SessionEnd {
                status: None,
                clean: false,
                timed_out: false,
            });
        }
        if Instant::now() >= startup_deadline {
            // S3a evidence: the old line named only `c1_generation=0`. A
            // timeout now carries the C1 layer/transaction state and the
            // newest probe age, so the next occurrence says which side never
            // produced a frame. A visibility skip fails earlier with
            // `POST_RESUME_NOT_READY` and `draw_skip=`
            // (SKIPPED_TRAVERSAL_NO_FRAME_BUDGET); an app-postponed pre-draw
            // reaches this deadline with its skip in the marker.
            let c1 = c1_state_summary(live);
            let probe_facts = match probe.as_ref() {
                Some(p) => format!(
                    "probe_seq={} probe_age_ms={} probe_gen={} probe_draw_seq={}",
                    p.seq,
                    host_ms().saturating_sub(p.at_ms),
                    p.generation,
                    p.draw_seq
                ),
                None => "probe_seq=none".to_string(),
            };
            kill_guest(child, cgroup);
            let reply = serde_json::json!({
                "ok": false, "cmd": "ready", "code": "NO_LIVE_FRAME",
                "error": format!(
                    "no live frame within {}s: activity_resumed={marker} probe={} c1_generation={generation} {probe_facts} {c1}",
                    startup_budget.as_secs(),
                    probe.is_some()
                ),
                "capture_source": CAPTURE_SOURCE,
            });
            protocol_write(&reply);
            evidence.push(reply);
            write_session_evidence(out, &evidence);
            return Ok(SessionEnd {
                status: None,
                clean: false,
                timed_out: false,
            });
        }
        // Woken by the guest's next probe sample; the 10 ms timeout is the
        // fallback for `activity-resumed.marker`, which is a file the guest
        // writes (no host event), so this loop never blocks past one old poll
        // quantum.
        wake.wait(&mut wake_seen, Duration::from_millis(10));
    }
    }
    if !shell_serve {
    let probe = latest_probe(probe_state).expect("startup required a probe sample");
    let (width, height) = {
        let state = live.compositor.lock().unwrap_or_else(|e| e.into_inner());
        state
            .newest_frame_layer()
            .map(|(_, buffer)| (buffer.width, buffer.height))
            .unwrap_or((1080, 2400))
    };
    // VIEW1a: bind the per-session live-view stream socket (protocol v1) and
    // start the frame tap. A viewer is optional: a bind failure is a log line,
    // never a failed session, and `stream_socket` is then absent from the ready
    // line. With no subscriber the tap does one atomic load per probe wake and
    // nothing else — no capture, no copy, no encode.
    let attach_epoch_slot = Arc::new(std::sync::OnceLock::new());
    let mut view_config = crate::live_view::LiveViewConfig::from_env();
    view_config.has_home = Some(has_home);
    let view = match crate::live_view::LiveView::bind(
        &sockets.join("view.sock"),
        view_config,
        (width, height),
        std::process::id(),
        live_view_source(Arc::clone(&live.compositor), Arc::clone(&attach_epoch_slot)),
        Arc::new(ProbeTapWake {
            wake: Arc::clone(&wake),
            seen: std::sync::Mutex::new(0),
        }),
    ) {
        Ok(view) => {
            let _ = attach_epoch_slot.set(view.attach_epoch());
            let _ = LIVE_VIEW.set(Arc::clone(&view));
            Some(view)
        }
        Err(error) => {
            eprintln!("raydo-art: live view: cannot bind the stream socket: {error}");
            None
        }
    };
    let stream_socket = match &view {
        Some(view) => serde_json::json!(view.socket_path().display().to_string()),
        None => serde_json::Value::Null,
    };
    let ready = serde_json::json!({
        "ok": true,
        "cmd": "ready",
        "modules": modules,
        "has_home": has_home,
        "package": package,
        "abi": run_abi,
        "translated": translated,
        "activity": activity.unwrap_or(""),
        // VIEW1a: the live-view stream socket (`docs/LIVE_VIEW.md`), null when
        // it could not be bound.
        "stream_socket": stream_socket,
        "width": width,
        "height": height,
        // The density the guest actually booted at (`--density`, or the
        // reference default) — not a constant, or a phone-matched run reports
        // the emulator's 420 while running at 400.
        "density": density_dpi,
        "theme": current_theme,
        "capture_source": CAPTURE_SOURCE,
        "buffer_generation": latest_generation(live),
        "probe_seq": probe.seq,
        // H13b: the boot-image mode and cache outcome of *this* session, so a
        // serve's launch reply can report a warm cache without a second probe.
        "boot_image": boot_image,
        // SERVELEAK: the guest runs in its **own** process group (`process_group(0)`
        // at spawn above, so the pgid is the guest's pid). The session owner must
        // know it, or its teardown proof only ever covers this launcher and a
        // `raydo_destroy` can report a clean tree while bwrap/dalvikvm64 still run.
        "guest_process_group": guest_pid,
        "label": "live ART session: real counter.apk Activity, in-guest view tree probe, Raydo C1 buffer captures",
    });
    protocol_write(&ready);
    evidence.push(ready);
    }

    // stdin -> channel, so the loop is event-driven (H4: no 100 ms idle poll).
    // The sender/receiver were created before the peer thread so permission
    // revocations can wake this loop.
    {
        let orientation_ctx = ctx.clone();
        std::thread::spawn(move || {
            while orientation_rx.recv().is_ok() {
                if orientation_ctx.send(ServeEvent::OrientationWake).is_err() {
                    return;
                }
            }
        });
    }
    if !shell_serve {
    let stdin_ctx = ctx.clone();
    std::thread::spawn(move || {
        use std::io::BufRead;
        let stdin = std::io::stdin();
        let mut lock = stdin.lock();
        let mut line = String::new();
        loop {
            line.clear();
            match lock.read_line(&mut line) {
                Ok(0) => {
                    let _ = stdin_ctx.send(ServeEvent::Line(None));
                    return;
                }
                Ok(_) => {
                    if stdin_ctx
                        .send(ServeEvent::Line(Some(line.clone())))
                        .is_err()
                    {
                        return;
                    }
                }
                Err(_) => {
                    let _ = stdin_ctx.send(ServeEvent::Line(None));
                    return;
                }
            }
        }
    });
    }
    // MPROC4 step 3b: spawn requests arrive on their own channel; forwarding
    // them into the session's event channel keeps one event loop (no second
    // poll path, no ordering question between a spawn and the next command).
    let pending_spawns: Arc<
        std::sync::Mutex<std::collections::VecDeque<raydo_services::ams::ProcessSpawnRequest>>,
    > = Arc::default();
    {
        let spawn_ctx = ctx.clone();
        let spawn_queue = Arc::clone(&pending_spawns);
        let spawn_wake = settle_wake(probe_state);
        std::thread::spawn(move || {
            while let Ok(request) = spawn_rx.recv() {
                spawn_queue
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_back(request);
                spawn_wake.notify();
                if spawn_ctx.send(ServeEvent::SpawnWake).is_err() {
                    return;
                }
            }
        });
    }
    // H4: child exit is a blocking kernel event, not a 100 ms poll. `WNOWAIT`
    // leaves the child reapable, so the existing `child.try_wait()`/`wait()`
    // paths still own the status and no error is retried twice.
    let exit_ctx = ctx.clone();
    let exit_pid = child.id() as libc::id_t;
    std::thread::spawn(move || {
        loop {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    exit_pid,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT,
                )
            };
            if rc == 0 {
                break;
            }
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                break;
            }
        }
        let _ = exit_ctx.send(ServeEvent::ChildExited);
    });

    let session_deadline =
        Instant::now() + Duration::from_secs(env_u64("RAYDOLAUNCH_SESSION_SECS", 900));
    let ack_wait = Duration::from_millis(env_u64("RAYDO_INPUT_ACK_MS", 2500));
    let clean: bool;
    let mut last_capture: Option<CaptureBaseline> = None;
    let mut panel_touch = PanelTouchState::default();
    loop {
        CURRENT_REQUEST_ID.store(0, std::sync::atomic::Ordering::Release);
        if shell_serve {
            if instrumentation.as_ref().is_some_and(|run| run.finished()) {
                kill_guest(child, cgroup);
                clean = true;
                break;
            }
            if Instant::now() >= started + startup_budget {
                kill_guest(child, cgroup);
                timed_out = true;
                clean = false;
                break;
            }
        }
        let deadline_left = session_deadline.saturating_duration_since(Instant::now());
        // A secondary guest that ended by itself is evidence, not a running
        // process: reap it before the next event is served.
        for record in secondary.reap(probe_state) {
            evidence.push(record);
        }
        if drain_permission_kills(
            permission_store.as_ref(),
            secondary,
            child,
            cgroup,
            &live.atms,
            &mut evidence,
        ) {
            continue;
        }
        drain_orientation_requests(
            live,
            probe_state,
            shared_rotation.as_ref(),
            &mut guest_stdin,
            child,
            secondary,
            &mut deferred_orientations,
            &mut evidence,
            frame_wait,
        );
        drain_app_night_mode(live, &mut guest_stdin, &mut current_theme, &mut theme_cmds_sent);
        drain_app_locales(
            live,
            package,
            &mut guest_stdin,
            secondary,
            &mut locale_cmds_sent,
        );
        drain_app_font_scale(
            live,
            &mut guest_stdin,
            secondary,
            &mut current_font_scale,
        );
        let _ = drain_pip_commands(live, &mut guest_stdin, secondary);
        // MPROC5c: the idle kill runs before every wait, and the wait itself is
        // bounded by the next idle deadline, so an idle process is killed on
        // time without a polling timer.
        let mut idle_killed = false;
        for record in secondary.idle_kill(idle_kill, &live.atms, &live.wms) {
            evidence.push(record);
            idle_killed = true;
        }
        if idle_killed && orientation_queue_pending(live) {
            drain_orientation_requests(
                live,
                probe_state,
                shared_rotation.as_ref(),
                &mut guest_stdin,
                child,
                secondary,
                &mut deferred_orientations,
                &mut evidence,
                frame_wait,
            );
        }
        let mut wait = deadline_left;
        if !idle_kill.is_zero() {
            let next_idle = live
                .atms
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .next_idle_deadline(idle_kill);
            if let Some(deadline) = next_idle {
                wait = wait.min(deadline.saturating_duration_since(Instant::now()));
            }
        }
        if let Some(deadline) = deferred_orientations
            .values()
            .map(|item| item.deadline)
            .min()
        {
            wait = wait.min(deadline.saturating_duration_since(Instant::now()));
        }
        if shell_serve {
            let run_left = (started + startup_budget).saturating_duration_since(Instant::now());
            wait = wait.min(run_left.min(Duration::from_millis(10)));
        }
        let line = match crx.recv_timeout(wait) {
            Ok(ServeEvent::SpawnWake) => {
                drain_pending_spawns(
                    Some((&pending_spawns, secondary)),
                    probe_state,
                    &live.compositor,
                );
                continue;
            }
            Ok(ServeEvent::KillWake) => continue,
            Ok(ServeEvent::OrientationWake) => continue,
            Ok(ServeEvent::LocaleWake) => continue,
            Ok(ServeEvent::Line(line)) => line,
            Ok(ServeEvent::ChildExited) => {
                if let Some(d) = dog {
                    if d.trip().is_some() {
                        kill_guest(child, cgroup);
                        let reply = serde_json::json!({
                            "ok": false, "cmd": "session", "code": HOST_MEMORY_LIMIT,
                            "error": "the launcher memory watchdog tripped",
                        });
                        protocol_write(&reply);
                        evidence.push(reply);
                        write_session_evidence(out, &evidence);
                        return Ok(SessionEnd {
                            status: None,
                            clean: false,
                            timed_out: false,
                        });
                    }
                }
                let status = child.try_wait()?;
                let reply = guest_exit_reply(
                    "session",
                    match &status {
                        Some(status) => format!("the guest ended while the session was idle (status {status})"),
                        None => "the guest ended while the session was idle".to_string(),
                    },
                    probe_state,
                    status,
                    serde_json::json!({}),
                );
                protocol_write(&reply);
                evidence.push(reply);
                write_session_evidence(out, &evidence);
                return Ok(SessionEnd {
                    status,
                    clean: false,
                    timed_out: false,
                });
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => None,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if shell_serve {
                    continue;
                }
                // An idle-kill wake is not the session cap: sweep (the next
                // iteration does that) and keep serving.
                if Instant::now() < session_deadline {
                    continue;
                }
                // The only periodic bound left is the 900 s session cap.
                kill_guest(child, cgroup);
                timed_out = true;
                let reply = serde_json::json!({
                    "ok": false, "cmd": "session", "code": "TIMEOUT",
                    "error": "the live session exceeded RAYDOLAUNCH_SESSION_SECS",
                });
                protocol_write(&reply);
                evidence.push(reply);
                write_session_evidence(out, &evidence);
                return Ok(SessionEnd {
                    status: None,
                    clean: false,
                    timed_out: true,
                });
            }
        };
        let Some(line) = line else {
            // stdin EOF: the caller went away; stop the guest like `close`.
            clean = true;
            break;
        };
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        let request: serde_json::Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(error) => {
                let reply = serde_json::json!({
                    "ok": false, "cmd": "unknown", "code": "BAD_REQUEST",
                    "error": format!("command line is not JSON: {error}"),
                });
                protocol_write(&reply);
                evidence.push(reply);
                continue;
            }
        };
        let req_id = request
            .get("req_id")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        CURRENT_REQUEST_ID.store(req_id, std::sync::atomic::Ordering::Release);
        let cmd = request.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
        // VIEW1a: the event feed reports the *request*'s coordinates/key/text
        // (a reply need not echo them); no-op with no viewer attached.
        if let Some(view) = LIVE_VIEW.get() {
            view.observe_request(&request);
        }
        match cmd {
            "session_guest" => {
                let (frame_width, frame_height, rotation, density) = {
                    let wms = live.wms.lock().unwrap_or_else(|e| e.into_inner());
                    let display = wms.display();
                    (
                        display.frame.width(),
                        display.frame.height(),
                        display.rotation % 4,
                        display.density_dpi,
                    )
                };
                let width = u32::try_from(frame_width).unwrap_or(0);
                let height = u32::try_from(frame_height).unwrap_or(0);
                let natural = if rotation % 2 == 1 {
                    (height, width)
                } else {
                    (width, height)
                };
                let apk_list: Vec<serde_json::Value> = apks
                    .iter()
                    .map(|path| serde_json::json!(path.display().to_string()))
                    .collect();
                let split_list: Vec<serde_json::Value> = splits
                    .iter()
                    .map(|path| serde_json::json!(path.display().to_string()))
                    .collect();
                let reply = serde_json::json!({
                    "ok": true,
                    "cmd": "session_guest",
                    "package": package,
                    "apks": apk_list,
                    "splits": split_list,
                    "natural": [natural.0, natural.1],
                    "display": [width, height],
                    "rotation": rotation,
                    "density": density,
                    "animations": animations,
                    "token": token,
                    "app_data": app_data.display().to_string(),
                });
                protocol_write(&reply);
            }
            "session_app_pid" => {
                let requested = request.get("package").and_then(|v| v.as_str()).unwrap_or("");
                let roots: Vec<i32> = if requested == package {
                    vec![guest_pid]
                } else {
                    secondary
                        .guests
                        .values()
                        .filter(|guest| guest.spec.package == requested)
                        .map(|guest| guest.pid)
                        .collect()
                };
                let pid = roots.into_iter().find_map(dalvik_pid_under);
                let reply = serde_json::json!({
                    "ok": true,
                    "cmd": "session_app_pid",
                    "pid": pid,
                });
                protocol_write(&reply);
            }
            "tree" => {
                // P3: absolute phase marks across processes (epoch microseconds).
                let p3_t_enter = p3_now_us();
                let mode = match SettleMode::from_request(&request) {
                    Ok(mode) => mode,
                    Err(error) => {
                        let reply = serde_json::json!({
                            "ok": false, "cmd": "tree", "code": "BAD_REQUEST",
                            "error": error,
                        });
                        protocol_write(&reply);
                        evidence.push(reply);
                        continue;
                    }
                };
                // A tree-only request (`pixels:false`) is the default shape for
                // `raydo_observe_tree`/`raydo_observe {tree}`: it returns the probe
                // tree plus cheap C1 frame identity, never a PNG. `pixels:true`
                // keeps the legacy capture reply for callers that need pixels.
                let want_pixels = request
                    .get("pixels")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true);
                // G3f1: a caller that already holds the window skeleton can
                // wait for the app's **next committed tree state** instead of
                // re-traversing on a timer. `baseline_tree` is the probe tree
                // the caller last bound; the strict settle rule is unchanged
                // except that a sample whose tree is still byte-identical to
                // the baseline is not a valid candidate. Same signal the
                // launch's own traversal uses (a settled sample bound to a
                // draw), so nothing new is claimed as evidence.
                let baseline_tree = request.get("baseline_tree").cloned();
                if mode == SettleMode::Fast && want_pixels {
                    let reply = serde_json::json!({
                        "ok": false, "cmd": "tree", "code": "BAD_REQUEST",
                        "error": "settle:fast is a tree-only mode; a fast frame may be mid-animation and cannot back a PNG capture",
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                    continue;
                }
                // SE2b: a caller may pin the sample floor (`min_probe_seq`), so
                // the guest can only answer with a probe sample *newer* than the
                // one the caller already consumed. The content-stable settle
                // requires strictly increasing samples across its window; a
                // request without the floor keeps the legacy behaviour.
                let min_probe_seq = request
                    .get("min_probe_seq")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                let await_frame = request
                    .get("await_frame")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let want_text_boxes = request
                    .get("text_boxes")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
                    && mode == SettleMode::Fast;
                let mut fast_read: Option<FrameRead> = None;
                let mut tree_timeout: Option<SettleTiming> = None;
                // G3f1: how a successful strict settle bound the reply (a fully
                // settled sample, or a draw commit after the caller's baseline).
                let mut tree_bind: Option<SettleTiming> = None;
                let tree_deadline = Instant::now()
                    + request_settle_timeout(
                        &request,
                        if mode == SettleMode::Fast {
                            Duration::from_millis(750)
                        } else {
                            Duration::from_millis(1500)
                        },
                    );
                let probe = if mode == SettleMode::Fast {
                    let deadline = tree_deadline;
                    let mut ctx = SettleContext {
                        guest_stdin: &mut guest_stdin,
                        secondary,
                        pending_spawns: Some(&pending_spawns),
                    };
                    match wait_for_fast_tree(
                        child,
                        cgroup,
                        live,
                        probe_state,
                        &mut ctx,
                        deadline,
                        min_probe_seq,
                        await_frame,
                        want_text_boxes,
                    ) {
                        FastTreeEnd::Ready(probe, read) => {
                            fast_read = read;
                            probe
                        }
                        FastTreeEnd::Timeout { probe_seq } => {
                            let reply = serde_json::json!({
                                "ok": false, "cmd": "tree", "code": "NO_FRESH_TREE",
                                "error": format!(
                                    "no guest probe sample newer than the floor {min_probe_seq} and the frame store that was current at request entry arrived within 750 ms (last probe_seq {probe_seq}); a fast tree never serves the pre-request sample"
                                ),
                                "min_probe_seq": min_probe_seq,
                                "settle": {
                                    "mode": "fast", "settled": false,
                                    "probe_seq": probe_seq, "tree_age_ms": null,
                                    "bound": "timeout",
                                },
                            });
                            protocol_write(&reply);
                            evidence.push(reply);
                            continue;
                        }
                        FastTreeEnd::Unsupported(marker) => {
                            let reply = serde_json::json!({
                                "ok": false, "cmd": "tree", "code": "UNSUPPORTED_ANDROID_API",
                                "error": "the app called an Android API the launcher does not implement",
                                "unsupported": marker,
                            });
                            protocol_write(&reply);
                            evidence.push(reply);
                            continue;
                        }
                        FastTreeEnd::GuestExited(status) => {
                            let reply = guest_exit_reply(
                                "tree",
                                format!("the guest ended while binding the tree (status {status})"),
                                probe_state,
                                Some(status),
                                serde_json::json!({}),
                            );
                            protocol_write(&reply);
                            evidence.push(reply);
                            write_session_evidence(out, &evidence);
                            return Ok(SessionEnd {
                                status: Some(status),
                                clean: false,
                                timed_out: false,
                            });
                        }
                    }
                } else {
                    // Strict (default): bind the tree and the pixels to the same
                    // settled state. P12b: `settle_timeout_ms` bounds the wait;
                    // a timeout still returns the latest tree (settled:false).
                    let mut ctx = SettleContext {
                        guest_stdin: &mut guest_stdin,
                        secondary,
                        pending_spawns: Some(&pending_spawns),
                    };
                    let settled = wait_for_settled_observation(
                        child,
                        cgroup,
                        live,
                        probe_state,
                        &mut ctx,
                        tree_deadline,
                        0,
                        0,
                        None,
                        SettleMode::Strict,
                        None,
                        0,
                        baseline_tree.as_ref(),
                        // A tree request publishes no input, so no gesture's
                        // acks can make it an unhandled-input settle (REL3H)
                        // and no delivered token can have been removed (REL3I3).
                        None,
                        None,
                        None,
                    );
                    match settled {
                        SettleEnd::Settled(settled) => {
                            tree_bind = Some(settled.timing);
                            settled.probe
                        }
                        SettleEnd::Timeout { timing, .. } => {
                            let mut timing = timing;
                            let latest = latest_probe_with_frame(live, probe_state);
                            if let Some((probe, None)) = &latest {
                                if timing.reason.as_deref()
                                    == Some(raydo_services::window_bind::WINDOW_FRAME_BEHIND)
                                {
                                    timing.reason = Some(
                                        probe
                                            .pending
                                            .first()
                                            .cloned()
                                            .unwrap_or_else(|| "deadline".to_string()),
                                    );
                                }
                            }
                            tree_timeout = Some(timing);
                            match latest.map(|(probe, _)| probe) {
                                Some(probe) => probe,
                                None => {
                                    let reply = serde_json::json!({
                                        "ok": false, "cmd": "tree", "code": "NO_TEXT",
                                        "error": "the in-guest tree probe has produced no sample",
                                    });
                                    protocol_write(&reply);
                                    evidence.push(reply);
                                    continue;
                                }
                            }
                        }
                        SettleEnd::Unsupported(_) => match latest_probe(probe_state) {
                            Some(probe) => probe,
                            None => {
                                let reply = serde_json::json!({
                                    "ok": false, "cmd": "tree", "code": "NO_TEXT",
                                    "error": "the in-guest tree probe has produced no sample",
                                });
                                protocol_write(&reply);
                                evidence.push(reply);
                                continue;
                            }
                        },
                        SettleEnd::GuestExited(status) => {
                            let reply = guest_exit_reply(
                                "tree",
                                format!("the guest ended while binding the tree (status {status})"),
                                probe_state,
                                Some(status),
                                serde_json::json!({}),
                            );
                            protocol_write(&reply);
                            evidence.push(reply);
                            write_session_evidence(out, &evidence);
                            return Ok(SessionEnd {
                                status: Some(status),
                                clean: false,
                                timed_out: false,
                            });
                        }
                    }
                };
                let p3_t_settled = p3_now_us();
                let tree_age_ms = host_ms().saturating_sub(probe.at_ms);
                let strict_event = mode == SettleMode::Strict;
                let (block, (bound_frame, bound_meta)) = match fast_read {
                    Some((block, meta)) => (block, (None, meta)),
                    None => read_bound(live, &probe, |state| {
                        if want_pixels {
                            (state.capture_latest(), None)
                        } else {
                            (None, state.latest_frame_metadata())
                        }
                    }),
                };
                if strict_event && tree_timeout.is_none() && Instant::now() >= tree_deadline {
                    tree_timeout = Some(SettleTiming {
                        mode: SettleMode::Strict,
                        first_change_ms: tree_bind.as_ref().and_then(|timing| timing.first_change_ms),
                        frame_ms: None,
                        state_changed: None,
                        bound: "timeout",
                        rule: Some("event"),
                        reason: Some("deadline".to_string()),
                        pixels_changed: None,
                        task_finished: false,
                        window_reshown: None,
                    });
                }
                // G3f1: a draw-commit bind is a fresh frame, not a settled one.
                let draw_commit = tree_timeout.is_none()
                    && tree_bind
                        .as_ref()
                        .map(|timing| timing.bound == "change-draw")
                        .unwrap_or(false);
                // ROT8: the tree request bound on the guest's window-gone state.
                let tree_window_gone = tree_timeout.is_none()
                    && tree_bind
                        .as_ref()
                        .map(|timing| timing.task_finished)
                        .unwrap_or(false);
                let mut settle_json = if tree_window_gone {
                    serde_json::json!({
                        "mode": "strict",
                        "settled": true,
                        "probe_seq": probe.seq,
                        "tree_age_ms": tree_age_ms,
                        "bound": "window-gone",
                        "strict_rule": "event",
                        "task_finished": true,
                        "window_gone": true,
                        "meaning": "the app's last Activity is destroyed and no window root remains: the window forest is empty and no frame exists to bind",
                    })
                } else if draw_commit {
                    serde_json::json!({
                        "mode": "strict",
                        "settled": false,
                        "probe_seq": probe.seq,
                        "tree_age_ms": tree_age_ms,
                        "bound": "change-draw",
                        "strict_rule": "event",
                        "awaited": "tree-change",
                        "changed_since_baseline": true,
                        "warning": "the tree changed and its draw is committed, but the framework still reports pending UI work (an animating screen): this is a fresh frame, not a settled one, and it is not assertion evidence",
                    })
                } else {
                    match &tree_timeout {
                        Some(timing) => serde_json::json!({
                            "mode": "strict",
                            "settled": false,
                            "probe_seq": probe.seq,
                            "tree_age_ms": tree_age_ms,
                            "bound": "timeout",
                            "strict_rule": "event",
                            "reason": timing.reason.clone(),
                            "animating": timing
                                .reason
                                .as_deref()
                                .map(|r| r.contains("anim") || r.contains("frame"))
                                .unwrap_or(false),
                            "warning": "strict settle timed out: the tree and frame identity are the \
                                        latest observed state, not a settled one; this is not assertion \
                                        evidence",
                        }),
                        None => serde_json::json!({
                        "mode": mode.as_str(),
                        "settled": true,
                        "probe_seq": probe.seq,
                        "tree_age_ms": tree_age_ms,
                        "bound": if mode == SettleMode::Fast {
                            "probe-fresh"
                        } else {
                            "strict-event"
                        },
                        "meaning": if strict_event {
                            "mode=strict uses the event rule: the guest reported no pending framework UI work, the sample was taken after a draw at/after request entry, and the same draw stayed newest for the confirmation window; tree_age_ms is host receipt -> reply"
                        } else {
                            "mode=fast returns the newest probe sample bound to a frame at least as new as the C1 store current at request entry; tree_age_ms is host receipt -> reply"
                        },
                        }),
                    }
                };
                if strict_event && tree_timeout.is_none() {
                    if let Some(map) = settle_json.as_object_mut() {
                        map.insert("strict_rule".into(), serde_json::json!("event"));
                    }
                }
                // G3f1: say what the request waited for, so a reply can never
                // be mistaken for "the same tree again": the sample it binds
                // was forced to differ from the caller's baseline tree.
                if tree_timeout.is_some() {
                    // SETTLE5: a timed-out tree request carries the probe
                    // channel's health, so `probe-floor` names its cause.
                    insert_settle_diagnostics(&mut settle_json, &probe);
                    if let Some(map) = settle_json.as_object_mut() {
                        map.insert("probe".into(), probe_health_json(probe_state));
                    }
                }
                if baseline_tree.is_some() {
                    if let Some(map) = settle_json.as_object_mut() {
                        map.insert("awaited".into(), serde_json::json!("tree-change"));
                        // Only a settled reply *proves* the change; a timeout
                        // returns the latest sample whatever it is.
                        map.insert(
                            "changed_since_baseline".into(),
                            serde_json::json!(tree_timeout.is_none()),
                        );
                    }
                }
                if let Some(reason) = block {
                    mark_frame_blocked(&mut settle_json, reason);
                }
                if !want_pixels {
                    // Metadata-only frame identity: no buffer clone, no PNG
                    // encode/write, no md5 (P3: that capture was 34.5 ms of the
                    // request and the tree reply never used its pixels).
                    //
                    // P9: the logical sequence advances on every tree reply, not
                    // only on captures. Before this, a session that only ever
                    // took metadata trees answered `frame_seq: 0` forever, so a
                    // launch reply had no sequence to be newer than and two
                    // observations could not be ordered. The number stays a
                    // host-side logical frame id; the bound C1 buffer is named by
                    // `buffer_generation`/`frame_number` below.
                    captures += 1;
                    let mut reply = serde_json::json!({
                        "ok": true,
                        "cmd": "tree",
                        "pixels": false,
                        "capture_source": CAPTURE_SOURCE,
                        "tree": probe.tree.clone(),
                        "probe_seq": probe.seq,
                        "probe_at_ms": probe.at_ms,
                        "settle": settle_json,
                        // Logical frame id (advances per tree reply, capture or
                        // not); frame identity below is the C1 metadata for the
                        // buffer this probe is bound to.
                        "frame_seq": captures,
                    });
                    attach_probe_activity(&mut reply, probe.activity.as_deref());
                    let map = reply.as_object_mut().expect("tree reply is an object");
                    if let Some(meta) = bound_meta.filter(|_| block.is_none()) {
                        map.insert(
                            "buffer_generation".into(),
                            serde_json::json!(meta.generation),
                        );
                        map.insert("frame_number".into(), serde_json::json!(meta.frame_number));
                        map.insert("buffer_id".into(), serde_json::json!(meta.buffer_id));
                        map.insert("producer_id".into(), serde_json::json!(meta.producer_id));
                        map.insert("layer_id".into(), serde_json::json!(meta.layer_id));
                        map.insert("layer_name".into(), serde_json::json!(meta.layer_name));
                        map.insert("width".into(), serde_json::json!(meta.width));
                        map.insert("height".into(), serde_json::json!(meta.height));
                        map.insert(
                            "frame_identity".to_string(),
                            serde_json::json!("C1 buffer metadata (no pixel copy)"),
                        );
                    }
                    attach_pip_snapshot(live, &mut reply);
                    let p3_t_built = p3_now_us();
                    protocol_write(&reply);
                    let p3_t_reply = p3_now_us();
                    if p3_enabled() {
                        let tree_bytes = serde_json::to_vec(&probe.tree)
                            .map(|value| value.len())
                            .unwrap_or(0);
                        p3_trace(
                            "art",
                            "art.tree",
                            p3_t_enter,
                            p3_t_reply,
                            &format!(
                                "settle_us={} capture_us=0 build_reply_us={} mode={} \
                                 probe_seq={} probe_at_ms={} frame_seq={} tree_bytes={}",
                                p3_t_settled.saturating_sub(p3_t_enter),
                                p3_t_reply.saturating_sub(p3_t_built),
                                mode.as_str(),
                                probe.seq,
                                probe.at_ms,
                                captures,
                                tree_bytes
                            ),
                        );
                    }
                    evidence.push(serde_json::json!({
                        "cmd": "tree", "ok": true, "pixels": false,
                        "frame_seq": captures,
                        "probe_seq": probe.seq,
                    }));
                } else {
                    match write_capture(bound_frame, frames_dir, &mut captures) {
                        Ok(Some(capture)) => {
                            last_capture = Some(capture.baseline);
                            let mut reply = capture.fields();
                            let map = reply.as_object_mut().expect("capture fields are an object");
                            map.insert("ok".into(), serde_json::json!(true));
                            map.insert("cmd".into(), serde_json::json!("tree"));
                            map.insert("pixels".into(), serde_json::json!(true));
                            map.insert("tree".into(), probe.tree.clone());
                            map.insert("probe_seq".into(), serde_json::json!(probe.seq));
                            map.insert("probe_at_ms".into(), serde_json::json!(probe.at_ms));
                            map.insert("settle".into(), settle_json);
                            attach_probe_activity(&mut reply, probe.activity.as_deref());
                            attach_pip_snapshot(live, &mut reply);
                            let p3_t_built = p3_now_us();
                            protocol_write(&reply);
                            let p3_t_reply = p3_now_us();
                            if p3_enabled() {
                                let tree_bytes = serde_json::to_vec(&probe.tree)
                                    .map(|value| value.len())
                                    .unwrap_or(0);
                                p3_trace(
                                    "art",
                                    "art.tree",
                                    p3_t_enter,
                                    p3_t_reply,
                                    &format!(
                                        "settle_us={} capture_us={} build_reply_us={} \
                                         probe_seq={} probe_at_ms={} frame_seq={} tree_bytes={}",
                                        p3_t_settled.saturating_sub(p3_t_enter),
                                        p3_t_built.saturating_sub(p3_t_settled),
                                        p3_t_reply.saturating_sub(p3_t_built),
                                        probe.seq,
                                        probe.at_ms,
                                        capture.seq,
                                        tree_bytes
                                    ),
                                );
                            }
                            evidence.push(serde_json::json!({
                                "cmd": "tree", "ok": true, "frame_seq": capture.seq,
                                "buffer_generation": capture.generation,
                                "frame_number": capture.frame_number,
                                "probe_seq": probe.seq, "png": capture.path.display().to_string(),
                            }));
                        }
                        Ok(None) => {
                            let reply = if captures > 0 && primary_process_gone(live) {
                                guest_exit_reply(
                                    "tree",
                                    "the app process ended, so no window is left to capture"
                                        .to_string(),
                                    probe_state,
                                    wait_for_child_exit(child, Duration::from_secs(1)),
                                    serde_json::json!({}),
                                )
                            } else {
                                serde_json::json!({
                                    "ok": false, "cmd": "tree", "code": "NO_FRESH_FRAME",
                                    "error": "C1 has stored no buffer yet",
                                })
                            };
                            protocol_write(&reply);
                            evidence.push(reply);
                        }
                        Err(error) => {
                            let reply = serde_json::json!({
                                "ok": false, "cmd": "tree", "code": "INTERNAL",
                                "error": format!("cannot write the C1 capture: {error}"),
                            });
                            protocol_write(&reply);
                            evidence.push(reply);
                        }
                    }
                }
            }
            "screenshot" => match capture_c1(live, frames_dir, &mut captures) {
                Ok(Some(capture)) => {
                    last_capture = Some(capture.baseline);
                    let mut reply = capture.fields();
                    let map = reply.as_object_mut().expect("capture fields are an object");
                    map.insert("ok".into(), serde_json::json!(true));
                    map.insert("cmd".into(), serde_json::json!("screenshot"));
                    map.insert("tree".into(), serde_json::Value::Null);
                    attach_pip_snapshot(live, &mut reply);
                    protocol_write(&reply);
                    evidence.push(serde_json::json!({
                        "cmd": "screenshot", "ok": true, "frame_seq": capture.seq,
                        "buffer_generation": capture.generation,
                        "frame_number": capture.frame_number,
                        "png": capture.path.display().to_string(),
                    }));
                }
                Ok(None) => {
                    let reply = serde_json::json!({
                        "ok": false, "cmd": "screenshot", "code": "NO_FRESH_FRAME",
                        "error": "C1 has stored no buffer yet",
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                }
                Err(error) => {
                    let reply = serde_json::json!({
                        "ok": false, "cmd": "screenshot", "code": "INTERNAL",
                        "error": format!("cannot write the C1 capture: {error}"),
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                }
            },
            "panel_touch" => {
                let Some(action) = request.get("action").and_then(|v| v.as_i64()).map(|v| v as i32)
                else {
                    protocol_write(&serde_json::json!({
                        "ok": false, "cmd": "panel_touch", "code": "BAD_REQUEST",
                        "error": "panel_touch needs integer action",
                    }));
                    continue;
                };
                let now_ns = raydo_services::input_channel::monotonic_nanos();
                let down_time = request
                    .get("down_time")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(now_ns);
                let event_time = request
                    .get("event_time")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(now_ns);
                let pointers: Option<Vec<(i32, f32, f32)>> = request
                    .get("pointers")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| {
                                let pair = item.as_array()?;
                                if pair.len() != 3 {
                                    return None;
                                }
                                Some((
                                    pair[0].as_i64()? as i32,
                                    pair[1].as_f64()? as f32,
                                    pair[2].as_f64()? as f32,
                                ))
                            })
                            .collect()
                    });
                let Some(pointers) = pointers.filter(|p| !p.is_empty()) else {
                    protocol_write(&serde_json::json!({
                        "ok": false, "cmd": "panel_touch", "code": "BAD_REQUEST",
                        "error": "panel_touch needs non-empty pointers [[id, x, y], ...]",
                    }));
                    continue;
                };
                let target: Option<(f32, f32)> = match request.get("target") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(v) => {
                        let parsed = v.as_array().and_then(|arr| {
                            if arr.len() != 2 {
                                return None;
                            }
                            let tx = arr[0].as_f64()? as f32;
                            let ty = arr[1].as_f64()? as f32;
                            if tx.is_finite() && ty.is_finite() {
                                Some((tx, ty))
                            } else {
                                None
                            }
                        });
                        let Some(pt) = parsed else {
                            protocol_write(&serde_json::json!({
                                "ok": false, "cmd": "panel_touch", "code": "BAD_REQUEST",
                                "error": "panel_touch target must be [x, y]",
                            }));
                            continue;
                        };
                        Some(pt)
                    }
                };
                let gesture = match request.get("gesture") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(v) => match v.as_str() {
                        Some(g @ ("scroll" | "pinch")) => Some(g),
                        _ => {
                            protocol_write(&serde_json::json!({
                                "ok": false, "cmd": "panel_touch", "code": "BAD_REQUEST",
                                "error": "panel_touch gesture must be \"scroll\" or \"pinch\"",
                            }));
                            continue;
                        }
                    },
                };
                let masked_action = action & 0xff;
                let touch_wait = if matches!(
                    masked_action,
                    raydo_services::input_channel::ACTION_MOVE
                ) {
                    Duration::ZERO
                } else {
                    Duration::from_millis(100)
                };
                if masked_action == raydo_services::input_channel::ACTION_DOWN {
                    let point = target.unwrap_or((pointers[0].1, pointers[0].2));
                    if let Err(reply) = split_focus_handoff(
                        live,
                        probe_state,
                        child,
                        &mut guest_stdin,
                        &mut window_cmds_sent,
                        &mut window_failed_seen,
                        &mut pending_split_focus,
                        frame_wait,
                        "panel_touch",
                        (point.0.round() as i32, point.1.round() as i32),
                    ) {
                        protocol_write(&reply);
                        continue;
                    }
                }
                match panel_touch.dispatch_with_hit_point(
                    &live.input,
                    action,
                    down_time,
                    event_time,
                    &pointers,
                    target,
                    touch_wait,
                ) {
                    Ok(outcome) => {
                        let mut reply = serde_json::json!({
                            "ok": true,
                            "cmd": "panel_touch",
                            "action": masked_action,
                            "x": pointers[0].1.round() as i64,
                            "y": pointers[0].2.round() as i64,
                        });
                        if let Some(map) = reply.as_object_mut() {
                            match outcome {
                                PanelTouchOutcome::Dispatched => {}
                                PanelTouchOutcome::TargetClosed => {
                                    map.insert("target_closed".into(), serde_json::json!(true));
                                }
                                PanelTouchOutcome::AlreadyEnded => {
                                    map.insert("already_ended".into(), serde_json::json!(true));
                                }
                            }
                            if let Some(g) = gesture {
                                map.insert("gesture".into(), serde_json::json!(g));
                            }
                        }
                        protocol_write(&reply);
                    }
                    Err(PanelTouchError { err, published }) => {
                        protocol_write(&serde_json::json!({
                            "ok": false,
                            "cmd": "panel_touch",
                            "code": if published {
                                "INPUT_PUBLISHED_ACK_FAILED"
                            } else {
                                "INPUT_UNAVAILABLE"
                            },
                            "published": published,
                            "error": format!("panel_touch failed: {err}"),
                        }));
                    }
                }
            }
            "panel_key" => {
                let Some(code) = request.get("code").and_then(|v| v.as_i64()).map(|v| v as i32) else {
                    protocol_write(&serde_json::json!({
                        "ok": false, "cmd": "panel_key", "code": "BAD_REQUEST",
                        "error": "panel_key needs integer code",
                    }));
                    continue;
                };
                let event_type = request
                    .get("event_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("press");
                let meta_state = request
                    .get("meta_state")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0) as i32;
                let device_id = request
                    .get("device_id")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(1) as i32;
                if let Some(reply) = recents_key_reply("panel_key", code) {
                    protocol_write(&reply);
                    continue;
                }
                if code == 3 {
                    if event_type == "up" {
                        protocol_write(&serde_json::json!({"ok": true, "cmd": "panel_key", "code": code}));
                        continue;
                    }
                    match control.submit(
                        serde_json::json!({"cmd": "services", "op": "launch_home"}),
                        Duration::from_secs(10),
                    ) {
                        Some(ServiceControlReply { reply: home_reply, .. })
                            if home_reply.get("ok").and_then(|v| v.as_bool()) == Some(true) =>
                        {
                            protocol_write(&serde_json::json!({"ok": true, "cmd": "panel_key", "code": code}));
                        }
                        Some(ServiceControlReply { reply: home_reply, .. }) => {
                            let err_code = home_reply
                                .get("code")
                                .and_then(|v| v.as_str())
                                .unwrap_or("HOME_UNAVAILABLE");
                            let err_msg = home_reply
                                .get("error")
                                .and_then(|v| v.as_str())
                                .unwrap_or("no HOME activity installed");
                            protocol_write(&serde_json::json!({
                                "ok": false, "cmd": "panel_key", "code": err_code, "error": err_msg,
                            }));
                        }
                        None => protocol_write(&serde_json::json!({
                            "ok": false, "cmd": "panel_key", "code": "SERVICE_CONTROL_TIMEOUT",
                            "error": "launch_home timed out",
                        })),
                    }
                    continue;
                }
                let now_ns = raydo_services::input_channel::monotonic_nanos();
                let key_wait = Duration::from_millis(250);
                let res = match event_type {
                    "longpress" => live.input.key_longpress_checked(
                        code,
                        meta_state,
                        device_id,
                        now_ns,
                        key_wait,
                    ),
                    "down" => live.input.key_event_checked(
                        raydo_services::input_channel::KEY_ACTION_DOWN,
                        code,
                        meta_state,
                        device_id,
                        now_ns,
                        now_ns,
                        key_wait,
                    ),
                    "up" => live.input.key_event_checked(
                        raydo_services::input_channel::KEY_ACTION_UP,
                        code,
                        meta_state,
                        device_id,
                        now_ns,
                        now_ns,
                        key_wait,
                    ),
                    _ => {
                        // Attempt the paired KEY_ACTION_UP whenever KEY_ACTION_DOWN
                        // was published (even if ack collection failed), so the key
                        // is not left stuck down in the guest. If DOWN failed
                        // pre-publish, surface the rejection without a spurious UP.
                        let down_res = live.input.key_event_checked(
                            raydo_services::input_channel::KEY_ACTION_DOWN,
                            code,
                            meta_state,
                            device_id,
                            now_ns,
                            now_ns,
                            key_wait,
                        );
                        match down_res {
                            Err((err, false)) => Err((err, false)),
                            Ok(_) => live
                                .input
                                .key_event_checked(
                                    raydo_services::input_channel::KEY_ACTION_UP,
                                    code,
                                    meta_state,
                                    device_id,
                                    now_ns,
                                    now_ns + raydo_services::input_channel::DEFAULT_TAP_HOLD_NANOS,
                                    key_wait,
                                )
                                .map_err(|(up_err, _)| (up_err, true)),
                            Err((down_err, true)) => {
                                let up_res = live.input.key_event_checked(
                                    raydo_services::input_channel::KEY_ACTION_UP,
                                    code,
                                    meta_state,
                                    device_id,
                                    now_ns,
                                    now_ns + raydo_services::input_channel::DEFAULT_TAP_HOLD_NANOS,
                                    key_wait,
                                );
                                match up_res {
                                    Ok(_) => Err((down_err, false)),
                                    Err((up_err, _)) => Err((up_err, true)),
                                }
                            }
                        }
                    }
                };
                match res {
                    Ok(_) => protocol_write(&serde_json::json!({"ok": true, "cmd": "panel_key", "code": code})),
                    Err((err, published)) => protocol_write(&serde_json::json!({
                        "ok": false,
                        "cmd": "panel_key",
                        "code": if published {
                            "INPUT_PUBLISHED_ACK_FAILED"
                        } else {
                            "INPUT_UNAVAILABLE"
                        },
                        "published": published,
                        "error": format!("panel_key failed: {err}"),
                    })),
                }
            }
            "panel_text" => {
                let Some(text) = request.get("text").and_then(|v| v.as_str()) else {
                    protocol_write(&serde_json::json!({
                        "ok": false, "cmd": "panel_text", "code": "BAD_REQUEST",
                        "error": "panel_text needs string text",
                    }));
                    continue;
                };
                if text.is_empty() {
                    match live.input.type_text(text, ack_wait) {
                        Ok(_) => protocol_write(&serde_json::json!({"ok": true, "cmd": "panel_text", "text": text})),
                        Err(err) => protocol_write(&serde_json::json!({
                            "ok": false, "cmd": "panel_text", "code": "INPUT_UNAVAILABLE",
                            "error": format!("panel_text failed: {err}"),
                        })),
                    }
                    continue;
                }
                match try_guest_commit_text(
                    child,
                    live,
                    probe_state,
                    &mut guest_stdin,
                    text,
                    ack_wait,
                ) {
                    GuestCommitResult::Committed { .. } => {
                        protocol_write(&serde_json::json!({"ok": true, "cmd": "panel_text", "text": text}));
                    }
                    GuestCommitResult::NoFocusedEditor { focus_class, error }
                    | GuestCommitResult::Rejected { focus_class, error } => {
                        if text.is_ascii() {
                            match live.input.type_text(text, ack_wait) {
                                Ok(_) => protocol_write(&serde_json::json!({"ok": true, "cmd": "panel_text", "text": text})),
                                Err(err) => protocol_write(&serde_json::json!({
                                    "ok": false, "cmd": "panel_text", "code": "INPUT_UNAVAILABLE",
                                    "error": format!("panel_text failed: {err}"),
                                })),
                            }
                        } else {
                            let suffix = focus_class
                                .map(|cls| format!(" (focused={cls})"))
                                .unwrap_or_default();
                            protocol_write(&serde_json::json!({
                                "ok": false, "cmd": "panel_text", "code": "INPUT_UNAVAILABLE",
                                "error": format!("panel_text InputConnection.commitText failed for non-ASCII text{suffix}: {error}"),
                            }));
                        }
                    }
                    GuestCommitResult::Unavailable { reason } => {
                        if text.is_ascii() {
                            match live.input.type_text(text, ack_wait) {
                                Ok(_) => protocol_write(&serde_json::json!({"ok": true, "cmd": "panel_text", "text": text})),
                                Err(err) => protocol_write(&serde_json::json!({
                                    "ok": false, "cmd": "panel_text", "code": "INPUT_UNAVAILABLE",
                                    "error": format!("panel_text failed: {err}"),
                                })),
                            }
                        } else {
                            protocol_write(&serde_json::json!({
                                "ok": false, "cmd": "panel_text", "code": "INPUT_UNAVAILABLE",
                                "error": format!("panel_text InputConnection.commitText unavailable for non-ASCII text: {reason}"),
                            }));
                        }
                    }
                    GuestCommitResult::Uncertain { code, reason } => {
                        protocol_write(&serde_json::json!({
                            "ok": false, "cmd": "panel_text", "code": code,
                            "error": format!("panel_text InputConnection.commitText did not confirm delivery: {reason}"),
                        }));
                    }
                }
            }
            "theme" | "set_theme" => {
                let requested = request
                    .get("theme")
                    .and_then(|v| v.as_str())
                    .map(|t| t.trim().to_ascii_lowercase());
                let next_theme: &'static str = match requested.as_deref() {
                    Some("dark") => "dark",
                    Some("light") => "light",
                    _ => {
                        let reply = serde_json::json!({
                            "ok": false, "cmd": cmd, "code": "BAD_REQUEST",
                            "error": "theme needs `dark` or `light`",
                        });
                        protocol_write(&reply);
                        evidence.push(reply);
                        continue;
                    }
                };
                let foreground = live.top_process.load(std::sync::atomic::Ordering::Relaxed);
                if foreground != 0 {
                    let reply = serde_json::json!({
                        "ok": false,
                        "cmd": cmd,
                        "code": "UNSUPPORTED_ANDROID_API",
                        "error": format!(
                            "theme targets foreground secondary process {foreground}; \
                             theme is not delivered to secondary processes"
                        ),
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                    continue;
                }
                let Some(writer) = guest_stdin.as_mut() else {
                    let reply = serde_json::json!({
                        "ok": false,
                        "cmd": cmd,
                        "code": "NO_GUEST_CONTROL",
                        "error": "the guest has no stdin control pipe for theme",
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                    continue;
                };
                let night_mode = if next_theme == "dark" {
                    raydo_services::declared::MODE_NIGHT_YES
                } else {
                    raydo_services::declared::MODE_NIGHT_NO
                };
                let ui_mode = raydo_services::declared::ui_mode_for_night_mode(night_mode);
                let previous_night = {
                    let mut state = live
                        .uimode
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let previous = (state.night_mode, state.custom_night_mode_type);
                    state.set_night_mode(night_mode);
                    previous
                };
                let outcome = with_wms_rollback(
                    &live.wms,
                    |wms| {
                        let previous = wms.wm.ui_mode;
                        wms.wm.set_ui_mode(ui_mode);
                        previous
                    },
                    |wms, previous| wms.wm.set_ui_mode(previous),
                    || {
                        send_config_command(
                            writer,
                            &format!("THEME {next_theme}"),
                            &mut theme_cmds_sent,
                            probe_state,
                            |sample| sample.theme_cmd.as_ref(),
                            || child.try_wait().ok().flatten(),
                            frame_wait,
                        )
                    },
                );
                match outcome {
                    Ok(sample) => {
                        current_theme = next_theme;
                        secondary.shared.theme = next_theme;
                        let activity = sample.activity.clone();
                        let mut reply = serde_json::json!({
                            "ok": true, "cmd": cmd,
                            "theme": next_theme,
                            "ui_mode": ui_mode,
                            "probe_seq": sample.seq,
                            "frame_seq": latest_generation(live),
                            "tree": sample.tree,
                        });
                        attach_probe_activity(&mut reply, activity.as_deref());
                        if webview_attached {
                            reply["webview_css_color_scheme"] = serde_json::json!("unchanged");
                            reply["fidelity_note"] = serde_json::json!(
                                "WebView CSS prefers-color-scheme is not changed by Raydo theme control: the host-shared Chromium broker has no theme channel; pages using prefers-color-scheme keep the broker default. Android framework resources (-night) and uiMode are changed."
                            );
                        }
                        protocol_write(&reply);
                        evidence.push(reply);
                    }
                    Err((code, error)) => {
                        {
                            let mut state = live
                                .uimode
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            (state.night_mode, state.custom_night_mode_type) = previous_night;
                        }
                        let reply = config_refusal(cmd, code, &error);
                        protocol_write(&reply);
                        evidence.push(reply);
                    }
                }
            }
            "set_locale" => {
                let Some(tag) = request
                    .get("locale")
                    .and_then(|v| v.as_str())
                    .and_then(raydo_wm::wms::normalize_locale)
                else {
                    let reply = serde_json::json!({
                        "ok": false, "cmd": cmd, "code": "BAD_REQUEST",
                        "error": "set_locale needs a BCP-47-ish `locale` string (e.g. fr-FR)",
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                    continue;
                };
                let foreground = live.top_process.load(std::sync::atomic::Ordering::Relaxed);
                if foreground != 0 {
                    let reply = serde_json::json!({
                        "ok": false,
                        "cmd": cmd,
                        "code": "UNSUPPORTED_ANDROID_API",
                        "error": format!(
                            "set_locale targets foreground secondary process {foreground}; \
                             locale is not delivered to secondary processes"
                        ),
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                    continue;
                }
                let Some(writer) = guest_stdin.as_mut() else {
                    let reply = serde_json::json!({
                        "ok": false,
                        "cmd": cmd,
                        "code": "NO_GUEST_CONTROL",
                        "error": "the guest has no stdin control pipe for locale",
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                    continue;
                };
                let app_locale = live
                    .locale
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .application_locales(package, 0)
                    .map(str::to_string);
                let effective = raydo_wm::wms::effective_locale(app_locale.as_deref(), Some(&tag))
                    .unwrap_or_else(|| tag.clone());
                let rtl = raydo_wm::wms::locale_is_rtl(&effective);
                let outcome = with_wms_rollback(
                    &live.wms,
                    |wms| {
                        let previous = wms.locale().map(str::to_string);
                        wms.set_locale(Some(tag.clone()));
                        previous
                    },
                    |wms, previous| wms.set_locale(previous),
                    || {
                        send_config_command(
                            writer,
                            &format!("LOCALE {effective}"),
                            &mut locale_cmds_sent,
                            probe_state,
                            |sample| sample.locale_cmd.as_ref(),
                            || child.try_wait().ok().flatten(),
                            frame_wait,
                        )
                    },
                );
                match outcome {
                    Ok(sample) => {
                        let activity = sample.activity.clone();
                        let rtl = sample
                            .locale_cmd
                            .as_ref()
                            .and_then(|c| c.layout_direction)
                            .map_or(rtl, |d| d != 0);
                        let broadcast =
                            control.submit(serde_json::json!({"op": "locale_changed"}), Duration::from_secs(10));
                        let broadcast_ok = match &broadcast {
                            Some(ServiceControlReply { reply: b, .. }) => {
                                b.get("ok").and_then(|v| v.as_bool()) == Some(true)
                            }
                            None => false,
                        };
                        if broadcast_ok {
                            let b = &broadcast.as_ref().expect("checked Some").reply;
                            let mut reply = serde_json::json!({
                                "ok": true, "cmd": cmd,
                                "locale": tag,
                                "layout_direction": if rtl { 1 } else { 0 },
                                "probe_seq": sample.seq,
                                "frame_seq": latest_generation(live),
                                "tree": sample.tree,
                            });
                            attach_probe_activity(&mut reply, activity.as_deref());
                            if let Some(action) = b.get("action") {
                                reply["broadcast_action"] = action.clone();
                            }
                            if let Some(receivers) = b.get("receivers") {
                                reply["receivers"] = receivers.clone();
                            }
                            protocol_write(&reply);
                            evidence.push(reply);
                        } else {
                            let (code, error) = match &broadcast {
                                Some(ServiceControlReply { reply: b, .. }) => (
                                    b.get("code")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("INTERNAL")
                                        .to_string(),
                                    b.get("error")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("locale_changed broadcast failed")
                                        .to_string(),
                                ),
                                None => (
                                    "SERVICE_CONTROL_TIMEOUT".to_string(),
                                    "the peer thread did not answer locale_changed within 10 s"
                                        .to_string(),
                                ),
                            };
                            let mut reply = serde_json::json!({
                                "ok": false, "cmd": cmd, "code": code, "error": error,
                                "locale": tag,
                                "layout_direction": if rtl { 1 } else { 0 },
                                "probe_seq": sample.seq,
                                "frame_seq": latest_generation(live),
                                "tree": sample.tree,
                                "rollback": {"session_controller": "kept", "guest": "applied"},
                            });
                            attach_probe_activity(&mut reply, activity.as_deref());
                            protocol_write(&reply);
                            evidence.push(reply);
                        }
                    }
                    Err((code, error)) => {
                        let reply = config_refusal(cmd, code, &error);
                        protocol_write(&reply);
                        evidence.push(reply);
                    }
                }
            }
            "reload" => {
                let reply = reload_guest(
                    &request,
                    reloader,
                    guest_stdin.as_mut(),
                    &mut reload_cmds_sent,
                    probe_state,
                    live,
                    || child.try_wait().ok().flatten(),
                    frame_wait,
                );
                protocol_write(&reply);
                evidence.push(reply);
            }
            "set_density" => {
                let Some(dpi) = request
                    .get("density_dpi")
                    .and_then(|v| v.as_i64())
                    .filter(|dpi| (72..=1000).contains(dpi))
                    .map(|dpi| dpi as u32)
                else {
                    let reply = serde_json::json!({
                        "ok": false, "cmd": cmd, "code": "BAD_REQUEST",
                        "error": "set_density needs integer `density_dpi` in 72..=1000",
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                    continue;
                };
                let foreground = live.top_process.load(std::sync::atomic::Ordering::Relaxed);
                if foreground != 0 {
                    let reply = serde_json::json!({
                        "ok": false,
                        "cmd": cmd,
                        "code": "UNSUPPORTED_ANDROID_API",
                        "error": format!(
                            "set_density targets foreground secondary process {foreground}; \
                             density is not delivered to secondary processes"
                        ),
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                    continue;
                }
                let Some(writer) = guest_stdin.as_mut() else {
                    let reply = serde_json::json!({
                        "ok": false, "cmd": cmd, "code": "NO_GUEST_CONTROL",
                        "error": "the guest has no stdin control pipe for density",
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                    continue;
                };
                let outcome = with_wms_rollback(
                    &live.wms,
                    |wms| {
                        let previous = (wms.wm.display, wms.facts.density_dpi);
                        wms.set_density(dpi);
                        previous
                    },
                    |wms, (display, density_dpi)| {
                        wms.wm.display = display;
                        wms.facts.density_dpi = density_dpi;
                    },
                    || {
                        send_config_command(
                            writer,
                            &format!("DENSITY {dpi}"),
                            &mut density_cmds_sent,
                            probe_state,
                            |sample| sample.density_cmd.as_ref(),
                            || child.try_wait().ok().flatten(),
                            frame_wait,
                        )
                    },
                );
                match outcome {
                    Ok(sample) => {
                        let activity = sample.activity.clone();
                        let mut reply = serde_json::json!({
                            "ok": true, "cmd": cmd,
                            "density_dpi": dpi,
                            "probe_seq": sample.seq,
                            "frame_seq": latest_generation(live),
                            "tree": sample.tree,
                        });
                        attach_probe_activity(&mut reply, activity.as_deref());
                        protocol_write(&reply);
                        evidence.push(reply);
                    }
                    Err((code, error)) => {
                        let reply = config_refusal(cmd, code, &error);
                        protocol_write(&reply);
                        evidence.push(reply);
                    }
                }
            }
            "set_ime_mode" => {
                let Some(mode) = request.get("mode").and_then(|v| v.as_str()) else {
                    let reply = serde_json::json!({
                        "ok": false, "cmd": cmd, "code": "BAD_REQUEST",
                        "error": "set_ime_mode needs `mode` full or toolbar",
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                    continue;
                };
                let result = live
                    .wms
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .set_ime_mode(mode);
                match result {
                    Ok(display) => {
                        let reply = serde_json::json!({
                            "ok": true, "cmd": cmd,
                            "mode": mode,
                            "ime_height": display.bars.ime_visible.height(),
                        });
                        protocol_write(&reply);
                        evidence.push(reply);
                    }
                    Err(error) => {
                        let reply = config_refusal(cmd, "BAD_REQUEST", &error);
                        protocol_write(&reply);
                        evidence.push(reply);
                    }
                }
            }
            "rotate" | "panel_rotate" => {
                // ROT3/U3: one shared display-rotation operation for the CLI op
                // and app-originated orientation requests. The helper refuses a
                // missing/closed writer before changing geometry, sends ROTATE,
                // rotates WMS/ATMS/shared state, waits for a fresh guest ack and
                // binds a newer C1 frame at the rotated bounds; any failure after
                // the change rolls the geometry back and reports it.
                let rotation = request
                    .get("rotation")
                    .and_then(|v| v.as_i64())
                    .or_else(|| {
                        request
                            .get("orientation")
                            .and_then(|v| v.as_str())
                            .map(|o| {
                                if o.eq_ignore_ascii_case("landscape") {
                                    1
                                } else {
                                    0
                                }
                            })
                    });
                let Some(rotation) = rotation.filter(|r| (0..=3).contains(r)) else {
                    let reply = serde_json::json!({
                        "ok": false, "cmd": cmd, "code": "BAD_REQUEST",
                        "error": "rotate needs rotation 0..3 or orientation portrait|landscape",
                    });
                    protocol_write(&reply);
                    evidence.push(reply);
                    continue;
                };
                let foreground = live.top_process.load(std::sync::atomic::Ordering::Relaxed);
                let session = probe_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .session_id
                    .clone();
                let (generation, secondary_eof) = if foreground == 0 {
                    (0u64, None)
                } else {
                    let Some(guest) = secondary.guests.get(&foreground) else {
                        let reply = serde_json::json!({
                            "ok": false, "cmd": cmd, "code": "NO_GUEST_CONTROL",
                            "error": format!(
                                "foreground process {foreground} has no running secondary guest for rotate"
                            ),
                            "session": session,
                            "process_tag": foreground,
                            "tree_process": foreground,
                        });
                        protocol_write(&reply);
                        evidence.push(reply);
                        continue;
                    };
                    (guest.spec.instance, Some(Arc::clone(&guest.stdout_eof)))
                };
                let identity = RotateIdentity {
                    session,
                    tag: foreground,
                    generation,
                };
                let result = if foreground == 0 {
                    let mut channel = RotateChannel::Primary {
                        writer: &mut guest_stdin,
                        child,
                    };
                    apply_rotate_for_process(
                        live,
                        probe_state,
                        shared_rotation.as_ref(),
                        &mut channel,
                        foreground,
                        identity,
                        rotation as u8,
                        frame_wait,
                        true,
                    )
                } else {
                    let guest = secondary
                        .guests
                        .get_mut(&foreground)
                        .expect("foreground guest checked above");
                    let mut channel = RotateChannel::Secondary { guest };
                    apply_rotate_for_process(
                        live,
                        probe_state,
                        shared_rotation.as_ref(),
                        &mut channel,
                        foreground,
                        identity,
                        rotation as u8,
                        frame_wait,
                        true,
                    )
                };
                match result {
                    Ok(applied) => {
                        let activity = applied.sample.activity.clone();
                        let mut reply = serde_json::json!({
                            "ok": true, "cmd": cmd,
                            "session": applied.identity.session,
                            "process_tag": foreground,
                            "tree_process": foreground,
                            "generation": applied.identity.generation,
                            "rotation": rotation,
                            "width": applied.display.frame.width(),
                            "height": applied.display.frame.height(),
                            "probe_seq": applied.sample.seq,
                            "frame_seq": applied.frame_seq,
                            "tree": applied.sample.tree,
                        });
                        attach_probe_activity(&mut reply, activity.as_deref());
                        protocol_write(&reply);
                        evidence.push(reply);
                    }
                    Err(failure) => {
                        let reply = match failure.code {
                            "UNSUPPORTED_ANDROID_API" => serde_json::json!({
                                "ok": false,
                                "cmd": cmd,
                                "code": failure.code,
                                "error": failure.message,
                            }),
                            "NO_GUEST_CONTROL" => serde_json::json!({
                                "ok": false,
                                "cmd": cmd,
                                "code": failure.code,
                                "error": failure.message,
                                "session": failure.identity.session,
                                "process_tag": foreground,
                                "tree_process": foreground,
                                "generation": failure.identity.generation,
                            }),
                            "GUEST_EXITED" => guest_exit_reply_for(
                                cmd,
                                failure.message.clone(),
                                probe_state,
                                foreground,
                                failure.identity.generation,
                                secondary_eof.as_deref(),
                                failure.exit_status,
                                serde_json::json!({
                                    "session": failure.identity.session,
                                    "process_tag": foreground,
                                    "tree_process": foreground,
                                    "generation": failure.identity.generation,
                                    "rotation": rotation,
                                    "rolled_back": failure.rolled_back,
                                }),
                            ),
                            _ => serde_json::json!({
                                "ok": false,
                                "cmd": cmd,
                                "code": failure.code,
                                "error": failure.message,
                                "session": failure.identity.session,
                                "process_tag": foreground,
                                "tree_process": foreground,
                                "generation": failure.identity.generation,
                                "rotation": rotation,
                                "width": failure.attempted_display.frame.width(),
                                "height": failure.attempted_display.frame.height(),
                                "rolled_back": failure.rolled_back,
                                "guest_error": failure.guest_error,
                                "effective_rotation": failure.restored_display.rotation,
                            }),
                        };
                        protocol_write(&reply);
                        evidence.push(reply);
                    }
                }
            }
            "services" => {
                // ADR-0029 item 4 + 2026-11-18 amendment (option A): list/status/
                // attach/detach/ctl/replay_intent on the live session. The peer
                // thread owns the host and returns both the module's reply and
                // any typed guest commands queued onto `ServiceHost`'s outbox.
                let svc_op = request
                    .get("op")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let svc_id = request
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let svc_profile = request
                    .get("profile")
                    .and_then(|v| v.as_str())
                    .unwrap_or("real");
                let mut forward_request = request.clone();
                let mut hot_staged_extra: Option<ExtraApk> = None;
                if svc_op == "attach"
                    && svc_id == raydo_services::modules::settings::MODULE_ID
                    && svc_profile != "off"
                {
                    if !secondary.has_package(raydo_services::modules::settings::SETTINGS_PACKAGE) {
                        let cfg = match request.get("config") {
                            None => Ok(raydo_services::module::ModuleConfig::default()),
                            Some(value) => {
                                raydo_services::module::ModuleConfig::from_json("<live>", value)
                            }
                        };
                        if let Ok(config) = cfg {
                            let apk_path = raydo_services::modules::settings::settings_apk(&config);
                            if apk_path.is_file() {
                                match secondary.stage_hot_apk(&apk_path) {
                                    Ok(extra) => {
                                        if let Some(obj) = forward_request.as_object_mut() {
                                            obj.insert(
                                                "_hot_extra_apk".into(),
                                                serde_json::json!({
                                                    "staged": extra.staged.to_string_lossy(),
                                                    "guest_path": extra.guest_path,
                                                    "guest_lib_dir": extra.layout.native_dir,
                                                    "package": extra.package,
                                                }),
                                            );
                                        }
                                        hot_staged_extra = Some(extra);
                                    }
                                    Err(err) => {
                                        let reply = serde_json::json!({
                                            "ok": false,
                                            "cmd": "services",
                                            "op": "attach",
                                            "code": "INTERNAL",
                                            "error": format!(
                                                "hot-staging system.settings APK failed: {err}"
                                            ),
                                        });
                                        protocol_write(&reply);
                                        evidence.push(reply);
                                        continue;
                                    }
                                }
                            }
                        }
                    } else if let Some(desc) = secondary
                        .hot_extra_descriptor(raydo_services::modules::settings::SETTINGS_PACKAGE)
                    {
                        if let Some(obj) = forward_request.as_object_mut() {
                            obj.insert("_hot_extra_apk".into(), desc);
                        }
                    }
                }
                let replay_g0 = (svc_op == "replay_intent").then(|| latest_generation(live));
                let mut paired_enter_split = false;
                let reply = match control.submit(forward_request, Duration::from_secs(10)) {
                    Some(ServiceControlReply {
                        mut reply,
                        guest_commands,
                        job_wait,
                        alarm_completion,
                    }) => {
                        let reply = if let (Some(waiter), Some(exec_id)) = (
                            job_wait,
                            reply
                                .get("value")
                                .and_then(|v| v.get("_pending_exec_id"))
                                .and_then(|v| v.as_u64()),
                        ) {
                            let job_ctl_op = reply
                                .get("value")
                                .and_then(|v| v.get("_kind"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("run")
                                .to_string();
                            let timeout_ms = reply
                                .get("value")
                                .and_then(|v| v.get("_wait_timeout_ms"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(raydo_services::job_bind::DEFAULT_START_TIMEOUT_MS);
                            let mut timed_out = true;
                            let mut guest_exited = false;
                            let mut terminal = false;
                            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                            loop {
                                let remaining =
                                    deadline.saturating_duration_since(Instant::now());
                                if remaining.is_zero() {
                                    break;
                                }
                                let slice = remaining.min(Duration::from_millis(50));
                                let status = waiter.wait_timeout(slice);
                                if status.settled {
                                    timed_out = false;
                                    guest_exited = status.guest_exited;
                                    terminal = status.terminal;
                                    break;
                                }
                                if child.try_wait().ok().flatten().is_some() {
                                    timed_out = false;
                                    guest_exited = true;
                                    terminal = true;
                                    break;
                                }
                            }
                            if !timed_out && !guest_exited && !terminal && job_ctl_op == "run" {
                                let grace_deadline = deadline
                                    .min(Instant::now() + Duration::from_millis(100));
                                loop {
                                    let remaining = grace_deadline
                                        .saturating_duration_since(Instant::now());
                                    if remaining.is_zero() {
                                        break;
                                    }
                                    let slice = remaining.min(Duration::from_millis(25));
                                    let status = waiter.wait_terminal_timeout(slice);
                                    if status.terminal {
                                        guest_exited = status.guest_exited;
                                        break;
                                    }
                                    if child.try_wait().ok().flatten().is_some() {
                                        guest_exited = true;
                                        break;
                                    }
                                }
                            }
                            let finalize_req = serde_json::json!({
                                "op": "finalize_job_exec",
                                "exec_id": exec_id,
                                "ctl_op": job_ctl_op,
                                "timed_out": timed_out,
                                "guest_exited": guest_exited,
                            });
                            match control.submit(finalize_req, Duration::from_secs(10)) {
                                Some(ServiceControlReply {
                                    reply: final_reply, ..
                                }) => final_reply,
                                None => serde_json::json!({
                                    "ok": false,
                                    "cmd": "services",
                                    "code": "SERVICE_CONTROL_TIMEOUT",
                                    "error": "the peer thread did not answer finalize_job_exec within 10 s",
                                }),
                            }
                        } else {
                            let reply_ok = reply
                                .get("ok")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            let hot_uid = reply
                                .as_object_mut()
                                .and_then(|obj| obj.remove("_hot_extra_uid"))
                                .and_then(|v| v.as_i64())
                                .map(|u| u as i32);
                            if reply_ok {
                                if let Some(completion) = alarm_completion.as_ref() {
                                    let _ = wait_for_alarm_completion(
                                        completion,
                                        child,
                                        frame_wait.min(Duration::from_secs(5)),
                                    );
                                    let snapshot = completion.delivery_snapshot();
                                    if let Some(value) =
                                        reply.get_mut("value").and_then(|v| v.as_object_mut())
                                    {
                                        value.insert(
                                            "completed".into(),
                                            serde_json::json!(snapshot.completed),
                                        );
                                        value.insert(
                                            "delivered".into(),
                                            serde_json::json!(snapshot.delivered),
                                        );
                                        value.insert(
                                            "dropped".into(),
                                            serde_json::json!(snapshot.dropped),
                                        );
                                        if let Some(reason) = snapshot.drop_reason {
                                            value.insert(
                                                "delivery_error".into(),
                                                serde_json::json!(reason),
                                            );
                                        }
                                    }
                                }
                                if let Some(mut extra) = hot_staged_extra {
                                    extra.uid = hot_uid;
                                    secondary.register_hot_extra(extra);
                                } else if svc_op == "attach"
                                    && svc_id == raydo_services::modules::settings::MODULE_ID
                                {
                                    if let Some(uid) = hot_uid {
                                        secondary.update_package_uid(
                                            raydo_services::modules::settings::SETTINGS_PACKAGE,
                                            uid,
                                        );
                                    }
                                }
                                if svc_id == raydo_services::modules::multiwindow::MODULE_ID
                                    && (svc_op == "detach"
                                        || (svc_op == "ctl"
                                            && request.get("ctl_op").and_then(|v| v.as_str())
                                                == Some("exit")))
                                {
                                    pending_split_focus = None;
                                }
                                if svc_op == "detach"
                                    && svc_id == raydo_services::modules::settings::MODULE_ID
                                {
                                    secondary.remove_package(
                                        raydo_services::modules::settings::SETTINGS_PACKAGE,
                                    );
                                }
                                if svc_op == "replay_intent" {
                                    let g0 = replay_g0.unwrap_or(0);
                                    drain_pending_spawns(
                                        Some((&pending_spawns, secondary)),
                                        probe_state,
                                        &live.compositor,
                                    );
                                    let deadline =
                                        Instant::now() + frame_wait.min(Duration::from_secs(5));
                                    let mut frame_advanced = false;
                                    while Instant::now() < deadline {
                                        drain_pending_spawns(
                                            Some((&pending_spawns, secondary)),
                                            probe_state,
                                            &live.compositor,
                                        );
                                        if latest_generation(live) > g0 {
                                            frame_advanced = true;
                                            break;
                                        }
                                        std::thread::sleep(Duration::from_millis(15));
                                    }
                                    if let Some(obj) = reply.as_object_mut() {
                                        obj.insert(
                                            "frame_advanced".into(),
                                            serde_json::json!(frame_advanced),
                                        );
                                    }
                                }
                            }
                            reply
                        };
                        let mut reply = reply;
                        let reply_ok = reply
                            .get("ok")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        if reply_ok
                            && guest_commands.iter().any(raydo_services::GuestCommand::is_time)
                        {
                            reply = handle_time_guest_commands(
                                reply,
                                &guest_commands,
                                control,
                                probe_state,
                                child,
                                &mut guest_stdin,
                                &mut time_cmds_sent,
                                &mut time_failed_seen,
                                frame_wait,
                            );
                            reply
                        } else if reply_ok && !guest_commands.is_empty() {
                            paired_enter_split = is_paired_enter_split(&svc_id, &request, &reply);
                            let mut dispatch_err: Option<serde_json::Value> = None;
                            for command in &guest_commands {
                                let process = command.process();
                                if process != 0 {
                                    dispatch_err = Some(serde_json::json!({
                                        "ok": false,
                                        "cmd": "services",
                                        "code": "UNSUPPORTED_ANDROID_API",
                                        "error": format!(
                                            "guest command `{}` targets secondary process {process}; \
                                             multi-process window-command routing is not implemented",
                                            command.control_line()
                                        ),
                                    }));
                                    break;
                                }
                                let Some(writer) = guest_stdin.as_mut() else {
                                    dispatch_err = Some(serde_json::json!({
                                        "ok": false,
                                        "cmd": "services",
                                        "code": "NO_GUEST_CONTROL",
                                        "error": "the guest has no stdin control pipe for GuestCommand",
                                    }));
                                    break;
                                };
                                use std::io::Write;
                                if let Err(err) = writeln!(writer, "{}", command.control_line())
                                    .and_then(|()| writer.flush())
                                {
                                    dispatch_err = Some(serde_json::json!({
                                        "ok": false,
                                        "cmd": "services",
                                        "code": "GUEST_IO",
                                        "error": format!("failed writing guest command: {err}"),
                                    }));
                                    break;
                                }
                                window_cmds_sent += 1;
                            }
                            if let Some(err_reply) = dispatch_err {
                                err_reply
                            } else {
                                let deadline = Instant::now() + frame_wait;
                                let mut fresh = None;
                                let mut exited: Option<serde_json::Value> = None;
                                let mut cmd_failed: Option<serde_json::Value> = None;
                                while Instant::now() < deadline {
                                    if let Some(sample) = command_ack_probe(probe_state, 0) {
                                        // CR1FIX #20: only the guest's own
                                        // command-specific counter proves the
                                        // tree was walked after the WINDOW
                                        // command was applied.
                                        match window_ack(
                                            &sample,
                                            window_cmds_sent,
                                            window_failed_seen,
                                        ) {
                                            WindowAck::Applied => {
                                                // The reply's tree comes from
                                                // the acknowledging process's
                                                // own post-apply sample, never
                                                // the foreground process's
                                                // newest one (which may predate
                                                // the command).
                                                fresh = Some(
                                                    window_reply_sample(
                                                        probe_state,
                                                        0,
                                                        window_cmds_sent,
                                                        window_failed_seen,
                                                    )
                                                    .unwrap_or(sample),
                                                );
                                                break;
                                            }
                                            WindowAck::Failed => {
                                                window_failed_seen = sample
                                                    .window_cmd
                                                    .map(|c| c.failed)
                                                    .unwrap_or(window_failed_seen);
                                                cmd_failed = Some(serde_json::json!({
                                                    "ok": false,
                                                    "cmd": "services",
                                                    "code": "GUEST_WINDOW_FAILED",
                                                    "error": "the guest failed to apply GuestCommand::Window (see its `RAYDOLAUNCH MARK window-failed` line)",
                                                }));
                                                break;
                                            }
                                            WindowAck::Pending => {}
                                        }
                                    }
                                    if let Ok(Some(status)) = child.try_wait() {
                                        exited = Some(guest_exit_reply(
                                            "services",
                                            format!(
                                                "the guest exited before it published a probe after GuestCommand::Window: {status}"
                                            ),
                                            probe_state,
                                            Some(status),
                                            serde_json::json!({}),
                                        ));
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                                if let Some(exit_reply) = exited {
                                    exit_reply
                                } else if let Some(failed_reply) = cmd_failed {
                                    failed_reply
                                } else if let Some(sample) = fresh {
                                    let foreground = probe_state
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .published_top();
                                    attach_window_reply_tree(&mut reply, sample, 0, foreground);
                                    reply
                                } else {
                                    serde_json::json!({
                                        "ok": false,
                                        "cmd": "services",
                                        "code": "NO_FRESH_TREE",
                                        "error": "the guest published no probe sample proving it applied GuestCommand::Window",
                                    })
                                }
                            }
                        } else {
                            reply
                        }
                    }
                    None => serde_json::json!({
                        "ok": false, "cmd": "services", "code": "SERVICE_CONTROL_TIMEOUT",
                        "error": "the peer thread did not answer the module request within 10 s",
                    }),
                };
                let reply = if paired_enter_split {
                    let mut reply = reply;
                    if reply.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        refresh_paired_resumed(&mut reply, control, child, frame_wait);
                    } else {
                        pending_split_focus = None;
                        let rolled_back = rollback_paired_enter_split(
                            control,
                            probe_state,
                            child,
                            &mut guest_stdin,
                            &mut window_cmds_sent,
                            &mut window_failed_seen,
                            frame_wait,
                        );
                        if let Some(obj) = reply.as_object_mut() {
                            obj.insert("rolled_back".into(), serde_json::json!(rolled_back));
                        }
                    }
                    reply
                } else {
                    reply
                };
                protocol_write(&reply);
                evidence.push(reply);
            }
            "tap" | "key" | "type_text" | "clear_text" | "swipe" | "long_press" => {
                let text_arg = request
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let input_masked = cmd == "type_text"
                    && request
                        .get("masked")
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false);
                if input_masked {
                    evidence.push(serde_json::json!({
                        "cmd": "masked-input",
                        "input_masked": true,
                        "ok": true,
                    }));
                }
                // REL3S: a swipe is a real interpolated MotionEvent stream, so
                // it names two points and a duration (never a direction the
                // guest would have to invent physics for).
                let mut swipe_from = (0.0f32, 0.0f32);
                let mut swipe_to = (0.0f32, 0.0f32);
                let mut swipe_duration = Duration::from_millis(300);
                let mut swipe_hold_duration = Duration::ZERO;
                let mut long_press_duration = Duration::from_millis(600);
                let (x, y, key_code) = if cmd == "swipe" {
                    let point = |suffix: &str| {
                        let x = request.get(&format!("x{suffix}")).and_then(|v| v.as_i64());
                        let y = request.get(&format!("y{suffix}")).and_then(|v| v.as_i64());
                        match (x, y) {
                            (Some(x), Some(y)) => Some((x as f32, y as f32)),
                            _ => None,
                        }
                    };
                    match (point("1"), point("2")) {
                        (Some(from), Some(to)) => {
                            swipe_from = from;
                            swipe_to = to;
                            swipe_duration = Duration::from_millis(
                                request
                                    .get("duration_ms")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(300)
                                    .clamp(1, 30_000),
                            );
                            swipe_hold_duration = Duration::from_millis(
                                request
                                    .get("hold_ms")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0)
                                    .min(30_000),
                            );
                            (from.0, from.1, None)
                        }
                        _ => {
                            let reply = serde_json::json!({
                                "ok": false, "cmd": cmd, "code": "BAD_REQUEST",
                                "error": "swipe needs integers x1, y1, x2 and y2 (and optional duration_ms)",
                            });
                            protocol_write(&reply);
                            evidence.push(reply);
                            continue;
                        }
                    }
                } else if cmd == "tap" {
                    let x = request.get("x").and_then(|v| v.as_i64());
                    let y = request.get("y").and_then(|v| v.as_i64());
                    match (x, y) {
                        (Some(x), Some(y)) => (x as f32, y as f32, None),
                        _ => {
                            let reply = serde_json::json!({
                                "ok": false, "cmd": cmd, "code": "BAD_REQUEST",
                                "error": "tap needs integer x and y",
                            });
                            protocol_write(&reply);
                            evidence.push(reply);
                            continue;
                        }
                    }
                } else if cmd == "long_press" {
                    let x = request.get("x").and_then(|v| v.as_i64());
                    let y = request.get("y").and_then(|v| v.as_i64());
                    match (x, y) {
                        (Some(x), Some(y)) => {
                            long_press_duration = Duration::from_millis(
                                request
                                    .get("duration_ms")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(600)
                                    .clamp(1, 30_000),
                            );
                            (x as f32, y as f32, None)
                        }
                        _ => {
                            let reply = serde_json::json!({
                                "ok": false, "cmd": cmd, "code": "BAD_REQUEST",
                                "error": "long_press needs integer x and y",
                            });
                            protocol_write(&reply);
                            evidence.push(reply);
                            continue;
                        }
                    }
                } else if cmd == "clear_text" {
                    (0.0, 0.0, None)
                } else if cmd == "type_text" {
                    match text_arg {
                        Some(_) => (0.0, 0.0, None),
                        None => {
                            let reply = serde_json::json!({
                                "ok": false, "cmd": cmd, "code": "BAD_REQUEST",
                                "error": "type_text needs a string text",
                            });
                            protocol_write(&reply);
                            evidence.push(reply);
                            continue;
                        }
                    }
                } else {
                    let code = request.get("code").and_then(|v| v.as_i64());
                    match code {
                        Some(code) => (0.0, 0.0, Some(code as i32)),
                        None => {
                            let reply = serde_json::json!({
                                "ok": false, "cmd": cmd, "code": "BAD_REQUEST",
                                "error": "key needs an integer code",
                            });
                            protocol_write(&reply);
                            evidence.push(reply);
                            continue;
                        }
                    }
                };
                // P1: the fast baseline is the tree *before* the input is
                // published, so a sample that differs from it can only be the
                // input's own state change. The publish timestamp is the zero
                // for ack_ms / first_change_ms / frame_ms.
                let mode = match SettleMode::from_request(&request) {
                    Ok(mode) => mode,
                    Err(error) => {
                        let reply = serde_json::json!({
                            "ok": false, "cmd": cmd, "code": "BAD_REQUEST",
                            "error": error,
                        });
                        protocol_write(&reply);
                        evidence.push(reply);
                        continue;
                    }
                };
                if cmd == "tap" || cmd == "swipe" {
                    let swipe_points = (cmd == "swipe").then(|| {
                        (
                            (swipe_from.0.round() as i32, swipe_from.1.round() as i32),
                            (swipe_to.0.round() as i32, swipe_to.1.round() as i32),
                        )
                    });
                    if let Some(reply) = handle_host_pip_gesture(
                        live,
                        probe_state,
                        control,
                        child,
                        &mut guest_stdin,
                        secondary,
                        &mut window_cmds_sent,
                        &mut window_failed_seen,
                        frames_dir,
                        &mut captures,
                        &mut last_capture,
                        &pending_spawns,
                        frame_wait,
                        request_settle_timeout(&request, frame_wait),
                        cmd,
                        x.round() as i32,
                        y.round() as i32,
                        swipe_points,
                        mode,
                    ) {
                        evidence.push(serde_json::json!({
                            "cmd": cmd,
                            "ok": reply.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
                            "handled_by": "pip",
                            "frame_seq": reply.get("frame_seq").cloned().unwrap_or(serde_json::Value::Null),
                            "probe_seq": reply.get("probe_seq").cloned().unwrap_or(serde_json::Value::Null),
                            "x": x.round() as i32,
                            "y": y.round() as i32,
                        }));
                        protocol_write(&reply);
                        continue;
                    }
                }
                if cmd == "tap" || cmd == "swipe" || cmd == "long_press" {
                    if let Err(reply) = split_focus_handoff(
                        live,
                        probe_state,
                        child,
                        &mut guest_stdin,
                        &mut window_cmds_sent,
                        &mut window_failed_seen,
                        &mut pending_split_focus,
                        frame_wait,
                        cmd,
                        (x as i32, y as i32),
                    ) {
                        protocol_write(&reply);
                        evidence.push(reply);
                        continue;
                    }
                }
                let (baseline_hash, baseline_probe, publish_epoch_ms, g0) =
                    action_baseline(live, probe_state, &mut last_capture, mode);
                let p0 = baseline_probe.as_ref().map(|p| p.seq).unwrap_or(0);
                let prompt_cursor = live
                    .prompts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .cursor();
                // W59: the guest's ack is the end of the host-visible input
                // phase; the looper lines the guest printed in between are the
                // stages. Both are stamped on the same monotonic base.
                let injection_started = Instant::now();
                // REL3I3: the host's own window-removal counter, taken before
                // the input is published. A window destroyed during this step
                // that is the one this gesture went to explains a missing ack:
                // its `InputEventReceiver` was disposed before it could finish
                // the event. A different window's removal never matches.
                let removal_mark = live.input.removal_mark();
                let gesture_label = if cmd == "swipe" {
                    format!(
                        "from ({},{}) to ({},{}) in {} ms",
                        swipe_from.0,
                        swipe_from.1,
                        swipe_to.0,
                        swipe_to.1,
                        swipe_duration.as_millis()
                    )
                } else if cmd == "long_press" {
                    format!("at ({x},{y}) held {} ms", long_press_duration.as_millis())
                } else {
                    format!("at ({x},{y})")
                };
                trace_host(
                    probe_state,
                    &format!(
                        "{cmd} publish_begin {gesture_label} ack_wait_ms={}",
                        ack_wait.as_millis()
                    ),
                );
                if cmd == "key" {
                    if let Some(reply) = key_code.and_then(|code| recents_key_reply(cmd, code)) {
                        protocol_write(&reply);
                        evidence.push(reply);
                        continue;
                    }
                }
                let is_home_key = cmd == "key" && key_code == Some(3);
                let shade_pull = cmd == "swipe" && {
                    let wms = live.wms.lock().unwrap_or_else(|error| error.into_inner());
                    is_shade_pull_down(&wms.wm.display, swipe_from, swipe_to)
                };
                let mut no_focused_editor = false;
                let on_keyboard = matches!(cmd, "tap" | "long_press" | "swipe")
                    && !shade_pull
                    && {
                        let (at_x, at_y) = if cmd == "swipe" { swipe_from } else { (x, y) };
                        live.wms
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .ime_consumes_point(at_x, at_y)
                    };
                let injected = if is_home_key {
                    match control.submit(
                        serde_json::json!({"cmd": "services", "op": "launch_home"}),
                        Duration::from_secs(10),
                    ) {
                        None => {
                            let reply = serde_json::json!({
                                "ok": false, "cmd": cmd, "code": "SERVICE_CONTROL_TIMEOUT",
                                "error": "the peer thread did not answer launch_home within 10 s",
                            });
                            protocol_write(&reply);
                            evidence.push(reply);
                            continue;
                        }
                        Some(ServiceControlReply {
                            reply: home_reply,
                            ..
                        }) => {
                            if home_reply.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                                let code_str = home_reply
                                    .get("code")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("HOME_UNAVAILABLE");
                                let err_str = home_reply
                                    .get("error")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("no HOME activity installed");
                                let reply = serde_json::json!({
                                    "ok": false, "cmd": cmd, "code": code_str,
                                    "error": err_str,
                                });
                                protocol_write(&reply);
                                evidence.push(reply);
                                continue;
                            }
                            Ok(raydo_services::window_session::input_dispatch::InjectedGesture {
                                token: raydo_parcel::BinderId(0),
                                seqs: Vec::new(),
                                acks: Vec::new(),
                            })
                        }
                    }
                } else if shade_pull {
                    match control.submit(
                        serde_json::json!({
                            "cmd": "services",
                            "op": "ctl",
                            "id": "system.notifications",
                            "ctl_op": "open_shade",
                            "args": null,
                        }),
                        Duration::from_secs(10),
                    ) {
                        None => {
                            let reply = serde_json::json!({
                                "ok": false,
                                "cmd": cmd,
                                "code": "SERVICE_CONTROL_TIMEOUT",
                                "error": "the peer thread did not answer open_shade within 10 s",
                            });
                            protocol_write(&reply);
                            evidence.push(reply);
                            continue;
                        }
                        Some(ServiceControlReply {
                            reply: shade_reply,
                            ..
                        }) => {
                            if shade_reply.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                                Ok(raydo_services::window_session::input_dispatch::InjectedGesture {
                                    token: raydo_parcel::BinderId(0),
                                    seqs: Vec::new(),
                                    acks: Vec::new(),
                                })
                            } else if shade_reply.get("code").and_then(|v| v.as_str())
                                == Some("SERVICE_MODULE_REJECTED")
                            {
                                live.input.swipe_hold(
                                    swipe_from,
                                    swipe_to,
                                    swipe_duration,
                                    swipe_hold_duration,
                                    ack_wait,
                                )
                            } else {
                                let code = shade_reply
                                    .get("code")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("SHADE_UNAVAILABLE");
                                let error = shade_reply
                                    .get("error")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("the notification shade did not open");
                                let reply = serde_json::json!({
                                    "ok": false,
                                    "cmd": cmd,
                                    "code": code,
                                    "error": error,
                                });
                                protocol_write(&reply);
                                evidence.push(reply);
                                continue;
                            }
                        }
                    }
                } else {
                    match (cmd, key_code) {
                        ("tap", _) => live.input.tap(x, y, ack_wait),
                        ("long_press", _) => live
                            .input
                            .long_press(x, y, long_press_duration, ack_wait),
                        ("swipe", _) => live.input.swipe_hold(
                            swipe_from,
                            swipe_to,
                            swipe_duration,
                            swipe_hold_duration,
                            ack_wait,
                        ),
                        ("clear_text", _) => match try_guest_clear_text(
                            child,
                            live,
                            probe_state,
                            &mut guest_stdin,
                            ack_wait,
                        ) {
                            GuestClearResult::Cleared {
                                seq,
                                handled,
                                latency_us,
                            } => Ok(
                                raydo_services::window_session::input_dispatch::InjectedGesture {
                                    token: raydo_parcel::BinderId(0),
                                    seqs: vec![seq as u32],
                                    acks: vec![
                                        raydo_services::window_session::input_dispatch::InjectedAck {
                                            seq: seq as u32,
                                            handled,
                                            latency_us: Some(latency_us),
                                        },
                                    ],
                                },
                            ),
                            GuestClearResult::NoFocusedEditor { error, .. } => {
                                let reply = serde_json::json!({
                                    "ok": false,
                                    "cmd": cmd,
                                    "code": "INPUT_NOT_HANDLED",
                                    "error": format!(
                                        "clear: no editable focused field accepted the InputConnection: {error}"
                                    ),
                                    "no_focused_editor": true,
                                });
                                protocol_write(&reply);
                                evidence.push(reply);
                                continue;
                            }
                            GuestClearResult::Rejected { error, .. } => {
                                let reply = serde_json::json!({
                                    "ok": false,
                                    "cmd": cmd,
                                    "code": "INPUT_NOT_HANDLED",
                                    "error": format!("clear: {error}"),
                                    "no_focused_editor": false,
                                });
                                protocol_write(&reply);
                                evidence.push(reply);
                                continue;
                            }
                            GuestClearResult::Unavailable { reason } => {
                                Err(raydo_services::input_channel::ChannelError::Io(format!(
                                    "InputConnection clear unavailable: {reason}"
                                )))
                            }
                            GuestClearResult::Uncertain { code, reason } => {
                                let reply = serde_json::json!({
                                    "ok": false,
                                    "cmd": cmd,
                                    "code": code,
                                    "error": format!(
                                        "InputConnection clear did not confirm delivery: {reason}"
                                    ),
                                });
                                protocol_write(&reply);
                                evidence.push(reply);
                                continue;
                            }
                        },
                        ("type_text", _) => {
                            let text = text_arg.as_deref().unwrap_or_default();
                            if text.is_empty() {
                                live.input.type_text(text, ack_wait)
                            } else {
                                match try_guest_commit_text(
                                    child,
                                    live,
                                    probe_state,
                                    &mut guest_stdin,
                                    text,
                                    ack_wait,
                                ) {
                                    GuestCommitResult::Committed {
                                        seq,
                                        handled,
                                        latency_us,
                                        focus_class: _,
                                    } => Ok(
                                        raydo_services::window_session::input_dispatch::InjectedGesture {
                                            token: raydo_parcel::BinderId(0),
                                            seqs: vec![seq as u32],
                                            acks: vec![
                                                raydo_services::window_session::input_dispatch::InjectedAck {
                                                    seq: seq as u32,
                                                    handled,
                                                    latency_us: Some(latency_us),
                                                },
                                            ],
                                        },
                                    ),
                                    GuestCommitResult::NoFocusedEditor { focus_class, error } => {
                                        no_focused_editor = true;
                                        if text.is_ascii() {
                                            live.input.type_text(text, ack_wait)
                                        } else {
                                            let suffix = focus_class
                                                .map(|cls| format!(" (focused={cls})"))
                                                .unwrap_or_default();
                                            let reply = serde_json::json!({
                                                "ok": false,
                                                "cmd": cmd,
                                                "code": "INPUT_UNAVAILABLE",
                                                "error": format!(
                                                    "InputConnection.commitText failed for non-ASCII text{suffix}: {error}"
                                                ),
                                            });
                                            protocol_write(&reply);
                                            evidence.push(reply);
                                            continue;
                                        }
                                    }
                                    GuestCommitResult::Rejected { focus_class, error } => {
                                        if text.is_ascii() {
                                            live.input.type_text(text, ack_wait)
                                        } else {
                                            let suffix = focus_class
                                                .map(|cls| format!(" (focused={cls})"))
                                                .unwrap_or_default();
                                            let reply = serde_json::json!({
                                                "ok": false,
                                                "cmd": cmd,
                                                "code": "INPUT_UNAVAILABLE",
                                                "error": format!(
                                                    "InputConnection.commitText failed for non-ASCII text{suffix}: {error}"
                                                ),
                                            });
                                            protocol_write(&reply);
                                            evidence.push(reply);
                                            continue;
                                        }
                                    }
                                    GuestCommitResult::Unavailable { reason } => {
                                        if text.is_ascii() {
                                            live.input.type_text(text, ack_wait)
                                        } else {
                                            let reply = serde_json::json!({
                                                "ok": false,
                                                "cmd": cmd,
                                                "code": "INPUT_UNAVAILABLE",
                                                "error": format!(
                                                    "InputConnection.commitText unavailable for non-ASCII text: {reason}"
                                                ),
                                            });
                                            protocol_write(&reply);
                                            evidence.push(reply);
                                            continue;
                                        }
                                    }
                                    GuestCommitResult::Uncertain { code, reason } => {
                                        let reply = serde_json::json!({
                                            "ok": false,
                                            "cmd": cmd,
                                            "code": code,
                                            "error": format!(
                                                "InputConnection.commitText did not confirm delivery: {reason}"
                                            ),
                                        });
                                        protocol_write(&reply);
                                        evidence.push(reply);
                                        continue;
                                    }
                                }
                            }
                        }
                        (_, Some(code)) => live.input.key(code, ack_wait),
                        _ => unreachable!(),
                    }
                };
                let injected = match injected {
                    Ok(injected) => {
                        trace_host(
                            probe_state,
                            &format!(
                                "{cmd} acks_returned total_ms={} seqs={:?} acks={:?}",
                                injection_started.elapsed().as_millis(),
                                injected.seqs,
                                injected
                                    .acks
                                    .iter()
                                    .map(|a| (a.seq, a.handled, a.latency_us))
                                    .collect::<Vec<_>>()
                            ),
                        );
                        injected
                    }
                    Err(error) => {
                        let reply = serde_json::json!({
                            "ok": false, "cmd": cmd, "code": "INPUT_UNAVAILABLE",
                            "error": format!("the real InputChannel accepted no gesture: {error}"),
                            "live_tokens": live.input.live_tokens(),
                        });
                        protocol_write(&reply);
                        evidence.push(reply);
                        continue;
                    }
                };
                // P1: the gesture's own FINISHED latency (stale acks are
                // filtered out in InputHost::collect, so this is publish ->
                // matching FINISHED, not the window-attach time).
                let ack_ms = injected
                    .acks
                    .iter()
                    .filter_map(|ack| ack.latency_us)
                    .map(|us| us / 1000)
                    .max()
                    .unwrap_or(0);
                let (u_baseline, _) = latest_unsupported(probe_state);
                // P12b: per-request strict/fast deadline, default = the engine's
                // long-standing frame wait.
                let settle_timeout = request_settle_timeout(&request, frame_wait);
                // REL3H: only a strict input whose *every* event came back
                // acknowledged unhandled can settle as "unhandled input".
                // REL3H2: the floor of that rule is the newest probe sample at
                // this moment - *after* every ack of this gesture had arrived -
                // because a sample taken earlier may have been taken before the
                // UI thread ran the handler (see [`UnhandledSettleGate`]).
                let unhandled_ack_floor = (mode == SettleMode::Strict
                    && every_event_acked_unhandled(&injected.seqs, &injected.acks))
                .then(|| {
                    latest_probe(probe_state)
                        .map(|sample| sample.seq)
                        .unwrap_or(p0)
                });
                // BACKSETTLE: the window forest as it is **now** - every ack of
                // this gesture has arrived (the collect above returned), so a
                // top-window change observed later is this gesture's, and one
                // that already happened is not. Strict inputs only: `fast` has
                // no re-show rule.
                let window_reshown = (mode == SettleMode::Strict).then(|| window_forest(live));
                let mut ctx = SettleContext {
                    guest_stdin: &mut guest_stdin,
                    secondary,
                    pending_spawns: Some(&pending_spawns),
                };
                let settle_deadline = Instant::now() + settle_timeout;
                let (settled, bound_frame) = loop {
                    let settled = wait_for_settled_observation(
                        child,
                        cgroup,
                        live,
                        probe_state,
                        &mut ctx,
                        settle_deadline,
                        g0,
                        p0,
                        baseline_hash,
                        mode,
                        baseline_probe.clone(),
                        publish_epoch_ms,
                        None,
                        unhandled_ack_floor,
                        (!is_home_key && injected.token.0 != 0)
                            .then_some((injected.token, removal_mark)),
                        window_reshown.clone(),
                    );
                    let mut bound = match settled {
                        SettleEnd::Settled(bound) if !bound.timing.task_finished => bound,
                        other => break (other, None),
                    };
                    let (block, frame) =
                        read_bound(live, &bound.probe, |state| state.capture_latest());
                    if mode == SettleMode::Strict {
                        bound.timing.pixels_changed = baseline_hash
                            .zip(frame.as_ref())
                            .map(|(before, frame)| frame.change_hash != before);
                    }
                    if Instant::now() >= settle_deadline {
                        let end = SettleEnd::Timeout {
                            generation: bound.generation,
                            probe_seq: bound.probe.seq,
                            timing: SettleTiming {
                                bound: "timeout",
                                reason: Some(
                                    block
                                        .map(str::to_string)
                                        .unwrap_or_else(|| "deadline".to_string()),
                                ),
                                ..bound.timing
                            },
                        };
                        break (end, None);
                    }
                    let Some(_reason) = block else {
                        break (SettleEnd::Settled(bound), frame);
                    };
                };
                let (settled_probe, g1, p1, settle_timing) = match settled {
                    SettleEnd::Settled(settled) => (
                        Some(settled.probe.clone()),
                        settled.generation,
                        settled.probe.seq,
                        settled.timing,
                    ),
                    SettleEnd::Timeout {
                        generation,
                        probe_seq,
                        timing,
                    } => (None, generation, probe_seq, timing),
                    SettleEnd::Unsupported(marker) => {
                        let reply = serde_json::json!({
                            "ok": false, "cmd": cmd, "code": "UNSUPPORTED_ANDROID_API",
                            // The guest's own `detail` is part of the message: the
                            // host turns it into a situation-specific hint (an
                            // implicit-intent `startActivity` has no Settings/browser
                            // to reach, which is a different next action from "this
                            // launcher has no second Activity").
                            "error": format!(
                                "the app called {} and the launcher has no multi-Activity path; the guest stayed alive and no Activity was fabricated{}",
                                marker.get("call").and_then(|v| v.as_str()).unwrap_or("startActivity"),
                                marker
                                    .get("detail")
                                    .and_then(|v| v.as_str())
                                    .map(|detail| format!(" ({detail})"))
                                    .unwrap_or_default()
                            ),
                            "unsupported": marker,
                            "gesture": {"seqs": injected.seqs, "token": format!("{:#x}", injected.token.0)},
                        });
                        protocol_write(&reply);
                        evidence.push(reply);
                        continue;
                    }
                    SettleEnd::GuestExited(status) => {
                        // Prefer a structured marker that arrived in the same
                        // tick the guest died.
                        let (seq, marker) = latest_unsupported(probe_state);
                        if seq > u_baseline {
                            let reply = serde_json::json!({
                                "ok": false, "cmd": cmd, "code": "UNSUPPORTED_ANDROID_API",
                                "error": format!(
                                    "the app called {} and the launcher has no multi-Activity path{}",
                                    marker.as_ref().and_then(|m| m.get("call")).and_then(|v| v.as_str())
                                        .unwrap_or("startActivity"),
                                    marker
                                        .as_ref()
                                        .and_then(|m| m.get("detail"))
                                        .and_then(|v| v.as_str())
                                        .map(|detail| format!(" ({detail})"))
                                        .unwrap_or_default()
                                ),
                                "unsupported": marker,
                                "gesture": {"seqs": injected.seqs, "token": format!("{:#x}", injected.token.0)},
                            });
                            protocol_write(&reply);
                            evidence.push(reply);
                            continue;
                        }
                        let reply = guest_exit_reply(
                            cmd,
                            format!(
                                "the guest ended after the gesture without a settled frame (status {status})"
                            ),
                            probe_state,
                            Some(status),
                            serde_json::json!({
                                "gesture": {"seqs": injected.seqs, "token": format!("{:#x}", injected.token.0)},
                            }),
                        );
                        protocol_write(&reply);
                        evidence.push(reply);
                        write_session_evidence(out, &evidence);
                        return Ok(SessionEnd {
                            status: Some(status),
                            clean: false,
                            timed_out: false,
                        });
                    }
                };
                trace_host(
                    probe_state,
                    &format!(
                        "{cmd} settle_done after_ms={} settled={} mode={}",
                        injection_started.elapsed().as_millis(),
                        settled_probe.is_some(),
                        settle_timing.mode.as_str()
                    ),
                );
                // The window this gesture went to is gone (dialog dismissed, task
                // finished): the host's fact, checked against the *delivered*
                // token only.
                let window_removed = injected.token.0 != 0
                    && live
                        .input
                        .window_removed_since(injected.token, removal_mark);
                if window_removed {
                    trace_host(
                        probe_state,
                        &format!(
                            "{cmd} delivered window {:#x} was removed within the step",
                            injected.token.0
                        ),
                    );
                }
                if settled_probe.is_none() {
                    // P12b: a settle timeout is still an observation. Return the
                    // latest tree and C1 frame identity with `settled:false` so
                    // an agent can use what is on screen; `raydo_assert`/verify
                    // refuse it as evidence. When there is no probe at all there
                    // is nothing honest to return, so that stays NO_FRESH_FRAME.
                    let Some(latest) = latest_probe(probe_state) else {
                        let reply = serde_json::json!({
                            "ok": false, "cmd": cmd, "code": "NO_FRESH_FRAME",
                            "error": format!(
                                "{cmd} {gesture_label} completed no settled observation within {} ms \
                                 (c1_generation {g0} -> {g1}, probe_seq {p0} -> {p1}) and the \
                                 in-guest probe has produced no sample",
                                settle_timeout.as_millis()
                            ),
                            "gesture": {
                                "seqs": injected.seqs,
                                "acks": injected.acks.iter().map(|a| serde_json::json!({
                                    "seq": a.seq, "handled": a.handled, "latency_us": a.latency_us,
                                })).collect::<Vec<_>>(),
                                "token": format!("{:#x}", injected.token.0),
                                "window_removed": window_removed,
                                "no_focused_editor": no_focused_editor,
                            },
                            "settle": settle_timing.to_json(false, ack_ms),
                        });
                        protocol_write(&reply);
                        evidence.push(reply);
                        continue;
                    };
                    let capture = match capture_c1(live, frames_dir, &mut captures) {
                        Ok(capture) => capture,
                        Err(error) => {
                            let code = if is_disk_full(&error) {
                                "HOST_DISK_FULL"
                            } else {
                                "INTERNAL"
                            };
                            let reply = serde_json::json!({
                                "ok": false, "cmd": cmd, "code": code,
                                "retryable": is_disk_full(&error),
                                "error": format!("cannot write the C1 capture: {error}"),
                            });
                            protocol_write(&reply);
                            evidence.push(reply);
                            continue;
                        }
                    };
                    let mut reply = match &capture {
                        Some(capture) => {
                            last_capture = Some(capture.baseline);
                            capture.fields()
                        }
                        None => serde_json::json!({
                            "frame_seq": captures,
                            "capture_source": CAPTURE_SOURCE,
                            "frame_identity": "no C1 buffer has been stored yet",
                        }),
                    };
                    let map = reply.as_object_mut().expect("timeout reply is an object");
                    map.insert("ok".into(), serde_json::json!(true));
                    map.insert("cmd".into(), serde_json::json!(cmd));
                    map.insert("settled".into(), serde_json::json!(false));
                    map.insert("bound".into(), serde_json::json!("timeout"));
                    map.insert("tree".into(), latest.tree.clone());
                    map.insert("probe_seq".into(), serde_json::json!(latest.seq));
                    map.insert("probe_at_ms".into(), serde_json::json!(latest.at_ms));
                    if let Some(activity) = latest.activity.as_deref().filter(|a| !a.is_empty()) {
                        map.insert("activity".into(), serde_json::json!(activity));
                    }
                    map.insert(
                        "gesture".into(),
                        serde_json::json!({
                            "seqs": injected.seqs,
                            "acks": injected.acks.iter().map(|a| serde_json::json!({
                                "seq": a.seq, "handled": a.handled, "latency_us": a.latency_us,
                            })).collect::<Vec<_>>(),
                            "token": format!("{:#x}", injected.token.0),
                            "window_removed": window_removed,
                            "no_focused_editor": no_focused_editor,
                        }),
                    );
                    let mut settle_json = settle_timing.to_json(false, ack_ms);
                    let health = probe_health_json(probe_state);
                    insert_settle_diagnostics(&mut settle_json, &latest);
                    if on_keyboard {
                        note_keyboard_touch(&mut settle_json);
                    }
                    if let Some(set) = settle_json.as_object_mut() {
                        set.insert("probe".into(), health.clone());
                    }
                    map.insert("settle".into(), settle_json);
                    map.insert("probe".into(), health);
                    map.insert(
                        "warning".into(),
                        serde_json::json!(format!(
                            "strict settle timed out after {} ms (reason: {}); the tree and frame \
                             identity are the latest observed state, not a settled one, and this is \
                             not assertion evidence",
                            settle_timeout.as_millis(),
                            settle_timing.reason.as_deref().unwrap_or("timeout"),
                        )),
                    );
                    let new_prompts: Vec<serde_json::Value> = live
                        .prompts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .since(prompt_cursor)
                        .into_iter()
                        .map(|p| p.to_json())
                        .collect();
                    if !new_prompts.is_empty() {
                        map.insert("capability_prompts".into(), serde_json::json!(new_prompts));
                    }
                    protocol_write(&reply);
                    evidence.push(reply);
                    continue;
                }
                let capture = match write_capture(bound_frame, frames_dir, &mut captures) {
                    // ROT8b: a finished task never publishes a capture, even if
                    // the compositor still holds a stale buffer of the
                    // destroyed window (it would be the dead window's pixels
                    // under a new frame id).
                    Ok(_) if settle_timing.task_finished => {
                        // ROT8: the app's last window is gone, so the
                        // compositor holds no layer and there is no frame to
                        // bind. The step is proven by the guest's STATE (task
                        // finished, empty window forest), not by a frame; none
                        // is invented.
                        let probe = settled_probe.expect("settled probe checked above");
                        // The logical frame id advances (as on every pixel-less
                        // tree reply, P9) so the observation is ordered after
                        // the previous one; no buffer is claimed.
                        captures += 1;
                        let mut reply = serde_json::json!({
                            "ok": true, "cmd": cmd,
                            "frame_seq": captures,
                            "pixels": false,
                            "capture_source": CAPTURE_SOURCE,
                            "frame_identity": "no frame: the app's task finished and no window layer remains",
                            "window_gone": true,
                            "task_finished": true,
                            "tree": probe.tree.clone(),
                            "probe_seq": probe.seq,
                            "probe_at_ms": probe.at_ms,
                            "gesture": {
                                "x": x, "y": y,
                                "seqs": injected.seqs,
                                "acks": injected.acks.iter().map(|a| serde_json::json!({
                                    "seq": a.seq, "handled": a.handled, "latency_us": a.latency_us,
                                })).collect::<Vec<_>>(),
                                "token": format!("{:#x}", injected.token.0),
                                "window_removed": window_removed,
                                "no_focused_editor": no_focused_editor,
                                "new_buffer_generation": g1,
                                "new_probe_seq": p1,
                            },
                            "settle": settle_timing.to_json(true, ack_ms),
                        });
                        attach_probe_activity(&mut reply, probe.activity.as_deref());
                        let new_prompts: Vec<serde_json::Value> = live
                            .prompts
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .since(prompt_cursor)
                            .into_iter()
                            .map(|p| p.to_json())
                            .collect();
                        if !new_prompts.is_empty() {
                            if let Some(obj) = reply.as_object_mut() {
                                obj.insert(
                                    "capability_prompts".into(),
                                    serde_json::json!(new_prompts),
                                );
                            }
                        }
                        protocol_write(&reply);
                        evidence.push(serde_json::json!({
                            "cmd": cmd, "ok": true, "window_gone": true,
                            "frame_seq": captures,
                            "probe_seq": probe.seq, "x": x, "y": y,
                            "handled": injected.acks.iter().map(|a| a.handled).collect::<Vec<_>>(),
                        }));
                        continue;
                    }
                    Ok(Some(capture)) => capture,
                    Ok(None) => {
                        let crash_deadline = Instant::now() + Duration::from_millis(150);
                        let (status, crashed) = loop {
                            let status = child.try_wait().ok().flatten();
                            let crashed = probe_state
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .guest_launch
                                .get(&0)
                                .is_some_and(|record| record.instance == 0);
                            if status.is_some() || crashed || Instant::now() >= crash_deadline {
                                break (status, crashed);
                            }
                            std::thread::sleep(Duration::from_millis(2));
                        };
                        if status.is_some() || crashed {
                            let reply = guest_exit_reply(
                                cmd,
                                format!(
                                    "the guest ended after the gesture with no C1 buffer (status {})",
                                    status
                                        .map(|s| s.to_string())
                                        .unwrap_or_else(|| "none".to_string())
                                ),
                                probe_state,
                                status,
                                serde_json::json!({
                                    "gesture": {"seqs": injected.seqs, "token": format!("{:#x}", injected.token.0)},
                                }),
                            );
                            protocol_write(&reply);
                            evidence.push(reply);
                            write_session_evidence(out, &evidence);
                            return Ok(SessionEnd {
                                status,
                                clean: false,
                                timed_out: false,
                            });
                        }
                        let reply = serde_json::json!({
                            "ok": false, "cmd": cmd, "code": "NO_FRESH_FRAME",
                            "error": "the guest reported a new frame but C1 stored no buffer",
                        });
                        protocol_write(&reply);
                        evidence.push(reply);
                        continue;
                    }
                    Err(error) => {
                        // W43: a full disk is a host condition, not an app or
                        // engine bug: name it and mark it retryable.
                        let code = if is_disk_full(&error) {
                            "HOST_DISK_FULL"
                        } else {
                            "INTERNAL"
                        };
                        let reply = serde_json::json!({
                            "ok": false, "cmd": cmd, "code": code,
                            "retryable": is_disk_full(&error),
                            "error": format!("cannot write the C1 capture: {error}"),
                        });
                        protocol_write(&reply);
                        evidence.push(reply);
                        continue;
                    }
                };
                last_capture = Some(capture.baseline);
                let probe = settled_probe.expect("settled probe checked above");
                let mut reply = capture.fields();
                let map = reply.as_object_mut().expect("capture fields are an object");
                map.insert("ok".into(), serde_json::json!(true));
                map.insert("cmd".into(), serde_json::json!(cmd));
                map.insert("tree".into(), probe.tree.clone());
                map.insert("probe_seq".into(), serde_json::json!(probe.seq));
                map.insert("probe_at_ms".into(), serde_json::json!(probe.at_ms));
                if let Some(activity) = probe.activity.as_deref().filter(|a| !a.is_empty()) {
                    map.insert("activity".into(), serde_json::json!(activity));
                }
                map.insert(
                    "gesture".into(),
                    serde_json::json!({
                        "x": x, "y": y,
                        "seqs": injected.seqs,
                        "acks": injected.acks.iter().map(|a| serde_json::json!({
                            "seq": a.seq, "handled": a.handled, "latency_us": a.latency_us,
                        })).collect::<Vec<_>>(),
                        "token": format!("{:#x}", injected.token.0),
                        "window_removed": window_removed,
                        "no_focused_editor": no_focused_editor,
                        "new_buffer_generation": g1,
                        "new_probe_seq": p1,
                    }),
                );
                let mut settle_json = settle_timing.to_json(true, ack_ms);
                if on_keyboard {
                    note_keyboard_touch(&mut settle_json);
                }
                map.insert("settle".into(), settle_json);
                let new_prompts: Vec<serde_json::Value> = live
                    .prompts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .since(prompt_cursor)
                    .into_iter()
                    .map(|p| p.to_json())
                    .collect();
                if !new_prompts.is_empty() {
                    map.insert("capability_prompts".into(), serde_json::json!(new_prompts));
                }
                protocol_write(&reply);
                evidence.push(serde_json::json!({
                    "cmd": cmd, "ok": true, "frame_seq": capture.seq,
                    "buffer_generation": capture.generation,
                    "frame_number": capture.frame_number,
                    "probe_seq": probe.seq,
                    "x": x, "y": y,
                    "handled": injected.acks.iter().map(|a| a.handled).collect::<Vec<_>>(),
                    "png": capture.path.display().to_string(),
                }));
            }
            "logs" if request.get("since").is_some() => {
                let since = request["since"].as_u64().unwrap_or(0);
                let (entries, stats) = logd.since(since);
                protocol_write(&serde_json::json!({
                    "ok": true, "cmd": "logs",
                    "total": stats.total,
                    "dropped": stats.dropped,
                    "entries": entries,
                }));
            }
            "logs" => {
                // W22: the guest's own logd sink, snapshotted live. The CLI maps
                // an entry's absolute ordinal to `LogRecord.seq`; entries are
                // guest-asserted (docs/SANDBOX_CERTIFICATION.md §7) and never
                // justify a pass on an untrusted run.
                // The live `logs/logcat.txt` mirror is that file's only
                // writer: flush it here and name it so the CLI never rewrites
                // (and truncates) the file under the mirror's open handle.
                logd.flush_logcat_mirror();
                let live_logcat_mirror = logd.live_logcat_mirror().map(|p| p.display().to_string());
                let entries = logd.snapshot();
                let stats = logd.stats();
                let reply = serde_json::json!({
                    "ok": true, "cmd": "logs",
                    "total": stats.total,
                    "kept": entries.len(),
                    "dropped": stats.dropped,
                    "cap": stats.cap,
                    "live_logcat_mirror": live_logcat_mirror,
                    "entries": entries,
                });
                protocol_write(&reply);
                evidence.push(serde_json::json!({
                    "cmd": "logs", "ok": true,
                    "total": stats.total, "kept": entries.len(), "dropped": stats.dropped,
                }));
            }
            // MPROC1: the session control op (`raydo_service_ctl`). The capture
            // target is a session service, so the agent reads and scripts it
            // through here: `{cmd:"ctl", module:"intents", op:"last"|"list"|
            // "clear"|"result"}`. It never fabricates a handler: a capture says
            // `handled_by:"captured"`.
            "ctl" => {
                let reply = session_ctl(
                    &request,
                    live,
                    &staging,
                    secondary,
                    control,
                    &pending_spawns,
                    probe_state,
                    frame_wait,
                );
                protocol_write(&reply);
                evidence.push(reply);
            }
            "reset" => {
                let reply = serde_json::json!({
                    "ok": false, "cmd": "reset", "code": "UNSUPPORTED_ANDROID_API",
                    "error": "the guest session cannot reset itself; the CLI relaunches the Activity in a fresh guest process for reset",
                });
                protocol_write(&reply);
                evidence.push(reply);
            }
            "close" => {
                let reply = serde_json::json!({
                    "ok": true, "cmd": "close",
                    "frame_seq": captures,
                    "capture_source": CAPTURE_SOURCE,
                });
                protocol_write(&reply);
                evidence.push(reply);
                clean = true;
                break;
            }
            other => {
                let reply = serde_json::json!({
                    "ok": false, "cmd": other, "code": "UNSUPPORTED_ANDROID_API",
                    "error": format!("the live launch session has no `{other}` command"),
                });
                protocol_write(&reply);
                evidence.push(reply);
            }
        }
    }
    kill_guest(child, cgroup);
    write_session_evidence(out, &evidence);
    Ok(SessionEnd {
        status: child.try_wait().ok().flatten(),
        clean,
        timed_out,
    })
}

// ----------------------------------------------------------------- PNG encoder
//
// `raydo-art` deliberately has no image dependency (the render path uses the
// guest's own Bitmap encoder). A live capture has no guest-side bitmap, so a
// minimal RGBA8 PNG writer lives here: real deflate (fdeflate, the fast deflate
// tuned for PNG) over a per-row adaptive Sub/Up filter, real CRC32/Adler-32.
// Deterministic and byte-checkable.
//
// ADR-0027 #6: the encoder used to write zlib *stored* blocks with filter 0 —
// pixel-exact but 10 371 258 B for a 1080x2400 frame, so every capture wrote
// (and hashed) 9.9 MB. Same pixels, real deflate: ~80 KB (measured on the
// counter/form-validation/dialog-menu frames), and the encode is *faster* than
// the stored-block framing it replaces because the 9.9 MB write+MD5 is gone.
// The file stays losslessly exact: pixel assertions decode it, so the bytes
// inside are unchanged.

/// PNG filter types this encoder emits: 1 = Sub, 2 = Up.
const FILTER_SUB: u8 = 1;
const FILTER_UP: u8 = 2;

/// Every Nth byte is sampled when choosing a row's filter (SHOTZ: `step_by`
/// sampling picks the same filter as the exhaustive sum for these frames at
/// ~1/8 the cost, so the choice costs ~0.05 ms instead of ~0.4 ms per row).
const FILTER_SAMPLE_STEP: usize = 8;

/// Filtered rows are handed to the deflater in blocks of this size, so `rgba`
/// is never copied into a frame-sized buffer and the deflater is called ~160
/// times per frame instead of once per row.
const DEFLATE_BLOCK: usize = 64 * 1024;

/// IDAT payloads are emitted in chunks of at most this size. A real frame's
/// zlib stream is ~80 KB (one chunk); the size keeps the 12-byte-per-chunk
/// framing irrelevant even for the stored-block floor.
const IDAT_CHUNK: usize = 1 << 20;

/// The buffered encoder, `#[cfg(test)]` only: the reference the streamed
/// encoder is compared against.
#[cfg(test)]
fn encode_png_rgba(width: u32, height: u32, stride: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(128 * 1024);
    encode_png_rgba_stream(width, height, stride, rgba, |bytes| {
        out.extend_from_slice(bytes)
    });
    out
}

/// Encode the frame and hand its bytes to `sink` as they are produced.
///
/// The caller writes and hashes the PNG in the same pass (P2), so the finished
/// file is never held in memory as a second copy: the sink sees the signature,
/// the header, each IDAT chunk and the trailer in order.
fn encode_png_rgba_stream<S: FnMut(&[u8])>(
    width: u32,
    height: u32,
    stride: u32,
    rgba: &[u8],
    mut sink: S,
) {
    encode_png_rgba_into(width, height, stride, rgba, &mut sink)
}

fn encode_png_rgba_into(
    width: u32,
    height: u32,
    stride: u32,
    rgba: &[u8],
    sink: &mut dyn FnMut(&[u8]),
) {
    let t0 = m5_now_us();
    let row = (width as usize).saturating_mul(4);
    let stride_bytes = (stride as usize).saturating_mul(4);
    sink(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA, no interlace
    png_chunk(sink, b"IHDR", &ihdr, crc32);

    // Filter + deflate. The zlib stream is deflated into a small buffer (~80 KB
    // at 1080x2400) and then written as one or more IDAT chunks: the row that
    // is filtered lives in `row_buf`, and only the compressed bytes are held.
    let t_filter = m5_now_us();
    let mut zlib: Vec<u8> = Vec::with_capacity(row.saturating_mul(height as usize) / 64 + 4096);
    {
        let mut deflater = fdeflate::Compressor::new(&mut zlib).expect("fdeflate header");
        let mut prev = vec![0u8; row];
        let mut cur = vec![0u8; row];
        let mut block: Vec<u8> = Vec::with_capacity(DEFLATE_BLOCK + row + 1);
        for y in 0..height as usize {
            let start = y.saturating_mul(stride_bytes);
            let end = start.saturating_add(row);
            if end <= rgba.len() {
                cur.copy_from_slice(&rgba[start..end]);
            } else if start < rgba.len() {
                // A row whose end is past the buffer is zero-padded, exactly as
                // the stored-block encoder did: the frame is never refused for a
                // short last row.
                let have = rgba.len() - start;
                cur[..have].copy_from_slice(&rgba[start..]);
                cur[have..].fill(0);
            } else {
                cur.fill(0);
            }
            // Filter straight into the deflate block: `block` gets the filter
            // byte and then the deltas, so no row-sized scratch buffer and no
            // second copy of the row exist.
            let kind = choose_filter(&cur, &prev);
            block.push(kind);
            let base = block.len();
            block.resize(base + row, 0);
            let deltas = &mut block[base..];
            if kind == FILTER_SUB {
                for i in 0..row {
                    let left = if i >= 4 { cur[i - 4] } else { 0 };
                    deltas[i] = cur[i].wrapping_sub(left);
                }
            } else {
                for i in 0..row {
                    deltas[i] = cur[i].wrapping_sub(prev[i]);
                }
            }
            if block.len() >= DEFLATE_BLOCK {
                deflater.write_data(&block).expect("fdeflate write");
                block.clear();
            }
            std::mem::swap(&mut prev, &mut cur);
        }
        if !block.is_empty() {
            deflater.write_data(&block).expect("fdeflate write");
            block.clear();
        }
        deflater.finish().expect("fdeflate finish");
    }
    // Never worse than the stored blocks this replaced: deflate cannot expand
    // *real* UI frames (they shrink ~130x), but a pathological high-entropy
    // frame would (fixed-Huffman overhead), so the stored layout is the floor.
    let filtered_len = row.saturating_add(1).saturating_mul(height as usize);
    let stored_len = 2 + filtered_len.div_ceil(65_535) * 5 + filtered_len + 4;
    // Compare what the file would cost, including the per-IDAT-chunk framing
    // (12 bytes each): the choice is about the artifact, not the stream.
    let framed = |len: usize| len + 12 * len.max(1).div_ceil(IDAT_CHUNK);
    let mut fallback = false;
    if framed(zlib.len()) > framed(stored_len) {
        zlib.clear();
        zlib_stored_rows(&mut zlib, width, height, stride, rgba);
        fallback = true;
    }
    let t_deflate = m5_now_us();
    m5_trace(
        "art.encode_deflate",
        t_filter,
        t_deflate,
        &format!(
            "fdeflate={} zlib_bytes={} row_filter=sample{FILTER_SAMPLE_STEP}",
            if fallback { 0 } else { 1 },
            zlib.len()
        ),
    );
    m5_trace("art.encode_filter", t0, t_filter, "streamed=1");
    for chunk in zlib.chunks(IDAT_CHUNK) {
        png_chunk(sink, b"IDAT", chunk, crc32);
    }
    m5_trace(
        "art.encode_idat_chunk",
        t_deflate,
        m5_now_us(),
        &format!(
            "chunks={} body_bytes={}",
            zlib.len().div_ceil(IDAT_CHUNK),
            zlib.len()
        ),
    );
    png_chunk(sink, b"IEND", &[], crc32);
    m5_trace(
        "art.encode_total",
        t0,
        m5_now_us(),
        &format!("png_bytes={}", zlib.len()),
    );
}

/// The stored-block zlib stream for a frame: filter 0 per row, no compression.
///
/// Only used as the floor for a frame deflate cannot shrink (and by the tests
/// as the pre-SHOTZ baseline). It reads rows straight out of `rgba` in 64 KiB
/// blocks with the same zero-padding rule as the encoder, so it never holds a
/// frame-sized buffer.
fn zlib_stored_rows(out: &mut Vec<u8>, width: u32, height: u32, stride: u32, rgba: &[u8]) {
    let row = (width as usize).saturating_mul(4);
    let stride_bytes = (stride as usize).saturating_mul(4);
    let filtered_row = row.saturating_add(1);
    let filtered_len = filtered_row.saturating_mul(height as usize);
    out.extend_from_slice(&[0x78, 0x01]);
    let mut adler = Adler32::new();
    let mut block: Vec<u8> = Vec::with_capacity(65_535);
    let mut offset = 0usize;
    while offset < filtered_len {
        let len = (filtered_len - offset).min(65_535);
        let final_block = offset + len == filtered_len;
        block.clear();
        block.push(u8::from(final_block));
        block.extend_from_slice(&(len as u16).to_le_bytes());
        block.extend_from_slice(&(!(len as u16)).to_le_bytes());
        for index in offset..offset + len {
            if filtered_row == 0 {
                block.push(0);
                continue;
            }
            let y = index / filtered_row;
            let within = index % filtered_row;
            let byte = if within == 0 {
                0
            } else {
                let at = y.saturating_mul(stride_bytes).saturating_add(within - 1);
                if y < height as usize && within - 1 < row && at < rgba.len() {
                    rgba[at]
                } else {
                    0
                }
            };
            block.push(byte);
        }
        adler.update(&block[5..]);
        out.extend_from_slice(&block);
        offset += len;
    }
    out.extend_from_slice(&adler.finish().to_be_bytes());
}

/// Pick the PNG filter for one row: Sub (1) or Up (2), whichever leaves the
/// smaller sum of absolute deltas over a sampled subset of the row.
///
/// Sampling is what makes the choice nearly free. On the four real frames this
/// was measured on (counter, form-validation, dialog-menu, text-input) the
/// sampled choice produced the same decision as the exhaustive sum and the same
/// PNG size to within 4 % (`results/handoff/SHOTZ.md`).
fn choose_filter(cur: &[u8], prev: &[u8]) -> u8 {
    let mut sub = 0u64;
    let mut up = 0u64;
    for i in (0..cur.len()).step_by(FILTER_SAMPLE_STEP) {
        let left = if i >= 4 { cur[i - 4] } else { 0 };
        sub += (cur[i].wrapping_sub(left) as i8).unsigned_abs() as u64;
        up += (cur[i].wrapping_sub(prev[i]) as i8).unsigned_abs() as u64;
    }
    if sub <= up {
        FILTER_SUB
    } else {
        FILTER_UP
    }
}

/// The historic catch encoder: filter 0 per row, zlib stored blocks.
///
/// Kept under `cfg(test)` as the A/B baseline the new encoder is measured
/// against (`png_encoder_candidates_on_real_frames`), so the "before" numbers in
/// `results/handoff/SHOTZ.md` come from the code v0.2.0 shipped, not from a
/// separate tool.
#[cfg(test)]
fn encode_png_stored_stream<S: FnMut(&[u8])>(
    width: u32,
    height: u32,
    stride: u32,
    rgba: &[u8],
    mut sink: S,
) {
    let row = (width as usize).saturating_mul(4);
    let stride_bytes = (stride as usize).saturating_mul(4);
    let filtered_len = row.saturating_add(1).saturating_mul(height as usize);
    sink(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    png_chunk(&mut sink, b"IHDR", &ihdr, crc32);
    let block_count = filtered_len.div_ceil(65_535);
    let idat_len = 2 + block_count * 5 + filtered_len + 4;
    sink(&(idat_len as u32).to_be_bytes());
    sink(b"IDAT");
    let mut crc = Crc32Stream::new();
    crc.update(b"IDAT");
    sink(&[0x78, 0x01]);
    crc.update(&[0x78, 0x01]);
    let mut adler = Adler32::new();
    let mut bytes = Vec::with_capacity(filtered_len + block_count * 5);
    for y in 0..height as usize {
        let start = y.saturating_mul(stride_bytes);
        let end = start.saturating_add(row);
        bytes.push(0);
        if end <= rgba.len() {
            bytes.extend_from_slice(&rgba[start..end]);
        } else if start < rgba.len() {
            let have = rgba.len() - start;
            bytes.extend_from_slice(&rgba[start..start + have]);
            bytes.resize(bytes.len() + (row - have), 0);
        } else {
            bytes.resize(bytes.len() + row, 0);
        }
    }
    adler.update(&bytes);
    let mut offset = 0usize;
    while offset < filtered_len {
        let len = (filtered_len - offset).min(65_535);
        let final_block = offset + len == filtered_len;
        let mut header = [0u8; 5];
        header[0] = if final_block { 1 } else { 0 };
        header[1..3].copy_from_slice(&(len as u16).to_le_bytes());
        header[3..5].copy_from_slice(&(!(len as u16)).to_le_bytes());
        sink(&header);
        crc.update(&header);
        sink(&bytes[offset..offset + len]);
        crc.update(&bytes[offset..offset + len]);
        offset += len;
    }
    let adler = adler.finish().to_be_bytes();
    sink(&adler);
    crc.update(&adler);
    sink(&crc.finish().to_be_bytes());
    png_chunk(&mut sink, b"IEND", &[], crc32);
}

fn png_chunk(sink: &mut dyn FnMut(&[u8]), kind: &[u8; 4], body: &[u8], crc32: fn(&[u8]) -> u32) {
    sink(&(body.len() as u32).to_be_bytes());
    sink(kind);
    sink(body);
    let t_crc = m5_now_us();
    let crc = if body.is_empty() {
        crc32(kind)
    } else {
        // CRC-32 is linear over the concatenation: run it over the kind and
        // continue over the body, so the body is not copied into a third buffer.
        let mut crc = Crc32Stream::new();
        crc.update(kind);
        crc.update(body);
        crc.finish()
    };
    let label = String::from_utf8_lossy(kind).to_string();
    m5_trace(
        "art.encode_crc32",
        t_crc,
        m5_now_us(),
        &format!("chunk={label} body_bytes={}", body.len()),
    );
    sink(&crc.to_be_bytes());
}

/// IEEE CRC-32 (the one PNG chunks use), slice-by-8 and streaming.
///
/// The eight 256-entry tables are built at compile time; the previous bit-serial
/// loop cost 43 ms of one warm screenshot's 80 ms
/// (`results/art-runtime/D-M5.md`). `Crc32Stream` lets the encoder fold each
/// produced chunk in as it is emitted instead of copying the whole body into a
/// second buffer first (P2).
const CRC32_TABLES: [[u32; 256]; 8] = crc32_make_tables();

struct Crc32Stream {
    crc: u32,
}

impl Crc32Stream {
    fn new() -> Self {
        Crc32Stream { crc: 0xffff_ffff }
    }

    fn update(&mut self, data: &[u8]) {
        let mut crc = self.crc;
        let mut chunks = data.chunks_exact(8);
        for c in &mut chunks {
            let low = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) ^ crc;
            crc = CRC32_TABLES[7][(low & 0xff) as usize]
                ^ CRC32_TABLES[6][((low >> 8) & 0xff) as usize]
                ^ CRC32_TABLES[5][((low >> 16) & 0xff) as usize]
                ^ CRC32_TABLES[4][(low >> 24) as usize]
                ^ CRC32_TABLES[3][c[4] as usize]
                ^ CRC32_TABLES[2][c[5] as usize]
                ^ CRC32_TABLES[1][c[6] as usize]
                ^ CRC32_TABLES[0][c[7] as usize];
        }
        for &byte in chunks.remainder() {
            crc = (crc >> 8) ^ CRC32_TABLES[0][((crc ^ u32::from(byte)) & 0xff) as usize];
        }
        self.crc = crc;
    }

    fn finish(self) -> u32 {
        !self.crc
    }
}

const fn crc32_make_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        tables[0][i] = crc;
        i += 1;
    }
    let mut k = 1usize;
    while k < 8 {
        let mut i = 0usize;
        while i < 256 {
            let prev = tables[k - 1][i];
            tables[k][i] = (prev >> 8) ^ tables[0][(prev & 0xff) as usize];
            i += 1;
        }
        k += 1;
    }
    tables
}

fn crc32(data: &[u8]) -> u32 {
    let mut stream = Crc32Stream::new();
    stream.update(data);
    stream.finish()
}

/// zlib's Adler-32 with the deferred modulo: `NMAX` bytes are summed in `u32`
/// and reduced once per block, instead of `%` on every byte. `NMAX = 5552` is
/// the largest block for which `b` cannot overflow a `u32` from a reduced state.
const ADLER_NMAX: usize = 5552;

/// Incremental Adler-32 over the zlib stream's filtered bytes. Calling
/// [`Adler32::update`] on arbitrary slices gives the same result as
/// [`adler32`] on their concatenation: both reduce modulo 65521 at the same
/// block boundaries and the sums are associative modulo 65521.
struct Adler32 {
    a: u32,
    b: u32,
}

impl Adler32 {
    fn new() -> Self {
        Adler32 { a: 1, b: 0 }
    }

    fn update(&mut self, data: &[u8]) {
        let mut a = self.a;
        let mut b = self.b;
        let mut rest = data;
        while !rest.is_empty() {
            let n = rest.len().min(ADLER_NMAX);
            let (block, tail) = rest.split_at(n);
            for &byte in block {
                a += u32::from(byte);
                b += a;
            }
            a %= 65_521;
            b %= 65_521;
            rest = tail;
        }
        self.a = a;
        self.b = b;
    }

    fn finish(self) -> u32 {
        (self.b << 16) | self.a
    }
}

fn adler32(data: &[u8]) -> u32 {
    let mut adler = Adler32::new();
    adler.update(data);
    adler.finish()
}

/// Undo bwrap's `128+signal` remap and return the guest's real termination.
fn split_exit_status(status: Option<std::process::ExitStatus>) -> (Option<i32>, Option<i32>) {
    let raw_exit = status.and_then(|s| s.code());
    let mut signal = status.and_then(|s| s.signal());
    let mut exit = raw_exit;
    if signal.is_none() {
        if let Some(code) = raw_exit {
            if (129..=192).contains(&code) {
                signal = Some(code - 128);
                exit = None;
            }
        }
    }
    (exit, signal)
}

/// Escape one `<meta-data>` name or value for the guest's `RAYDOLAUNCH_PROVIDERS`
/// field encoding: the record uses `|`, `;` and `=` as separators and newlines
/// as record terminators, so those characters (and the escape itself) are
/// spelled out.
fn meta_spec_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\p"),
            ';' => out.push_str("\\s"),
            '=' => out.push_str("\\e"),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out
}

/// Encode a component's `<meta-data>` for the guest: `name=type+value` entries
/// joined with `;`. The type letters are the four `Bundle` value types
/// `PackageParser.parseMetaData` stores — `s`tring, `i`nt (an
/// `android:resource` reference is an int id, exactly as the platform stores
/// it), `b`ool and `f`loat.
fn meta_spec(entries: &[raydo_services::pms::MetaDataEntry]) -> String {
    use raydo_services::pms::MetaDataValue;
    entries
        .iter()
        .map(|entry| {
            let (kind, value) = match &entry.value {
                MetaDataValue::String(text) => ('s', text.clone()),
                MetaDataValue::Int(number) => ('i', number.to_string()),
                MetaDataValue::Boolean(flag) => ('b', u8::from(*flag).to_string()),
                MetaDataValue::Float(number) => ('f', number.to_string()),
                MetaDataValue::Reference(id) => ('i', (*id as i32).to_string()),
            };
            format!(
                "{}={kind}{}",
                meta_spec_escape(&entry.name),
                meta_spec_escape(&value)
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

struct ServiceControlReply {
    reply: serde_json::Value,
    guest_commands: Vec<raydo_services::GuestCommand>,
    job_wait: Option<raydo_services::job_bind::JobExecWait>,
    alarm_completion: Option<Arc<raydo_services::alarm_manager::AlarmCompletion>>,
}

fn wait_for_alarm_completion(
    completion: &raydo_services::alarm_manager::AlarmCompletion,
    child: &mut std::process::Child,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if completion.is_completed() {
            return true;
        }
        if completion.is_detached() || completion.is_dropped() {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return completion.is_completed();
        }
        let slice = (deadline - now).min(Duration::from_millis(50));
        if completion.wait_bounded(slice) {
            return true;
        }
        if let Ok(Some(_)) = child.try_wait() {
            return completion.is_completed();
        }
    }
}

/// ADR-0029 item 4 + 2026-11-18 amendment: live module attach/detach/ctl
/// crosses from the interactive command loop (the thread that answers the
/// caller and owns the guest pipes) to the peer thread (the only owner of
/// `ServiceHost`). Each reply carries both the module's JSON result and any
/// typed [`raydo_services::GuestCommand`]s queued onto `ServiceHost`'s outbox.
#[derive(Default)]
struct ServiceControl {
    requests: Mutex<Vec<(u64, serde_json::Value)>>,
    replies: Mutex<HashMap<u64, Option<ServiceControlReply>>>,
    next_id: AtomicU64,
    reply_cv: Condvar,
    /// The peer's wake-pipe write end (`-1` until the launcher installs it). A
    /// request must wake the peer's idle `poll(2)`: with no timed module the peer
    /// sleeps until the guest speaks, so a queued request would otherwise wait
    /// for a frame that never comes.
    wake: std::sync::atomic::AtomicI32,
}

impl ServiceControl {
    fn set_wake(&self, fd: RawFd) {
        self.wake.store(fd, Ordering::Release);
    }
}

impl ServiceControl {
    fn submit(
        &self,
        request: serde_json::Value,
        timeout: Duration,
    ) -> Option<ServiceControlReply> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        {
            let mut replies = self.replies.lock().unwrap_or_else(|e| e.into_inner());
            replies.insert(id, None);
        }
        {
            let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
            requests.push((id, request));
        }
        let wake = self.wake.load(Ordering::Acquire);
        if wake >= 0 {
            let byte = 1u8;
            unsafe {
                libc::write(wake, (&byte as *const u8).cast::<libc::c_void>(), 1);
            }
        }
        let deadline = Instant::now() + timeout;
        let mut replies = self.replies.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if replies.get(&id).is_some_and(Option::is_some) {
                return replies.remove(&id).flatten();
            }
            let now = Instant::now();
            if now >= deadline {
                if let Some(Some(reply)) = replies.remove(&id) {
                    return Some(reply);
                }
                drop(replies);
                self.requests
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|(req_id, _)| *req_id != id);
                return None;
            }
            let (guard, _) = self
                .reply_cv
                .wait_timeout(replies, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            replies = guard;
        }
    }

    /// Peer-thread side: the oldest pending request, if any.
    fn take(&self) -> Option<(u64, serde_json::Value)> {
        let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        if requests.is_empty() {
            None
        } else {
            Some(requests.remove(0))
        }
    }

    /// Peer-thread side: publish the answer and wake the caller.
    ///
    /// Returns `false` if the caller already timed out and removed its slot.
    fn reply(&self, id: u64, value: ServiceControlReply) -> bool {
        let mut replies = self.replies.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = replies.get_mut(&id) else {
            return false;
        };
        *slot = Some(value);
        self.reply_cv.notify_all();
        true
    }
}

#[derive(Default)]
struct PeerSummary {
    /// MPROC4 step 3b: the activity manager's process list at the end of the
    /// session (`tag`, package, uid, pid, app thread, attached).
    processes: Vec<serde_json::Value>,
    /// Spawn requests the peer handed to the launcher.
    spawn_requests: u64,
    calls: Vec<ServiceCall>,
    unsupported: Vec<UnsupportedCall>,
    bind_bytes: Option<usize>,
    app_thread: Option<u32>,
    delivered: bool,
    txn_bytes: Option<usize>,
    txn_delivered: bool,
    reverse_replies: u64,
    reverse_failed: u64,
    resource_limits: u64,
}

fn host_has_package(host: &mut raydo_services::ServiceHost, package: &str) -> bool {
    host.ensure("android.content.pm.IPackageManager")
        .ok()
        .and_then(|obj| {
            obj.as_any_mut()
                .and_then(|any| any.downcast_mut::<raydo_services::pms::PmsService>())
        })
        .is_some_and(|pms| {
            pms.shared_state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .lookup(Some(package))
                .is_some()
        })
}

/// Roll back a hot-attach that succeeded on the peer thread after the
/// launcher's `ServiceControl::submit` timed out and abandoned the operation.
///
/// Without this, `system.settings` stays attached and `com.android.settings`
/// remains installed in PMS/ATMS while `SecondaryPool` never received a spec,
/// breaking both process spawns and subsequent retries.
fn rollback_timed_out_hot_attach(
    peer: &mut Peer,
    modules: &mut raydo_services::module::ModuleRegistry,
    request: &serde_json::Value,
    reply: &serde_json::Value,
) -> bool {
    if request.get("op").and_then(|v| v.as_str()) != Some("attach") {
        return false;
    }
    let Some(extra) = request.get("_hot_extra_apk").and_then(|v| v.as_object()) else {
        return false;
    };
    if reply.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        return false;
    }
    let reinstall_if_missing = extra
        .get("reinstall_if_missing")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if reinstall_if_missing && reply.get("_hot_extra_uid").is_none() {
        // The package was already present before this attach (no-op re-attach);
        // do not tear down a pre-existing installation.
        return false;
    }
    let Some(id_str) = request.get("id").and_then(|v| v.as_str()) else {
        return false;
    };
    let package = extra
        .get("package")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(raydo_services::modules::settings::SETTINGS_PACKAGE);
    let _ = modules.detach_live(peer.host_mut(), id_str);
    peer.host_mut().remove_extra_package(package);
    true
}

/// One `{"cmd":"services", ...}` operation against the peer thread's host.
///
/// `list`/`status` are read-only. `attach`/`detach` go through
/// `attach_live`/`detach_live`, which refuse an `at-launch` module with the
/// launch call in the message; a refusal is never turned into a success.
fn service_request(
    peer: &mut Peer,
    modules: &mut raydo_services::module::ModuleRegistry,
    request: &serde_json::Value,
) -> serde_json::Value {
    let op = request.get("op").and_then(|v| v.as_str()).unwrap_or("");
    let result = match op {
        "list" | "status" => {
            let mut body = serde_json::json!({
                "attached": modules.attached().iter().map(|(id, profile)| serde_json::json!({
                    "id": id,
                    "profile": profile.as_str(),
                })).collect::<Vec<_>>(),
                "modules": modules.verdict_modules(),
            });
            if let Some(prompts_arc) = peer.host_mut().capability_prompts() {
                let guard = prompts_arc.lock().unwrap_or_else(|e| e.into_inner());
                let prompts: Vec<serde_json::Value> =
                    guard.recent(16).into_iter().map(|p| p.to_json()).collect();
                // S3: the Google Play services probes Raydo answered "absent".
                let gms_probed = guard.gms_probes().to_json();
                drop(guard);
                if let Some(obj) = body.as_object_mut() {
                    if !prompts.is_empty() {
                        obj.insert("capability_prompts".into(), serde_json::json!(prompts));
                    }
                    if let Some(gms_probed) = gms_probed {
                        obj.insert("gms_probed".into(), gms_probed);
                    }
                }
            }
            if let Some(started) = peer.host_mut().started_services_status() {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("started_services".into(), started);
                }
            }
            if let Some(warning) = peer.host_mut().protected_broadcast_warning() {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("warnings".into(), serde_json::json!([warning]));
                }
            }
            Ok(body)
        }
        "attach" => {
            let Some(id) = request.get("id").and_then(|v| v.as_str()) else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "code": "BAD_REQUEST",
                    "error": "attach needs a string `id`",
                });
            };
            let profile = match request.get("profile").and_then(|v| v.as_str()) {
                None => raydo_services::module::Profile::Real,
                Some(name) => match raydo_services::module::Profile::parse(name) {
                    Some(profile) => profile,
                    None => {
                        return serde_json::json!({
                            "ok": false, "cmd": "services", "code": "BAD_REQUEST",
                            "error": format!("unknown profile {name:?}"),
                        })
                    }
                },
            };
            let config = match request.get("config") {
                None => raydo_services::module::ModuleConfig::default(),
                Some(value) => {
                    match raydo_services::module::ModuleConfig::from_json("<live>", value) {
                        Ok(config) => config,
                        Err(error) => {
                            return serde_json::json!({
                                "ok": false, "cmd": "services", "code": "BAD_REQUEST",
                                "error": error.to_string(),
                            })
                        }
                    }
                }
            };
            modules
                .attach_live(peer.host_mut(), id, profile, &config)
                .and_then(|()| {
                    let mut hot_uid: Option<i32> = None;
                    if let Some(extra) = request.get("_hot_extra_apk").and_then(|v| v.as_object()) {
                        let staged = extra.get("staged").and_then(|v| v.as_str()).unwrap_or("");
                        let guest_path = extra.get("guest_path").and_then(|v| v.as_str());
                        let guest_lib_dir = extra.get("guest_lib_dir").and_then(|v| v.as_str());
                        let package = extra
                            .get("package")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(raydo_services::modules::settings::SETTINGS_PACKAGE);
                        let reinstall_if_missing = extra
                            .get("reinstall_if_missing")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let already_installed =
                            reinstall_if_missing && host_has_package(peer.host_mut(), package);
                        if !staged.is_empty() && !already_installed {
                            let staged_path = Path::new(staged);
                            let uid = match peer.host_mut().install_extra_package_from_apk_as(
                                staged_path,
                                guest_path,
                                guest_lib_dir,
                            ) {
                                Ok(uid) => uid,
                                Err(err) => {
                                    let _ = modules.detach_live(peer.host_mut(), id);
                                    return Err(raydo_services::ServiceError::Internal(format!(
                                        "hot install_extra_package_from_apk_as failed: {err}"
                                    )));
                                }
                            };
                            if let Ok(object) = peer
                                .host_mut()
                                .ensure("android.app.IActivityTaskManager")
                            {
                                if let Some(atms) = object
                                    .as_any_mut()
                                    .and_then(|any| any.downcast_mut::<raydo_services::atms::AtmsService>())
                                {
                                    if let Err(err) =
                                        atms.seed_manifest_from_apk_with_uid(staged_path, uid)
                                    {
                                        let _ = modules.detach_live(peer.host_mut(), id);
                                        peer.host_mut().remove_extra_package(package);
                                        return Err(raydo_services::ServiceError::Internal(format!(
                                            "hot seed_manifest_from_apk_with_uid failed: {err}"
                                        )));
                                    }
                                }
                            }
                            hot_uid = Some(uid);
                        }
                    }
                    let mut body = serde_json::json!({
                        "attached": modules.attached().iter().map(|(id, profile)| serde_json::json!({
                            "id": id,
                            "profile": profile.as_str(),
                        })).collect::<Vec<_>>(),
                        "modules": modules.verdict_modules(),
                    });
                    if let (Some(uid), Some(obj)) = (hot_uid, body.as_object_mut()) {
                        obj.insert("_hot_extra_uid".into(), serde_json::json!(uid));
                    }
                    Ok(body)
                })
        }
        "detach" => {
            let Some(id) = request.get("id").and_then(|v| v.as_str()) else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "code": "BAD_REQUEST",
                    "error": "detach needs a string `id`",
                });
            };
            modules.detach_live(peer.host_mut(), id).map(|()| {
                if id == raydo_services::modules::settings::MODULE_ID {
                    peer.host_mut()
                        .remove_extra_package(raydo_services::modules::settings::SETTINGS_PACKAGE);
                }
                serde_json::json!({
                    "attached": modules.attached().iter().map(|(id, profile)| serde_json::json!({
                        "id": id,
                        "profile": profile.as_str(),
                    })).collect::<Vec<_>>(),
                    "modules": modules.verdict_modules(),
                })
            })
        }
        "replay_intent" => {
            let Some(intent_id) = request.get("intent_id").and_then(|v| v.as_u64()) else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": "replay_intent", "code": "BAD_REQUEST",
                    "error": "replay_intent needs an integer `intent_id`",
                });
            };
            match peer.host_mut().replay_saved_intent(intent_id) {
                Ok(code) if code >= 0 => Ok(serde_json::json!({
                    "intent_id": intent_id,
                    "start_result": code,
                })),
                Ok(code) => {
                    return serde_json::json!({
                        "ok": false,
                        "cmd": "services",
                        "op": "replay_intent",
                        "code": "START_NOT_FOUND",
                        "start_result": code,
                        "error": format!(
                            "replayed intent {intent_id} was not resolved (start_result={code})"
                        ),
                    });
                }
                Err(error) => Err(error),
            }
        }
        "open_url" => {
            let Some(url) = request.get("url").and_then(|v| v.as_str()) else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": "open_url", "code": "BAD_REQUEST",
                    "error": "open_url needs a string `url`",
                });
            };
            let package = request.get("package").and_then(|v| v.as_str());
            let mime_type = request.get("mime_type").and_then(|v| v.as_str());
            let flags = match open_url_flags(request.get("flags")) {
                Ok(flags) => flags,
                Err(error) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "services", "op": "open_url", "code": "BAD_REQUEST",
                        "error": error,
                    });
                }
            };
            match peer.host_mut().open_url(url, package, mime_type, flags) {
                Ok(outcome) => Ok(outcome.to_json()),
                Err(raydo_services::ServiceError::StartNotFound { detail }) => {
                    return serde_json::json!({
                        "ok": false,
                        "cmd": "services",
                        "op": "open_url",
                        "code": "START_NOT_FOUND",
                        "start_result": raydo_services::ams::START_NOT_FOUND,
                        "error": detail,
                    });
                }
                Err(error) => Err(error),
            }
        }
        "activity_stack" => peer.host_mut().activity_stack().map(|tasks| {
            serde_json::json!({"tasks": tasks.iter().map(|(id, activities)| {
                serde_json::json!({"id": id, "activities": activities})
            }).collect::<Vec<_>>()})
        }),
        "shell_settings" => {
            let text = |key: &str| request.get(key).and_then(|v| v.as_str());
            peer.host_mut()
                .shell_settings(
                    text("verb").unwrap_or(""),
                    text("namespace").unwrap_or(""),
                    text("key").unwrap_or(""),
                    text("value"),
                )
                .map(|value| serde_json::json!({"value": value}))
        }
        "shell_content" => {
            let verb = request.get("verb").and_then(|v| v.as_str()).unwrap_or("");
            let uri = request.get("uri").and_then(|v| v.as_str()).unwrap_or("");
            let projection: Option<Vec<String>> = request
                .get("projection")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                });
            let selection = request.get("where").and_then(|v| v.as_str());
            let binds: Vec<(String, String)> = request
                .get("binds")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|pair| {
                            let a = pair.as_array()?;
                            Some((a.first()?.as_str()?.to_string(), a.get(1)?.as_str()?.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            peer.host_mut()
                .shell_content(verb, uri, projection.as_deref(), selection, &binds)
                .map(|value| serde_json::json!({"value": value}))
        }
        "shell_appops" => peer.host_mut().shell_appops(request),
        "shell_uimode_night" => peer
            .host_mut()
            .shell_uimode_night()
            .map(|value| serde_json::json!({"value": value})),
        "shell_uimode" => peer
            .host_mut()
            .shell_uimode(request)
            .map(|value| serde_json::json!({"value": value})),
        "shell_deviceidle" => peer.host_mut().shell_deviceidle(request),
        "shell_thermal" => {
            let status = request
                .get("status")
                .and_then(|value| value.as_i64())
                .and_then(|value| i32::try_from(value).ok());
            let Some(status) = status else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": op, "code": "BAD_REQUEST",
                    "error": "shell_thermal needs integer `status`",
                });
            };
            peer.host_mut()
                .shell_thermal_status(status)
                .map(|()| serde_json::json!({}))
        }
        "shell_battery" => {
            let action = request.get("action").and_then(|value| value.as_str()).unwrap_or("");
            let bad = |detail: String| raydo_services::ServiceError::BadRequest {
                interface: "battery".into(),
                method: action.to_string(),
                detail,
            };
            let number = request.get("value").and_then(|value| value.as_i64());
            let control = match action {
                "unplug" => Ok(("set", serde_json::json!({"charging": false}))),
                "reset" => Ok(("reset", serde_json::Value::Null)),
                "set_ac" => match number {
                    Some(0) => Ok(("set", serde_json::json!({"charging": false}))),
                    Some(1) => Ok(("set", serde_json::json!({"charging": true}))),
                    _ => Err(bad("set ac needs 0 or 1".into())),
                },
                "set_level" => match number {
                    Some(level) if (0..=100).contains(&level) => {
                        Ok(("set", serde_json::json!({"level": level})))
                    }
                    _ => Err(bad("set level needs an integer in 0..=100".into())),
                },
                other => Err(bad(format!(
                    "unknown battery action {other:?}; use unplug, reset, set ac 0|1, set level N"
                ))),
            };
            control.and_then(|(control_op, args)| {
                let attached = modules
                    .attached()
                    .iter()
                    .any(|(id, _)| *id == raydo_services::modules::battery::MODULE_ID);
                if !attached {
                    modules.attach_live(
                        peer.host_mut(),
                        raydo_services::modules::battery::MODULE_ID,
                        raydo_services::module::Profile::Scripted,
                        &raydo_services::module::ModuleConfig::default(),
                    )?;
                }
                modules
                    .control(
                        peer.host_mut(),
                        raydo_services::modules::battery::MODULE_ID,
                        control_op,
                        &args,
                    )
                    .map(|_| serde_json::json!({}))
            })
        }
        "shell_wifi" => {
            let Some(enabled) = request.get("enabled").and_then(|v| v.as_bool()) else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": op, "code": "BAD_REQUEST",
                    "error": "shell_wifi needs boolean `enabled`",
                });
            };
            let attached = modules
                .attached()
                .iter()
                .any(|(id, _)| *id == raydo_services::modules::wifi::MODULE_ID);
            if !attached {
                if let Err(error) = modules.attach_live(
                    peer.host_mut(),
                    raydo_services::modules::wifi::MODULE_ID,
                    raydo_services::module::Profile::Scripted,
                    &raydo_services::module::ModuleConfig::default(),
                ) {
                    return serde_json::json!({
                        "ok": false, "cmd": "services", "op": op, "code": "BAD_REQUEST",
                        "error": error.to_string(),
                    });
                }
            }
            let args = if !enabled && raydo_services::network::networked() {
                serde_json::json!({"on": false, "keep_network": true})
            } else {
                serde_json::json!({"on": enabled})
            };
            modules
                .control(
                    peer.host_mut(),
                    raydo_services::modules::wifi::MODULE_ID,
                    "enable",
                    &args,
                )
                .map(|_| serde_json::json!({}))
        }
        "shell_device_config" => {
            let text = |key: &str| request.get(key).and_then(|v| v.as_str());
            peer.host_mut()
                .shell_device_config(
                    text("verb").unwrap_or(""),
                    text("namespace").unwrap_or(""),
                    text("key").unwrap_or(""),
                    text("value"),
                )
                .map(|value| serde_json::json!({"value": value}))
        }
        "shell_time_detector" => peer
            .host_mut()
            .shell_time_detector(&request)
            .map(|value| serde_json::json!({"value": value})),
        "shell_alarm_set_time" => {
            let Some(millis) = request.get("value").and_then(|v| v.as_i64()) else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": op, "code": "BAD_REQUEST",
                    "error": "shell_alarm_set_time needs integer `value`",
                });
            };
            peer.host_mut()
                .shell_alarm_set_time(millis)
                .map(|()| serde_json::json!({}))
        }
        "start_activity" | "broadcast" => {
            let intent = match shell_intent(request.get("intent")) {
                Ok(intent) => intent,
                Err(error) => {
                    return serde_json::json!({
                        "ok": false, "cmd": "services", "op": op, "code": "BAD_REQUEST",
                        "error": error,
                    });
                }
            };
            if op == "broadcast" {
                peer.host_mut().broadcast_from_shell(&intent).map(|(matched, queued, skipped)| {
                    serde_json::json!({"matched": matched, "queued": queued, "skipped": skipped})
                })
            } else {
                match peer.host_mut().start_activity_from_shell(&intent) {
                    Ok(Ok(started)) => Ok(serde_json::json!({
                        "package": started.package,
                        "class": started.class,
                        "start_result": started.start_result,
                    })),
                    Ok(Err(refused)) => {
                        return serde_json::json!({
                            "ok": false, "cmd": "services", "op": op, "code": "START_NOT_FOUND",
                            "error": format!("the running session cannot start this intent: {refused:?}"),
                        });
                    }
                    Err(error) => Err(error),
                }
            }
        }
        // METRO5: React Native's reload receiver (`DevSupportManagerBase`
        // registers `<package>.RELOAD_APP_ACTION`), delivered as a broadcast
        // the session's own activity manager originates — what `adb shell am
        // broadcast -a <package>.RELOAD_APP_ACTION` is on a device. The count
        // of receivers is the answer: zero means the app has no RN dev support
        // registered (a release build, or not React Native), never a success.
        "locale_changed" => {
            let action = "android.intent.action.LOCALE_CHANGED".to_string();
            peer.host_mut()
                .broadcast_intent(&raydo_services::ams::IntentFacts::action(action.clone()))
                .map(|receivers| {
                    serde_json::json!({
                        "action": action,
                        "receivers": receivers,
                    })
                })
        }
        "rn_reload" => {
            let Some(package) = request
                .get("package")
                .and_then(|v| v.as_str())
                .filter(|p| !p.is_empty())
            else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": "rn_reload", "code": "BAD_REQUEST",
                    "error": "rn_reload needs a string `package`",
                });
            };
            let action = format!("{package}.RELOAD_APP_ACTION");
            let mut intent = raydo_services::ams::IntentFacts::action(action.clone());
            intent.package = Some(package.to_string());
            peer.host_mut()
                .broadcast_intent(&intent)
                .map(|receivers| serde_json::json!({"action": action, "receivers": receivers}))
        }
        "launch_home" => match peer.host_mut().launch_home() {
            Ok(code) => Ok(serde_json::json!({ "start_result": code })),
            Err(raydo_services::ServiceError::IllegalState { detail, .. }) => {
                return serde_json::json!({
                    "ok": false,
                    "cmd": "services",
                    "code": "HOME_UNAVAILABLE",
                    "error": detail,
                });
            }
            Err(error) => Err(error),
        },
        "shell_uid_snapshot" => {
            let Some(atms) = peer.host_mut().atms() else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": op, "code": "BAD_REQUEST",
                    "error": "this session has no activity manager state",
                });
            };
            let state = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let uids: Vec<serde_json::Value> = state
                .uid_snapshot_entries()
                .into_iter()
                .map(|(uid, state, capability)| {
                    serde_json::json!({
                        "uid": uid,
                        "state": state,
                        "capability": capability,
                    })
                })
                .collect();
            Ok(serde_json::json!({ "uids": uids }))
        }
        "shell_uid_events" => {
            let Some(atms) = peer.host_mut().atms() else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": op, "code": "BAD_REQUEST",
                    "error": "this session has no activity manager state",
                });
            };
            let since = request.get("since").and_then(|v| v.as_u64());
            let mut state = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.refresh_uid_observers();
            let (cursor, events) = state.uid_events_since(since);
            let events: Vec<serde_json::Value> = events
                .into_iter()
                .map(|event| {
                    serde_json::json!({
                        "id": event.id,
                        "uid": event.uid,
                        "change": event.change,
                        "proc_state": event.proc_state,
                        "capability": event.capability,
                        "seq": event.seq,
                    })
                })
                .collect();
            Ok(serde_json::json!({ "cursor": cursor, "events": events }))
        }
        "shell_make_uid_idle" => {
            let Some(package) = request
                .get("package")
                .and_then(|v| v.as_str())
                .filter(|p| !p.is_empty())
            else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": op, "code": "BAD_REQUEST",
                    "error": "shell_make_uid_idle needs a non-empty string `package`",
                });
            };
            let user = request
                .get("user")
                .and_then(|v| v.as_i64())
                .and_then(|v| i32::try_from(v).ok())
                .unwrap_or(-1);
            let Some(atms) = peer.host_mut().atms() else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": op, "code": "BAD_REQUEST",
                    "error": "this session has no activity manager state",
                });
            };
            let mut state = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.make_package_idle(package, user).map(|()| {
                serde_json::json!({ "package": package })
            })
        }
        "shell_foreground_state" => {
            let Some(atms) = peer.host_mut().atms() else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": op, "code": "BAD_REQUEST",
                    "error": "this session has no activity manager state",
                });
            };
            let state = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let processes: Vec<serde_json::Value> = state
                .foreground_process_snapshot()
                .into_iter()
                .map(|(pid, uid, proc_state, top)| {
                    serde_json::json!({
                        "pid": pid,
                        "uid": uid,
                        "state": proc_state,
                        "top": top,
                    })
                })
                .collect();
            Ok(serde_json::json!({ "processes": processes }))
        }
        "force_stop" => {
            let Some(package) = request.get("package").and_then(|v| v.as_str()) else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": "force_stop", "code": "BAD_REQUEST",
                    "error": "force_stop needs a string `package`",
                });
            };
            peer.host_mut().force_stop_package(package).map(|()| {
                serde_json::json!({
                    "package": package,
                    "stopped": true,
                })
            })
        }
        "ctl" => {
            // `raydo_service_ctl` (MCP) / a scenario `service_ctl` step: a
            // module's own control op (`sensors.set_value`, `telephony.sms`, ...).
            // The module gets the session's host ([`Module::control`]) so a
            // control that changes what the app observes can deliver it through
            // the same path the framework uses; the peer thread flushes those
            // deliveries after the control returns. The registry refuses a
            // detached module, so a control can never look applied when the
            // module is off.
            let Some(id) = request.get("id").and_then(|v| v.as_str()) else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": "ctl", "code": "BAD_REQUEST",
                    "error": "ctl needs a string `id`",
                });
            };
            let Some(ctl_op) = request.get("ctl_op").and_then(|v| v.as_str()) else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": "ctl", "code": "BAD_REQUEST",
                    "error": "ctl needs a string `ctl_op` (the module's control op)",
                });
            };
            if ctl_op.starts_with('_') {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": "ctl", "code": "BAD_REQUEST",
                    "error": format!("ctl_op {ctl_op:?} is reserved for the launcher"),
                });
            }
            let args = request
                .get("args")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            modules.control(peer.host_mut(), id, ctl_op, &args).map(|value| {
                serde_json::json!({
                    "id": id,
                    "op": ctl_op,
                    "value": value,
                    "attached": modules.attached().iter().map(|(id, profile)| serde_json::json!({
                        "id": id,
                        "profile": profile.as_str(),
                    })).collect::<Vec<_>>(),
                    "modules": modules.verdict_modules(),
                })
            })
        }
        "time_commit" | "time_abort" => {
            let ctl_op = if op == "time_commit" {
                raydo_services::modules::time::COMMIT_TIME_OP
            } else {
                raydo_services::modules::time::ABORT_TIME_OP
            };
            modules
                .control(
                    peer.host_mut(),
                    raydo_services::modules::time::MODULE_ID,
                    ctl_op,
                    &serde_json::Value::Null,
                )
                .map(|value| {
                    serde_json::json!({
                        "id": raydo_services::modules::time::MODULE_ID,
                        "op": "ctl",
                        "value": value,
                        "attached": modules.attached().iter().map(|(id, profile)| serde_json::json!({
                            "id": id,
                            "profile": profile.as_str(),
                        })).collect::<Vec<_>>(),
                        "modules": modules.verdict_modules(),
                    })
                })
        }
        "multiwindow_rollback" => modules.control(
            peer.host_mut(),
            raydo_services::modules::multiwindow::MODULE_ID,
            raydo_services::modules::multiwindow::ROLLBACK_ENTER_SPLIT_OP,
            &serde_json::Value::Null,
        ),
        "multiwindow_rollback_commit" => modules.control(
            peer.host_mut(),
            raydo_services::modules::multiwindow::MODULE_ID,
            raydo_services::modules::multiwindow::COMMIT_ROLLBACK_ENTER_SPLIT_OP,
            &serde_json::Value::Null,
        ),
        "finalize_job_exec" => {
            let Some(exec_id) = request.get("exec_id").and_then(|v| v.as_u64()) else {
                return serde_json::json!({
                    "ok": false, "cmd": "services", "op": "finalize_job_exec", "code": "BAD_REQUEST",
                    "error": "finalize_job_exec needs integer `exec_id`",
                });
            };
            let ctl_op = request
                .get("ctl_op")
                .and_then(|v| v.as_str())
                .unwrap_or("run");
            let timed_out = request
                .get("timed_out")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let guest_exited = request
                .get("guest_exited")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            match raydo_services::modules::jobs::finalize_exec(
                peer.host_mut(),
                exec_id,
                ctl_op,
                timed_out,
                guest_exited,
            ) {
                Ok(value) => Ok(serde_json::json!({
                    "id": raydo_services::modules::jobs::MODULE_ID,
                    "op": ctl_op,
                    "value": value,
                    "attached": modules.attached().iter().map(|(id, profile)| serde_json::json!({
                        "id": id,
                        "profile": profile.as_str(),
                    })).collect::<Vec<_>>(),
                    "modules": modules.verdict_modules(),
                })),
                Err(error) => {
                    return service_error_reply(ctl_op, &error);
                }
            }
        }
        other => {
            return serde_json::json!({
                "ok": false, "cmd": "services", "code": "BAD_REQUEST",
                "error": format!("unknown op {other:?}; use list, status, attach, detach, ctl or replay_intent"),
            })
        }
    };
    match result {
        Ok(value) => {
            let mut reply = serde_json::json!({"ok": true, "cmd": "services", "op": op});
            if let (Some(target), Some(object)) = (reply.as_object_mut(), Some(())) {
                let _ = object;
                if let Some(source) = value.as_object() {
                    for (key, item) in source {
                        target.insert(key.clone(), item.clone());
                    }
                }
            }
            reply
        }
        Err(error) => service_error_reply(op, &error),
    }
}

fn service_error_reply(op: &str, error: &raydo_services::ServiceError) -> serde_json::Value {
    let mut out = serde_json::json!({
        "ok": false,
        "cmd": "services",
        "op": op,
        "code": error.code(),
        "error": error.to_string(),
    });
    if let Some((unsatisfied, unknown)) = error.constraint_unsatisfied_fields() {
        out["unsatisfied"] = serde_json::json!(unsatisfied);
        out["unknown"] = serde_json::json!(unknown);
        out["constraints"] = serde_json::json!({
            "unsatisfied": unsatisfied,
            "unknown": unknown,
        });
    }
    out
}

/// `open_url`'s optional `flags`: absent or null is none; anything that is not
/// an Intent flags integer is refused, never read as zero.
fn open_url_flags(value: Option<&serde_json::Value>) -> std::result::Result<i32, String> {
    match value {
        None | Some(serde_json::Value::Null) => Ok(0),
        Some(value) => value
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .ok_or_else(|| format!("open_url `flags` must be a 32-bit integer, got {value}")),
    }
}

/// The `LaunchIntent` of an `am` control op, as the activity manager's facts.
fn shell_intent(
    value: Option<&serde_json::Value>,
) -> std::result::Result<raydo_services::ams::IntentFacts, String> {
    let intent: raydo_protocol::LaunchIntent =
        serde_json::from_value(value.cloned().unwrap_or(serde_json::Value::Null))
            .map_err(|e| format!("`intent` is not a launch intent: {e}"))?;
    match intent.unsupported_detail() {
        Some(detail) => Err(detail),
        None => Ok((&intent).into()),
    }
}

/// The launcher's half of the peer's idle wait: a self-pipe it writes to when it
/// stops the session, so the peer can sleep in `poll(2)` until a guest frame or
/// the earliest module deadline instead of pollong a socket on a timer.
struct PeerWakeup {
    read: RawFd,
    write: RawFd,
}

impl PeerWakeup {
    fn new() -> std::io::Result<Self> {
        let mut fds = [0 as RawFd; 2];
        let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            read: fds[0],
            write: fds[1],
        })
    }

    /// Wake the peer's idle wait. Idempotent: the pipe is only a wakeup, the
    /// `stop` flag carries the decision.
    fn wake(&self) {
        let byte = 1u8;
        unsafe {
            libc::write(self.write, (&byte as *const u8).cast::<libc::c_void>(), 1);
        }
    }
}

impl Drop for PeerWakeup {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.read);
            libc::close(self.write);
        }
    }
}

/// Write `outs` to the guest and close their fds, reporting the first failure.
fn write_out(fd: RawFd, outs: Vec<Frame>, context: &str) -> std::io::Result<()> {
    for out in outs {
        if let Err(error) = write_frame(fd, &out) {
            eprintln!(
                "peer-trace: write_frame FAILED {context}: {error} (ty={} seq={} code={} data={})",
                out.ty,
                out.seq,
                out.code,
                out.data.len()
            );
            close_frame_fds(&out);
            return Err(error);
        }
        close_frame_fds(&out);
    }
    Ok(())
}
/// Compile the userspace binder driver (`crates/raydo-binder-peer/native`) with
/// the NDK's bionic clang into `<data>/lib/libacos_binder_driver.so`.
///
/// FLAKEWIN: the driver's transaction-buffer heap is a second translation unit
/// (`txn_heap.c` + `txn_heap.h`, host-testable on its own). It is embedded and
/// compiled here with the driver, and it is part of the build-cache key: a heap
/// change must never reuse a cached `.so` that still carries the old allocator.
fn build_driver(root: &ArtRoot) -> Result<PathBuf> {
    const SOURCE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../raydo-binder-peer/native/binder_driver.c"
    ));
    const HEAP_SOURCE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../raydo-binder-peer/native/txn_heap.c"
    ));
    const HEAP_HEADER: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../raydo-binder-peer/native/txn_heap.h"
    ));
    let dir = root.data.join("lib");
    fs::create_dir_all(&dir)?;
    let src = dir.join("binder_driver.c");
    let heap_src = dir.join("txn_heap.c");
    let heap_hdr = dir.join("txn_heap.h");
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for b in SOURCE
        .as_bytes()
        .iter()
        .chain(HEAP_SOURCE.as_bytes())
        .chain(HEAP_HEADER.as_bytes())
    {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    let stamp = dir.join("binder_driver.hash");
    fs::write(&src, SOURCE)?;
    fs::write(&heap_src, HEAP_SOURCE)?;
    fs::write(&heap_hdr, HEAP_HEADER)?;
    let clang = ndk_clang()?;
    let cache_key = crate::build_cache::digest(&[
        b"raydo-art/binder-driver/v3",
        SOURCE.as_bytes(),
        HEAP_SOURCE.as_bytes(),
        HEAP_HEADER.as_bytes(),
        crate::build_cache::file_id(&clang).as_bytes(),
    ]);
    let built = crate::build_cache::ensure(&cache_key, &["libacos_binder_driver.so"], |stage| {
        let stage_src = stage.join("binder_driver.c");
        let stage_heap = stage.join("txn_heap.c");
        let stage_hdr = stage.join("txn_heap.h");
        fs::write(&stage_src, SOURCE)?;
        fs::write(&stage_heap, HEAP_SOURCE)?;
        fs::write(&stage_hdr, HEAP_HEADER)?;
        let st = Command::new(&clang)
            .args([
                "-O2",
                "-fPIC",
                "-shared",
                "-Wall",
                "-Wno-unused-parameter",
                "-Wno-unused-function",
                "-o",
            ])
            .arg(stage.join("libacos_binder_driver.so"))
            .arg(&stage_src)
            .arg(&stage_heap)
            .arg("-I")
            .arg(stage)
            .args(["-llog", "-ldl"])
            .status()
            .map_err(|e| Error::Tool(format!("running {}: {e}", clang.display())))?;
        if !st.success() {
            return Err(Error::Tool(format!(
                "{} failed to build the binder driver",
                clang.display()
            )));
        }
        fs::remove_file(&stage_src)?;
        fs::remove_file(&stage_heap)?;
        fs::remove_file(&stage_hdr)?;
        Ok(())
    })?;
    crate::build_cache::install(&built, &["libacos_binder_driver.so"], &dir)?;
    fs::write(&stamp, format!("{hash}\n"))?;
    Ok(built.path("libacos_binder_driver.so"))
}

/// Compile only the launch guest (`LaunchMain` + `RenderNat`) so unrelated
/// guest sources under `guest/java` cannot break this command.
fn build_launch_guest(root: &ArtRoot) -> Result<PathBuf> {
    let src_dir = crate::app::guest_source_dir();
    let out_dir = root.data.join("app/launch-guest");
    fs::create_dir_all(&out_dir)?;
    let sources = [
        src_dir.join("dev/acos/art/LaunchMain.java"),
        src_dir.join("dev/acos/art/HotReload.java"),
        // The software AndroidKeyStore provider (installed by LaunchMain.main,
        // the way the zygote installs the real one before app code).
        src_dir.join("dev/acos/art/SoftwareKeyStore.java"),
        src_dir.join("dev/acos/art/RenderNat.java"),
        src_dir.join("dev/acos/art/ViewChildren.java"),
        // The driver's JNI surface (`startBinderLooper`), shared with SessionMain
        // and with the P2f acceptance dex (`dev.acos.e3g.Nat`); one copy under
        // guest/java so this command never compiles another crate's test dex.
        src_dir.join("dev/acos/art/Nat.java"),
    ];
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for p in &sources {
        let bytes = fs::read(p)?;
        for b in &bytes {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
    }
    let stamp = out_dir.join(".hash");
    let sdk = android_sdk()?;
    let android_jar = sdk.join("platforms/android-34/android.jar");
    let d8 = find_tool(&sdk, "d8")?;
    let javac = PathBuf::from(std::env::var("JAVAC").unwrap_or_else(|_| "javac".into()));
    // W37 (flagged call-site edit in the W36-owned launch.rs): the launch guest
    // DEX is a pure function of these sources and the toolchain. Build it once
    // under the shared cache lock; subsequent launches (and the other N-1
    // sessions of a cold cohort) install the verified `classes.dex` instead.
    let cache_key = {
        let mut parts: Vec<Vec<u8>> = vec![b"raydo-art/launch-guest/v3".to_vec()];
        for p in &sources {
            // The source's place in the guest tree, never its absolute path: a
            // worktree (or any other prefix) holding the same bytes is the same key.
            parts.push(
                p.strip_prefix(&src_dir)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .as_bytes()
                    .to_vec(),
            );
            parts.push(fs::read(p)?);
        }
        for tool in [&android_jar, &d8, &javac] {
            parts.push(crate::build_cache::file_id(tool).into_bytes());
        }
        parts.push(b"--min-api 34".to_vec());
        crate::build_cache::digest_owned(&parts)
    };
    let built = crate::build_cache::ensure(&cache_key, &["classes.dex"], |stage| {
        let classes = stage.join("classes");
        let _ = fs::remove_dir_all(&classes);
        fs::create_dir_all(&classes)?;
        let out = Command::new(&javac)
            .args(crate::jvm::dump_args())
            .args([
                "-nowarn",
                "-source",
                "11",
                "-target",
                "11",
                "-encoding",
                "UTF-8",
            ])
            .arg("-cp")
            .arg(&android_jar)
            .arg("-d")
            .arg(&classes)
            .args(&sources)
            .output()?;
        if !out.status.success() {
            return Err(Error::Tool(format!(
                "javac failed for the launch guest:\n{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        let mut class_files = Vec::new();
        walk_classes(&classes, &mut class_files)?;
        class_files.sort();
        let out = Command::new(&d8)
            .args(crate::jvm::d8_dump_args())
            .arg("--lib")
            .arg(&android_jar)
            .args(["--min-api", "34", "--output"])
            .arg(stage)
            .args(&class_files)
            .output()?;
        if !out.status.success() || !stage.join("classes.dex").is_file() {
            return Err(Error::Tool(format!(
                "d8 failed for the launch guest:\n{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        let _ = fs::remove_dir_all(&classes);
        Ok(())
    })?;
    crate::build_cache::install(&built, &["classes.dex"], &out_dir)?;
    fs::write(&stamp, format!("{hash}\n"))?;
    Ok(built.path("classes.dex"))
}

fn walk_classes(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            walk_classes(&p, out)?;
        } else if p.extension().and_then(|s| s.to_str()) == Some("class") {
            out.push(p);
        }
    }
    Ok(())
}

fn android_sdk() -> Result<PathBuf> {
    for var in ["ANDROID_SDK_ROOT", "ANDROID_HOME"] {
        if let Some(p) = std::env::var_os(var) {
            let p = PathBuf::from(p);
            if p.join("platforms").is_dir() {
                return Ok(p);
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let p = PathBuf::from(home).join("Android/Sdk");
        if p.join("platforms").is_dir() {
            return Ok(p);
        }
    }
    Err(Error::Tool(
        "no Android SDK found (set ANDROID_SDK_ROOT)".into(),
    ))
}

fn find_tool(sdk: &Path, name: &str) -> Result<PathBuf> {
    let mut versions: Vec<PathBuf> = fs::read_dir(sdk.join("build-tools"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    versions.sort();
    for v in versions.into_iter().rev() {
        let p = v.join(name);
        if p.is_file() {
            return Ok(p);
        }
    }
    Err(Error::Tool(format!(
        "no {name} under {}/build-tools",
        sdk.display()
    )))
}

fn ndk_clang() -> Result<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(p) =
        std::env::var_os("ANDROID_NDK_HOME").or_else(|| std::env::var_os("ANDROID_NDK_ROOT"))
    {
        roots.push(PathBuf::from(p));
    }
    if let Some(home) = std::env::var_os("HOME") {
        if let Ok(rd) = fs::read_dir(PathBuf::from(home).join("Android/Sdk/ndk")) {
            let mut v: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
            v.sort();
            v.reverse();
            roots.extend(v);
        }
    }
    for r in roots {
        let dir = r.join("toolchains/llvm/prebuilt/linux-x86_64/bin");
        for target in [
            "x86_64-linux-android34-clang",
            "x86_64-linux-android33-clang",
        ] {
            let p = dir.join(target);
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    if let Ok(cc) = std::env::var("CC") {
        return Ok(PathBuf::from(cc));
    }
    Err(Error::Tool(
        "no NDK clang found (set ANDROID_NDK_HOME; needs x86_64-linux-android34-clang)".into(),
    ))
}

/// The APK's launcher component, from the parsed manifest (`PackageParser`
/// rules: `<activity>` or `<activity-alias>` with MAIN/LAUNCHER).
fn apk_launcher_activity(
    apk: &Path,
    intent: &raydo_protocol::LaunchIntent,
) -> Result<raydo_services::manifest_resolve::LauncherActivity> {
    apk_launcher_activity_with_splits(apk, &[], intent)
}

fn apk_launcher_activity_with_splits(
    apk: &Path,
    splits: &[PathBuf],
    intent: &raydo_protocol::LaunchIntent,
) -> Result<raydo_services::manifest_resolve::LauncherActivity> {
    raydo_services::manifest_resolve::launch_activity_from_apks(apk, splits, intent).map_err(|e| {
        Error::Tool(format!(
            "{}: {} ({}; resolved from AndroidManifest.xml, not aapt2 badging)",
            apk.display(),
            e,
            e.code()
        ))
    })
}

fn validate_manifest_names(manifest: &raydo_apk::Manifest) -> Result<()> {
    raydo_apk::validate_package_name(&manifest.package)
        .map_err(|e| Error::Layout(format!("Invalid manifest package: {e}")))?;
    if let Some(split) = manifest.split.as_deref() {
        raydo_apk::validate_split_name(split)
            .map_err(|e| Error::Layout(format!("Invalid manifest split: {e}")))?;
    }
    Ok(())
}

fn unique_guest_apk_name(
    path: &Path,
    split_name: Option<&str>,
    index: usize,
    used: &mut std::collections::BTreeSet<String>,
) -> String {
    let orig = path
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .filter(|n| !n.is_empty() && !n.contains('/') && !n.contains(':'))
        .unwrap_or_else(|| format!("split_{index}.apk"));
    if used.insert(orig.clone()) {
        return orig;
    }
    let stem: String = split_name
        .unwrap_or("split")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let mut n = index;
    loop {
        let candidate = format!("split_{n}_{stem}.apk");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

fn split_refusal_result(
    opts: &LaunchOpts,
    package: &str,
    code: &str,
    message: &str,
) -> LaunchResult {
    LaunchResult {
        outcome: Outcome::Unsupported,
        code: Some(code.to_string()),
        boot_image: None,
        apk: opts.apk.display().to_string(),
        package: package.to_string(),
        until: opts.until.clone(),
        application_created: false,
        activity_launched: false,
        guest_exit: None,
        guest_signal: None,
        wall_ms: 0,
        activity: None,
        activity_target: None,
        timeout_ms: None,
        application_marker: None,
        activity_marker: None,
        looper_trace: Vec::new(),
        bind_application: BindDelivery {
            request_bytes: None,
            delivered: false,
            app_thread_wire: None,
            code: raydo_binder_peer::peer::BIND_APPLICATION_CODE,
        },
        service_calls: Vec::new(),
        unsupported: Vec::new(),
        stdout: String::new(),
        stderr: String::new(),
        logs: Vec::new(),
        heap: Some(crate::props::effective_heap_json()),
        extra_packages: None,
        processes: None,
        notes: vec![format!("{code}: {message}")],
        abi: None,
        translated: None,
        system_apk: None,
        marker: None,
    }
}

/// Lowercase hex of `bytes`: the `RAYDOLAUNCH_INTENT_BYTES` spelling (the guest
/// unmarshals the Intent payload from it, so an env value never carries a NUL
/// byte or a quoting hazard).
fn hex_bytes(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Read one `key=value` field from a marker file's lines. The guest writes one
/// field per line, so the value is the rest of that line.
fn marker_field<'a>(marker: &'a str, key: &str) -> Option<&'a str> {
    marker
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('=').map(str::trim))
}

/// Read a numeric `key=value` from a marker file's lines.
fn marker_u64(marker: &str, key: &str) -> Option<u64> {
    marker_field(marker, key).and_then(|v| v.parse().ok())
}

/// S3PERF: the skipped-draw reason the guest published in its
/// `activity-resumed.marker`, or `None` when the first traversal drew (or an
/// older guest wrote no evidence at all). `none`/empty means "it drew".
fn resumed_marker_draw_skip(marker: &str) -> Option<String> {
    let value = marker_field(marker, "draw_skip")?;
    if value.is_empty() || value == "none" {
        return None;
    }
    Some(value.to_string())
}

fn bind_guest_seccomp(
    sb: &mut crate::Sandbox<'_>,
    root: &ArtRoot,
    primary_internet: bool,
    zygote_app: Option<&Path>,
) {
    sb.ro_bind(&root.data.join("seccomp"), "/data/seccomp");
    let allow_inet = zygote_app.is_none() && primary_internet;
    if allow_inet {
        sb.ro_bind(
            &root.data.join("seccomp").join(crate::seccomp::GUEST_BLOB_INET_HOST),
            crate::seccomp::GUEST_BLOB,
        );
    }
    if let Some(dir) = zygote_app {
        sb.ro_bind(
            &dir.join("lib/libacos_seccomp_guest.so"),
            "/data/seccomp/libacos_seccomp_guest.so",
        );
    }
}

fn tail(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let start = s.len() - max;
    s[start..].to_string()
}

#[allow(dead_code)]
fn is_file(p: &Path) -> bool {
    p.is_file()
}

#[cfg(test)]
#[path = "probe_line_tests.rs"]
mod probe_line_tests;

#[cfg(test)]
#[path = "shared_boot_image_tests.rs"]
mod shared_boot_image_tests;

#[cfg(test)]
#[path = "crash_evidence_tests.rs"]
mod crash_evidence_tests;

/// VIEW1c M1/L6: the live-view directory is host-only and private.
#[cfg(test)]
#[path = "view_socket_dir_tests.rs"]
mod view_socket_dir_tests;

#[cfg(test)]
#[path = "png_checksum_tests.rs"]
mod png_checksum_tests;
#[cfg(test)]
#[path = "shotz_png_tests.rs"]
mod shotz_png_tests;

#[cfg(test)]
#[path = "md5_frame_tests.rs"]
mod md5_frame_tests;

#[cfg(test)]
#[path = "probe_channel_tests.rs"]
mod probe_channel_tests;

/// S3PERF (E2.17): the skipped-draw evidence is never a readiness gate.
///
/// The guest publishes readiness exactly as main does, and reports a skipped
/// first traversal only as evidence. A visibility skip that never produces a
/// live C1 frame fails early on the short budget (`POST_RESUME_NOT_READY` +
/// `draw_skip=`); an app-postponed pre-draw waits for the normal startup
/// deadline.
#[cfg(test)]
#[path = "skipped_traversal_tests.rs"]
mod skipped_traversal_tests;

/// ABIGATE: the pre-guest ABI refusal is structured, carries its inventory, and
/// can never be read as a pass.
///
/// This is the whole point of the gate: the pre-fix launcher logged
/// `UNSUPPORTED_ABI` and started the guest anyway, so the caller saw a
/// `GUEST_EXITED` app failure (or, on the oldest path, an `INTERNAL`) instead
/// of the documented `UNSUPPORTED_ABI`. `oc` (onCreate) and `resumed` are
/// false because nothing ran, and the `abi` block is the caller's evidence.
#[cfg(test)]
#[path = "abi_gate_tests.rs"]
mod abi_gate_tests;

/// REL3H: unhandled input is a settled observation, not a timeout.
///
/// The rule is only as strong as the framework acks behind it, so these pin the
/// two halves: *when* the guest may take the shortcut (every published event
/// delivered and acknowledged unhandled) and *what* it reports when it does
/// (`settled: true`, `reason: unhandled_input`, `pixels_changed: false`, under
/// the strict rule).
#[cfg(test)]
#[path = "rel3h_unhandled_input_tests.rs"]
mod rel3h_unhandled_input_tests;

/// BACKSETTLE: the `window_reshown` settle rule, on its own.
///
/// Every test states one of the guards the rule must not be able to skip, so a
/// future change that widens it fails here instead of turning a timeout into a
/// false pass:
///
/// * the change is measured against the forest at the gesture's **ack**, so a
///   change that already happened before the action can never bind;
/// * the re-shown window's frame must be a complete stored buffer (no
///   placeholder), and the tree that is bound must be newer than the change and
///   non-empty;
/// * if the app draws after the action within the settle window, that newer
///   frame wins and the re-show never binds;
/// * a window the action *created* becoming top is not a re-show;
/// * `bound: "window-reshown"` carries the token and the frame the host
///   composites, and still reports the measured `pixels_changed`, so an
///   `expect_change: true` claim fails on an unchanged screen.
#[cfg(test)]
#[path = "backsettle_tests.rs"]
mod backsettle_tests;

/// The one freshness rule, driven through the real settle loops: which windows
/// of a guest tree must have their own stored frame before the tree is bound.
#[cfg(test)]
#[path = "window_bind_tests.rs"]
mod window_bind_tests;

/// REFAPPE2E: the final logd dump keeps the sink's absolute ordinals.
#[cfg(test)]
#[path = "final_logd_tests.rs"]
mod final_logd_tests;

#[cfg(test)]
#[path = "panel_touch_tests.rs"]
mod panel_touch_tests;

#[cfg(test)]
#[path = "service_control_hot_attach_tests.rs"]
mod service_control_hot_attach_tests;

#[cfg(test)]
#[path = "picker_routing_tests.rs"]
mod picker_routing_tests;

fn unsupported_recents_reply(cmd: &str) -> serde_json::Value {
    serde_json::json!({
        "ok": false,
        "cmd": cmd,
        "code": "UNSUPPORTED_ANDROID_API",
        "error": "recents not implemented",
    })
}

fn recents_key_reply(cmd: &str, key_code: i32) -> Option<serde_json::Value> {
    (key_code == 187).then(|| unsupported_recents_reply(cmd))
}

#[cfg(test)]
#[path = "recents_key_tests.rs"]
mod recents_key_tests;

#[cfg(test)]
#[path = "shade_gesture_tests.rs"]
mod shade_gesture_tests;

#[cfg(test)]
#[path = "wait_for_alarm_completion_tests.rs"]
mod wait_for_alarm_completion_tests;

#[cfg(test)]
#[path = "network_join_tests.rs"]
mod network_join_tests;

#[cfg(test)]
#[path = "relay_pid_tests.rs"]
mod relay_pid_tests;

#[cfg(test)]
#[path = "activity_theme_tests.rs"]
mod activity_theme_tests;

#[cfg(test)]
#[path = "orientation_deferred_tests.rs"]
mod orientation_deferred_tests;

#[cfg(test)]
#[path = "seccomp_bind_tests.rs"]
mod seccomp_bind_tests;

#[cfg(test)]
#[path = "arm64_auxv_tests.rs"]
mod arm64_auxv_tests;

#[cfg(test)]
#[path = "isolated_spec_tests.rs"]
mod isolated_spec_tests;

#[cfg(test)]
#[path = "auto_network_tests.rs"]
mod auto_network_tests;
