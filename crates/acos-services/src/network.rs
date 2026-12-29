//! Which network this session has — the one fact the framework and the
//! launcher both need.
//!
//! The `network` module ([`crate::modules::network`]) owns the real network
//! (ADR-0030). Three places have to agree with the module's attached profile and
//! none of them can see the module registry:
//!
//! * `ConnectivityManager`'s answer (`crate::connectivity`: capabilities,
//!   `LinkProperties`, the DHCP/DNS facts), which is a **free** parcelable
//!   builder with no host access;
//! * the launcher's sandbox (`acos-art`): whether `--unshare-net` is dropped and
//!   the guest is spawned inside the relay's session netns;
//! * the guest's seccomp program: whether `AF_INET`/`AF_INET6` are allowed.
//!
//! So the module publishes its profile here, at attach, before the guest's
//! command is built, and detach clears it. This is the seam
//! `crate::connectivity`'s old comment promised ("the product will ask the
//! module registry instead"); the env flag it used before
//! (`ACOS_SPIKE_NET`) is now only an override for the standalone `acos-art`
//! binary's own spikes and tests.
//!
//! # One process, one session
//!
//! A launcher process hosts exactly one guest, so one slot is enough and it is
//! what makes the seam usable from the parcelable builders that take no
//! arguments. `acos-services` is otherwise state-in-`ServiceHost`; a second
//! session in one process would have to move this into the host, and that is
//! noted in `docs/handoff/NET5` rather than pretended away.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{OnceLock, RwLock};

use crate::module::Profile;

/// Environment override kept for the standalone `acos-art` binary (its own
/// boundary tests and the NET1–NET4 spike scripts). The product path is the
/// module: a session that attaches `network` needs no variable set.
pub const SPIKE_FLAG: &str = "ACOS_SPIKE_NET";

static PROFILE: AtomicU8 = AtomicU8::new(0);

/// The session's own `offline` control (NET6).
///
/// A phone that loses its network does not only drop packets: the resolver fails
/// fast and the app's sockets are destroyed. The relay does the guest-side half
/// inside the session netns; this flag is the half that lives in the launcher —
/// `dnsproxyd` is served by this process, so the resolver proxy is the one place
/// a *new* lookup can be told the truth without inventing a fake interface.
static OFFLINE: AtomicBool = AtomicBool::new(false);

/// Preset name expanded by the `network` config `block` list.
pub const TELEMETRY_PRESET: &str = "telemetry";

/// Hosts blocked by the `telemetry` preset: Crashlytics reports and settings,
/// Firebase logging, Google Analytics (app-measurement) and Mixpanel.
pub const TELEMETRY_HOSTS: &[&str] = &[
    "*.crashlytics.com",
    "crashlyticsreports-pa.googleapis.com",
    "firebasecrashlyticssymbols.googleapis.com",
    "firebaselogging.googleapis.com",
    "firebaselogging-pa.googleapis.com",
    "app-measurement.com",
    "*.app-measurement.com",
    "app-analytics-services.com",
    "*.app-analytics-services.com",
    "google-analytics.com",
    "*.google-analytics.com",
    "mixpanel.com",
    "*.mixpanel.com",
];

static BLOCKED_LOOKUPS: AtomicU64 = AtomicU64::new(0);

static BLOCKED: OnceLock<RwLock<Vec<String>>> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct SessionEgress {
    pub netd_socket: PathBuf,
    pub relay_session: String,
    pub dns_socket: PathBuf,
}

static SESSION_EGRESS: OnceLock<RwLock<Option<SessionEgress>>> = OnceLock::new();

fn egress_slot() -> &'static RwLock<Option<SessionEgress>> {
    SESSION_EGRESS.get_or_init(|| RwLock::new(None))
}

pub fn set_session_egress(egress: Option<SessionEgress>) {
    if let Ok(mut slot) = egress_slot().write() {
        *slot = egress;
    }
}

#[must_use]
pub fn session_egress() -> Option<SessionEgress> {
    egress_slot().read().ok().and_then(|slot| slot.clone())
}

fn blocked_slot() -> &'static RwLock<Vec<String>> {
    BLOCKED.get_or_init(|| RwLock::new(Vec::new()))
}

fn encode(profile: Profile) -> u8 {
    match profile {
        Profile::Off => 0,
        Profile::Stub => 1,
        Profile::Scripted => 2,
        Profile::Real => 3,
        Profile::Microg => 4,
    }
}

fn decode(value: u8) -> Profile {
    match value {
        1 => Profile::Stub,
        2 => Profile::Scripted,
        4 => Profile::Microg,
        _ => Profile::Real,
    }
}

/// Publish the attached profile (called by the module's `attach`).
pub fn set_profile(profile: Profile) {
    PROFILE.store(encode(profile), Ordering::SeqCst);
}

/// Back to no network (called by the module's `detach`).
pub fn clear() {
    PROFILE.store(0, Ordering::SeqCst);
    OFFLINE.store(false, Ordering::SeqCst);
    BLOCKED_LOOKUPS.store(0, Ordering::Relaxed);
    if let Ok(mut rules) = blocked_slot().write() {
        rules.clear();
    }
    if let Ok(mut egress) = egress_slot().write() {
        *egress = None;
    }
}

/// The profile the module attached, `Off` when it is not attached.
#[must_use]
pub fn profile() -> Profile {
    match PROFILE.load(Ordering::SeqCst) {
        0 => Profile::Off,
        other => decode(other),
    }
}

/// True when the session really has a network interface and traffic.
///
/// `real` is the only profile that does: `stub`/`scripted` are not implemented
/// for this module (there is no scripted network: the real arm already has
/// deterministic online/offline/latency/loss controls, and a fake interface
/// would be a lie about the app's actual connectivity).
#[must_use]
pub fn networked() -> bool {
    profile() == Profile::Real
}

/// The spike override (`ACOS_SPIKE_NET=1`): only the standalone launcher honours
/// it, and only when no module published a profile.
#[must_use]
pub fn spike_override() -> bool {
    matches!(std::env::var(SPIKE_FLAG).as_deref(), Ok("1") | Ok("true"))
}

/// The one gate every consumer asks: does this session have a real network?
#[must_use]
pub fn session_has_network() -> bool {
    networked() || spike_override()
}

/// The process that owns a session's id, published by the engine to its launcher.
pub const NET_SCOPE_ENV: &str = "ACOS_NET_SCOPE";

/// The relay session name for a session id: `acos-<id>-<engine pid>`.
///
/// One rule for every path (NET4): the launcher names the relay session with it,
/// and the module's control ops resolve the same name from the id the caller
/// holds. A session id is unique in one engine only, and all engines of a build
/// share one relay, so the name carries the engine's pid.
#[must_use]
pub fn relay_session_name(session_id: &str) -> String {
    let scope = std::env::var(NET_SCOPE_ENV).unwrap_or_else(|_| std::process::id().to_string());
    format!("acos-{session_id}-{scope}")
}

/// Publish the session's `offline` control (NET6).
///
/// Set by the `network` module's `offline`/`online` op **after** the relay
/// accepted the change, and read by the resolver proxy this process serves: while
/// offline every `getaddrinfo` answers `EAI_NODATA` (Android's
/// `UnknownHostException`) instead of resolving a name the session cannot route
/// to. That is the same answer a phone gives in airplane mode, and it is what
/// keeps a lookup bounded when the app's `InetAddress` cache has expired.
pub fn set_offline(offline: bool) {
    OFFLINE.store(offline, Ordering::SeqCst);
}

/// Is this session's network switched off by its own `offline` control?
///
/// `false` whenever the module is off: a session with no network at all answers
/// `EAI_NODATA` because there is no resolver proxy, not because of this flag.
#[must_use]
pub fn offline() -> bool {
    OFFLINE.load(Ordering::SeqCst)
}

/// Publish the normalized host names blocked by this session's resolver proxy.
pub fn set_blocked(rules: &[String]) {
    if let Ok(mut slot) = blocked_slot().write() {
        *slot = rules.to_vec();
    }
}

/// The blocked host names in rule order.
#[must_use]
pub fn blocked_names() -> Vec<String> {
    blocked_slot()
        .read()
        .map(|rules| rules.clone())
        .unwrap_or_default()
}

/// Count one lookup that the block list refused.
pub fn note_blocked_lookup() {
    BLOCKED_LOOKUPS.fetch_add(1, Ordering::Relaxed);
}

/// The lookups refused by the block list since the module was attached.
#[must_use]
pub fn blocked_lookups() -> u64 {
    BLOCKED_LOOKUPS.load(Ordering::Relaxed)
}

/// True when `host` matches a blocked name or `*.suffix` wildcard.
#[must_use]
pub fn host_blocked(host: &str) -> bool {
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if name.is_empty() {
        return false;
    }
    let Ok(rules) = blocked_slot().read() else {
        return false;
    };
    rules.iter().any(|rule| {
        if let Some(suffix) = rule.strip_prefix("*.") {
            name.len() > suffix.len() + 1
                && name.ends_with(suffix)
                && name.as_bytes()[name.len() - suffix.len() - 1] == b'.'
        } else {
            name == *rule
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The slot is process-wide, so the tests that touch it run in one thread and
    /// restore `off` afterwards. `ACOS_SPIKE_NET` is not set by the test harness.
    #[test]
    fn the_module_profile_is_the_gate_and_off_is_the_default() {
        clear();
        assert_eq!(profile(), Profile::Off);
        assert!(!networked());
        assert!(!session_has_network());

        set_profile(Profile::Real);
        assert_eq!(profile(), Profile::Real);
        assert!(networked());
        assert!(session_has_network());
        assert_eq!(
            relay_session_name("verify-7"),
            format!("acos-verify-7-{}", std::process::id())
        );

        // A profile the module does not implement is still *not* a network: the
        // gate asks for `real`, so a stray `stub` can never fake one.
        set_profile(Profile::Stub);
        assert!(!networked());

        set_profile(Profile::Microg);
        assert_eq!(profile(), Profile::Microg);
        assert!(!networked());
        assert!(!session_has_network());

        // NET6: the offline control is process-wide like the profile, and detach
        // clears it (a detached module cannot leave a session resolving names it
        // cannot reach).
        assert!(!offline());
        set_offline(true);
        assert!(offline());
        clear();
        assert!(!offline());

        // The opt-in name blocklist is process-wide and detach clears it.
        assert!(blocked_names().is_empty());
        set_blocked(&["blocked.test".to_string(), "*.wild.test".to_string()]);
        assert_eq!(
            blocked_names(),
            vec!["blocked.test".to_string(), "*.wild.test".to_string()]
        );
        assert!(host_blocked("blocked.test"));
        assert!(host_blocked("BLOCKED.TEST."));
        assert!(host_blocked("a.wild.test"));
        assert!(!host_blocked("wild.test"));
        assert!(!host_blocked("blocked.test.evil"));
        assert!(!host_blocked("other.test"));
        clear();
        assert!(blocked_names().is_empty());
        assert!(!host_blocked("blocked.test"));

        clear();
        assert_eq!(profile(), Profile::Off);
    }
}
