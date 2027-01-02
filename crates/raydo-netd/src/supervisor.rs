//! The relay supervisor: one relay netns + one `pasta` per host, one netns +
//! veth per session (design **B2**, ADR-0030 amendment 3).
//!
//! ```text
//! supervisor (this process: root in the user namespace it was started in)
//!  ├─ raydo-netd fabric        relay netns: tap0 (pasta), every session's veth
//!  │                          end, and all drop/control rules
//!  ├─ pasta --netns <fabric>  the only NAT process on the host
//!  └─ per session: `unshare -n` child (its own netns) joined by a veth pair
//! ```
//!
//! Why the supervisor spawns the session instead of the session attaching
//! itself: moving a veth end into a netns requires `CAP_NET_ADMIN` in the user
//! namespace that owns **that** netns, and capability only flows from an
//! ancestor user namespace. The relay netns and every session netns must be
//! owned by the same user namespace (the supervisor's) for the veth move to be
//! possible at all; a session launched by an unrelated process owns its netns in
//! a user namespace of its own and the move is denied by the kernel. The spike
//! had the same shape — `pasta` spawned the guest inside the netns it had
//! created — so this is the spike's model, not a new constraint.
//!
//! Fail closed: while the relay is down (`pasta` died and has not been restarted,
//! or the fabric never came up) every networked request is answered
//! `network-unavailable`, never "offline".

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::plan::{self, SessionNet};
use crate::proto::{ErrorCode, ProtoError, Request, SessionInfo, StatusInfo, SupervisorInfo};

/// How long the supervisor waits for `pasta` to configure `tap0` in the relay
/// netns. Measured 60–200 ms; a second is already pathological.
const TAP_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the supervision thread checks `pasta`'s liveness.
pub const TICK: Duration = Duration::from_millis(500);

/// The name of the fabric's control socket inside the state directory.
const FABRIC_SOCK: &str = "fabric.sock";
/// The supervisor's own control socket inside the state directory (defined next
/// to the client that connects to it, `raydo_services::netd::NETD_SOCK`).
pub use raydo_netd_ctl::NETD_SOCK;

/// One attached session.
struct Session {
    net: SessionNet,
    name: String,
    joined_to: Option<String>,
    pid: Option<i32>,
    pgid: Option<i32>,
    child: Option<Child>,
    offline: bool,
    delay_ms: u32,
    delay_jitter_ms: u32,
    loss_pct: u32,
    down_kbps: u32,
    up_kbps: u32,
    host_ports: BTreeSet<u16>,
    /// Every rule this supervisor installed for the session, exactly as it was
    /// written, so detach can remove precisely those and nothing else.
    rules: Vec<String>,
    /// The launcher process this session is bound to (see `Request::Spawn`'s
    /// `owner_pid`). Its death detaches the session.
    owner_pid: Option<i32>,
    /// The guest's exit status, once reaped (`None` while it runs or when it
    /// died from a signal — then `signal` carries the signal).
    exit: Option<i32>,
    signal: Option<i32>,
    /// The guest's cgroup scope (`Request::Spawn::cgroup`), for the report.
    cgroup: Option<String>,
    /// The loopback forwarders this session opted in to (one per port): a
    /// process inside the session netns binding `127.0.0.1:<port>`.
    forwards: Vec<(u16, Child)>,
    /// Guest-port forwarders for `adb forward tcp:N tcp:M`: a Host Unix socket
    /// (path) dialing `127.0.0.1:<port>` from inside the session netns.
    guest_forwards: Vec<(u16, Child, PathBuf)>,
    /// The session's egress helper: dials TCP from inside the session netns and
    /// listens on a Host Unix socket.
    egress: Option<(Child, PathBuf)>,
    join_token: Option<String>,
}

impl Session {
    fn info(&self) -> SessionInfo {
        SessionInfo {
            index: self.net.idx,
            name: self.name.clone(),
            veth: self.net.veth.clone(),
            address: plan::ip(self.net.address),
            gateway: plan::ip(self.net.gateway),
            pid: self.pid,
            offline: self.offline,
            delay_ms: self.delay_ms,
            delay_jitter_ms: self.delay_jitter_ms,
            loss_pct: self.loss_pct,
            down_kbps: self.down_kbps,
            up_kbps: self.up_kbps,
            host_ports: self.host_ports.iter().copied().collect(),
            alive: self.pid.is_some_and(pid_alive),
            exit: self.exit,
            signal: self.signal,
            joined_target: self.joined_to.clone(),
        }
    }
}

/// Is `pid` still running (and not a zombie)?
fn pid_alive(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // Field 3 is the state; a zombie (`Z`) is dead for our purposes.
    stat.rsplit(')')
        .next()
        .and_then(|s| s.trim_start().chars().next())
        != Some('Z')
}

/// Wait until `pid` has switched to its own network namespace (the `unshare -n`
/// the supervisor spawned it for), or it died / timed out.
fn wait_for_new_netns(pid: i32) -> bool {
    let Ok(own) = std::fs::read_link("/proc/self/ns/net") else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if !pid_alive(pid) {
            return false;
        }
        if let Ok(net) = std::fs::read_link(format!("/proc/{pid}/ns/net")) {
            if net != own {
                return true;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The binary this supervisor runs, for its helper processes. The link in `/proc`
/// also works after a rebuild or an upgrade replaced the file, and the supervisor
/// outlives both.
fn own_binary() -> PathBuf {
    PathBuf::from(format!("/proc/{}/exe", std::process::id()))
}

/// The supervisor's state. One instance per host.
pub struct Relay {
    state_dir: PathBuf,
    pasta_override: Option<PathBuf>,
    fabric: Option<Child>,
    fabric_pid: Option<i32>,
    pasta: Option<Child>,
    pasta_version: Option<String>,
    up: bool,
    down_reason: Option<String>,
    host_ports: BTreeSet<u16>,
    sessions: BTreeMap<String, Session>,
    attach_ms_last: Option<f64>,
    /// The relay is deliberately held down (fail-closed proof); [`Relay::ensure_up`]
    /// clears it.
    hold_down: bool,
    /// This supervisor's own identity (binary path + content build id).
    identity: SupervisorInfo,
    last_use: Instant,
}

impl Relay {
    #[must_use]
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            pasta_override: None,
            fabric: None,
            fabric_pid: None,
            pasta: None,
            pasta_version: None,
            up: false,
            down_reason: Some("relay not started".into()),
            host_ports: BTreeSet::new(),
            sessions: BTreeMap::new(),
            attach_ms_last: None,
            hold_down: false,
            identity: crate::client::self_identity(),
            last_use: Instant::now(),
        }
    }

    /// Record a request that uses the relay, for [`Self::shutdown_idle`].
    pub fn note_use(&mut self) {
        self.last_use = Instant::now();
    }

    /// Stop everything when no session is attached and the relay was not used for
    /// `unused`; otherwise change nothing and say what still uses it.
    pub fn shutdown_idle(&mut self, unused: Duration) -> Result<(), ProtoError> {
        let busy = if !self.sessions.is_empty() {
            format!("it serves {} live session(s)", self.sessions.len())
        } else if self.last_use.elapsed() < unused {
            format!("it was used in the last {} s", unused.as_secs())
        } else {
            self.shutdown();
            return Ok(());
        };
        Err(ProtoError {
            code: ErrorCode::SupervisorBusy,
            message: busy,
        })
    }

    /// This supervisor's identity (`Status` reports it; clients compare it with
    /// the binary they would have started).
    #[must_use]
    pub fn identity(&self) -> &SupervisorInfo {
        &self.identity
    }

    fn info_for(&self, s: &Session) -> SessionInfo {
        let mut info = s.info();
        if let Some(target) = s.joined_to.as_deref() {
            if let Some(t) = self.sessions.get(target) {
                info.offline = t.offline;
                info.delay_ms = t.delay_ms;
                info.delay_jitter_ms = t.delay_jitter_ms;
                info.loss_pct = t.loss_pct;
                info.down_kbps = t.down_kbps;
                info.up_kbps = t.up_kbps;
                info.host_ports = t.host_ports.iter().copied().collect();
            }
        }
        info
    }

    fn log(&self, msg: &str) {
        let path = self.state_dir.join("netd.log");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(f, "{msg}");
        }
    }

    fn fabric_sock(&self) -> PathBuf {
        self.state_dir.join(FABRIC_SOCK)
    }

    // -- fabric -------------------------------------------------------------

    /// The relay netns' executor: one long-lived child of the supervisor.
    ///
    /// `AF_UNIX` sockets are not namespaced by the network namespace, so the
    /// fabric's socket is reachable from the host namespace where the supervisor
    /// lives, even though the fabric itself runs inside the relay netns.
    fn start_fabric(&mut self) -> Result<(), ProtoError> {
        if let Some(pid) = self.fabric_pid {
            if pid_alive(pid) {
                return Ok(());
            }
        }
        let sock = self.fabric_sock();
        let _ = std::fs::remove_file(&sock);
        let exe = own_binary();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.state_dir.join("fabric.log"))
            .map_err(io_err)?;
        let child = Command::new("unshare")
            .arg("-n")
            .arg("--")
            .arg(exe)
            .arg("fabric")
            .arg("--socket")
            .arg(&sock)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(io_err)?)
            .stderr(log)
            .spawn()
            .map_err(|e| ProtoError {
                code: ErrorCode::NetworkUnavailable,
                message: format!("cannot start the relay netns (`unshare -n`): {e}"),
            })?;
        let pid = i32::try_from(child.id()).unwrap_or(-1);
        self.fabric = Some(child);
        self.fabric_pid = Some(pid);
        let deadline = Instant::now() + TAP_TIMEOUT;
        while Instant::now() < deadline {
            if sock.exists() && self.fabric_run("true").is_ok() {
                self.log(&format!("fabric up pid={pid}"));
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(ProtoError {
            code: ErrorCode::NetworkUnavailable,
            message: "the relay netns did not come up".into(),
        })
    }

    /// Run one shell command inside the relay netns.
    fn fabric_run(&self, cmd: &str) -> Result<String, ProtoError> {
        // One connection per command: the fabric is a 2-line request, and a
        // fresh connection has no ordering state to get wrong.
        let mut s = UnixStream::connect(self.fabric_sock()).map_err(|e| ProtoError {
            code: ErrorCode::NetworkUnavailable,
            message: format!("relay netns unreachable: {e}"),
        })?;
        s.set_read_timeout(Some(Duration::from_secs(30))).ok();
        writeln!(s, "{cmd}").map_err(io_err)?;
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).map_err(io_err)?;
        let v: serde_json::Value = serde_json::from_str(&line).map_err(|e| ProtoError {
            code: ErrorCode::RelayCommand,
            message: format!("relay reply: {e} ({line:?})"),
        })?;
        let rc = v
            .get("rc")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(-1);
        let out = v
            .get("out")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if rc != 0 {
            return Err(ProtoError {
                code: ErrorCode::RelayCommand,
                message: format!("relay command failed rc={rc}: {cmd}: {}", tail(out)),
            });
        }
        Ok(out.to_string())
    }

    fn fabric_run_all(&self, cmds: &[String]) -> Result<(), ProtoError> {
        for c in cmds {
            self.fabric_run(c)?;
        }
        Ok(())
    }

    // -- pasta --------------------------------------------------------------

    /// The `pasta` binary this relay runs.
    ///
    /// Order: `--pasta`, `RAYDO_NET_PASTA` (both verbatim: a named path that
    /// does not work must fail *with that path in the error*, never silently use
    /// another binary), then the one product rule in [`raydo_netd_ctl::pasta`]
    /// (`<root>/libexec/pasta` for an install or a checkout, `$RAYDO_PREFIX`'s
    /// `current`, then `PATH`).
    fn pasta_bin(&self) -> PathBuf {
        if let Some(p) = &self.pasta_override {
            return p.clone();
        }
        if let Some(p) = std::env::var_os(plan::PASTA_ENV) {
            return PathBuf::from(p);
        }
        raydo_netd_ctl::pasta::resolved_path().unwrap_or_else(|| PathBuf::from("pasta"))
    }

    fn pasta_alive(&mut self) -> bool {
        match self.pasta.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(None) => true,
                _ => false,
            },
            None => false,
        }
    }

    /// Start `pasta` for the relay netns and wait until `tap0` exists there.
    fn start_pasta(&mut self) -> Result<(), ProtoError> {
        let fabric_pid = self.fabric_pid.ok_or_else(|| ProtoError {
            code: ErrorCode::NetworkUnavailable,
            message: "no relay netns".into(),
        })?;
        let bin = self.pasta_bin();
        let ports: Vec<u16> = self.host_ports.iter().copied().collect();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.state_dir.join("pasta.log"))
            .map_err(io_err)?;
        let mut cmd = Command::new(&bin);
        cmd.arg("--netns")
            .arg(format!("/proc/{fabric_pid}/ns/net"))
            .args(plan::relay_pasta_args())
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(io_err)?)
            .stderr(log);
        let child = cmd.spawn().map_err(|e| ProtoError {
            code: ErrorCode::NetworkUnavailable,
            message: format!("cannot start pasta ({}): {e}", bin.display()),
        })?;
        let pid = i32::try_from(child.id()).unwrap_or(-1);
        self.pasta = Some(child);
        self.log(&format!("pasta started pid={pid} ports={ports:?}"));
        let deadline = Instant::now() + TAP_TIMEOUT;
        while Instant::now() < deadline {
            if !self.pasta_alive() {
                let tail = read_tail(&self.state_dir.join("pasta.log"), 400);
                self.pasta = None;
                return Err(ProtoError {
                    code: ErrorCode::NetworkUnavailable,
                    message: format!("pasta exited during startup: {tail}"),
                });
            }
            if self
                .fabric_run(&format!("ip link show {}", plan::RELAY_IFACE))
                .is_ok()
            {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(ProtoError {
            code: ErrorCode::NetworkUnavailable,
            message: format!(
                "pasta did not create {} in the relay netns",
                plan::RELAY_IFACE
            ),
        })
    }

    fn pasta_version(&self) -> Option<String> {
        let out = Command::new(self.pasta_bin())
            .arg("--version")
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text.lines().next().unwrap_or("").trim().to_string();
        line.split_whitespace().last().map(str::to_string)
    }

    /// Bring the relay up (idempotent). Installs the boundary **before** any
    /// session can attach.
    pub fn ensure_up(&mut self, pasta: Option<String>) -> Result<(), ProtoError> {
        if let Some(p) = pasta {
            self.pasta_override = Some(PathBuf::from(p));
        }
        if self.up && self.pasta_alive() {
            return Ok(());
        }
        self.hold_down = false;
        self.start_fabric()?;
        if !self.pasta_alive() {
            self.start_pasta()?;
        }
        if self.pasta_version.is_none() {
            self.pasta_version = self.pasta_version();
        }
        self.fabric_run_all(&plan::relay_rules())?;
        self.up = true;
        self.down_reason = None;
        self.log("relay up");
        Ok(())
    }

    fn down(&mut self, reason: String) {
        self.up = false;
        self.down_reason = Some(reason.clone());
        self.log(&format!("relay down: {reason}"));
    }

    /// One supervision tick: restart `pasta` when it died, and reap sessions.
    pub fn tick(&mut self) {
        for s in self.sessions.values_mut() {
            if let Some(child) = s.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    self_log(
                        &self.state_dir,
                        &format!("session {} exited: {status}", s.name),
                    );
                    s.exit = status.code();
                    s.signal = if status.code().is_none() {
                        std::os::unix::process::ExitStatusExt::signal(&status)
                    } else {
                        None
                    };
                    if let Some(pgid) = s.pgid.take() {
                        kill_process_group(pgid);
                    }
                    s.child = None;
                    s.pid = None;
                }
            }
        }
        // A session lives as long as its owner (the launcher's stdio proxy) and
        // the relay: a `SIGKILL`ed launcher must not leak a guest, a veth or a
        // rule, and no bookkeeping in the launcher can be trusted to run.
        let orphans: Vec<String> = self
            .sessions
            .values()
            .filter(|s| s.owner_pid.is_some_and(|p| !pid_alive(p)))
            .map(|s| s.name.clone())
            .collect();
        for name in orphans {
            self.log(&format!("session {name}: its owner died, detaching"));
            let _ = self.detach(&name);
        }
        if self.fabric_pid.is_some_and(|p| !pid_alive(p)) {
            self.fabric_pid = None;
            self.down("the relay netns died".into());
        }
        if self.up && !self.pasta_alive() {
            let reason = "pasta died".to_string();
            self.down(reason);
        }
        if self.hold_down {
            return;
        }
        if !self.up && self.fabric_pid.is_some() {
            // Restart the relay: sessions keep their veths and default routes,
            // so they recover as soon as pasta has configured the tap again.
            match self
                .start_pasta()
                .and_then(|()| self.fabric_run_all(&plan::relay_rules()))
            {
                Ok(()) => {
                    self.up = true;
                    self.down_reason = None;
                    self.log("relay restarted");
                }
                Err(e) => self.log(&format!("relay restart failed: {}", e.message)),
            }
        }
    }

    fn require_up(&mut self) -> Result<(), ProtoError> {
        if self.up && self.pasta_alive() {
            return Ok(());
        }
        Err(ProtoError {
            code: ErrorCode::NetworkUnavailable,
            message: self
                .down_reason
                .clone()
                .unwrap_or_else(|| "the network relay is unavailable".into()),
        })
    }

    // -- sessions -----------------------------------------------------------

    fn free_index(&self) -> Option<u32> {
        (1..=raydo_services::connectivity::NET_SESSION_MAX_INDEX)
            .find(|i| !self.sessions.values().any(|s| s.net.idx == *i))
    }

    /// Detach the session `name` when its owner is dead, without the wait for
    /// the next supervision tick: a restart of an app reuses the name at once.
    fn detach_orphan(&mut self, name: &str) {
        let orphan = self
            .sessions
            .get(name)
            .is_some_and(|s| s.owner_pid.is_some_and(|p| !pid_alive(p)));
        if orphan {
            let _ = self.detach(name);
        }
    }

    fn alloc(&self, name: &str, index: Option<u32>) -> Result<SessionNet, ProtoError> {
        if self.sessions.contains_key(name) {
            return Err(ProtoError {
                code: ErrorCode::Invalid,
                message: format!("session {name} is already attached"),
            });
        }
        let idx = match index {
            Some(i) => {
                if self.sessions.values().any(|s| s.net.idx == i) {
                    return Err(ProtoError {
                        code: ErrorCode::Invalid,
                        message: format!("session index {i} is already attached"),
                    });
                }
                i
            }
            None => self.free_index().ok_or_else(|| ProtoError {
                code: ErrorCode::Invalid,
                message: "no free session index".into(),
            })?,
        };
        plan::session(idx).ok_or_else(|| ProtoError {
            code: ErrorCode::Invalid,
            message: format!("session index {idx} has no address block"),
        })
    }

    /// Create a session netns and run `argv` inside it, joined to the relay by a
    /// veth pair.
    pub fn spawn(&mut self, req: &Request) -> Result<(SessionInfo, f64, String), ProtoError> {
        self.spawn_with_fds(req, &[])
    }

    /// [`Self::spawn`] with the guest's stdio descriptors (stdin, stdout,
    /// stderr) passed over the control socket.
    pub fn spawn_with_fds(
        &mut self,
        req: &Request,
        fds: &[std::os::unix::io::RawFd],
    ) -> Result<(SessionInfo, f64, String), ProtoError> {
        let Request::Spawn {
            session,
            argv,
            index,
            stdout,
            stderr,
            ready_timeout_s,
            die_with_relay,
            fds: fd_count,
            owner_pid,
            cgroup,
        } = req
        else {
            unreachable!("spawn() is called with Request::Spawn");
        };
        if fd_count.unwrap_or(0) as usize != fds.len() {
            return Err(ProtoError {
                code: ErrorCode::Invalid,
                message: format!(
                    "spawn declares {} fds but {} arrived",
                    fd_count.unwrap_or(0),
                    fds.len()
                ),
            });
        }
        self.require_up()?;
        if argv.is_empty() {
            return Err(ProtoError {
                code: ErrorCode::Invalid,
                message: "empty argv".into(),
            });
        }
        let stdin_f = if fds.first().is_some_and(|fd| *fd >= 0) {
            session_stdio(&self.state_dir, fds, 0, "session-in.log", None)?
        } else {
            Stdio::null()
        };
        let stdout_f = session_stdio(&self.state_dir, fds, 1, "session-out.log", stdout.as_deref())?;
        let stderr_f = session_stdio(&self.state_dir, fds, 2, "session-err.log", stderr.as_deref())?;
        let join_token = generate_join_token()?;
        self.detach_orphan(session);
        let net = self.alloc(session, *index)?;
        let ready = self.state_dir.join(format!("ready-{}.txt", net.idx));
        let _ = std::fs::remove_file(&ready);
        let shim = plan::session_shim(&net, &ready.to_string_lossy());
        let t0 = Instant::now();
        // `unshare -n` in *this* user namespace: the netns is owned by the same
        // user namespace as the relay netns, which is what lets the fabric move
        // the session's veth end into it.
        let mut cmd = Command::new("unshare");
        cmd.arg("-n")
            .arg("--")
            .arg("/bin/sh")
            .arg("-c")
            .arg(&shim)
            .arg("raydo-session");
        cmd.args(argv);
        cmd.stdin(stdin_f).stdout(stdout_f).stderr(stderr_f);
        cmd.process_group(0);
        if die_with_relay.unwrap_or(true) {
            // The guest dies with the supervisor (`PR_SET_PDEATHSIG` is not
            // available through `unshare`, so the supervisor kills it explicitly
            // in `shutdown`; a lost supervisor is still fail-closed because the
            // session's only route is the relay's tap).
        }
        let mut child = cmd.spawn().map_err(|e| ProtoError {
            code: ErrorCode::Io,
            message: format!("cannot start the session netns: {e}"),
        })?;
        let pid = i32::try_from(child.id()).unwrap_or(-1);
        // The run's memory/pids ceiling follows the guest onto the relay arm:
        // the supervisor is not inside the caller's scope, so the guest would
        // otherwise be charged to the host's root cgroup. Fail closed: a session
        // that cannot be put inside its own scope is not started (an unbounded
        // guest is exactly what `--mem` exists to prevent).
        if let Some(path) = cgroup {
            if let Err(e) = move_to_cgroup(u32::try_from(pid).unwrap_or(0), path) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProtoError {
                    code: ErrorCode::Io,
                    message: format!("cannot place the guest in cgroup {path}: {e}"),
                });
            }
            self.log(&format!("session {session} guest pid={pid} cgroup={path}"));
        }
        let mut session_state = Session {
            net: net.clone(),
            name: session.clone(),
            joined_to: None,
            pid: Some(pid),
            pgid: Some(pid),
            child: Some(child),
            offline: false,
            delay_ms: 0,
            delay_jitter_ms: 0,
            loss_pct: 0,
            down_kbps: 0,
            up_kbps: 0,
            host_ports: BTreeSet::new(),
            rules: Vec::new(),
            owner_pid: owner_pid.map(|p| i32::try_from(p).unwrap_or(-1)),
            exit: None,
            signal: None,
            cgroup: cgroup.clone(),
            forwards: Vec::new(),
            guest_forwards: Vec::new(),
            egress: None,
            join_token: Some(join_token.clone()),
        };
        // `Command::spawn` returns after `exec`, not after the child has
        // called `unshare -n`. Moving the veth peer before that switch would
        // put it in this process's netns (or fail while the child switches),
        // leaving the pair behind in the relay. Wait for the child's netns.
        if !wait_for_new_netns(pid) {
            if let Some(pgid) = session_state.pgid.take() {
                kill_process_group(pgid);
            }
            if let Some(mut c) = session_state.child.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            let log = stderr
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(|| self.state_dir.join("session-err.log"));
            return Err(ProtoError {
                code: ErrorCode::NetworkUnavailable,
                message: format!(
                    "session {session} exited before entering its network namespace: {}",
                    read_tail(&log, 400)
                ),
            });
        }
        // The attach itself: create the pair in the relay netns and move the
        // session end into the new netns.
        let result = self.attach_veth(&net, u32::try_from(pid).unwrap_or(0));
        match result {
            Ok(gates) => session_state.rules.extend(gates),
            Err(e) => {
                if let Some(pgid) = session_state.pgid.take() {
                    kill_process_group(pgid);
                }
                if let Some(mut c) = session_state.child.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                return Err(e);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(ready_timeout_s.unwrap_or(30));
        while Instant::now() < deadline {
            if ready.exists() {
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                self.attach_ms_last = Some(ms);
                let info = self.info_for(&session_state);
                self.log(&format!(
                    "session {session} attached idx={} addr={} pid={pid} attach_ms={ms:.1}",
                    net.idx,
                    net.cidr()
                ));
                self.sessions.insert(session.clone(), session_state);
                // The relay's own opt-ins are defaults for every session that
                // attaches after them: a guest whose *first* request is its
                // launch traffic (Metro's bundle fetch, METRO1) has no window
                // between "the netns exists" and "the app connects".
                self.apply_relay_host_ports(session)?;
                return Ok((info, ms, join_token));
            }
            if !pid_alive(pid) {
                let log = stderr
                    .as_deref()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.state_dir.join("session-err.log"));
                let tail = read_tail(&log, 400);
                self.cleanup_unattached(&mut session_state);
                return Err(ProtoError {
                    code: ErrorCode::NetworkUnavailable,
                    message: format!(
                        "session {session} exited before its network was up: {tail}"
                    ),
                });
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        self.cleanup_unattached(&mut session_state);
        Err(ProtoError {
            code: ErrorCode::NetworkUnavailable,
            message: format!("session {session} never got a default route"),
        })
    }

    /// Tear down a session that was never inserted into `sessions`: remove its
    /// veth and rules, kill its guests. Without this a failed attach leaves the
    /// veth (or the veth name) in the relay netns and every later spawn fails.
    fn cleanup_unattached(&mut self, s: &mut Session) {
        for (_, mut fwd) in s.forwards.drain(..) {
            let _ = fwd.kill();
            let _ = fwd.wait();
        }
        stop_guest_forwarders(s);
        stop_egress(s);
        for r in std::mem::take(&mut s.rules) {
            let inverse = invert_rule(&r);
            if let Err(e) = self.fabric_run(&inverse) {
                self.log(&format!("cleanup {}: {} ({})", s.name, inverse, e.message));
            }
        }
        for c in plan::veth_detach_rules(&s.net) {
            if let Err(e) = self.fabric_run(&c) {
                self.log(&format!("cleanup {}: {} ({})", s.name, c, e.message));
            }
        }
        if let Some(pgid) = s.pgid.take() {
            kill_process_group(pgid);
        }
        if let Some(mut child) = s.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        s.pid = None;
    }

    pub fn join_with_fds(
        &mut self,
        req: &Request,
        fds: &[std::os::unix::io::RawFd],
    ) -> Result<(SessionInfo, f64), ProtoError> {
        let Request::Join {
            session,
            target,
            join_token,
            argv,
            stdout,
            stderr,
            ready_timeout_s: _,
            die_with_relay: _,
            fds: fd_count,
            owner_pid,
            cgroup,
        } = req
        else {
            unreachable!("join_with_fds() is called with Request::Join");
        };
        if fd_count.unwrap_or(0) as usize != fds.len() {
            return Err(ProtoError {
                code: ErrorCode::Invalid,
                message: format!(
                    "join declares {} fds but {} arrived",
                    fd_count.unwrap_or(0),
                    fds.len()
                ),
            });
        }
        self.require_up()?;
        if argv.is_empty() {
            return Err(ProtoError {
                code: ErrorCode::Invalid,
                message: "empty argv".into(),
            });
        }
        let stdin_f = if fds.first().is_some_and(|fd| *fd >= 0) {
            session_stdio(&self.state_dir, fds, 0, "session-in.log", None)?
        } else {
            Stdio::null()
        };
        let stdout_f = session_stdio(&self.state_dir, fds, 1, "session-out.log", stdout.as_deref())?;
        let stderr_f = session_stdio(&self.state_dir, fds, 2, "session-err.log", stderr.as_deref())?;
        let (net, target_pid) = {
            let Some(target_session) = self.sessions.get(target) else {
                return Err(ProtoError {
                    code: ErrorCode::NoSuchSession,
                    message: format!("no session {target}"),
                });
            };
            if let Some(joined) = target_session.joined_to.as_deref() {
                return Err(ProtoError {
                    code: ErrorCode::Invalid,
                    message: format!("session {target} is joined to {joined}"),
                });
            }
            check_join_token(target_session.join_token.as_deref(), join_token)?;
            let target_pid = target_session.pid.filter(|p| pid_alive(*p)).ok_or_else(|| {
                ProtoError {
                    code: ErrorCode::Invalid,
                    message: format!("session {target} has no live guest to join"),
                }
            })?;
            (target_session.net.clone(), target_pid)
        };
        if self.sessions.contains_key(session) {
            return Err(ProtoError {
                code: ErrorCode::Invalid,
                message: format!("session {session} is already attached"),
            });
        }
        let ns = std::fs::File::open(format!("/proc/{target_pid}/ns/net")).map_err(|e| {
            ProtoError {
                code: ErrorCode::Io,
                message: format!("cannot open /proc/{target_pid}/ns/net for {target}: {e}"),
            }
        })?;
        use std::os::unix::io::AsRawFd;
        let ns_fd = ns.as_raw_fd();
        if let Err(e) = inherit_fd(ns_fd) {
            return Err(io_err(e));
        }
        let mut sync_pipe = [0i32; 2];
        if unsafe { libc::pipe2(sync_pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io_err(std::io::Error::last_os_error()));
        }
        let read_fd = sync_pipe[0];
        let write_fd = sync_pipe[1];
        if let Err(e) = inherit_fd(read_fd) {
            unsafe {
                libc::close(read_fd);
                libc::close(write_fd);
            }
            return Err(io_err(e));
        }
        let exe = own_binary();
        let t0 = Instant::now();
        let mut cmd = Command::new(exe);
        cmd.arg("joined-exec")
            .arg("--netns-fd")
            .arg(ns_fd.to_string())
            .arg("--sync-fd")
            .arg(read_fd.to_string())
            .arg("--")
            .args(argv);
        cmd.stdin(stdin_f).stdout(stdout_f).stderr(stderr_f);
        cmd.process_group(0);
        let spawned = cmd.spawn();
        unsafe { libc::close(read_fd) };
        drop(ns);
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                unsafe { libc::close(write_fd) };
                return Err(ProtoError {
                    code: ErrorCode::Io,
                    message: format!("cannot start joined session: {e}"),
                });
            }
        };
        let pid = i32::try_from(child.id()).unwrap_or(-1);
        if let Some(path) = cgroup {
            if let Err(e) = move_to_cgroup(u32::try_from(pid).unwrap_or(0), path) {
                unsafe { libc::close(write_fd) };
                kill_process_group(pid);
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProtoError {
                    code: ErrorCode::Io,
                    message: format!("cannot place the guest in cgroup {path}: {e}"),
                });
            }
            self.log(&format!(
                "session {session} guest pid={pid} cgroup={path} joined={target}"
            ));
        }
        if let Err(e) = release_join_barrier(write_fd) {
            kill_process_group(pid);
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let session_state = Session {
            net: net.clone(),
            name: session.clone(),
            joined_to: Some(target.clone()),
            pid: Some(pid),
            pgid: Some(pid),
            child: Some(child),
            offline: false,
            delay_ms: 0,
            delay_jitter_ms: 0,
            loss_pct: 0,
            down_kbps: 0,
            up_kbps: 0,
            host_ports: BTreeSet::new(),
            rules: Vec::new(),
            owner_pid: owner_pid.map(|p| i32::try_from(p).unwrap_or(-1)),
            exit: None,
            signal: None,
            cgroup: cgroup.clone(),
            forwards: Vec::new(),
            guest_forwards: Vec::new(),
            egress: None,
            join_token: None,
        };
        let info = self.info_for(&session_state);
        self.sessions.insert(session.clone(), session_state);
        self.attach_ms_last = Some(ms);
        self.log(&format!(
            "session {session} joined {target} idx={} addr={} pid={pid} attach_ms={ms:.1}",
            net.idx,
            net.cidr()
        ));
        Ok((info, ms))
    }

    /// Attach an already-running netns (harness/tests). The caller must be in the
    /// supervisor's user namespace for the veth move to be permitted.
    pub fn attach(
        &mut self,
        session: &str,
        netns_pid: u32,
        index: Option<u32>,
    ) -> Result<SessionInfo, ProtoError> {
        self.require_up()?;
        let net = self.alloc(session, index)?;
        if !Path::new(&format!("/proc/{netns_pid}/ns/net")).exists() {
            return Err(ProtoError {
                code: ErrorCode::Invalid,
                message: format!("no netns for pid {netns_pid}"),
            });
        }
        let gates = self.attach_veth(&net, netns_pid)?;
        let s = Session {
            net,
            name: session.to_string(),
            joined_to: None,
            pid: Some(i32::try_from(netns_pid).unwrap_or(-1)),
            pgid: None,
            child: None,
            offline: false,
            delay_ms: 0,
            delay_jitter_ms: 0,
            loss_pct: 0,
            down_kbps: 0,
            up_kbps: 0,
            host_ports: BTreeSet::new(),
            rules: gates,
            owner_pid: None,
            exit: None,
            signal: None,
            cgroup: None,
            forwards: Vec::new(),
            guest_forwards: Vec::new(),
            egress: None,
            join_token: None,
        };
        let info = s.info();
        self.sessions.insert(session.to_string(), s);
        self.apply_relay_host_ports(session)?;
        Ok(info)
    }

    /// Returns the host-port gate rules it installed, so the caller can record
    /// them for teardown.
    fn attach_veth(&mut self, net: &SessionNet, netns_pid: u32) -> Result<Vec<String>, ProtoError> {
        if let Err(e) = self.fabric_run_all(&plan::veth_attach_rules(net, netns_pid)) {
            // A failure after `ip link add` must not leave `acosvN` behind:
            // the next spawn reuses the index and its `ip link add` would fail
            // forever. Best effort also removes a stale veth from an old leak.
            let _ = self.fabric_run_all(&plan::veth_detach_rules(net));
            return Err(e);
        }
        // Default deny: this session reaches none of the host's loopback until
        // it opts a port in (which inserts an ACCEPT above this DROP).
        let mut gates: Vec<String> = Vec::new();
        for gate in plan::hostport_default_rules(net) {
            if let Err(e) = self.fabric_run(&gate) {
                for r in gates.iter().rev() {
                    let _ = self.fabric_run(&invert_rule(r));
                }
                let _ = self.fabric_run_all(&plan::veth_detach_rules(net));
                return Err(e);
            }
            gates.push(gate);
        }
        Ok(gates)
    }

    /// Remove the session's veth (which removes its peer in the session netns)
    /// and every rule the relay installed for it.
    pub fn detach(&mut self, session: &str) -> Result<SessionInfo, ProtoError> {
        let Some(joined_to) = self.sessions.get(session).map(|s| s.joined_to.clone()) else {
            return Err(ProtoError {
                code: ErrorCode::NoSuchSession,
                message: format!("no session {session}"),
            });
        };
        if joined_to.is_none() {
            let children: Vec<String> = self
                .sessions
                .values()
                .filter(|s| s.joined_to.as_deref() == Some(session))
                .map(|s| s.name.clone())
                .collect();
            for child in children {
                let _ = self.detach(&child);
            }
        }
        let Some(mut s) = self.sessions.remove(session) else {
            return Err(ProtoError {
                code: ErrorCode::NoSuchSession,
                message: format!("no session {session}"),
            });
        };
        if s.joined_to.is_some() {
            stop_egress(&mut s);
            if let Some(pgid) = s.pgid.take() {
                kill_process_group(pgid);
            }
            if let Some(mut child) = s.child.take() {
                let _ = child.kill();
                let _ = child.wait();
                s.pid = None;
            }
            let info = self.info_for(&s);
            self.log(&format!("session {} detached", s.name));
            return Ok(info);
        }
        let mut cmds: Vec<String> = Vec::new();
        if s.offline {
            cmds.push(plan::offline_rule(&s.net, false));
        }
        if s.delay_ms > 0 || s.loss_pct > 0 || s.down_kbps > 0 {
            cmds.push(plan::netem_clear_rule(&s.net));
        }
        if s.up_kbps > 0 {
            if let Some(pid) = s.pid.filter(|p| *p > 0 && pid_alive(*p)) {
                cmds.push(plan::up_clear_rule(&s.net, u32::try_from(pid).unwrap_or(0)));
            }
        }
        for p in &s.host_ports {
            cmds.push(plan::hostport_allow_rule(&s.net, *p, false));
        }
        for (_, mut fwd) in s.forwards.drain(..) {
            let _ = fwd.kill();
            let _ = fwd.wait();
        }
        stop_guest_forwarders(&mut s);
        stop_egress(&mut s);
        for r in std::mem::take(&mut s.rules) {
            let inverse = invert_rule(&r);
            cmds.push(inverse);
        }
        cmds.extend(plan::veth_detach_rules(&s.net));
        // Best effort teardown: a relay that is down has no rules to remove, and
        // the veth dies with the relay netns anyway.
        for c in &cmds {
            if let Err(e) = self.fabric_run(c) {
                self.log(&format!("detach {}: {} ({})", s.name, c, e.message));
            }
        }
        if let Some(pgid) = s.pgid.take() {
            kill_process_group(pgid);
        }
        if let Some(mut child) = s.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            s.pid = None;
        }
        let info = self.info_for(&s);
        self.log(&format!("session {} detached", s.name));
        Ok(info)
    }

    /// One session's state (the light query a waiting launcher polls).
    ///
    /// Reaps this session's guest first: a query about a guest that has already
    /// ended must answer with its exit status, not with "not alive, status
    /// unknown" (the supervision tick is only every `TICK`, so a fast guest can
    /// otherwise be observed as statusless).
    pub fn session(&mut self, name: &str) -> Result<SessionInfo, ProtoError> {
        {
            let Some(s) = self.sessions.get_mut(name) else {
                return Err(ProtoError {
                    code: ErrorCode::NoSuchSession,
                    message: format!("no session {name}"),
                });
            };
            if let Some(child) = s.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    s.exit = status.code();
                    s.signal = if status.code().is_none() {
                        std::os::unix::process::ExitStatusExt::signal(&status)
                    } else {
                        None
                    };
                    if let Some(pgid) = s.pgid.take() {
                        kill_process_group(pgid);
                    }
                    s.child = None;
                    s.pid = None;
                }
            }
        }
        let s = self.sessions.get(name).expect("session still present");
        Ok(self.info_for(s))
    }

    fn session_mut(&mut self, name: &str) -> Result<&mut Session, ProtoError> {
        self.sessions.get_mut(name).ok_or_else(|| ProtoError {
            code: ErrorCode::NoSuchSession,
            message: format!("no session {name}"),
        })
    }

    /// Drop or restore a session's traffic, the way a phone loses and regains a
    /// network.
    ///
    /// `offline` is two changes, in this order (NET6): the relay's own drop rule
    /// (fail closed at the packet level), then **inside the session netns** the
    /// default route is removed and the session's live TCP sockets are destroyed
    /// ([`plan::session_offline_cmds`]). `online` restores one route and removes
    /// the rule. Without the guest-side half, an app whose socket is already open
    /// has nothing to observe: that was the NET5 finding, and it is why the
    /// guest-side half is not optional (a failure there is a structured error,
    /// never a half-applied "offline").
    pub fn set_offline(&mut self, name: &str, offline: bool) -> Result<SessionInfo, ProtoError> {
        self.require_up()?;
        let (net, pid) = {
            let s = self.sessions.get_mut(name).ok_or_else(|| ProtoError {
                code: ErrorCode::NoSuchSession,
                message: format!("no session {name}"),
            })?;
            if let Some(target) = s.joined_to.as_deref() {
                return Err(ProtoError {
                    code: ErrorCode::Invalid,
                    message: format!("session {name} is joined to {target}"),
                });
            }
            (s.net.clone(), s.pid)
        };
        if offline {
            self.fabric_run(&plan::offline_rule(&net, true))?;
            if let Some(pid) = pid.filter(|p| *p > 0) {
                let pid = u32::try_from(pid).unwrap_or(0);
                for cmd in plan::session_offline_cmds(&net, pid) {
                    self.fabric_run(&cmd)?;
                }
            }
        } else {
            if let Some(pid) = pid.filter(|p| *p > 0) {
                let pid = u32::try_from(pid).unwrap_or(0);
                for cmd in plan::session_online_cmds(&net, pid) {
                    self.fabric_run(&cmd)?;
                }
            }
            self.fabric_run(&plan::offline_rule(&net, false))?;
        }
        let s = self.session_mut(name)?;
        s.offline = offline;
        Ok(s.info())
    }

    /// Apply the requested delay and throughput state, keeping both qdiscs
    /// when only one control changes. A failure rolls back the other direction.
    fn set_shaping(
        &mut self,
        name: &str,
        delay_ms: u32,
        jitter_ms: u32,
        loss_pct: u32,
        down_kbps: u32,
        up_kbps: u32,
    ) -> Result<SessionInfo, ProtoError> {
        self.require_up()?;
        if loss_pct > 100 {
            return Err(ProtoError {
                code: ErrorCode::Invalid,
                message: "loss_pct must be 0..=100".into(),
            });
        }
        let max = raydo_netd_ctl::net_ctl::MAX_SPEED_KBPS;
        if down_kbps > max || up_kbps > max {
            return Err(ProtoError {
                code: ErrorCode::Invalid,
                message: format!("speed must be 0..={max} kbps"),
            });
        }
        let (net, pid, old_delay_ms, old_jitter_ms, old_loss_pct, old_down_kbps, old_up_kbps) = {
            let s = self.sessions.get(name).ok_or_else(|| ProtoError {
                code: ErrorCode::NoSuchSession,
                message: format!("no session {name}"),
            })?;
            if let Some(target) = s.joined_to.as_deref() {
                return Err(ProtoError {
                    code: ErrorCode::Invalid,
                    message: format!("session {name} is joined to {target}"),
                });
            }
            (
                s.net.clone(),
                s.pid,
                s.delay_ms,
                s.delay_jitter_ms,
                s.loss_pct,
                s.down_kbps,
                s.up_kbps,
            )
        };
        let live_pid = pid
            .filter(|p| *p > 0 && pid_alive(*p))
            .and_then(|p| u32::try_from(p).ok());
        if up_kbps > 0 && live_pid.is_none() {
            return Err(ProtoError {
                code: ErrorCode::Invalid,
                message: format!("session {name} has no running guest to shape uplink"),
            });
        }
        let old_down_active = old_delay_ms > 0 || old_loss_pct > 0 || old_down_kbps > 0;
        let old_up_active = old_up_kbps > 0;
        if let Some(pid) = live_pid {
            if up_kbps > 0 {
                self.fabric_run(&plan::up_shaping_rule(&net, pid, up_kbps))?;
            } else if old_up_active {
                self.fabric_run(&plan::up_clear_rule(&net, pid))?;
            }
        }
        let mut new_down_rules =
            plan::down_shaping_rules(&net, down_kbps, delay_ms, jitter_ms, loss_pct);
        let old_netem_child = old_down_kbps > 0 && (old_delay_ms > 0 || old_loss_pct > 0);
        if old_netem_child && down_kbps > 0 && delay_ms == 0 && loss_pct == 0 {
            // Before the root rule: that rule gives the emptied `tbf` its FIFO back.
            new_down_rules.insert(0, plan::netem_child_clear_rule(&net));
        }
        let down_result = if new_down_rules.is_empty() {
            if old_down_active {
                self.fabric_run(&plan::netem_clear_rule(&net)).map(|_| ())
            } else {
                Ok(())
            }
        } else {
            let mut outcome = Ok(());
            for cmd in &new_down_rules {
                if let Err(error) = self.fabric_run(cmd) {
                    outcome = Err(error);
                    break;
                }
            }
            outcome
        };
        if let Err(error) = down_result {
            if let Some(pid) = live_pid {
                if old_up_active {
                    let _ = self.fabric_run(&plan::up_shaping_rule(&net, pid, old_up_kbps));
                } else if up_kbps > 0 {
                    let _ = self.fabric_run(&plan::up_clear_rule(&net, pid));
                }
            }
            if old_down_active {
                let old_rules = plan::down_shaping_rules(
                    &net,
                    old_down_kbps,
                    old_delay_ms,
                    old_jitter_ms,
                    old_loss_pct,
                );
                for cmd in &old_rules {
                    let _ = self.fabric_run(cmd);
                }
            } else {
                let _ = self.fabric_run(&plan::netem_clear_rule(&net));
            }
            return Err(error);
        }
        let s = self.session_mut(name)?;
        s.delay_ms = delay_ms;
        s.delay_jitter_ms = jitter_ms;
        s.loss_pct = loss_pct;
        s.down_kbps = down_kbps;
        s.up_kbps = up_kbps;
        Ok(s.info())
    }

    /// `netem` on the session's veth (`ms = 0, loss_pct = 0` clears it).
    pub fn set_delay(
        &mut self,
        name: &str,
        ms: u32,
        jitter_ms: u32,
        loss_pct: u32,
    ) -> Result<SessionInfo, ProtoError> {
        self.require_up()?;
        let (down_kbps, up_kbps) = {
            let s = self.sessions.get(name).ok_or_else(|| ProtoError {
                code: ErrorCode::NoSuchSession,
                message: format!("no session {name}"),
            })?;
            (s.down_kbps, s.up_kbps)
        };
        self.set_shaping(name, ms, jitter_ms, loss_pct, down_kbps, up_kbps)
    }

    /// Throughput caps on the session's veth (`down = 0, up = 0` clears both).
    pub fn set_speed(
        &mut self,
        name: &str,
        down_kbps: u32,
        up_kbps: u32,
    ) -> Result<SessionInfo, ProtoError> {
        self.require_up()?;
        let (delay_ms, jitter_ms, loss_pct) = {
            let s = self.sessions.get(name).ok_or_else(|| ProtoError {
                code: ErrorCode::NoSuchSession,
                message: format!("no session {name}"),
            })?;
            (s.delay_ms, s.delay_jitter_ms, s.loss_pct)
        };
        self.set_shaping(name, delay_ms, jitter_ms, loss_pct, down_kbps, up_kbps)
    }

    /// Opt a session (or all attached sessions) in to a named host port.
    ///
    /// `session: None` is the relay-level opt-in: it opens the port for every
    /// attached session **and** becomes the default for sessions that attach
    /// later ([`Self::apply_relay_host_ports`]), which is what a launcher needs
    /// when the guest's first request is its launch traffic. A named session is
    /// the per-session form (NET3), and a session that never opted in gets its
    /// loopback requests refused.
    pub fn host_port(
        &mut self,
        port: u16,
        on: bool,
        session: Option<&str>,
    ) -> Result<StatusInfo, ProtoError> {
        self.require_up()?;
        if port == 0 {
            return Err(ProtoError {
                code: ErrorCode::Invalid,
                message: "port 0".into(),
            });
        }
        let targets: Vec<String> = match session {
            Some(name) => {
                let Some(s) = self.sessions.get(name) else {
                    return Err(ProtoError {
                        code: ErrorCode::NoSuchSession,
                        message: format!("no session {name}"),
                    });
                };
                if let Some(target) = s.joined_to.as_deref() {
                    return Err(ProtoError {
                        code: ErrorCode::Invalid,
                        message: format!("session {name} is joined to {target}"),
                    });
                }
                vec![name.to_string()]
            }
            None => self
                .sessions
                .values()
                .filter(|s| s.joined_to.is_none())
                .map(|s| s.name.clone())
                .collect(),
        };
        for t in &targets {
            let net = self.session_mut(t)?.net.clone();
            // Open (or close) exactly this port of the host's loopback for this
            // session. Rows land above the session's default-deny DROP.
            self.fabric_run(&plan::hostport_allow_rule(&net, port, on))?;
            let s = self.session_mut(t)?;
            if on {
                s.host_ports.insert(port);
            } else {
                s.host_ports.remove(&port);
            }
            // The session's own loopback listener: bind 127.0.0.1:port inside
            // the session netns (a separate borrow: `start_forwarder` needs
            // `&self.state_dir` too).
            let exe = own_binary();
            let state_dir = self.state_dir.clone();
            let log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(state_dir.join("forwarder.log"))
                .map_err(io_err)?;
            let s = self.session_mut(t)?;
            if on {
                start_forwarder(s, port, &exe, &state_dir, log)?;
            } else {
                stop_forwarder(s, port);
            }
        }
        if on {
            self.host_ports.insert(port);
        } else {
            self.host_ports.remove(&port);
        }
        self.log(&format!("hostport {port} on={on} sessions={:?}", targets));
        Ok(self.status())
    }

    /// Start (or reuse) the Host Unix socket that dials `127.0.0.1:<port>`
    /// inside the session netns (`adb forward tcp:N tcp:M`). The forwarder is a
    /// child of the supervisor, joins the session's netns and dies with the
    /// session, so the guest port stays inside the Session boundary.
    pub fn guest_port(&mut self, session: &str, port: u16) -> Result<String, ProtoError> {
        if port == 0 {
            return Err(ProtoError {
                code: ErrorCode::Invalid,
                message: "port 0".into(),
            });
        }
        self.require_up()?;
        {
            let s = self.session_mut(session)?;
            if let Some(target) = s.joined_to.as_deref() {
                return Err(ProtoError {
                    code: ErrorCode::Invalid,
                    message: format!("session {session} is joined to {target}"),
                });
            }
            if let Some((_, _, path)) = s.guest_forwards.iter().find(|(p, _, _)| *p == port) {
                return Ok(path.to_string_lossy().into_owned());
            }
        }
        let exe = own_binary();
        let state_dir = self.state_dir.clone();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(state_dir.join("forwarder.log"))
            .map_err(io_err)?;
        let s = self.session_mut(session)?;
        let pid = s.pid.filter(|p| pid_alive(*p)).ok_or_else(|| ProtoError {
            code: ErrorCode::NetworkUnavailable,
            message: format!("session {} has no running guest to join", s.name),
        })?;
        let path = state_dir.join(format!("guest-{}-{port}.sock", s.net.idx));
        let ready = state_dir.join(format!("guest-{}-{port}.ready", s.net.idx));
        let _ = std::fs::remove_file(&path);
        let args = vec![
            "guest-forward".to_string(),
            "--listen".to_string(),
            path.display().to_string(),
            "--target".to_string(),
            format!("127.0.0.1:{port}"),
        ];
        let child = spawn_in_netns(
            pid,
            &s.name,
            &exe,
            &args,
            &ready,
            log,
            &format!("the guest forwarder for {port}"),
        )?;
        let socket = path.to_string_lossy().into_owned();
        s.guest_forwards.push((port, child, path));
        self.log(&format!("guest port {port} session {session} socket {socket}"));
        Ok(socket)
    }

    /// Start (or reuse) the session's Host Unix socket that dials TCP from
    /// inside the session netns. The helper dies with the session.
    pub fn session_proxy(&mut self, session: &str) -> Result<String, ProtoError> {
        self.require_up()?;
        let (pid, idx, name) = {
            let s = self.session_mut(session)?;
            if let Some((_, path)) = &s.egress {
                return Ok(path.to_string_lossy().into_owned());
            }
            if let Some(target) = s.joined_to.as_deref() {
                return Err(ProtoError {
                    code: ErrorCode::Invalid,
                    message: format!("session {session} is joined to {target}"),
                });
            }
            let pid = s.pid.filter(|p| pid_alive(*p)).ok_or_else(|| ProtoError {
                code: ErrorCode::NetworkUnavailable,
                message: format!("session {} has no running guest to join", s.name),
            })?;
            (pid, s.net.idx, s.name.clone())
        };
        let exe = own_binary();
        let path = self.state_dir.join(format!("egress-{idx}.sock"));
        let ready = self.state_dir.join(format!("egress-{idx}.ready"));
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.state_dir.join("egress.log"))
            .map_err(io_err)?;
        let args = vec![
            "egress".to_string(),
            "--listen".to_string(),
            path.display().to_string(),
        ];
        let child = spawn_in_netns(
            pid,
            &name,
            &exe,
            &args,
            &ready,
            log,
            &format!("the session egress helper for {session}"),
        )?;
        let socket = path.to_string_lossy().into_owned();
        let s = self.session_mut(session)?;
        s.egress = Some((child, path));
        self.log(&format!("session egress {session} socket {socket}"));
        Ok(socket)
    }

    /// Apply the relay's own host-port opt-ins to one session at attach.
    ///
    /// The gate ([`plan::hostport_default_rules`]) is installed with the veth, so
    /// without this an opted-in port exists only for sessions that were already
    /// attached when `hostport add` ran, and a session whose first request is its
    /// launch traffic (React Native's bundle fetch, METRO1) could never use it.
    /// Fail closed: if a port cannot be opened, the session is detached rather
    /// than left half-attached.
    fn apply_relay_host_ports(&mut self, session: &str) -> Result<(), ProtoError> {
        let ports: Vec<u16> = self.host_ports.iter().copied().collect();
        for port in ports {
            if let Err(error) = self.host_port(port, true, Some(session)) {
                let _ = self.detach(session);
                return Err(error);
            }
        }
        Ok(())
    }

    fn restart_pasta(&mut self) -> Result<(), ProtoError> {
        if let Some(mut child) = self.pasta.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.down("pasta restarting".into());
        self.start_pasta()?;
        self.fabric_run_all(&plan::relay_rules())?;
        self.up = true;
        self.down_reason = None;
        Ok(())
    }

    /// Kill `pasta` on purpose (the fail-closed proof). Without `hold` the tick
    /// restarts it; with `hold` it stays down until the next `ensure_up`.
    pub fn kill_pasta(&mut self, hold: bool) -> Result<(), ProtoError> {
        let Some(mut child) = self.pasta.take() else {
            return Err(ProtoError {
                code: ErrorCode::NetworkUnavailable,
                message: "no pasta running".into(),
            });
        };
        let _ = child.kill();
        let _ = child.wait();
        self.hold_down = hold;
        self.down(if hold {
            "pasta killed (held down)".into()
        } else {
            "pasta killed".into()
        });
        Ok(())
    }

    /// The relay netns' own view of what is attached (the leak check).
    fn relay_footprint(&self) -> (Vec<String>, usize) {
        if self.fabric_pid.is_none() || !self.fabric_run("true").is_ok() {
            return (Vec::new(), 0);
        }
        let veths = self
            .fabric_run("ip -o link show")
            .map(|out| {
                out.lines()
                    .filter_map(|l| {
                        let name = l
                            .split(':')
                            .nth(1)?
                            .trim()
                            .split('@')
                            .next()?
                            .trim()
                            .to_string();
                        name.starts_with(plan::VETH_PREFIX).then_some(name)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let rules = self
            .fabric_run(&format!("iptables -w -S {}", plan::SESSION_CHAIN))
            .map(|out| out.lines().filter(|l| !l.starts_with("-N ")).count())
            .unwrap_or(0);
        (veths, rules)
    }

    #[must_use]
    pub fn status(&mut self) -> StatusInfo {
        let alive = self.pasta_alive();
        let (relay_veths, session_rules) = self.relay_footprint();
        StatusInfo {
            up: self.up && alive,
            supervisor: self.identity.clone(),
            down_reason: if self.up && alive {
                None
            } else {
                self.down_reason.clone()
            },
            fabric_pid: self.fabric_pid,
            pasta_pid: self
                .pasta
                .as_ref()
                .map(|c| i32::try_from(c.id()).unwrap_or(-1)),
            pasta_version: self.pasta_version.clone(),
            pasta_tag_expected: plan::PASTA_TAG.to_string(),
            host_ports: self.host_ports.iter().copied().collect(),
            sessions: self.sessions.values().map(|s| self.info_for(s)).collect(),
            relay_veths,
            session_rules,
            attach_ms_last: self.attach_ms_last,
        }
    }

    /// Stop everything: sessions, pasta, the relay netns.
    pub fn shutdown(&mut self) {
        let names: Vec<String> = self.sessions.keys().cloned().collect();
        for n in names {
            let _ = self.detach(&n);
        }
        if let Some(mut child) = self.pasta.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(mut child) = self.fabric.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.fabric_pid = None;
        self.up = false;
        self.log("supervisor shutdown");
    }
}

/// Start the session's loopback forwarder for `port` (idempotent).
///
/// The forwarder is a child of the supervisor that joins the **session's** netns
/// (`unshare --net=/proc/<guest>/ns/net`) and binds `127.0.0.1:<port>` there,
/// then dials the relay's host-loopback map address (the only path from a session
/// to the host's loopback). It lives and dies with the session, and it exists
/// only for ports the session opted in to, so a connection to any other host
/// loopback port is refused rather than proxied.
/// Spawn `exe args --ready <ready>` inside session `pid`'s netns and wait until
/// the child writes `ready` (or fails/exits). The netns fd is opened in the
/// parent and `setns` runs in the child before exec, because a path lookup is
/// not async-signal-safe there.
fn spawn_in_netns(
    pid: i32,
    session: &str,
    exe: &Path,
    args: &[String],
    ready: &Path,
    log: std::fs::File,
    what: &str,
) -> Result<Child, ProtoError> {
    use std::os::unix::io::AsRawFd;
    let ns = std::fs::File::open(format!("/proc/{pid}/ns/net")).map_err(|e| ProtoError {
        code: ErrorCode::NetworkUnavailable,
        message: format!("session {session}: /proc/{pid}/ns/net: {e}"),
    })?;
    let _ = std::fs::remove_file(ready);
    let ns_fd = ns.as_raw_fd();
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .arg("--ready")
        .arg(ready)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(io_err)?)
        .stderr(log);
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(move || {
            if libc::setns(ns_fd, libc::CLONE_NEWNET) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| ProtoError {
        code: ErrorCode::Io,
        message: format!("cannot start {what}: {e}"),
    })?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if ready.is_file() {
            let _ = std::fs::remove_file(ready);
            return Ok(child);
        }
        if let Ok(Some(status)) = child.try_wait() {
            let _ = std::fs::remove_file(ready);
            return Err(ProtoError {
                code: ErrorCode::Io,
                message: format!("{what} exited: {status}"),
            });
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(ready);
            return Err(ProtoError {
                code: ErrorCode::Io,
                message: format!("{what} did not bind within 5s"),
            });
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn start_forwarder(
    s: &mut Session,
    port: u16,
    exe: &Path,
    state_dir: &Path,
    log: std::fs::File,
) -> Result<(), ProtoError> {
    if s.forwards.iter().any(|(p, _)| *p == port) {
        return Ok(());
    }
    let pid = s.pid.filter(|p| pid_alive(*p)).ok_or_else(|| ProtoError {
        code: ErrorCode::NetworkUnavailable,
        message: format!("session {} has no running guest to join", s.name),
    })?;
    let ready = state_dir.join(format!("forward-{}-{port}.ready", s.net.idx));
    let args = plan::forwarder_args(port, &plan::forwarder_target(port));
    let child = spawn_in_netns(
        pid,
        &s.name,
        exe,
        &args,
        &ready,
        log,
        &format!("the loopback forwarder for {port}"),
    )?;
    s.forwards.push((port, child));
    Ok(())
}

/// Kill one session's forwarder for `port` (absent = nothing to do).
fn stop_forwarder(s: &mut Session, port: u16) {
    if let Some(pos) = s.forwards.iter().position(|(p, _)| *p == port) {
        let (_, mut child) = s.forwards.remove(pos);
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Stop every guest-port forwarder of a session and remove its socket files.
fn stop_guest_forwarders(s: &mut Session) {
    for (_, mut child, path) in s.guest_forwards.drain(..) {
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(path);
    }
}

fn stop_egress(s: &mut Session) {
    if let Some((mut child, path)) = s.egress.take() {
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(path);
    }
}

/// Move `pid` into the cgroup v2 scope named by `path` (the `0::…` line of
/// `/proc/<launcher>/cgroup`) and verify it landed there.
///
/// A `cgroup.procs` write is how a process joins a cgroup; the guest's own
/// children inherit it, and `memory.max`/`pids.max` of the caller's run scope
/// then bound the guest on the relay arm exactly as they bound a directly
/// spawned guest.
fn move_to_cgroup(pid: u32, path: &str) -> Result<(), String> {
    let rel = path.trim();
    let rel = rel.strip_prefix('/').unwrap_or(rel);
    let mut dir = PathBuf::new();
    for mount in ["/sys/fs/cgroup"] {
        let cand = Path::new(mount).join(rel);
        if cand.is_dir() {
            dir = cand;
            break;
        }
    }
    if dir.as_os_str().is_empty() {
        return Err(format!("cgroup {path} is not visible"));
    }
    std::fs::write(dir.join("cgroup.procs"), pid.to_string())
        .map_err(|e| format!("{}: {e}", dir.join("cgroup.procs").display()))?;
    // Verify: a silent no-op would leave the guest unbounded.
    let actual = std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .map_err(|e| format!("/proc/{pid}/cgroup: {e}"))?;
    let got = actual
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .unwrap_or("")
        .trim();
    if got != path.trim() {
        return Err(format!("guest landed in {got:?}, wanted {path:?}"));
    }
    Ok(())
}

fn self_log(dir: &Path, msg: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("netd.log"))
    {
        let _ = writeln!(f, "{msg}");
    }
}

fn io_err(e: std::io::Error) -> ProtoError {
    ProtoError {
        code: ErrorCode::Io,
        message: e.to_string(),
    }
}

fn tail(s: &str) -> String {
    let s = s.trim();
    if s.chars().count() <= 400 {
        return s.to_string();
    }
    s.chars().skip(s.chars().count() - 400).collect()
}

fn read_tail(path: &Path, bytes: usize) -> String {
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    let mut s = String::new();
    let _ = f.read_to_string(&mut s);
    tail(&s[s.len().saturating_sub(bytes)..])
}

fn session_stdio(
    dir: &Path,
    fds: &[std::os::unix::io::RawFd],
    i: usize,
    default: &str,
    path: Option<&str>,
) -> Result<Stdio, ProtoError> {
    match fds.get(i) {
        Some(fd) if *fd >= 0 => {
            let dup = unsafe { libc::fcntl(*fd, libc::F_DUPFD_CLOEXEC, 3) };
            if dup < 0 {
                return Err(io_err(std::io::Error::last_os_error()));
            }
            Ok(Stdio::from(unsafe {
                <std::fs::File as std::os::unix::io::FromRawFd>::from_raw_fd(dup)
            }))
        }
        _ => open_stdio(path, dir, default),
    }
}

fn generate_join_token() -> Result<String, ProtoError> {
    let mut bytes = [0u8; 32];
    let mut f = std::fs::File::open("/dev/urandom").map_err(io_err)?;
    f.read_exact(&mut bytes).map_err(io_err)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.is_empty() || a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn check_join_token(expected: Option<&str>, provided: &str) -> Result<(), ProtoError> {
    let Some(expected) = expected.filter(|t| !t.is_empty()) else {
        return Err(ProtoError {
            code: ErrorCode::Unauthorized,
            message: "session has no join token".into(),
        });
    };
    if provided.is_empty() {
        return Err(ProtoError {
            code: ErrorCode::Unauthorized,
            message: "join token required".into(),
        });
    }
    if !constant_time_eq(expected.as_bytes(), provided.as_bytes()) {
        return Err(ProtoError {
            code: ErrorCode::Unauthorized,
            message: "invalid join token".into(),
        });
    }
    Ok(())
}

fn inherit_fd(fd: libc::c_int) -> std::io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub fn await_join_barrier(fd: libc::c_int) -> Result<(), String> {
    let mut byte = [0u8; 1];
    loop {
        let n = unsafe { libc::read(fd, byte.as_mut_ptr().cast(), 1) };
        if n == 1 {
            return Ok(());
        }
        if n == 0 {
            return Err("join barrier closed before release".into());
        }
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(format!("join barrier read failed: {e}"));
    }
}

fn release_join_barrier(fd: libc::c_int) -> Result<(), ProtoError> {
    let go = [1u8; 1];
    let n = unsafe { libc::write(fd, go.as_ptr().cast(), 1) };
    let err = std::io::Error::last_os_error();
    unsafe { libc::close(fd) };
    if n == 1 {
        Ok(())
    } else {
        Err(io_err(err))
    }
}

fn kill_process_group(pid: i32) {
    if pid > 0 {
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
}

fn open_stdio(path: Option<&str>, dir: &Path, fallback: &str) -> Result<Stdio, ProtoError> {
    let p = match path {
        Some(p) => PathBuf::from(p),
        None => dir.join(fallback),
    };
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .map_err(io_err)?;
    Ok(Stdio::from(f))
}

/// Turn a rule into the command that removes it (the inverse used by detach).
fn invert_rule(rule: &str) -> String {
    // Only the `-I`/`-A` insert forms are tracked; their inverse is `-D`.
    if let Some(rest) = rule.strip_prefix("iptables -w -I ") {
        return format!("iptables -w -D {rest}");
    }
    if let Some(rest) = rule.strip_prefix("iptables -w -A ") {
        return format!("iptables -w -D {rest}");
    }
    rule.to_string()
}

// ---------------------------------------------------------------------------
// The fabric: the relay netns' executor
// ---------------------------------------------------------------------------

/// Serve the relay netns until killed: `ip`, `iptables` and `tc` commands from
/// the supervisor, one per connection.
///
/// This process is started by the supervisor as `unshare -n -- raydo-netd fabric`,
/// so it is the only code that ever runs inside the relay netns. It executes a
/// shell command per line and answers with `{"rc":n,"out":"…"}`.
pub fn run_fabric(socket: &Path) -> std::io::Result<()> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    // Same-uid only: the socket sits in a 0700 directory, and the peer check is
    // the second line of defence (the guest never sees this filesystem).
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    let _ = Command::new("ip")
        .args(["link", "set", "lo", "up"])
        .status();
    for conn in listener.incoming() {
        let Ok(mut c) = conn else { continue };
        if !same_uid(&c) {
            let _ = c.write_all(b"{\"rc\":1,\"out\":\"peer uid\"}\n");
            continue;
        }
        let mut line = String::new();
        if BufReader::new(&c).read_line(&mut line).is_err() {
            continue;
        }
        let cmd = line.trim_end().to_string();
        let out = Command::new("/bin/sh").arg("-c").arg(&cmd).output();
        let reply = match out {
            Ok(o) => {
                let mut s = String::from_utf8_lossy(&o.stdout).to_string();
                s.push_str(&String::from_utf8_lossy(&o.stderr));
                serde_json::json!({"rc": o.status.code().unwrap_or(-1), "out": s}).to_string()
            }
            Err(e) => serde_json::json!({"rc": -1, "out": e.to_string()}).to_string(),
        };
        let _ = c.write_all(reply.as_bytes());
        let _ = c.write_all(b"\n");
    }
    Ok(())
}

pub(crate) fn same_uid(s: &UnixStream) -> bool {
    use std::os::unix::io::AsRawFd;
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred) as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    rc == 0 && cred.uid == unsafe { libc::geteuid() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn join_token_generation_and_checks() {
        let a = generate_join_token().expect("token");
        let b = generate_join_token().expect("token");
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(a, b);
        assert!(check_join_token(Some(&a), &a).is_ok());
        assert_eq!(
            check_join_token(Some(&a), "").expect_err("missing").code,
            ErrorCode::Unauthorized
        );
        assert_eq!(
            check_join_token(Some(&a), &b).expect_err("wrong").code,
            ErrorCode::Unauthorized
        );
        assert_eq!(
            check_join_token(None, &a).expect_err("none").code,
            ErrorCode::Unauthorized
        );
    }

    #[test]
    fn join_barrier_blocks_until_release_and_fails_closed_on_close() {
        let mut pipe = [0i32; 2];
        assert_eq!(unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let (read_fd, write_fd) = (pipe[0], pipe[1]);
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let result = await_join_barrier(read_fd);
            tx.send(result).expect("send");
            unsafe { libc::close(read_fd) };
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(80)).is_err(),
            "barrier must block until release"
        );
        release_join_barrier(write_fd).expect("release");
        assert!(rx.recv_timeout(Duration::from_secs(2)).expect("unblocked").is_ok());
        waiter.join().expect("waiter");

        let mut pipe = [0i32; 2];
        assert_eq!(unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let (read_fd, write_fd) = (pipe[0], pipe[1]);
        unsafe { libc::close(write_fd) };
        assert!(await_join_barrier(read_fd).is_err());
        unsafe { libc::close(read_fd) };
    }

    #[test]
    fn kill_process_group_cleans_up_descendants() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 30 & wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.process_group(0);
        let mut child = cmd.spawn().expect("spawn group leader");
        let pid = i32::try_from(child.id()).expect("pid");
        std::thread::sleep(Duration::from_millis(80));
        kill_process_group(pid);
        let status = child.wait().expect("wait leader");
        assert!(!status.success(), "leader must be killed");
        let _ = child.kill();
    }

    fn temp_state(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "raydo-netd-{name}-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("state dir");
        dir
    }

    /// Serve the fabric socket for one unit test. Every request is recorded;
    /// requests containing `fail_on` answer rc=1, all others rc=0.
    fn fake_fabric(
        dir: &Path,
        fail_on: String,
    ) -> (
        Arc<std::sync::atomic::AtomicBool>,
        std::thread::JoinHandle<Vec<String>>,
    ) {
        let sock = dir.join(FABRIC_SOCK);
        let listener = UnixListener::bind(&sock).expect("bind fake fabric");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            while !stop_thread.load(std::sync::atomic::Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut conn, _)) => {
                        conn.set_nonblocking(false).expect("blocking");
                        let mut line = String::new();
                        if BufReader::new(&conn).read_line(&mut line).is_err() {
                            continue;
                        }
                        let cmd = line.trim_end().to_string();
                        let fail = !fail_on.is_empty() && cmd.contains(&fail_on);
                        let reply = serde_json::json!({
                            "rc": if fail { 1 } else { 0 },
                            "out": if fail { "injected failure" } else { "" },
                        })
                        .to_string();
                        seen.push(cmd);
                        let _ = conn.write_all(reply.as_bytes());
                        let _ = conn.write_all(b"\n");
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
            seen
        });
        (stop, handle)
    }

    #[test]
    fn failed_veth_attach_removes_the_partial_veth() {
        let dir = temp_state("attach-cleanup");
        let (stop, handle) = fake_fabric(&dir, "netns /proc/4242/ns/net".into());
        let mut relay = Relay::new(dir.clone());
        let net = plan::session(1).expect("net");
        let err = relay.attach_veth(&net, 4242).expect_err("attach must fail");
        assert_eq!(err.code, ErrorCode::RelayCommand);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let seen = handle.join().expect("fake fabric");
        assert!(
            seen.iter().any(|c| c == "ip link del acosv1"),
            "a failed attach must delete the veth it created: {seen:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_gate_install_rolls_back_rules_and_veth() {
        let dir = temp_state("gate-cleanup");
        let fail = format!("-d {}/32 -j REJECT", plan::host_loopback_map());
        let (stop, handle) = fake_fabric(&dir, fail);
        let mut relay = Relay::new(dir.clone());
        let net = plan::session(1).expect("net");
        let err = relay.attach_veth(&net, 4242).expect_err("attach must fail");
        assert_eq!(err.code, ErrorCode::RelayCommand);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let seen = handle.join().expect("fake fabric");
        let expected_inverse = invert_rule(&plan::hostport_default_rules(&net)[0]);
        assert!(
            seen.iter().any(|c| c == &expected_inverse),
            "the installed gate must be removed: {seen:?}"
        );
        assert!(
            seen.iter().any(|c| c == "ip link del acosv1"),
            "the veth must be removed: {seen:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn unattached_session(net: &SessionNet) -> Session {
        Session {
            net: net.clone(),
            name: "test".into(),
            joined_to: None,
            pid: None,
            pgid: None,
            child: None,
            offline: false,
            delay_ms: 0,
            delay_jitter_ms: 0,
            loss_pct: 0,
            down_kbps: 0,
            up_kbps: 0,
            host_ports: BTreeSet::new(),
            rules: plan::hostport_default_rules(net),
            owner_pid: None,
            exit: None,
            signal: None,
            cgroup: None,
            forwards: Vec::new(),
            guest_forwards: Vec::new(),
            egress: None,
            join_token: None,
        }
    }

    #[test]
    fn an_idle_shutdown_spares_a_session_and_a_relay_in_use() {
        let dir = temp_state("idle-shutdown");
        let mut relay = Relay::new(dir.clone());
        let net = plan::session(1).expect("net");
        relay.sessions.insert("test".into(), unattached_session(&net));
        let error = relay.shutdown_idle(Duration::ZERO).expect_err("a session");
        assert_eq!(error.code, ErrorCode::SupervisorBusy);
        assert_eq!(relay.sessions.len(), 1, "the session stays attached");
        relay.sessions.clear();
        relay
            .shutdown_idle(Duration::from_secs(60))
            .expect_err("used a moment ago");
        relay.shutdown_idle(Duration::ZERO).expect("nothing uses it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_unattached_session_removes_rules_and_veth() {
        let dir = temp_state("unattached-cleanup");
        let (stop, handle) = fake_fabric(&dir, String::new());
        let mut relay = Relay::new(dir.clone());
        let net = plan::session(1).expect("net");
        let mut session = unattached_session(&net);
        relay.cleanup_unattached(&mut session);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let seen = handle.join().expect("fake fabric");
        assert!(session.rules.is_empty(), "rules must be drained");
        for gate in plan::hostport_default_rules(&net) {
            let inverse = invert_rule(&gate);
            assert!(
                seen.iter().any(|c| c == &inverse),
                "missing rule cleanup {inverse}: {seen:?}"
            );
        }
        assert!(
            seen.iter().any(|c| c == "ip link del acosv1"),
            "missing veth cleanup: {seen:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
