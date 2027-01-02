//! # The production zygote (`RAYDO_ART_ZYGOTE=on`, ZPROD P2)
//!
//! Owner: `docs/decisions/2026-11-14-zygote-prod.md` §2–§4, `DECISIONS.md`
//! ADR-0026 decision 1. This module is the **P1 port**: the keeper launcher, the
//! plan directory, the command FIFO and the four verbs
//! (`spawn`/`kill`/`boot_epoch`/`reset`) that `research/zygote-proto/z4/reset.py`
//! drove from Python.
//!
//! ## What a keeper is
//!
//! ```text
//! PersistentZygote (this type, owned by `raydo serve`)
//! └── keeper launcher  `raydo-art launch`  (RAYDO_ZYGOTE_APP + RAYDO_ZYGOTE_PLAN_DIR
//!     │                                    + RAYDO_ZYGOTE_N=0 + RAYDO_ZYGOTE_PERSIST=1)
//!     └── bwrap → ZygoteApp  (PID 2 of its sandbox; the pre-fork core, built once)
//!         ├── child tag 0 : own mount ns + own pidns + own run root
//!         └── child tag k
//! ```
//!
//! The keeper is **not** a session: it has no peer, no `ServiceHost` and no
//! contract of its own. It only forks and reaps children on request.
//!
//! ## The contract (files, exactly as Z4 wrote them)
//!
//! | file | writer | meaning |
//! |---|---|---|
//! | `<plan>/ready` | zygote | `epoch=<n> boot_ms=<ms>` — the zygote is up |
//! | `<plan>/zygote.pid` | zygote | the zygote's pid inside its sandbox |
//! | `<plan>/cmd` | host | a **FIFO**: `spawn <tag>` / `kill <tag>` / `exit` |
//! | `<plan>/<tag>/argv` | session launcher | the session published its contract |
//! | `<plan>/<tag>/binds` | **host (this module)** | the run root the child binds |
//! | `<plan>/<tag>/pid` | zygote | the child's pid |
//! | `<plan>/<tag>/spawned` | zygote | `pid=<n>` — the spawn was acked |
//! | `<plan>/<tag>/reaped` | zygote | `status=0x9 pid=<n>` — the kill was acked |
//!
//! Every ack is a **file the zygote wrote**, never a host-side guess: a missing
//! or timed-out ack is a structured error (`ZygoteError::AckTimeout`), never a
//! silent fallback to the exec path (§6 "reset is never best effort").
//!
//! ## What this increment does NOT do (orchestrator decision, 2026-11-14)
//!
//! * **No per-child cgroup (F3)** — deferred to P3. Children share the keeper's
//!   scope, so a child is killed **by process group**, never by `cgroup.kill`
//!   (that is what Z7 §6 measured taking the zygote down). Consequence, stated
//!   in every reply that carries memory: session memory is *not* per-child
//!   under the zygote.
//! * No fd allowlist (F4), no pre-fork invariant assert (F5), no `tgkill`
//!   filter (F2 defence-in-depth): P3/P4.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::Error;

/// Default idle exit: the keeper ends itself after this long with no live child.
/// Orchestrator decision (2026-11-14): the **default is "live until `raydo serve`
/// ends"**, an idle exit is opt-in through this knob.
pub const DEFAULT_IDLE_EXIT_S: u64 = 0;
/// How long a `spawn`/`kill` ack may take before the keeper is declared dead.
pub const DEFAULT_ACK_TIMEOUT_MS: u64 = 30_000;
/// How long the zygote may take to build its pre-fork core (ZPROD1 measured
/// 13 ms; a cold boot image or a debug build is far slower).
pub const DEFAULT_READY_TIMEOUT_MS: u64 = 180_000;

/// What a keeper is valid for. A zygote's pre-fork heap only makes sense for one
/// such tuple (§3), so one keeper per key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ZygoteKey {
    pub apk: String,
    pub boot_image: String,
    pub width: u32,
    pub height: u32,
    pub density: u32,
    pub status_inset: u32,
    pub nav_inset: u32,
    pub insets: String,
    pub animations: String,
    pub theme: String,
    /// MPROC1: the extra APKs the session installs, in the caller's order. A
    /// child forked for one package set must never serve a session that asks
    /// for another, so the list is part of the identity (and of the hash).
    pub extra_apks: Vec<String>,
    /// Split APKs for the primary package, in AOSP sorted order.
    pub split_apks: Vec<String>,
    pub abi: String,
}

impl ZygoteKey {
    /// A filesystem-safe directory name for this key (stable, sorted, short).
    pub fn dir_name(&self) -> String {
        let mut hash: u64 = 0xcbf29ce484222325;
        let geometry = format!(
            "{}x{}@{}/{}/{}",
            self.width, self.height, self.density, self.status_inset, self.nav_inset
        );
        let mut parts: Vec<&str> = vec![
            self.apk.as_str(),
            self.boot_image.as_str(),
            geometry.as_str(),
            self.insets.as_str(),
            self.animations.as_str(),
            self.theme.as_str(),
            self.abi.as_str(),
        ];
        parts.extend(self.extra_apks.iter().map(String::as_str));
        parts.extend(self.split_apks.iter().map(String::as_str));
        for part in parts {
            for byte in part.as_bytes() {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x100000001b3);
            }
            hash ^= 0xff;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!(
            "{}-{}x{}-{}-{}-{:016x}",
            short_hash(&self.apk, 8),
            self.width,
            self.height,
            self.density,
            self.insets,
            hash
        )
    }

    /// The key as it is reported in replies (never a path).
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "apk": self.apk,
            "boot_image": self.boot_image,
            "width": self.width,
            "height": self.height,
            "density": self.density,
            "status_inset": self.status_inset,
            "nav_inset": self.nav_inset,
            "insets": self.insets,
            "animations": self.animations,
            "theme": self.theme,
            "extra_apks": self.extra_apks,
            "split_apks": self.split_apks,
            "abi": self.abi,
        })
    }
}

fn short_hash(text: &str, hex: usize) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")[..hex].to_string()
}

/// Why a keeper could not do what it was asked. Every variant is fatal for the
/// *session*, never for the process: the engine turns it into `ZYGOTE_DEAD`
/// plus a new boot epoch and a refork (§6).
#[derive(Debug)]
pub enum ZygoteError {
    /// The keeper process is gone (or its `ready` file vanished).
    Dead {
        status: Option<String>,
        tail: String,
    },
    /// The keeper is alive but never acked a verb.
    AckTimeout {
        verb: String,
        tag: u32,
        waited_ms: u64,
        tail: String,
    },
    /// The keeper never came up.
    NotReady {
        waited_ms: u64,
        tail: String,
    },
    /// A contract file was absent or unparsable.
    Contract(String),
    Io(String),
}

impl std::fmt::Display for ZygoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ZygoteError::Dead { status, tail } => write!(
                f,
                "ZYGOTE_DEAD: the zygote keeper is gone (exit {}) last log: {}",
                status.as_deref().unwrap_or("unknown"),
                tail
            ),
            ZygoteError::AckTimeout { verb, tag, waited_ms, tail } => write!(
                f,
                "ZYGOTE_DEAD: `{verb} {tag}` was not acked within {waited_ms} ms (keeper not responding) last log: {tail}"
            ),
            ZygoteError::NotReady { waited_ms, tail } => write!(
                f,
                "ZYGOTE_DEAD: the zygote never wrote <plan>/ready within {waited_ms} ms: {tail}"
            ),
            ZygoteError::Contract(detail) => write!(f, "ZYGOTE_DEAD: {detail}"),
            ZygoteError::Io(detail) => write!(f, "ZYGOTE_DEAD: io: {detail}"),
        }
    }
}

impl From<io::Error> for ZygoteError {
    fn from(error: io::Error) -> Self {
        ZygoteError::Io(error.to_string())
    }
}

impl From<ZygoteError> for Error {
    fn from(error: ZygoteError) -> Self {
        // The message starts with `ZYGOTE_DEAD` so a caller can classify it
        // without parsing prose, exactly like the other structured seams.
        Error::Zygote(error.to_string())
    }
}

pub type ZygoteResult<T> = std::result::Result<T, ZygoteError>;

/// One child of the keeper, as the host observed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZygoteChild {
    pub tag: u32,
    pub child_pid: u32,
    /// The forked warden PID translated from the keeper's PID namespace into
    /// the host PID namespace. `SO_PEERCRED` on the host listener reports host
    /// PIDs, so this is the value the primary listener is bound to.
    pub host_pid: u32,
    pub run_root: PathBuf,
}

impl ZygoteChild {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "tag": self.tag,
            "child_pid": self.child_pid,
            "host_pid": self.host_pid,
            "run_root": self.run_root.display().to_string(),
        })
    }
}

/// The keepers one `raydo serve` owns (§3: at most one per [`ZygoteKey`]).
#[derive(Default)]
pub struct ZygoteRegistry {
    keepers: HashMap<ZygoteKey, PersistentZygote>,
    next_tag: u32,
}

impl ZygoteRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.keepers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keepers.is_empty()
    }

    /// The keeper for `key`, booting one if this is the first request (§3).
    pub fn keeper_mut(&mut self, key: &ZygoteKey) -> Option<&mut PersistentZygote> {
        self.keepers.get_mut(key)
    }

    pub fn insert(&mut self, key: ZygoteKey, keeper: PersistentZygote) {
        self.keepers.insert(key, keeper);
    }

    /// Drop a keeper from the registry (the dead-keeper restart path, ZPROD4).
    /// The caller has already shut it down; a removed keeper can never answer.
    pub fn remove(&mut self, key: &ZygoteKey) -> Option<PersistentZygote> {
        self.keepers.remove(key)
    }

    /// A tag that no live session of this serve holds. Tags are never reused, so
    /// a stale contract in `<plan>/<tag>` can never be mistaken for a new child.
    pub fn allocate_tag(&mut self) -> u32 {
        let tag = self.next_tag;
        self.next_tag = self.next_tag.wrapping_add(1);
        tag
    }

    /// Shut every keeper down (serve exit — §3 "the keeper outlives sessions,
    /// never a serve").
    pub fn shutdown_all(&mut self) {
        for (_, mut keeper) in self.keepers.drain() {
            keeper.shutdown();
        }
    }

    /// The keeper launcher pids this registry owns (a leak check reads these:
    /// after `shutdown_all` none of them may be alive).
    pub fn keeper_pids(&self) -> Vec<u32> {
        self.keepers
            .values()
            .filter_map(PersistentZygote::keeper_pid)
            .collect()
    }

    /// The last child pid this registry handed out for `tag` of `key`.
    pub fn child_pid_of(&self, key: &ZygoteKey, tag: u32) -> Option<u32> {
        self.keepers.get(key).and_then(|k| k.child_pid_of(tag))
    }

    pub fn epochs(&self) -> HashMap<String, String> {
        self.keepers
            .iter()
            .map(|(key, keeper)| (key.dir_name(), keeper.boot_epoch().to_string()))
            .collect()
    }
}

impl Drop for ZygoteRegistry {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

/// The persistent zygote keeper (§2/§4). One per (APK, boot image, geometry,
/// insets, animations); owned by the engine, never by a session.
pub struct PersistentZygote {
    root: PathBuf,
    plan: PathBuf,
    key: ZygoteKey,
    keeper: Option<Child>,
    cmd: Option<File>,
    epoch: String,
    zygote_pid: u32,
    boot_ms: Option<u64>,
    idle_exit_s: u64,
    ack_timeout: Duration,
    log_path: PathBuf,
    /// The last child this keeper handed out per tag (so `previous_child_pid`
    /// survives a kill even after `<tag>/pid` was removed).
    last_child: HashMap<u32, u32>,
    /// NET2: the netd `dnsproxyd` responder for this keeper's current session,
    /// served on `<plan>/<tag>/sock` — the directory the zygote child mounts as
    /// `/dev/socket`. This is the fourth producer (`prepare_session`); the
    /// launcher's own dir is not the one a zygote child sees.
    dns: Option<crate::spike_net::DnsProxy>,
}

impl PersistentZygote {
    /// Boot a keeper for `key`.
    ///
    /// `binary` is the `raydo-art` executable the *session* launchers also use, so
    /// the keeper and its children are the same build by construction. `env`
    /// carries the launch-time sandbox knobs the engine already decided
    /// (geometry, fonts, sysroot); the zygote-specific variables are set here and
    /// never inherited from the caller (§7: the product knob is the single
    /// `RAYDO_ART_ZYGOTE`).
    pub fn start(
        root: &Path,
        key: ZygoteKey,
        binary: &Path,
        apk: &Path,
        env: &[(String, String)],
        zygote_build: &Path,
    ) -> ZygoteResult<Self> {
        let root = root.join(key.dir_name());
        fs::create_dir_all(&root)?;
        let plan = root.join("plan");
        fs::create_dir_all(&plan)?;
        let log_path = root.join("keeper.log");

        let cmd_path = plan.join("cmd");
        // A stale FIFO from a dead serve would be opened happily and never read.
        let _ = fs::remove_file(&cmd_path);
        make_fifo(&cmd_path)?;
        // ZPROD4: a restarted keeper must not inherit the dead keeper's contract.
        // `ready` carries the boot epoch, so a stale file would make a brand-new
        // zygote answer with the dead epoch (and the restart would look like a
        // reset on a live keeper). §4.2: nothing the old process wrote survives.
        let _ = fs::remove_file(plan.join("ready"));
        let _ = fs::remove_file(plan.join("zygote.pid"));

        let timeout = Duration::from_millis(DEFAULT_READY_TIMEOUT_MS);
        let started = Instant::now();
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&log_path)?;
        let log_err = log.try_clone()?;
        let out = root.join("out");
        fs::create_dir_all(&out)?;
        let mut command = Command::new(binary);
        command
            .arg("launch")
            .arg("--apk")
            .arg(apk)
            .arg("--until")
            .arg("activity-resumed")
            .arg("--out")
            .arg(&out)
            .arg("--timeout")
            .arg("300")
            // The keeper is a zygote host, not a session: no interactive peer,
            // no live probe. It only serves the command FIFO.
            .env("RAYDO_ZYGOTE_APP", zygote_build)
            .env("RAYDO_ZYGOTE_PLAN_DIR", &plan)
            // N=0: the cohort is forked on request, not once at boot.
            .env("RAYDO_ZYGOTE_N", "0")
            .env("RAYDO_ZYGOTE_PERSIST", "1")
            .env_remove("RAYDO_ZYGOTE_SESSION")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err));
        for (name, value) in env {
            command.env(name, value);
        }
        let keeper = command
            .spawn()
            .map_err(|error| ZygoteError::Io(format!("cannot start the keeper: {error}")))?;
        let ready_path = plan.join("ready");
        let mut zygote = PersistentZygote {
            root,
            plan,
            key,
            keeper: Some(keeper),
            cmd: None,
            epoch: String::new(),
            zygote_pid: 0,
            boot_ms: None,
            idle_exit_s: idle_exit_from_env(),
            ack_timeout: ack_timeout_from_env(),
            log_path,
            last_child: HashMap::new(),
            dns: None,
        };
        // O_RDWR: neither side blocks on open, and the FIFO never signals EOF
        // when one writer restarts (the keeper never sees a spurious `cmd eof`).
        let fd = OpenOptions::new().read(true).write(true).open(&cmd_path)?;
        zygote.cmd = Some(fd);
        if !zygote.wait_path(&ready_path, timeout, started) {
            let tail = zygote.log_tail(20);
            zygote.shutdown();
            return Err(ZygoteError::NotReady {
                waited_ms: started.elapsed().as_millis() as u64,
                tail,
            });
        }
        let ready = read_kv(&ready_path)
            .ok_or_else(|| ZygoteError::Contract("<plan>/ready is unreadable".into()))?;
        zygote.epoch = ready.get("epoch").cloned().unwrap_or_default();
        zygote.boot_ms = ready.get("boot_ms").and_then(|v| v.parse().ok());
        zygote.zygote_pid = fs::read_to_string(zygote.plan.join("zygote.pid"))
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .ok_or_else(|| ZygoteError::Contract("<plan>/zygote.pid is unreadable".into()))?;
        Ok(zygote)
    }

    pub fn key(&self) -> &ZygoteKey {
        &self.key
    }

    /// The keeper's own directory (`<art-context>/zygote/<key>/`).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `<plan>/<tag>` — the directory the session launcher and the child share.
    pub fn plan(&self) -> &Path {
        &self.plan
    }

    pub fn session_dir(&self, tag: u32) -> PathBuf {
        self.plan.join(tag.to_string())
    }

    /// `epoch=<n>` from `<plan>/ready`: **unchanged** across a reset, and a new
    /// value whenever the keeper restarted (§4.5/§6).
    pub fn boot_epoch(&self) -> &str {
        &self.epoch
    }

    /// The zygote's pid inside its sandbox.
    pub fn zygote_pid(&self) -> u32 {
        self.zygote_pid
    }

    pub fn boot_ms(&self) -> Option<u64> {
        self.boot_ms
    }

    pub fn idle_exit_s(&self) -> u64 {
        self.idle_exit_s
    }

    /// The keeper launcher's pid (the process this struct reaps on shutdown).
    pub fn keeper_pid(&self) -> Option<u32> {
        self.keeper.as_ref().map(Child::id)
    }

    pub fn child_pid_of(&self, tag: u32) -> Option<u32> {
        read_pid(&self.session_dir(tag).join("pid")).or_else(|| self.last_child.get(&tag).copied())
    }

    pub fn run_root_of(&self, tag: u32) -> PathBuf {
        self.session_dir(tag).join("run")
    }

    /// Is the keeper process (and its zygote) still there? A dead keeper is a
    /// **reported** condition, never a silent fallback (§6).
    pub fn alive(&mut self) -> bool {
        let Some(child) = self.keeper.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => {}
            _ => return false,
        }
        self.plan.join("ready").is_file() && self.plan.join("zygote.pid").is_file()
    }

    /// Why the keeper is dead, as the reply carries it: exit status + log tail.
    pub fn dead_reason(&mut self) -> Option<ZygoteError> {
        if self.alive() {
            return None;
        }
        let status = self
            .keeper
            .as_mut()
            .and_then(|child| child.try_wait().ok().flatten())
            .map(describe_status);
        Some(ZygoteError::Dead {
            status,
            tail: self.log_tail(20),
        })
    }

    /// Prepare `<plan>/<tag>` for a **fresh** child: empty `run` and `sock`, and
    /// no contract or ack from the previous child (§4.2: "nothing the old child
    /// wrote survives"). The previous launcher's `run-relay` sibling goes too,
    /// unless its `owner` process is still alive.
    pub fn prepare_session(&mut self, tag: u32) -> ZygoteResult<PathBuf> {
        // The previous session's resolver stops with its socket directory: a
        // responder left on the old inode would leak a thread and serve nobody.
        self.dns = None;
        let dir = self.session_dir(tag);
        fs::create_dir_all(&dir)?;
        for sub in ["run", "sock"] {
            let path = dir.join(sub);
            crate::session_data::remove_tree(&path)?;
            fs::create_dir_all(&path)?;
        }
        // The primary listener lives in a private sibling directory, outside
        // the shared `sock/` mounted at `/dev/socket` in secondary processes.
        let peer_primary = dir.join("peer");
        crate::session_data::remove_tree(&peer_primary)?;
        fs::create_dir_all(&peer_primary)?;
        let relay = dir.join("run-relay");
        if !crate::run_dir_is_live(&relay) {
            crate::session_data::remove_tree(&relay)?;
        }
        // X1Z: the per-session scoped Landlock plan lives under `seccomp/`; a
        // previous child's plan must never survive into a fresh session.
        crate::session_data::remove_tree(&dir.join("seccomp"))?;
        for name in [
            "argv",
            "argv.tmp",
            "binds",
            "binds.tmp",
            "session.json",
            "session.json.tmp",
            "intent.hex",
            "intent.hex.tmp",
            "keystore.env",
            "keystore.env.tmp",
            "guest.fifo",
            "probe.fifo",
            "spawned",
            "reaped",
            "pid",
            "expected_pid",
            "expected_pid.ack",
            "expected_pid.ack.tmp",
        ] {
            match fs::remove_file(dir.join(name)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        // The child binds its own run root; the directories it mounts must exist
        // before `spawn` so the bind cannot race the fork.
        for sub in [
            "run/dalvik-cache",
            "run/misc",
            "run/tmp",
            "run/out",
            "run/task",
            "run/app-lib",
            "run/app-stage",
            "run/app-installed",
        ] {
            fs::create_dir_all(dir.join(sub))?;
        }
        // NET2: `<plan>/<tag>/sock` is bound at `/dev/socket` in the zygote child,
        // so the resolver proxy has to be served there (not in the launcher's
        // directory, which the child never sees). Held until the next session.
        self.dns =
            crate::spike_net::serve_dnsproxyd_if_enabled(&dir.join("sock")).map_err(|e| {
                ZygoteError::Io(format!("dnsproxyd in {}: {e}", dir.join("sock").display()))
            })?;
        Ok(dir)
    }

    /// Publish `<plan>/<tag>/binds`: the run root, sockets, package storage view
    /// and per-child Landlock plan the child is told to bind (the host half of
    /// the Z4 contract, `drive.write_binds`).
    ///
    /// X1Z: the session package comes from the launcher's `session.json` and
    /// must agree with the package line in `argv`; a missing, unparsable,
    /// invalid, or mismatched contract fails closed before any bind row or
    /// storage view is published.
    pub fn publish_binds(&self, tag: u32) -> ZygoteResult<()> {
        let dir = self.session_dir(tag);
        let package = session_contract_package(&dir)?;
        let app_data = crate::session_data::zygote_data_path(&self.key.dir_name(), tag)
            .map_err(|error| ZygoteError::Io(format!("resolve zygote app-data: {error}")))?;
        let storage = crate::session_data::provision_package_storage(&app_data, &package)
            .map_err(|error| {
                ZygoteError::Contract(format!(
                    "cannot provision package storage for {package:?} in {}: {error}",
                    app_data.display()
                ))
            })?;
        let guest_files = format!("/storage/emulated/0/Android/data/{package}/files");
        let guest_cache = format!("/storage/emulated/0/Android/data/{package}/cache");
        let plan_dir = dir.join("seccomp");
        let plan = crate::landlock::write_scoped_plan(
            &plan_dir,
            &[guest_files.clone(), guest_cache.clone()],
            None,
        )
        .map_err(|error| {
            ZygoteError::Contract(format!(
                "cannot publish the per-child Landlock plan in {}: {error}",
                plan_dir.display()
            ))
        })?;

        let data_name = crate::session_data::zygote_data_name(&self.key.dir_name(), tag);
        let view_in_keeper = format!("/session-data/{data_name}.storage/{package}");
        let app_lib_guest = if self.key.abi == raydo_apk::ARM64_ABI {
            "/data/app-lib/lib"
        } else {
            "/data/app-lib"
        };
        let rows = [
            (
                format!("/sessions/{tag}/run/dalvik-cache"),
                "/data/dalvik-cache",
            ),
            (format!("/sessions/{tag}/run/misc"), "/data/misc"),
            (format!("/sessions/{tag}/run/tmp"), "/data/tmp"),
            (format!("/sessions/{tag}/run/out"), "/data/out"),
            (format!("/sessions/{tag}/run/task"), "/data/task"),
            (
                format!("/session-data/{data_name}"),
                "/data/app-data",
            ),
            (format!("/sessions/{tag}/run/app-lib"), app_lib_guest),
            (format!("/sessions/{tag}/sock"), "/dev/socket"),
            (
                format!("/sessions/{tag}/peer/peer.sock"),
                "/data/raydo-launch.sock",
            ),
        ];
        let mut text = String::new();
        for (a, b) in rows {
            text.push_str(&a);
            text.push('\t');
            text.push_str(b);
            text.push('\n');
        }
        text.push_str(&format!("/sessions/{tag}/run/app-stage\t/data/app-stage\tro\n"));
        text.push_str(&format!(
            "/sessions/{tag}/run/app-installed\t/data/app-installed\tro\n"
        ));
        text.push_str(&view_in_keeper);
        text.push_str("\t/storage/emulated/0\tro\n");
        text.push_str(&format!("{view_in_keeper}/Android/data/{package}/files"));
        text.push('\t');
        text.push_str(&guest_files);
        text.push_str("\trw\n");
        text.push_str(&format!("{view_in_keeper}/Android/data/{package}/cache"));
        text.push('\t');
        text.push_str(&guest_cache);
        text.push_str("\trw\n");
        if plan.is_some() {
            text.push_str(&format!("/sessions/{tag}/seccomp/landlock.run.plan"));
            text.push('\t');
            text.push_str(crate::landlock::GUEST_PLAN);
            text.push_str("\tro\n");
        }
        write_atomic(&dir.join("binds"), text.as_bytes())?;
        let _ = storage.commit();
        Ok(())
    }

    /// Wait until the session launcher published `<plan>/<tag>/argv`, then write
    /// `binds`. Returns the launcher-observed contract path.
    pub fn wait_contract(&mut self, tag: u32, timeout: Duration) -> ZygoteResult<()> {
        self.wait_contract_with(tag, timeout, || None)
    }

    /// [`Self::wait_contract`] that also watches the **peer** that has to produce
    /// the contract (the session launcher process, owned by the caller).
    ///
    /// ZPROD5: the contract timeout alone is not a diagnosis. A launcher that
    /// exits before it writes `<plan>/<tag>/argv` (measured: `raydo serve`'s bench
    /// cohort, where the session dir pushed `peer/peer.sock` past `sun_path` and
    /// the launcher died with `io: path must be shorter than SUN_LEN`) left the
    /// engine waiting the full 180 s with nothing but the *keeper's* log. Here the
    /// caller passes `peer_gone`, which returns `Some(reason)` as soon as the
    /// launcher can no longer answer; the reason becomes the `ZYGOTE_DEAD` detail
    /// (the launcher's exit status and its stderr tail, not a timeout).
    pub fn wait_contract_with<F>(
        &mut self,
        tag: u32,
        timeout: Duration,
        peer_gone: F,
    ) -> ZygoteResult<()>
    where
        F: FnMut() -> Option<String>,
    {
        self.wait_argv_with(tag, timeout, peer_gone)?;
        self.publish_binds(tag)
    }

    /// Wait only for the launcher's `<plan>/<tag>/argv` contract.
    ///
    /// The Host Zygote spawn path needs this split: the child waits inside the
    /// sandbox for `<tag>/binds`, so the host forks, binds the keeper-confirmed
    /// child PID to the session's primary listener, and only then publishes
    /// `binds`. That ordering removes any race where the child connects before
    /// its expected PID is known.
    pub fn wait_argv_with<F>(
        &mut self,
        tag: u32,
        timeout: Duration,
        mut peer_gone: F,
    ) -> ZygoteResult<()>
    where
        F: FnMut() -> Option<String>,
    {
        let argv = self.session_dir(tag).join("argv");
        let started = Instant::now();
        while started.elapsed() < timeout {
            if argv.is_file() {
                return Ok(());
            }
            if !self.alive() {
                return Err(self.dead_reason().unwrap_or(ZygoteError::Contract(
                    "the keeper died before <tag>/argv".into(),
                )));
            }
            if let Some(reason) = peer_gone() {
                return Err(ZygoteError::Contract(format!(
                    "the session launcher cannot publish `<plan>/{tag}/argv` and never will \
                     (waited {} ms): {reason}",
                    started.elapsed().as_millis()
                )));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(ZygoteError::AckTimeout {
            verb: "argv".into(),
            tag,
            waited_ms: started.elapsed().as_millis() as u64,
            tail: self.log_tail(20),
        })
    }

    /// `spawn <tag>`: the zygote forks one fresh child for an already-published
    /// contract and acks it in `<plan>/<tag>/spawned` (§4.4).
    pub fn spawn(&mut self, tag: u32) -> ZygoteResult<ZygoteChild> {
        let dir = self.session_dir(tag);
        let _ = fs::remove_file(dir.join("spawned"));
        let _ = fs::remove_file(dir.join("pid"));
        self.send(&format!("spawn {tag}"))?;
        let ack = self.wait_ack(&dir.join("spawned"), "spawn", tag)?;
        let child_pid = ack
            .get("pid")
            .and_then(|v| v.parse().ok())
            .or_else(|| read_pid(&dir.join("pid")))
            .ok_or_else(|| {
                ZygoteError::Contract(format!("spawn ack for tag {tag} named no pid"))
            })?;
        let host_pid = self.keeper_pid().and_then(|keeper| {
            resolve_host_child_pid(keeper, child_pid)
        }).ok_or_else(|| {
            ZygoteError::Contract(format!(
                "spawn ack for tag {tag} named pid {child_pid} with no matching host process under the keeper"
            ))
        })?;
        self.last_child.insert(tag, child_pid);
        Ok(ZygoteChild {
            tag,
            child_pid,
            host_pid,
            run_root: dir.join("run"),
        })
    }

    /// `kill <tag>`: the zygote SIGKILLs **that child's process group** and reaps
    /// it; siblings and the zygote are untouched (§4.1, §6: by pid/group, never
    /// by `cgroup.kill`).
    pub fn kill(&mut self, tag: u32) -> ZygoteResult<Option<u32>> {
        let dir = self.session_dir(tag);
        let previous = self.child_pid_of(tag);
        let _ = fs::remove_file(dir.join("reaped"));
        let _ = fs::remove_file(dir.join("spawned"));
        self.send(&format!("kill {tag}"))?;
        let ack = self.wait_ack(&dir.join("reaped"), "kill", tag)?;
        let _ = fs::remove_file(dir.join("pid"));
        Ok(ack.get("pid").and_then(|v| v.parse().ok()).or(previous))
    }

    /// §4: the whole reset — kill one child, wipe its run root, fork one fresh
    /// child from the **same** zygote (same pid, same boot epoch).
    ///
    /// The session launcher is the caller's business (it is the session's peer and
    /// its `ServiceHost`): the engine stops the old launcher, calls this, and
    /// starts a new launcher for the returned tag. Returns `(previous, fresh)`.
    pub fn clear_app_data(&self, tag: u32) -> ZygoteResult<()> {
        let path = crate::session_data::zygote_data_path(&self.key.dir_name(), tag)
            .map_err(|error| ZygoteError::Io(error.to_string()))?;
        crate::session_data::remove_session_path(&path)
            .map_err(|error| ZygoteError::Io(error.to_string()))
    }

    pub fn reset(&mut self, tag: u32, clear_app_data: bool) -> ZygoteResult<(Option<u32>, ZygoteChild)> {
        let previous = self.kill(tag)?;
        self.prepare_session(tag)?;
        if clear_app_data {
            self.clear_app_data(tag)?;
        }
        let fresh = self.spawn(tag)?;
        Ok((previous, fresh))
    }

    /// Send one verb line on `<plan>/cmd`. The FIFO is held open O_RDWR by this
    /// process for its whole life, so a write never blocks on a reader.
    pub fn send(&mut self, line: &str) -> ZygoteResult<()> {
        if !self.alive() {
            return Err(self.dead_reason().unwrap_or(ZygoteError::Dead {
                status: None,
                tail: self.log_tail(20),
            }));
        }
        let Some(cmd) = self.cmd.as_mut() else {
            return Err(ZygoteError::Dead {
                status: None,
                tail: self.log_tail(20),
            });
        };
        cmd.write_all(line.as_bytes())?;
        cmd.write_all(b"\n")?;
        cmd.flush()?;
        Ok(())
    }

    /// Shut the keeper down and reap it. Idempotent; also the `Drop` path, so a
    /// serve that panics cannot leak a zygote (§3, and the acceptance "keeper not
    /// leaked after serve exit").
    pub fn shutdown(&mut self) {
        if let Some(mut cmd) = self.cmd.take() {
            let _ = cmd.write_all(b"exit\n");
            let _ = cmd.flush();
        }
        if let Some(mut keeper) = self.keeper.take() {
            // The keeper launcher owns bwrap --die-with-parent, so ending the
            // launcher ends the zygote; the grace period lets it exit cleanly.
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = keeper.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = keeper.kill();
            let _ = keeper.wait();
        }
    }

    fn wait_ack(
        &mut self,
        path: &Path,
        verb: &str,
        tag: u32,
    ) -> ZygoteResult<HashMap<String, String>> {
        let started = Instant::now();
        while started.elapsed() < self.ack_timeout {
            if let Some(kv) = read_kv(path) {
                if !kv.is_empty() {
                    return Ok(kv);
                }
            }
            if !self.alive() {
                return Err(self.dead_reason().unwrap_or(ZygoteError::Dead {
                    status: None,
                    tail: self.log_tail(20),
                }));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(ZygoteError::AckTimeout {
            verb: verb.into(),
            tag,
            waited_ms: started.elapsed().as_millis() as u64,
            tail: self.log_tail(20),
        })
    }

    fn wait_path(&mut self, path: &Path, timeout: Duration, started: Instant) -> bool {
        while started.elapsed() < timeout {
            if path.is_file() {
                return true;
            }
            if let Some(child) = self.keeper.as_mut() {
                if let Ok(Some(_)) = child.try_wait() {
                    return false;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// The last `lines` lines of the keeper log: evidence, not prose. A dead
    /// keeper's reply carries them (§6).
    pub fn log_tail(&self, lines: usize) -> String {
        let Ok(text) = fs::read_to_string(&self.log_path) else {
            return String::from("<no keeper log>");
        };
        let all: Vec<&str> = text.lines().collect();
        let start = all.len().saturating_sub(lines);
        all[start..].join(" | ")
    }
}

impl Drop for PersistentZygote {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// `mkfifo(3)` for the command channel. Mode 0600: the FIFO is the keeper's only
/// control surface and must not be writable by another user.
pub fn make_fifo(path: &Path) -> ZygoteResult<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| ZygoteError::Io("FIFO path contains a NUL".into()))?;
    // SAFETY: `c` is a valid NUL-terminated path; mkfifo only writes the file.
    let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
    if rc != 0 {
        return Err(ZygoteError::Io(format!(
            "mkfifo {}: {}",
            path.display(),
            io::Error::last_os_error()
        )));
    }
    Ok(())
}

/// `key=value` tokens from a contract file, whitespace separated (Z4's format).
pub fn read_kv(path: &Path) -> Option<HashMap<String, String>> {
    let text = fs::read_to_string(path).ok()?;
    let mut out = HashMap::new();
    for token in text.split_whitespace() {
        if let Some((key, value)) = token.split_once('=') {
            out.insert(key.to_string(), value.to_string());
        }
    }
    Some(out)
}

/// `<tag>/pid` holds a bare integer (Z4's contract), not `key=value`.
pub fn read_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Parse `/proc/<pid>/status` `NSpid:` (outermost to innermost namespace).
fn proc_nspid(pid: u32) -> Option<Vec<u32>> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find(|line| line.starts_with("NSpid:"))?;
    let values: Vec<u32> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|value| value.parse().ok())
        .collect();
    if values.is_empty() {
        None
    } else {
        Some(values)
    }
}

/// Host parent PID from `/proc/<pid>/stat`.
fn proc_ppid(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close = stat.rfind(')')?;
    let mut fields = stat[close + 1..].split_whitespace();
    let _state = fields.next()?;
    fields.next()?.parse().ok()
}

fn is_descendant_of(pid: u32, ancestor: u32) -> bool {
    let mut current = pid;
    for _ in 0..64 {
        let Some(ppid) = proc_ppid(current) else {
            return false;
        };
        if ppid == ancestor {
            return true;
        }
        if ppid <= 1 || ppid == current {
            return false;
        }
        current = ppid;
    }
    false
}

/// Translate a keeper-reported child PID into the host PID namespace.
///
/// The keeper's zygote forks children inside its own PID namespace, while the
/// session launcher's listener sees `SO_PEERCRED` PIDs in the host namespace.
/// Find the unique descendant of the keeper launcher whose innermost `NSpid`
/// matches the reported PID. The matched process is the forked warden, which
/// stays as ancestor of the sandboxed app process that connects to the peer.
fn resolve_host_child_pid(keeper_pid: u32, local_pid: u32) -> Option<u32> {
    let entries = fs::read_dir("/proc").ok()?;
    let mut matches = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == keeper_pid {
            continue;
        }
        let Some(nspid) = proc_nspid(pid) else {
            continue;
        };
        if nspid.last().copied() != Some(local_pid) {
            continue;
        }
        if is_descendant_of(pid, keeper_pid) {
            matches.push(pid);
        }
    }
    if matches.len() == 1 {
        Some(matches[0])
    } else {
        None
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> ZygoteResult<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Write the keeper-confirmed child PID into the session's private control
/// file (`0600`, atomic rename). The session launcher watches this file and
/// binds the value to its primary listener before any guest can be admitted.
pub fn write_expected_pid(dir: &Path, pid: u32) -> ZygoteResult<()> {
    let path = dir.join("expected_pid");
    let tmp = dir.join("expected_pid.tmp");
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(format!("{pid}\n").as_bytes())?;
        file.sync_all()?;
    }
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// Read the session launcher's acknowledgement that it bound the PID: returns
/// the acknowledged PID only when the file is a private regular file of ours.
pub fn read_expected_pid_ack(dir: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    let path = dir.join("expected_pid.ack");
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.uid() != unsafe { libc::getuid() } || meta.mode() & 0o077 != 0 {
        return None;
    }
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn describe_status(status: std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("code {code}"),
        (None, Some(signal)) => format!("signal {signal}"),
        _ => "unknown".to_string(),
    }
}

fn idle_exit_from_env() -> u64 {
    std::env::var("RAYDO_ART_ZYGOTE_IDLE_S")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_IDLE_EXIT_S)
}

fn ack_timeout_from_env() -> Duration {
    Duration::from_millis(
        std::env::var("RAYDO_ART_ZYGOTE_ACK_MS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(DEFAULT_ACK_TIMEOUT_MS),
    )
}

/// X1Z: read and cross-check the session launcher's contract package.
///
/// `session.json` and `argv` are both written by the launcher from the same APK
/// package. `publish_binds` refuses to derive a storage view from a missing,
/// unparsable, invalid, or mismatched pair; the child never gets a bind row in
/// that case.
fn session_contract_package(dir: &Path) -> ZygoteResult<String> {
    let json_path = dir.join("session.json");
    let bytes = fs::read(&json_path).map_err(|error| {
        ZygoteError::Contract(format!(
            "cannot read {}: {error}",
            json_path.display()
        ))
    })?;
    let doc: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
        ZygoteError::Contract(format!(
            "{} is not valid JSON: {error}",
            json_path.display()
        ))
    })?;
    let package = doc
        .get("package")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            ZygoteError::Contract(format!("{} does not name a package", json_path.display()))
        })?;
    crate::session_data::validate_package_name(package).map_err(|error| {
        ZygoteError::Contract(format!(
            "{} has invalid package {package:?}: {error}",
            json_path.display()
        ))
    })?;
    let argv_path = dir.join("argv");
    let argv = fs::read_to_string(&argv_path).map_err(|error| {
        ZygoteError::Contract(format!(
            "cannot read {}: {error}",
            argv_path.display()
        ))
    })?;
    let argv_package = argv.lines().nth(1).ok_or_else(|| {
        ZygoteError::Contract(format!(
            "{} does not contain the package argument",
            argv_path.display()
        ))
    })?;
    if argv_package != package {
        return Err(ZygoteError::Contract(format!(
            "{} package {package:?} does not match {} package {argv_package:?}",
            json_path.display(),
            argv_path.display()
        )));
    }
    Ok(package.to_string())
}

/// Read the terminal ack file's raw bytes (used by tests and diagnostics).
pub fn read_ack_text(path: &Path) -> Option<String> {
    let mut text = String::new();
    File::open(path).ok()?.read_to_string(&mut text).ok()?;
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zprod2-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_session_contract(dir: &Path, package: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("session.json"),
            serde_json::to_vec(&serde_json::json!({"package": package})).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("argv"),
            format!("/data/app/app.apk\n{package}\n/data/out/launch\n"),
        )
        .unwrap();
    }

    fn key() -> ZygoteKey {
        ZygoteKey {
            apk: "counter".into(),
            boot_image: "stock".into(),
            width: 1080,
            height: 2400,
            density: 400,
            status_inset: 108,
            nav_inset: 0,
            insets: "carve".into(),
            animations: "on".into(),
            theme: "light".into(),
            extra_apks: Vec::new(),
            split_apks: Vec::new(),
            abi: raydo_apk::HOST_ABI.into(),
        }
    }

    #[test]
    fn key_dir_names_are_stable_distinct_and_path_safe() {
        let a = key().dir_name();
        let b = key().dir_name();
        assert_eq!(a, b, "the same key must name the same directory");
        let mut other = key();
        other.insets = "report".into();
        assert_ne!(a, other.dir_name(), "insets is part of the key");
        let mut third = key();
        third.width = 720;
        let mut arm = key();
        arm.abi = raydo_apk::ARM64_ABI.into();
        assert_ne!(a, arm.dir_name(), "abi is part of the key");
        assert_ne!(a, third.dir_name(), "geometry is part of the key");
        let mut status = key();
        status.status_inset = 128;
        assert_ne!(a, status.dir_name(), "status inset is part of the key");
        let mut nav = key();
        nav.nav_inset = 63;
        assert_ne!(a, nav.dir_name(), "nav inset is part of the key");
        let json = key().to_json();
        assert_eq!(json["status_inset"], serde_json::json!(108));
        assert_eq!(json["nav_inset"], serde_json::json!(0));
        assert!(a
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert!(!a.contains('/'));
    }

    #[test]
    fn kv_and_pid_contracts_parse_z4_shapes() {
        let dir = std::env::temp_dir().join(format!("zprod2-kv-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let ready = dir.join("ready");
        fs::write(&ready, "epoch=26971873464 boot_ms=13\n").unwrap();
        let kv = read_kv(&ready).unwrap();
        assert_eq!(kv.get("epoch").map(String::as_str), Some("26971873464"));
        assert_eq!(kv.get("boot_ms").map(String::as_str), Some("13"));
        let pid = dir.join("pid");
        fs::write(&pid, "62\n").unwrap();
        assert_eq!(read_pid(&pid), Some(62));
        // A missing file is `None`, never a fake zero pid.
        assert_eq!(read_pid(&dir.join("absent")), None);
        assert!(read_kv(&dir.join("absent")).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_session_wipes_the_previous_run_root_and_contract() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("zprod2-prep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut keeper = PersistentZygote {
            root: dir.clone(),
            plan: dir.clone(),
            key: key(),
            keeper: None,
            cmd: None,
            epoch: "1".into(),
            zygote_pid: 2,
            boot_ms: Some(13),
            idle_exit_s: 0,
            ack_timeout: Duration::from_millis(100),
            log_path: dir.join("keeper.log"),
            last_child: HashMap::new(),
            dns: None,
        };
        let tag_dir = dir.join("7");
        fs::create_dir_all(tag_dir.join("run/tmp")).unwrap();
        fs::write(tag_dir.join("run/tmp/state.txt"), b"leaked").unwrap();
        fs::create_dir_all(tag_dir.join("seccomp")).unwrap();
        fs::write(tag_dir.join("seccomp/landlock.run.plan"), b"stale").unwrap();
        fs::write(tag_dir.join("guest.fifo"), b"stale").unwrap();
        fs::write(tag_dir.join("probe.fifo"), b"stale").unwrap();
        fs::write(tag_dir.join("spawned"), b"pid=41\n").unwrap();
        fs::write(tag_dir.join("pid"), b"41\n").unwrap();
        fs::write(tag_dir.join("argv"), b"stale").unwrap();
        keeper.prepare_session(7).unwrap();
        assert!(
            !tag_dir.join("run/tmp/state.txt").exists(),
            "run root must be empty"
        );
        assert!(
            tag_dir.join("run/tmp").is_dir(),
            "the mount points must exist"
        );
        assert!(
            !tag_dir.join("seccomp").exists(),
            "a stale per-child Landlock plan must not survive"
        );
        assert!(!tag_dir.join("guest.fifo").exists());
        assert!(!tag_dir.join("probe.fifo").exists());
        assert!(
            !tag_dir.join("spawned").exists(),
            "a stale ack must never answer a new spawn"
        );
        assert!(!tag_dir.join("pid").exists());
        assert!(!tag_dir.join("argv").exists());

        let relay = tag_dir.join("run-relay");
        fs::create_dir_all(&relay).unwrap();
        fs::write(relay.join("owner"), b"pid=999999999\nstart=1\ntag=launch\n").unwrap();
        fs::write(relay.join("net-join.token"), b"stale").unwrap();
        keeper.prepare_session(7).unwrap();
        assert!(
            !relay.exists(),
            "a dead launcher's relay directory must not survive"
        );
        let stat = fs::read_to_string("/proc/self/stat").unwrap();
        let start = stat[stat.rfind(')').unwrap() + 2..]
            .split_whitespace()
            .nth(19)
            .unwrap();
        fs::create_dir_all(&relay).unwrap();
        fs::write(
            relay.join("owner"),
            format!("pid={}\nstart={start}\ntag=launch\n", std::process::id()),
        )
        .unwrap();
        keeper.prepare_session(7).unwrap();
        assert!(
            relay.join("owner").exists(),
            "a live launcher's relay directory is kept"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn publish_binds_writes_storage_and_scoped_landlock_rows_for_the_package() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("binds");
        let _data = EnvGuard::set("RAYDO_ART_DATA", dir.join("data"));
        let mut keeper = PersistentZygote {
            root: dir.clone(),
            plan: dir.clone(),
            key: key(),
            keeper: None,
            cmd: None,
            epoch: "1".into(),
            zygote_pid: 2,
            boot_ms: Some(13),
            idle_exit_s: 0,
            ack_timeout: Duration::from_millis(100),
            log_path: dir.join("keeper.log"),
            last_child: HashMap::new(),
            dns: None,
        };
        keeper.prepare_session(3).unwrap();
        let package = "com.example.zprod.binds";
        write_session_contract(&dir.join("3"), package);
        let data_name = crate::session_data::zygote_data_name(&key().dir_name(), 3);
        let app_data = crate::session_data::zygote_data_path(&key().dir_name(), 3).unwrap();
        let session_data =
            crate::session_data::SessionData::create_at(app_data.clone(), "3", true).unwrap();
        keeper.publish_binds(3).unwrap();
        let text = fs::read_to_string(dir.join("3/binds")).unwrap();
        let data_guest = format!("/session-data/{data_name}\t/data/app-data");
        assert!(text.contains(&data_guest), "{text}");
        assert!(
            text.contains("/sessions/3/peer/peer.sock\t/data/raydo-launch.sock"),
            "{text}"
        );
        assert!(
            text.contains("/sessions/3/run/app-stage\t/data/app-stage\tro"),
            "{text}"
        );
        assert!(
            text.contains("/sessions/3/run/app-installed\t/data/app-installed\tro"),
            "{text}"
        );
        let view_source = format!("/session-data/{data_name}.storage/{package}");
        let guest_files = format!("/storage/emulated/0/Android/data/{package}/files");
        let guest_cache = format!("/storage/emulated/0/Android/data/{package}/cache");
        assert!(
            text.contains(&format!("{view_source}\t/storage/emulated/0\tro")),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "{view_source}/Android/data/{package}/files\t{guest_files}\trw"
            )),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "{view_source}/Android/data/{package}/cache\t{guest_cache}\trw"
            )),
            "{text}"
        );
        let storage_root = crate::session_data::storage_root_for(&app_data);
        let view = storage_root.join(package);
        assert!(view.is_dir(), "the package view must be provisioned");
        assert!(
            !text.contains("com.example.zprod.sibling"),
            "no sibling package row is ever published: {text}"
        );
        if raydo_sandbox::landlock_abi().is_some() {
            assert!(
                text.contains(&format!(
                    "/sessions/3/seccomp/landlock.run.plan\t{}\tro",
                    crate::landlock::GUEST_PLAN
                )),
                "{text}"
            );
            let plan =
                fs::read_to_string(dir.join("3/seccomp/landlock.run.plan")).expect("scoped plan");
            let rw: Vec<&str> = plan
                .lines()
                .filter_map(|l| {
                    l.strip_prefix("rw ")
                        .and_then(|r| r.splitn(2, ' ').nth(1))
                })
                .collect();
            assert!(rw.contains(&guest_files.as_str()), "{rw:?}");
            assert!(rw.contains(&guest_cache.as_str()), "{rw:?}");
            assert!(!rw.contains(&"/storage/emulated/0"), "{rw:?}");
            assert!(!rw.iter().any(|r| r.contains("com.example.zprod.sibling")), "{rw:?}");
            assert_eq!(text.lines().count(), 15, "{text}");
        } else {
            assert!(!text.contains("/data/seccomp/landlock.plan"), "{text}");
            assert_eq!(text.lines().count(), 14, "{text}");
        }
        drop(session_data);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn publish_binds_fails_closed_on_missing_invalid_or_mismatched_contract() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("binds-bad");
        let _data = EnvGuard::set("RAYDO_ART_DATA", dir.join("data"));
        let mut keeper = PersistentZygote {
            root: dir.clone(),
            plan: dir.clone(),
            key: key(),
            keeper: None,
            cmd: None,
            epoch: "1".into(),
            zygote_pid: 2,
            boot_ms: Some(13),
            idle_exit_s: 0,
            ack_timeout: Duration::from_millis(100),
            log_path: dir.join("keeper.log"),
            last_child: HashMap::new(),
            dns: None,
        };
        keeper.prepare_session(4).unwrap();
        let tag_dir = dir.join("4");
        // Missing session.json.
        let error = keeper.publish_binds(4).unwrap_err();
        assert!(error.to_string().starts_with("ZYGOTE_DEAD"), "{error}");
        assert!(!tag_dir.join("binds").exists());
        // Invalid package name.
        write_session_contract(&tag_dir, "../escape");
        let error = keeper.publish_binds(4).unwrap_err();
        assert!(error.to_string().starts_with("ZYGOTE_DEAD"), "{error}");
        assert!(!tag_dir.join("binds").exists());
        // session.json and argv disagree.
        write_session_contract(&tag_dir, "com.example.zprod.one");
        fs::write(
            tag_dir.join("argv"),
            "/data/app/app.apk\ncom.example.zprod.two\n",
        )
        .unwrap();
        let error = keeper.publish_binds(4).unwrap_err();
        assert!(
            error.to_string().contains("does not match"),
            "{error}"
        );
        assert!(!tag_dir.join("binds").exists());
        assert!(!tag_dir.join("seccomp/landlock.run.plan").exists());
        assert!(!tag_dir.join("seccomp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A mock keeper: the real protocol (§"The contract" above), no ART. It proves
    /// the host half — FIFO verbs, file acks, run-root wipe, epoch stability,
    /// shutdown — the same way Z4's Java zygote proved the guest half.
    fn mock_keeper(dir: &Path) -> PathBuf {
        let script = dir.join("mock-keeper.sh");
        fs::write(
            &script,
            r#"#!/bin/sh
plan="$RAYDO_ZYGOTE_PLAN_DIR"
[ -n "$RAYDO_ZYGOTE_APP" ] || { echo "no zygote build" >&2; exit 64; }
[ "$RAYDO_ZYGOTE_PERSIST" = "1" ] || { echo "not persistent" >&2; exit 64; }
echo 2 > "$plan/zygote.pid"
echo "epoch=$$.1 boot_ms=13" > "$plan/ready.tmp"
mv "$plan/ready.tmp" "$plan/ready"
while read -r verb tag; do
  case "$verb" in
    spawn)
      sh -c 'while kill -0 '"$$"' 2>/dev/null; do sleep 0.05; done' &
      child=$!
      echo "pid=$child" > "$plan/$tag/spawned"
      echo "$child" > "$plan/$tag/pid"
      ;;
    kill)
      p=$(cat "$plan/$tag/pid" 2>/dev/null)
      [ -n "$p" ] && kill -9 "$p" 2>/dev/null
      [ -n "$p" ] && wait "$p" 2>/dev/null
      echo "status=0x9 pid=$p" > "$plan/$tag/reaped"
      ;;
    exit)
      for p in $(cat "$plan"/*/pid 2>/dev/null); do kill -9 "$p" 2>/dev/null; done
      exit 0
      ;;
  esac
done < "$plan/cmd"
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[test]
    fn the_keeper_protocol_spawn_kill_reset_and_shutdown() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("proto");
        let data_root = dir.join("data");
        let _data_env = EnvGuard::set("RAYDO_ART_DATA", &data_root);
        let script = mock_keeper(&dir);
        let zygote_build = dir.join("zbuild");
        fs::create_dir_all(&zygote_build).unwrap();
        let mut keeper = PersistentZygote::start(
            &dir,
            key(),
            &script,
            Path::new("/nonexistent/counter.apk"),
            &[],
            &zygote_build,
        )
        .expect("the mock keeper boots");
        assert!(keeper.alive());
        assert_eq!(keeper.zygote_pid(), 2);
        let epoch = keeper.boot_epoch().to_string();
        assert!(!epoch.is_empty(), "the boot epoch comes from <plan>/ready");
        assert_eq!(keeper.boot_ms(), Some(13));

        // A session: prepare (fresh run root), publish binds, spawn.
        keeper.prepare_session(0).unwrap();
        let data_path = crate::session_data::zygote_data_path(&key().dir_name(), 0).unwrap();
        let session_data =
            crate::session_data::SessionData::create_at(data_path.clone(), "0", true).unwrap();
        let state = data_path.join("state.txt");
        fs::write(&state, b"keep").unwrap();
        fs::write(keeper.run_root_of(0).join("tmp/state.txt"), b"leak").unwrap();
        write_session_contract(&keeper.session_dir(0), "com.example.zprod.proto");
        keeper.publish_binds(0).unwrap();
        let first = keeper.spawn(0).expect("spawn is acked");
        assert!(first.child_pid > 0);
        assert_eq!(first.host_pid, first.child_pid);
        assert_eq!(keeper.child_pid_of(0), Some(first.child_pid));

        // The reset: kill one child, wipe its run root, fork one fresh child from
        // the same zygote (same pid, same boot epoch).
        let (previous, fresh) = keeper.reset(0, false).expect("reset is acked");
        let first_pid = first.child_pid;
        assert_eq!(
            previous,
            Some(first_pid),
            "the reply must name the child it killed"
        );
        assert!(fresh.child_pid > 0);
        assert_ne!(
            fresh.child_pid, first_pid,
            "a genuinely different process answered"
        );
        assert_ne!(fresh.child_pid, previous.unwrap());
        assert!(!keeper.run_root_of(0).join("tmp/state.txt").exists());
        assert_eq!(
            fs::read(&state).unwrap(),
            b"keep",
            "a task reset preserves app data"
        );
        let second_pid = fresh.child_pid;
        let (previous, fresh) = keeper.reset(0, true).expect("data-clearing reset is acked");
        assert_eq!(previous, Some(second_pid));
        assert!(fresh.child_pid > 0);
        assert_ne!(fresh.child_pid, second_pid);
        assert!(!state.exists(), "a data-clearing reset removes app data");
        assert_eq!(
            keeper.boot_epoch(),
            epoch,
            "a reset must not restart the zygote"
        );
        assert_eq!(keeper.zygote_pid(), 2);

        // Shutdown ends the keeper: no leaked zygote process after serve exit.
        let keeper_pid = keeper.keeper.as_ref().map(|c| c.id()).unwrap();
        keeper.shutdown();
        assert!(!keeper.alive());
        assert!(keeper.keeper.is_none(), "the child handle is reaped");
        assert!(
            !Path::new(&format!("/proc/{keeper_pid}")).exists(),
            "the keeper process {keeper_pid} is gone"
        );
        drop(session_data);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_session_bad_tag_is_a_structured_error_not_a_hang() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("timeout");
        let script = mock_keeper(&dir);
        let mut keeper = PersistentZygote::start(
            &dir,
            key(),
            &script,
            Path::new("/nonexistent/counter.apk"),
            &[],
            &dir,
        )
        .unwrap();
        keeper.ack_timeout = Duration::from_millis(80);
        keeper.prepare_session(1).unwrap();
        // `kill 1` on a tag that never spawned: the mock keeper writes an empty
        // pid, and the host must fail with a named error rather than hang.
        keeper.kill(1).expect("the mock acks with the pid it had");
        let error = keeper
            .wait_contract(9, Duration::from_millis(60))
            .unwrap_err();
        assert!(error.to_string().starts_with("ZYGOTE_DEAD"), "{error}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dead_keeper_is_a_structured_error_never_a_write() {
        let dir = std::env::temp_dir().join(format!("zprod2-dead-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("keeper.log"),
            "ZP1 ready epoch=1\nZL update failed\n",
        )
        .unwrap();
        let mut keeper = PersistentZygote {
            root: dir.clone(),
            plan: dir.clone(),
            key: key(),
            keeper: None,
            cmd: None,
            epoch: "1".into(),
            zygote_pid: 2,
            boot_ms: Some(13),
            idle_exit_s: 0,
            ack_timeout: Duration::from_millis(50),
            log_path: dir.join("keeper.log"),
            last_child: HashMap::new(),
            dns: None,
        };
        assert!(!keeper.alive(), "no keeper process and no ready file");
        let error = keeper.spawn(0).unwrap_err();
        let text = error.to_string();
        assert!(text.starts_with("ZYGOTE_DEAD"), "{text}");
        assert!(
            text.contains("ZL update failed"),
            "the log tail is evidence: {text}"
        );
        assert!(keeper.dead_reason().is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    const Z2_PROBE_SOURCE: &str = r#"
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef int (*spawn_fn)(void *, void *, int);
static int out_fd = -1;
static int failed = 0;

static void emit_line(const char *line) {
  size_t n = strlen(line);
  while (n) {
    ssize_t w = write(out_fd, line, n);
    if (w <= 0) break;
    line += w;
    n -= (size_t)w;
  }
}

static void allow_result(const char *name, int ok) {
  char b[256];
  if (ok) snprintf(b, sizeof b, "%s=ok\n", name);
  else {
    snprintf(b, sizeof b, "%s=failed\n", name);
    failed = 1;
  }
  emit_line(b);
}

static void deny_result(const char *name, int denied, int err) {
  char b[256];
  if (denied && err > 0) snprintf(b, sizeof b, "%s=denied:%d\n", name, err);
  else {
    snprintf(b, sizeof b, "%s=unexpected-ok\n", name);
    failed = 1;
  }
  emit_line(b);
}

static void deny_open(const char *name, const char *path, int flags) {
  errno = 0;
  int fd = open(path, flags, 0644);
  if (fd >= 0) {
    close(fd);
    deny_result(name, 0, 0);
    return;
  }
  int e = errno;
  deny_result(name, 1, e);
}

static int read_equals(const char *path, const char *want) {
  int fd = open(path, O_RDONLY);
  if (fd < 0) return 0;
  char b[64];
  ssize_t n = read(fd, b, sizeof b);
  close(fd);
  if (n < 0) return 0;
  size_t wl = strlen(want);
  return n == (ssize_t)wl && memcmp(b, want, wl) == 0;
}

static int write_then_read(const char *path, const char *text) {
  int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
  if (fd < 0) return 0;
  size_t n = strlen(text);
  ssize_t w = write(fd, text, n);
  close(fd);
  if (w != (ssize_t)n) return 0;
  return read_equals(path, text);
}

static void emit_selected_mounts(void) {
  FILE *f = fopen("/proc/self/mountinfo", "r");
  if (!f) return;
  char line[2048];
  while (fgets(line, sizeof line, f)) {
    if (strstr(line, " /storage/emulated/0") ||
        strstr(line, " /sessions ") ||
        strstr(line, " /session-data ") ||
        strstr(line, " /data/seccomp/landlock.plan ")) {
      char out[3000];
      snprintf(out, sizeof out, "mountinfo=%s", line);
      emit_line(out);
    }
  }
  fclose(f);
}

int main(int argc, char **argv) {
  if (argc != 11) return 10;
  int tag = atoi(argv[1]);
  const char *pkg = argv[2];
  const char *sibling_guest_secret = argv[3];
  const char *sibling_guest_files = argv[4];
  const char *shared_sibling_secret = argv[5];
  const char *other = argv[6];
  const char *host_storage_root = argv[7];
  const char *host_storage_secret = argv[8];
  const char *host_plan_dir = argv[9];
  const char *host_sessions_root = argv[10];

  void *lib = dlopen("/data/shim/libz2fork.so", RTLD_NOW | RTLD_LOCAL);
  if (!lib) return 11;
  spawn_fn spawn = (spawn_fn)dlsym(lib, "Java_dev_raydo_z1_Nat_spawnSession");
  if (!spawn) return 12;
  int rc = spawn(NULL, NULL, tag);
  if (rc != 0) return 13;

  out_fd = open("/data/out/z2-result.txt", O_WRONLY | O_CREAT | O_TRUNC, 0644);
  if (out_fd < 0) return 14;
  void *guard = dlopen("/data/seccomp/libacos_seccomp_guest.so", RTLD_NOW | RTLD_LOCAL);
  if (!guard) {
    emit_line("guard_loaded=failed\n");
    close(out_fd);
    return 15;
  }
  emit_line("guard_loaded=ok\n");
  emit_selected_mounts();

  char path[1024];
  snprintf(path, sizeof path,
           "/storage/emulated/0/Android/data/%s/files/allowed.txt", pkg);
  allow_result("allowed_read", read_equals(path, "allowed"));
  snprintf(path, sizeof path,
           "/storage/emulated/0/Android/data/%s/files/written.txt", pkg);
  allow_result("allowed_write_files", write_then_read(path, "files-ok"));
  snprintf(path, sizeof path,
           "/storage/emulated/0/Android/data/%s/cache/written.txt", pkg);
  allow_result("allowed_write_cache", write_then_read(path, "cache-ok"));

  snprintf(path, sizeof path,
           "/storage/emulated/0/Android/data/%s/parent.txt", pkg);
  deny_open("parent_write", path, O_WRONLY | O_CREAT);
  deny_open("sibling_read", sibling_guest_secret, O_RDONLY);
  deny_open("sibling_list", sibling_guest_files, O_RDONLY | O_DIRECTORY);
  snprintf(path, sizeof path,
           "/storage/emulated/0/Android/data/%s/files/escape_sibling.txt", pkg);
  deny_open("link_read", path, O_RDONLY);
  snprintf(path, sizeof path,
           "/storage/emulated/0/Android/data/%s/files/escape_parent/written.txt", pkg);
  deny_open("link_write", path, O_WRONLY | O_CREAT);
  snprintf(path, sizeof path, "/session-data/%s/secret.txt", other);
  deny_open("cross_session_read", path, O_RDONLY);
  snprintf(path, sizeof path, "/session-data/%s/pwned.txt", other);
  deny_open("cross_session_write", path, O_WRONLY | O_CREAT);
  snprintf(path, sizeof path, "/sessions/%d/binds", tag);
  deny_open("shared_sessions_read", path, O_RDONLY);
  deny_open("shared_storage_read", shared_sibling_secret, O_RDONLY);
  // Finding B: mountinfo field 4 can name Host mount sources. Those Host
  // paths are not mounted in this namespace and remain unreachable.
  deny_open("host_storage_secret_read", host_storage_secret, O_RDONLY);
  deny_open("host_storage_root_list", host_storage_root, O_RDONLY | O_DIRECTORY);
  snprintf(path, sizeof path, "%s/write-escape.txt", host_storage_root);
  deny_open("host_storage_root_write", path, O_WRONLY | O_CREAT);
  deny_open("host_plan_dir_list", host_plan_dir, O_RDONLY | O_DIRECTORY);
  deny_open("host_sessions_root_list", host_sessions_root, O_RDONLY | O_DIRECTORY);
  close(out_fd);
  out_fd = -1;
  return failed ? 1 : 0;
}
"#;

    fn compile_artifact(program: &str, args: &[&str], out: &Path, source: &Path) {
        let output = Command::new(program)
            .args(args)
            .arg(out)
            .arg(source)
            .output()
            .unwrap_or_else(|error| panic!("cannot run {program}: {error}"));
        assert!(
            output.status.success(),
            "{program} failed for {}: status={:?}\nstdout:\n{}\nstderr:\n{}",
            source.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn real_z2fork_child_mounts_only_its_package_and_landlock_denies_escape() {
        use std::os::unix::fs::symlink;
        if raydo_test_support::require_prereq(
            raydo_sandbox::landlock_abi().is_some(),
            "real_z2fork_child_mounts_only_its_package_and_landlock_denies_escape",
            "this kernel has no Landlock (landlock_abi() is None)",
        )
        .is_none()
        {
            return;
        }
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("z2-real");
        let _data = EnvGuard::set("RAYDO_ART_DATA", dir.join("data"));
        let plan_dir = dir.join("plan");
        fs::create_dir_all(&plan_dir).unwrap();
        let mut keeper = PersistentZygote {
            root: dir.clone(),
            plan: plan_dir.clone(),
            key: key(),
            keeper: None,
            cmd: None,
            epoch: "1".into(),
            zygote_pid: 2,
            boot_ms: Some(13),
            idle_exit_s: 0,
            ack_timeout: Duration::from_millis(100),
            log_path: dir.join("keeper.log"),
            last_child: HashMap::new(),
            dns: None,
        };
        let tag = 3;
        keeper.prepare_session(tag).unwrap();
        let session_dir = keeper.session_dir(tag);
        let package = "com.example.z2.pkg";
        let sibling = "com.example.z2.sibling";
        write_session_contract(&session_dir, package);
        fs::write(session_dir.join("peer/peer.sock"), b"peer").unwrap();
        make_fifo(&session_dir.join("guest.fifo")).unwrap();
        let data_name = crate::session_data::zygote_data_name(&key().dir_name(), tag);
        let app_data = crate::session_data::zygote_data_path(&key().dir_name(), tag).unwrap();
        let session_data =
            crate::session_data::SessionData::create_at(app_data.clone(), "3", true).unwrap();
        keeper.publish_binds(tag).unwrap();

        let storage_root = crate::session_data::storage_root_for(&app_data);
        let view = storage_root.join(package);
        let files = view.join(format!("Android/data/{package}/files"));
        let cache = view.join(format!("Android/data/{package}/cache"));
        fs::write(files.join("allowed.txt"), b"allowed").unwrap();
        let sibling_storage =
            crate::session_data::provision_package_storage(&app_data, sibling)
                .expect("sibling storage")
                .commit();
        // X1Z review fix #4: derive the shared-storage sentinel from the
        // provisioned sibling directory, not a hand-written partial path. The
        // Host sentinel must exist and be readable before the child masks the
        // source tree; otherwise a bad fixture path could look like a denial.
        let sibling_secret_host = sibling_storage.files.join("secret.txt");
        fs::write(&sibling_secret_host, b"sibling-secret").unwrap();
        assert!(
            sibling_secret_host.is_file(),
            "sibling sentinel must exist on the Host: {}",
            sibling_secret_host.display()
        );
        assert_eq!(
            fs::read(&sibling_secret_host).unwrap(),
            b"sibling-secret",
            "sibling sentinel must be readable on the Host"
        );
        let storage_name = storage_root
            .file_name()
            .and_then(|name| name.to_str())
            .expect("storage root has a UTF-8 name");
        let sibling_rel = sibling_storage
            .files
            .strip_prefix(&storage_root)
            .expect("sibling files live under the same storage root");
        let shared_sibling_files = format!(
            "/session-data/{storage_name}/{}",
            sibling_rel.to_str().expect("UTF-8 sibling storage path")
        );
        assert!(
            shared_sibling_files.ends_with(&format!("/Android/data/{sibling}/files")),
            "shared sibling path must come from the provisioned directory: {shared_sibling_files}"
        );
        let shared_sibling_secret = format!("{shared_sibling_files}/secret.txt");
        assert_eq!(
            shared_sibling_secret,
            format!(
                "/session-data/{data_name}.storage/{sibling}/Android/data/{sibling}/files/secret.txt"
            )
        );
        let sibling_guest_files =
            format!("/storage/emulated/0/Android/data/{sibling}/files");
        let sibling_guest_secret = format!("{sibling_guest_files}/secret.txt");
        symlink(
            &shared_sibling_secret,
            files.join("escape_sibling.txt"),
        )
        .unwrap();
        assert_eq!(
            fs::read_link(files.join("escape_sibling.txt")).unwrap(),
            PathBuf::from(&shared_sibling_secret),
            "escape symlink must target the real provisioned sibling sentinel"
        );
        symlink(
            format!("/storage/emulated/0/Android/data/{package}"),
            files.join("escape_parent"),
        )
        .unwrap();

        let sessions_root = crate::session_data::sessions_root().unwrap();
        let other_path = sessions_root.join(format!("zygote-other-{}-{tag}", std::process::id()));
        let other = crate::session_data::SessionData::create_at(other_path.clone(), "other", true)
            .unwrap();
        fs::write(other_path.join("secret.txt"), b"other-secret").unwrap();
        let other_name = other_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap()
            .to_string();

        // Build the guest guard artefacts and the real z2fork shim in this test's
        // own scratch tree (never the shared .cache).
        let art_data = dir.join("art-data");
        let seccomp_dir = art_data.join("seccomp");
        fs::create_dir_all(&seccomp_dir).unwrap();
        let clang = std::env::var("CC").unwrap_or_else(|_| "clang".to_string());
        let z2_source = art_data.join("z2fork.c");
        fs::write(
            &z2_source,
            include_str!("../../../research/zygote-proto/shim/z2fork.c"),
        )
        .unwrap();
        let z2_lib = art_data.join("libz2fork.so");
        compile_artifact(
            &clang,
            &[
                "-nostdlib",
                "-ffreestanding",
                "-fno-builtin",
                "-fno-stack-protector",
                "-fPIC",
                "-shared",
                "-O2",
                "-Wall",
                "-o",
            ],
            &z2_lib,
            &z2_source,
        );
        let guard_source = art_data.join("seccomp_guest.c");
        fs::write(&guard_source, crate::seccomp::GUEST_SOURCE).unwrap();
        compile_artifact(
            &clang,
            &[
                "-nostdlib",
                "-ffreestanding",
                "-fno-builtin",
                "-fno-stack-protector",
                "-fPIC",
                "-shared",
                "-O2",
                "-Wall",
                "-o",
            ],
            &seccomp_dir.join("libacos_seccomp_guest.so"),
            &guard_source,
        );
        fs::write(
            seccomp_dir.join("seccomp.bpf"),
            crate::seccomp::build_blob_for(&crate::seccomp::DenyAction::Errno, false),
        )
        .unwrap();
        crate::landlock::write_plan(&seccomp_dir).expect("default plan");
        let probe_source = art_data.join("z2probe.c");
        fs::write(&probe_source, Z2_PROBE_SOURCE).unwrap();
        let probe_bin = art_data.join("z2probe");
        let probe_compile = Command::new("cc")
            .args(["-O2", "-Wall", "-o"])
            .arg(&probe_bin)
            .arg(&probe_source)
            .arg("-ldl")
            .output()
            .expect("run cc");
        assert!(
            probe_compile.status.success(),
            "probe compile failed: {}",
            String::from_utf8_lossy(&probe_compile.stderr)
        );

        let mut command = Command::new("bwrap");
        command.args([
            "--die-with-parent",
            "--unshare-user",
            "--uid",
            "20000",
            "--gid",
            "20000",
            "--unshare-pid",
            "--cap-drop",
            "ALL",
            "--clearenv",
        ]);
        for path in ["/usr", "/lib", "/lib64"] {
            match fs::symlink_metadata(path) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    let target = fs::read_link(path).unwrap();
                    command.arg("--symlink").arg(target).arg(path);
                }
                Ok(_) => {
                    command.arg("--ro-bind").arg(path).arg(path);
                }
                Err(_) => {}
            }
        }
        command.args(["--dir", "/etc"]);
        if Path::new("/etc/ld.so.cache").exists() {
            command
                .arg("--ro-bind")
                .arg("/etc/ld.so.cache")
                .arg("/etc/ld.so.cache");
        }
        command
            .args(["--dev", "/dev", "--proc", "/proc"])
            .args(["--dir", "/data"])
            .arg("--dir")
            .arg("/data/shim")
            .arg("--dir")
            .arg("/data/seccomp")
            .arg("--ro-bind")
            .arg(&seccomp_dir)
            .arg("/data/seccomp")
            .arg("--bind")
            .arg(&plan_dir)
            .arg("/sessions")
            .arg("--bind")
            .arg(&sessions_root)
            .arg("/session-data")
            .arg("--ro-bind")
            .arg(&probe_bin)
            .arg("/z2probe")
            .arg("--ro-bind")
            .arg(&z2_lib)
            .arg("/data/shim/libz2fork.so")
            .args(["--", "/z2probe"])
            .arg(tag.to_string())
            .arg(package)
            .arg(&sibling_guest_secret)
            .arg(&sibling_guest_files)
            .arg(&shared_sibling_secret)
            .arg(&other_name)
            .arg(&storage_root)
            .arg(&sibling_secret_host)
            .arg(&plan_dir)
            .arg(&sessions_root);
        let _fifo = OpenOptions::new()
            .read(true)
            .write(true)
            .open(session_dir.join("guest.fifo"))
            .unwrap();
        let output = command.output().expect("run bwrap probe");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let result_path = session_dir.join("run/out/z2-result.txt");
        let result = fs::read_to_string(&result_path).unwrap_or_default();
        let guard_log = fs::read_to_string(session_dir.join("run/out/seccomp.log"))
            .unwrap_or_default();
        assert!(
            output.status.success(),
            "confined z2fork child failed: status={:?}\nresult:\n{result}\nguard:\n{guard_log}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        );
        for expected in [
            "guard_loaded=ok",
            "allowed_read=ok",
            "allowed_write_files=ok",
            "allowed_write_cache=ok",
        ] {
            assert!(result.contains(expected), "missing {expected:?}:\n{result}");
        }
        for (suffix, options) in [
            (format!("/storage/emulated/0 "), " ro,"),
            (
                format!("/storage/emulated/0/Android/data/{package}/files "),
                " rw,",
            ),
            (
                format!("/storage/emulated/0/Android/data/{package}/cache "),
                " rw,",
            ),
            (format!("/data/seccomp/landlock.plan "), " ro,"),
        ] {
            let line = result
                .lines()
                .find(|line| line.starts_with("mountinfo=") && line.contains(&suffix))
                .unwrap_or_else(|| panic!("missing mountinfo for {suffix:?}:\n{result}"));
            assert!(
                line.contains(options),
                "mountinfo for {suffix:?} must contain {options:?}: {line}"
            );
        }
        for hidden in [" /sessions ", " /session-data "] {
            let lines: Vec<&str> = result
                .lines()
                .filter(|line| line.starts_with("mountinfo=") && line.contains(hidden))
                .collect();
            assert!(
                !lines.is_empty(),
                "missing hidden mountinfo for {hidden:?}:\n{result}"
            );
            assert!(
                lines.iter().any(|line| line.contains(" - tmpfs tmpfs ")),
                "source tree {hidden:?} must be hidden by tmpfs: {lines:?}"
            );
        }
        // Each denial has its own exact expectation from the real mount mask:
        // writes to the read-only package view are EROFS; paths under the
        // masked `/sessions` and `/session-data` trees (including the symlink
        // escape target and the provisioned sibling sentinel) are ENOENT; a
        // sibling package path absent from the package view is ENOENT. An
        // arbitrary positive errno could hide a fixture path that never existed.
        for (denied, expected_errno) in [
            ("parent_write", libc::EROFS),
            ("sibling_read", libc::ENOENT),
            ("sibling_list", libc::ENOENT),
            ("link_read", libc::ENOENT),
            ("link_write", libc::EROFS),
            ("cross_session_read", libc::ENOENT),
            ("cross_session_write", libc::ENOENT),
            ("shared_sessions_read", libc::ENOENT),
            ("shared_storage_read", libc::ENOENT),
        ] {
            let line = result
                .lines()
                .find(|line| line.starts_with(&format!("{denied}=")))
                .unwrap_or_else(|| panic!("missing {denied:?}:\n{result}"));
            let expected_line = format!("{denied}=denied:{expected_errno}");
            assert_eq!(
                line, expected_line,
                "{denied} must be denied with exact errno {expected_errno}:\n{result}"
            );
        }
        for host_denied in [
            "host_storage_secret_read",
            "host_storage_root_list",
            "host_storage_root_write",
            "host_plan_dir_list",
            "host_sessions_root_list",
        ] {
            let line = result
                .lines()
                .find(|line| line.starts_with(&format!("{host_denied}=")))
                .unwrap_or_else(|| panic!("missing {host_denied:?}:\n{result}"));
            let errno = line
                .rsplit_once("=denied:")
                .and_then(|(_, raw)| raw.parse::<i32>().ok())
                .unwrap_or_else(|| panic!("{host_denied:?} was not denied: {line}"));
            assert!(
                errno == libc::EACCES || errno == libc::ENOENT,
                "{host_denied:?} must fail with EACCES or ENOENT, saw {errno}:\n{result}"
            );
        }
        assert!(
            guard_log.contains("OK landlock=active"),
            "Landlock was not proven: {guard_log}"
        );
        assert!(
            guard_log.contains("OK guard=active"),
            "seccomp guard was not proven: {guard_log}"
        );
        assert_eq!(fs::read(&files.join("written.txt")).unwrap(), b"files-ok");
        assert_eq!(fs::read(&cache.join("written.txt")).unwrap(), b"cache-ok");
        assert!(!view.join("Android/data").join(package).join("parent.txt").exists());
        assert!(!sibling_storage.files.join("written.txt").exists());
        assert!(!sibling_storage.files.join("pwned.txt").exists());
        assert!(!other_path.join("pwned.txt").exists());

        keeper.clear_app_data(tag).unwrap();
        assert!(!app_data.exists(), "clear_app_data removes app-data");
        assert!(
            !storage_root.exists(),
            "clear_app_data removes the storage sibling"
        );
        other.remove().unwrap();
        assert!(!other_path.exists());
        drop(session_data);
        let _ = fs::remove_dir_all(&dir);
    }
}
