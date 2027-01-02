//! Client side: find (or start) the host's supervisor, then speak its protocol.
//!
//! This is the surface the session API (CLI/MCP `serve` verbs, later the module
//! framework) wraps: [`Client::ensure_up`], [`Client::status`],
//! [`Client::spawn`], [`Client::detach`], [`Client::offline`], [`Client::delay`],
//! [`Client::speed`], [`Client::host_port`].

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::proto::{self, ErrorCode, ProtoError, Reply, Request, SessionInfo, StatusInfo};
use crate::NETD_SOCK;

/// How long [`Client::ensure_up`] waits for a fresh supervisor to answer.
pub const START_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a supervisor of another build stays after its last use.
const UNUSED_BUILD: Duration = Duration::from_secs(60);

/// Environment variable that selects the transport arm:
/// `relay` (design B2, the default once the module ships) or `base` (the
/// proven per-session `pasta` of the spike, kept as the fallback arm for one
/// release).
pub const ARM_ENV: &str = "RAYDO_NET_ARM";

/// The transport arm in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arm {
    /// Per-session `pasta` (the spike's transport).
    Base,
    /// Design B2: one relay netns + one `pasta` for the host, one netns + veth
    /// per session.
    Relay,
}

impl Arm {
    /// Read [`ARM_ENV`]; anything but `base`/`relay` is an error, never a
    /// silent default (a typo must not switch the transport).
    pub fn from_env() -> Result<Self, ProtoError> {
        match std::env::var(ARM_ENV).as_deref() {
            Ok("relay") => Ok(Self::Relay),
            Ok("base") => Ok(Self::Base),
            Ok(other) => Err(ProtoError {
                code: ErrorCode::Invalid,
                message: format!("{ARM_ENV}={other}: expected `relay` or `base`"),
            }),
            Err(_) => Ok(Self::Relay),
        }
    }
}

/// The parent of the default state directories, one per `raydo-netd` build.
fn default_state_root() -> PathBuf {
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/run/user/{uid}/raydo-netd"))
}

/// The short, private state directory: `RAYDO_NETD_STATE`, else
/// `/run/user/<uid>/raydo-netd/<build id>`.
///
/// Short because the control socket is an `AF_UNIX` path (108 bytes), private
/// because it is the handle to the NAT process. The build id keeps two installed
/// builds apart: they never talk to, or stop, each other's supervisor.
pub fn state_dir() -> PathBuf {
    let dir = match std::env::var_os("RAYDO_NETD_STATE") {
        Some(dir) => PathBuf::from(dir),
        None => match expected_identity().1 {
            Some(build) => default_state_root().join(build),
            None => default_state_root(),
        },
    };
    let _ = std::fs::create_dir_all(&dir);
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    dir
}

/// The supervisor's control socket.
#[must_use]
pub fn socket_path() -> PathBuf {
    state_dir().join(NETD_SOCK)
}

/// The `raydo-netd` binary a supervisor is started from: `RAYDO_NETD_BIN`, else the
/// one built next to this executable, else `PATH`.
///
/// **Not** `current_exe()`: the client can be `raydo`, `raydo-art` or an MCP
/// request, and `<raydo> serve` is the *MCP daemon*, not the relay supervisor. The
/// supervisor is always the `raydo-netd` binary of the same build.
#[must_use]
pub fn netd_bin() -> PathBuf {
    if let Some(p) = std::env::var_os("RAYDO_NETD_BIN") {
        return PathBuf::from(p);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let cand = dir.join("raydo-netd");
            if cand.is_file() {
                return cand;
            }
        }
    }
    PathBuf::from("raydo-netd")
}

/// FNV-1a 64 of a file's bytes, as 16 hex digits; `None` when it cannot be read.
///
/// A content hash is the identity that matters: the same path rebuilt is a
/// different binary. `mtime`/size would also change, but a hash is not fooled by a
/// restored mtime.
#[must_use]
pub fn file_build_id(path: &std::path::Path) -> Option<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 1 << 20];
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        for b in &buf[..n] {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    Some(format!("{hash:016x}"))
}

/// This process's own cgroup v2 path (`/proc/self/cgroup`'s `0::…` line), the
/// scope a guest spawned from here must join to be bounded by `--mem`.
#[must_use]
pub fn own_cgroup() -> Option<String> {
    let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("0::").map(|p| p.trim().to_string()))
        .filter(|p| !p.is_empty())
}

/// The supervisor's identity as *this* client sees it: the binary it would start
/// and that binary's content hash. Read once, so a rebuild during a session does
/// not move this process to another supervisor.
#[must_use]
pub fn expected_identity() -> (PathBuf, Option<String>) {
    static IDENTITY: std::sync::OnceLock<(PathBuf, Option<String>)> = std::sync::OnceLock::new();
    IDENTITY
        .get_or_init(|| {
            let exe = netd_bin();
            let id = file_build_id(&exe);
            (exe, id)
        })
        .clone()
}

/// This process's identity when it *is* a supervisor.
#[must_use]
pub fn self_identity() -> crate::proto::SupervisorInfo {
    let exe = std::env::current_exe().unwrap_or_default();
    let started_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    crate::proto::SupervisorInfo {
        pid: i32::try_from(std::process::id()).unwrap_or(-1),
        exe: exe.to_string_lossy().to_string(),
        build_id: file_build_id(&exe),
        version: env!("CARGO_PKG_VERSION").to_string(),
        started_ms,
    }
}

/// A connected supervisor.
pub struct Client {
    stream: UnixStream,
}

impl Client {
    /// Connect to an already-running supervisor.
    ///
    /// A supervisor of **another build** (only possible under a fixed
    /// `RAYDO_NETD_STATE`) is replaced, but only while it has no session. With
    /// a live session the answer is [`ErrorCode::SupervisorBusy`]: every guest
    /// dies with its supervisor, so a replacement would kill the sessions of
    /// somebody else.
    pub fn connect() -> Result<Self, ProtoError> {
        let mut c = Self::connect_raw()?;
        let Some(reason) = stale_reason(&c.identity()?) else {
            return Ok(c);
        };
        if let Some(error) = c.request(&Request::ShutdownIdle { unused_s: 0 })?.error {
            return Err(ProtoError {
                code: ErrorCode::SupervisorBusy,
                message: format!(
                    "the relay supervisor on {} cannot be replaced ({reason}): {}",
                    socket_path().display(),
                    error.message
                ),
            });
        }
        eprintln!("raydo-netd: replacing the relay supervisor: {reason}");
        drop(c);
        if !gone_within(Duration::from_secs(3)) {
            return Err(ProtoError {
                code: ErrorCode::SupervisorGone,
                message: format!("a stale supervisor is still running: {reason}"),
            });
        }
        Self::start_supervisor()?;
        let deadline = Instant::now() + START_TIMEOUT;
        let mut last = None;
        while Instant::now() < deadline {
            if let Ok(c) = Self::connect_raw() {
                return Ok(c);
            }
            last = Some("the replacement supervisor did not come up".to_string());
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(ProtoError {
            code: ErrorCode::SupervisorGone,
            message: last.unwrap_or_else(|| "no supervisor".into()),
        })
    }

    /// Connect without the identity check (the check itself needs a connection).
    pub fn connect_raw() -> Result<Self, ProtoError> {
        Self::connect_at(&socket_path())
    }

    fn connect_at(path: &std::path::Path) -> Result<Self, ProtoError> {
        let stream = UnixStream::connect(path).map_err(|e| ProtoError {
            code: ErrorCode::SupervisorGone,
            message: format!("{}: {e}", path.display()),
        })?;
        stream.set_read_timeout(Some(Duration::from_secs(120))).ok();
        Ok(Self { stream })
    }

    /// Bound every later read and write on this connection by `timeout`, for a
    /// caller that must not wait the default two minutes on a stalled
    /// supervisor.
    pub fn with_io_timeout(self, timeout: Duration) -> Result<Self, ProtoError> {
        self.stream.set_read_timeout(Some(timeout)).map_err(io)?;
        self.stream.set_write_timeout(Some(timeout)).map_err(io)?;
        Ok(self)
    }

    /// The supervisor's own identity (binary path + content build id).
    pub fn identity(&mut self) -> Result<crate::proto::SupervisorInfo, ProtoError> {
        let mut r = self.request(&Request::Identity)?;
        r.identity.take().ok_or_else(|| no_payload(&r))
    }

    /// Connect, starting the supervisor when it is not running.
    ///
    /// The supervisor is started in its **own user namespace**
    /// (`unshare --user --map-root-user`), because both the relay netns and
    /// every session netns are owned by it: an unprivileged process cannot
    /// create a netns in the host's user namespace, and a veth can only be moved
    /// into a netns of the same (or a descendant) user namespace.
    pub fn ensure_up() -> Result<Self, ProtoError> {
        // A live supervisor is never replaced by a second one: two supervisors
        // would mean two relay netns and two `pasta` processes for one build.
        match Self::connect() {
            Err(e) if e.code == ErrorCode::SupervisorBusy => return Err(e),
            Err(_) => {}
            Ok(mut c) => match c.status() {
                Ok(s) if s.up => return Ok(c),
                Ok(_) => {
                    // The supervisor is alive but its relay is down (pasta died,
                    // or it is held down): it is the only process that can
                    // restart it, so ask it to.
                    let r = c.request(&Request::Up { pasta: None })?;
                    if r.status.as_ref().is_some_and(|s| s.up) {
                        return Ok(c);
                    }
                    return Err(r.error.map_or_else(
                        || ProtoError {
                            code: ErrorCode::NetworkUnavailable,
                            message: "the network relay is down".into(),
                        },
                        |e| e,
                    ));
                }
                Err(_) => {}
            },
        }
        Self::start_supervisor()?;
        let deadline = Instant::now() + START_TIMEOUT;
        let mut last = None;
        while Instant::now() < deadline {
            match Self::connect() {
                Ok(mut c) => match c.status() {
                    Ok(s) if s.up => return Ok(c),
                    Ok(s) => last = s.down_reason.or(last),
                    Err(e) => last = Some(e.message),
                },
                Err(e) => last = Some(e.message),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(ProtoError {
            code: ErrorCode::NetworkUnavailable,
            message: format!(
                "the network relay did not come up: {}",
                last.unwrap_or_else(|| "no status".into())
            ),
        })
    }

    /// Connect to the running supervisor, or bootstrap one. Unlike
    /// [`Self::ensure_up`] this never asks an existing supervisor to recover:
    /// a session attach on a down relay must answer `network-unavailable`
    /// (fail closed), not silently restart the network under the caller.
    pub fn attach_client() -> Result<Self, ProtoError> {
        match Self::connect() {
            Ok(c) => Ok(c),
            Err(_) => Self::ensure_up(),
        }
    }

    /// Stop the supervisors of other builds that nobody uses any more, so that a
    /// rebuild or an upgrade leaves no relay behind.
    fn raw_json(&mut self, line: &str) -> Result<serde_json::Value, ProtoError> {
        self.stream.write_all(line.as_bytes()).map_err(io)?;
        self.stream.flush().map_err(io)?;
        let mut reply_line = String::new();
        BufReader::new(self.stream.try_clone().map_err(io)?)
            .read_line(&mut reply_line)
            .map_err(io)?;
        if reply_line.trim().is_empty() {
            return Err(ProtoError {
                code: ErrorCode::SupervisorGone,
                message: "the supervisor closed the connection".into(),
            });
        }
        serde_json::from_str(reply_line.trim_end()).map_err(|e| ProtoError {
            code: ErrorCode::Io,
            message: format!("reply: {e} ({reply_line:?})"),
        })
    }

    fn stop_legacy_supervisor(root: &std::path::Path, own: &std::path::Path) {
        if own == root {
            return;
        }
        let Ok(client) = Self::connect_at(&root.join(NETD_SOCK)) else {
            return;
        };
        let Ok(mut client) = client.with_io_timeout(Duration::from_secs(1)) else {
            return;
        };
        for attempt in 0..2 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(200));
            }
            let Ok(reply) = client.raw_json("{\"op\":\"status\"}\n") else {
                return;
            };
            let idle = reply.get("ok").and_then(serde_json::Value::as_bool) == Some(true)
                && reply
                    .pointer("/status/sessions")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(Vec::is_empty);
            if !idle {
                return;
            }
        }
        let _ = client.raw_json("{\"op\":\"shutdown\"}\n");
    }

    fn stop_unused_builds() {
        let root = default_state_root();
        let own = state_dir();
        let Ok(entries) = std::fs::read_dir(&root) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.path() == own {
                continue;
            }
            let Ok(client) = Self::connect_at(&entry.path().join(NETD_SOCK)) else {
                continue;
            };
            let _ = client.with_io_timeout(Duration::from_secs(1)).and_then(|mut c| {
                c.request(&Request::ShutdownIdle {
                    unused_s: UNUSED_BUILD.as_secs(),
                })
            });
        }
        Self::stop_legacy_supervisor(&root, &own);
    }

    fn start_supervisor() -> Result<(), ProtoError> {
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;
        if std::env::var_os("RAYDO_NETD_STATE").is_none() {
            Self::stop_unused_builds();
        }
        let exe = netd_bin();
        let dir = state_dir();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("supervisor.log"))
            .map_err(|e| ProtoError {
                code: ErrorCode::Io,
                message: e.to_string(),
            })?;
        let mut cmd = supervisor_command();
        cmd.arg("--user")
            .arg("--map-root-user")
            .arg("--")
            .arg(exe)
            .arg("serve");
        // Inside `--map-root-user` the supervisor's euid is 0, so it cannot
        // derive the user's runtime directory itself: it is handed over
        // explicitly (the same directory the client bound the socket in).
        cmd.env("RAYDO_NETD_STATE", &dir);
        // The teardown of the session that starts the relay must not kill it
        // (`HOST_DAEMON_ENV` in `raydo-cli`).
        cmd.env("RAYDO_HOST_DAEMON", "1");
        cmd.stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| ProtoError {
                code: ErrorCode::Io,
                message: e.to_string(),
            })?)
            .stderr(log);
        unsafe {
            // `setsid`: the supervisor outlives the session that started it (the
            // relay is per host, not per session).
            // FIX041: also mark every inherited fd >= 3 close-on-exec so a
            // caller's lock fd (such as `run-exclusive.sh`'s `art.lock` on fd 10)
            // is never inherited by the long-lived daemon. Using
            // `CLOSE_RANGE_CLOEXEC` / `FD_CLOEXEC` (rather than closing eagerly)
            // keeps Rust's internal `Command::spawn` exec-error pipe working
            // until `execve`.
            cmd.pre_exec(|| {
                libc::setsid();
                mark_fds_cloexec_from(3);
                Ok(())
            });
        }
        let child = cmd.spawn().map_err(|e| ProtoError {
            code: ErrorCode::NetworkUnavailable,
            message: format!("cannot start the relay supervisor: {e}"),
        })?;
        // The child is detached on purpose; it is reaped by init after this
        // process exits, and `ensure_up` talks to it over the socket.
        std::mem::forget(child);
        Ok(())
    }

    /// Send one request and read one reply.
    pub fn request(&mut self, req: &Request) -> Result<Reply, ProtoError> {
        let line = proto::encode(req);
        self.stream.write_all(line.as_bytes()).map_err(io)?;
        self.stream.flush().map_err(io)?;
        let mut reply_line = String::new();
        BufReader::new(self.stream.try_clone().map_err(io)?)
            .read_line(&mut reply_line)
            .map_err(io)?;
        if reply_line.trim().is_empty() {
            return Err(ProtoError {
                code: ErrorCode::SupervisorGone,
                message: "the supervisor closed the connection".into(),
            });
        }
        serde_json::from_str(reply_line.trim_end()).map_err(|e| ProtoError {
            code: ErrorCode::Io,
            message: format!("reply: {e} ({reply_line:?})"),
        })
    }

    /// Relay state, including `up` and the reason it is down.
    pub fn status(&mut self) -> Result<StatusInfo, ProtoError> {
        let mut r = self.request(&Request::Status)?;
        r.status.take().ok_or_else(|| no_payload(&r))
    }

    /// Spawn a command in a new session netns joined to the relay.
    pub fn spawn(
        &mut self,
        session: &str,
        argv: Vec<String>,
        stdout: Option<String>,
        stderr: Option<String>,
    ) -> Result<(SessionInfo, f64), ProtoError> {
        self.spawn_with(session, argv, stdout, stderr, None)
    }

    /// [`Self::spawn_with`] with the guest's own stdio descriptors
    /// (stdin, stdout, stderr) passed to the supervisor as `SCM_RIGHTS`.
    ///
    /// This is what the ART launcher uses: it keeps its pipes and hands them
    /// over, so the guest writes logcat and the interaction protocol into the
    /// same ends the launcher reads. `owner_pid` binds the session's lifetime to
    /// the calling launcher (its death detaches the session).
    pub fn spawn_stdio(
        &mut self,
        session: &str,
        argv: Vec<String>,
        fds: &[std::os::unix::io::RawFd],
        owner_pid: Option<u32>,
        cgroup: Option<String>,
    ) -> Result<(SessionInfo, f64), ProtoError> {
        self.spawn_stdio_with_token(session, argv, fds, owner_pid, cgroup)
            .map(|(s, ms, _)| (s, ms))
    }

    pub fn spawn_stdio_with_token(
        &mut self,
        session: &str,
        argv: Vec<String>,
        fds: &[std::os::unix::io::RawFd],
        owner_pid: Option<u32>,
        cgroup: Option<String>,
    ) -> Result<(SessionInfo, f64, String), ProtoError> {
        let req = Request::Spawn {
            session: session.to_string(),
            argv,
            index: None,
            stdout: None,
            stderr: None,
            ready_timeout_s: None,
            die_with_relay: None,
            fds: Some(u32::try_from(fds.len()).unwrap_or(0)),
            owner_pid,
            cgroup,
        };
        let mut r = self.request_with_fds(&req, fds)?;
        let ms = r.attach_ms.unwrap_or(0.0);
        match r.session.take() {
            Some(s) => {
                let token = r
                    .join_token
                    .take()
                    .filter(|token| !token.is_empty())
                    .ok_or_else(|| ProtoError {
                        code: ErrorCode::Io,
                        message: "spawn reply is missing its join token".into(),
                    })?;
                Ok((s, ms, token))
            }
            None => Err(no_payload(&r)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn_join_stdio(
        &mut self,
        session: &str,
        target: &str,
        token: &str,
        argv: Vec<String>,
        fds: &[std::os::unix::io::RawFd],
        owner_pid: Option<u32>,
        cgroup: Option<String>,
    ) -> Result<(SessionInfo, f64), ProtoError> {
        let req = Request::Join {
            session: session.to_string(),
            target: target.to_string(),
            join_token: token.to_string(),
            argv,
            stdout: None,
            stderr: None,
            ready_timeout_s: None,
            die_with_relay: None,
            fds: Some(u32::try_from(fds.len()).unwrap_or(0)),
            owner_pid,
            cgroup,
        };
        let mut r = self.request_with_fds(&req, fds)?;
        if !r.ok {
            return Err(payload_error(&r));
        }
        let ms = r.attach_ms.unwrap_or(0.0);
        let reply_target = r.joined_target.take();
        let Some(s) = r.session.take() else {
            return Err(no_payload(&r));
        };
        if reply_target.as_deref() != Some(target) || s.joined_target.as_deref() != Some(target) {
            return Err(ProtoError {
                code: ErrorCode::Io,
                message: format!(
                    "joined session confirmation mismatch: expected {target}, reply={reply_target:?}, session={:?}",
                    s.joined_target
                ),
            });
        }
        Ok((s, ms))
    }

    /// One session's state, without the relay-wide probes `status()` runs.
    pub fn session(&mut self, name: &str) -> Result<SessionInfo, ProtoError> {
        let mut r = self.request(&Request::Session {
            session: name.to_string(),
        })?;
        r.session.take().ok_or_else(|| no_payload(&r))
    }

    /// Block until `name`'s guest has ended, then return its exit code
    /// (`128 + signal` when it died from a signal). `None` when the session is
    /// gone without a recorded status (the relay's fail-closed teardown).
    pub fn wait_exit(&mut self, name: &str, poll: Duration) -> Result<Option<i32>, ProtoError> {
        // The guest's pid can be gone a moment before the supervisor has reaped
        // it (`Session` reaps on query, the background tick every 500 ms), so a
        // dead-but-statusless session is polled for a short grace window instead
        // of being reported as "exited, status unknown".
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let s = self.session(name)?;
            if !s.alive && (s.exit.is_some() || s.signal.is_some()) {
                return Ok(match s.signal {
                    Some(sig) => Some(128 + sig),
                    None => s.exit,
                });
            }
            if !s.alive && Instant::now() > deadline {
                return Ok(None);
            }
            std::thread::sleep(poll);
        }
    }

    /// Send one request with descriptors attached (`SCM_RIGHTS`).
    pub fn request_with_fds(
        &mut self,
        req: &Request,
        fds: &[std::os::unix::io::RawFd],
    ) -> Result<Reply, ProtoError> {
        use std::os::unix::io::AsRawFd;
        let line = proto::encode(req);
        if !fds.is_empty() {
            send_with_fds(&self.stream, line.as_bytes(), fds)?;
        } else {
            self.stream.write_all(line.as_bytes()).map_err(io)?;
        }
        self.stream.flush().map_err(io)?;
        let _ = AsRawFd::as_raw_fd(&self.stream);
        let mut reply_line = String::new();
        BufReader::new(self.stream.try_clone().map_err(io)?)
            .read_line(&mut reply_line)
            .map_err(io)?;
        if reply_line.trim().is_empty() {
            return Err(ProtoError {
                code: ErrorCode::SupervisorGone,
                message: "the supervisor closed the connection".into(),
            });
        }
        serde_json::from_str(reply_line.trim_end()).map_err(|e| ProtoError {
            code: ErrorCode::Io,
            message: format!("reply: {e} ({reply_line:?})"),
        })
    }

    /// [`Self::spawn`] with an explicit address-block index.
    pub fn spawn_with(
        &mut self,
        session: &str,
        argv: Vec<String>,
        stdout: Option<String>,
        stderr: Option<String>,
        index: Option<u32>,
    ) -> Result<(SessionInfo, f64), ProtoError> {
        let mut r = self.request(&Request::Spawn {
            session: session.to_string(),
            argv,
            index,
            stdout,
            stderr,
            ready_timeout_s: None,
            die_with_relay: None,
            fds: None,
            owner_pid: None,
            cgroup: None,
        })?;
        let ms = r.attach_ms.unwrap_or(0.0);
        match r.session.take() {
            Some(s) => Ok((s, ms)),
            None => Err(no_payload(&r)),
        }
    }

    /// Attach an existing netns (harness/tests).
    pub fn attach(&mut self, session: &str, netns_pid: u32) -> Result<SessionInfo, ProtoError> {
        let mut r = self.request(&Request::Attach {
            session: session.to_string(),
            netns_pid,
            index: None,
        })?;
        r.session.take().ok_or_else(|| no_payload(&r))
    }

    /// Tear a session down (veth, rules, guest).
    pub fn detach(&mut self, session: &str) -> Result<SessionInfo, ProtoError> {
        let mut r = self.request(&Request::Detach {
            session: session.to_string(),
        })?;
        r.session.take().ok_or_else(|| no_payload(&r))
    }

    /// Per-session online/offline.
    pub fn offline(&mut self, session: &str, offline: bool) -> Result<SessionInfo, ProtoError> {
        let mut r = self.request(&Request::Offline {
            session: session.to_string(),
            offline,
        })?;
        r.session.take().ok_or_else(|| no_payload(&r))
    }

    /// Per-session latency/loss (`ms = 0, loss_pct = 0` clears).
    pub fn delay(
        &mut self,
        session: &str,
        ms: u32,
        jitter_ms: u32,
        loss_pct: u32,
    ) -> Result<SessionInfo, ProtoError> {
        let mut r = self.request(&Request::Delay {
            session: session.to_string(),
            ms,
            jitter_ms,
            loss_pct,
        })?;
        r.session.take().ok_or_else(|| no_payload(&r))
    }

    /// Per-session throughput caps in kbps (`down = 0, up = 0` clears).
    pub fn speed(
        &mut self,
        session: &str,
        down_kbps: u32,
        up_kbps: u32,
    ) -> Result<SessionInfo, ProtoError> {
        let mut r = self.request(&Request::Speed {
            session: session.to_string(),
            down_kbps,
            up_kbps,
        })?;
        r.session.take().ok_or_else(|| no_payload(&r))
    }

    /// Explicit host-port opt-in.
    pub fn host_port(
        &mut self,
        port: u16,
        on: bool,
        session: Option<&str>,
    ) -> Result<StatusInfo, ProtoError> {
        let mut r = self.request(&Request::HostPort {
            port,
            on,
            session: session.map(str::to_string),
        })?;
        r.status.take().ok_or_else(|| no_payload(&r))
    }

    /// Start (or reuse) the session's Host Unix socket that dials
    /// `127.0.0.1:<port>` inside the session netns.
    pub fn guest_port(&mut self, session: &str, port: u16) -> Result<String, ProtoError> {
        let mut r = self.request(&Request::GuestPort {
            session: session.to_string(),
            port,
        })?;
        r.socket.take().ok_or_else(|| no_payload(&r))
    }

    /// Start (or reuse) the session's Host Unix socket that dials TCP from
    /// inside the session netns.
    pub fn session_proxy(&mut self, session: &str) -> Result<String, ProtoError> {
        let mut r = self.request(&Request::SessionProxy {
            session: session.to_string(),
        })?;
        r.socket.take().ok_or_else(|| no_payload(&r))
    }

    /// Kill `pasta` on purpose (fail-closed proof). `hold` keeps the relay down
    /// until the next `ensure_up`.
    pub fn kill_pasta(&mut self, hold: bool) -> Result<(), ProtoError> {
        let mut r = self.request(&Request::KillPasta { hold })?;
        if r.ok {
            Ok(())
        } else {
            Err(payload_error(&r))
        }
    }

    /// Stop the supervisor and the relay netns.
    pub fn shutdown(&mut self) -> Result<(), ProtoError> {
        let mut r = self.request(&Request::Shutdown)?;
        if r.ok {
            Ok(())
        } else {
            Err(payload_error(&r))
        }
    }
}

/// `sendmsg` one line with descriptors as `SCM_RIGHTS` ancillary data.
fn send_with_fds(
    sock: &UnixStream,
    line: &[u8],
    fds: &[std::os::unix::io::RawFd],
) -> Result<(), ProtoError> {
    use std::os::unix::io::AsRawFd;
    let mut iov = libc::iovec {
        iov_base: line.as_ptr() as *mut _,
        iov_len: line.len(),
    };
    let space =
        unsafe { libc::CMSG_SPACE((fds.len() * std::mem::size_of::<i32>()) as u32) } as usize;
    let mut control = vec![0u8; space];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space;
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN((fds.len() * std::mem::size_of::<i32>()) as u32) as usize;
        let data = libc::CMSG_DATA(cmsg).cast::<std::os::unix::io::RawFd>();
        for (i, fd) in fds.iter().enumerate() {
            *data.add(i) = *fd;
        }
    }
    let n = unsafe { libc::sendmsg(sock.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) };
    if n < 0 {
        return Err(io(std::io::Error::last_os_error()));
    }
    Ok(())
}

/// True when nothing answers on the supervisor's socket.
fn gone_within(window: Duration) -> bool {
    let deadline = Instant::now() + window;
    while Instant::now() < deadline {
        if Client::connect_raw().is_err() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Client::connect_raw().is_err()
}

/// `unshare` in a transient systemd scope of its own.
///
/// The first networked session starts the supervisor, from inside its own cgroup.
/// Without a scope the supervisor stays there, and the end of that session kills
/// it and, with it, the guest of every other session. A host without
/// `systemd --user` has no such cgroup and gets the plain command.
fn supervisor_command() -> std::process::Command {
    use std::process::{Command, Stdio};
    let scope = ["--user", "--scope", "--quiet", "--collect", "--"];
    let usable = raydo_sandbox::systemd_run("systemd-run")
        .args(scope)
        .arg("true")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !usable {
        eprintln!(
            "raydo-netd: warning: systemd --user is not usable, so the relay supervisor stays in \
             the cgroup of the session that starts it"
        );
        return Command::new("unshare");
    }
    let mut cmd = raydo_sandbox::systemd_run("systemd-run");
    cmd.args(scope).arg("unshare");
    cmd
}

/// Why a running supervisor must be replaced, or `None` when it is this build.
///
/// The comparison is **content**, not path: a rebuild at the same path is a
/// different identity, and the same bytes at another path are not.
#[must_use]
pub fn stale_reason(running: &crate::proto::SupervisorInfo) -> Option<String> {
    let (exe, build) = expected_identity();
    match (&build, &running.build_id) {
        (Some(want), Some(have)) if want != have => Some(format!(
            "it runs {exe} build {have}, this client has build {want}",
            exe = exe.display()
        )),
        (Some(_), None) => Some("it does not report a build id".to_string()),
        _ => None,
    }
}

fn io(e: std::io::Error) -> ProtoError {
    ProtoError {
        code: ErrorCode::Io,
        message: e.to_string(),
    }
}

fn payload_error(r: &Reply) -> ProtoError {
    r.error.clone().unwrap_or(ProtoError {
        code: ErrorCode::Io,
        message: "reply has no error".into(),
    })
}

fn no_payload(r: &Reply) -> ProtoError {
    if r.ok {
        ProtoError {
            code: ErrorCode::Io,
            message: "reply is missing its payload".into(),
        }
    } else {
        payload_error(r)
    }
}

/// Mark every open file descriptor `>= first_fd` close-on-exec.
///
/// Async-signal-safe: safe to call inside `CommandExt::pre_exec` after `fork`
/// and before `execve`. Uses `close_range(first_fd, u32::MAX, CLOSE_RANGE_CLOEXEC)`
/// when available (Linux >= 5.11), falling back to `fcntl(fd, F_SETFD, FD_CLOEXEC)`
/// up to `RLIMIT_NOFILE`.
pub fn mark_fds_cloexec_from(first_fd: libc::c_int) {
    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
    let start = first_fd.max(0) as libc::c_uint;
    let rc = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            start,
            libc::c_uint::MAX,
            CLOSE_RANGE_CLOEXEC,
        )
    };
    if rc == 0 {
        return;
    }
    let mut lim = libc::rlimit {
        rlim_cur: 4096,
        rlim_max: 4096,
    };
    let max_fd = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } == 0 {
        (lim.rlim_cur as libc::c_int).clamp(first_fd, 65536)
    } else {
        4096
    };
    for fd in first_fd..max_fd {
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    #[test]
    fn daemonize_pre_exec_does_not_inherit_non_cloexec_flock_fd() {
        let dir = std::env::temp_dir().join(format!("raydo-netd-cloexec-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let lock_path = dir.join("art.lock");
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open lock file");
        let raw_fd = lock_file.as_raw_fd();
        // Simulate bash `exec {fd}>art.lock`: clear FD_CLOEXEC and take an exclusive flock.
        unsafe {
            let flags = libc::fcntl(raw_fd, libc::F_GETFD);
            assert!(flags >= 0);
            assert_eq!(
                libc::fcntl(raw_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC),
                0
            );
            assert_eq!(libc::flock(raw_fd, libc::LOCK_EX | libc::LOCK_NB), 0);
        }

        // Spawn a long-lived setsid child using the same pre_exec hook as
        // Client::start_supervisor().
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 30"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                mark_fds_cloexec_from(3);
                Ok(())
            });
        }
        let mut child = cmd.spawn().expect("spawn setsid child");
        // Give the child a moment to complete execve.
        std::thread::sleep(Duration::from_millis(50));

        // Release our own lock fd; if the child inherited it without CLOEXEC,
        // the non-blocking flock below will fail with EWOULDBLOCK.
        drop(lock_file);

        let check = std::fs::OpenOptions::new()
            .write(true)
            .open(&lock_path)
            .expect("reopen lock file");
        let rc = unsafe { libc::flock(check.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        let err = std::io::Error::last_os_error();

        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            rc, 0,
            "lock must be released after parent drops fd (child must not inherit it): {err}"
        );
    }

    fn session_info(name: &str, joined_target: Option<&str>) -> SessionInfo {
        SessionInfo {
            index: 2,
            name: name.to_string(),
            veth: "acosv2".into(),
            address: "10.200.0.2".into(),
            gateway: "10.200.0.1".into(),
            pid: Some(42),
            offline: false,
            delay_ms: 0,
            delay_jitter_ms: 0,
            loss_pct: 0,
            down_kbps: 0,
            up_kbps: 0,
            host_ports: Vec::new(),
            alive: true,
            exit: None,
            signal: None,
            joined_target: joined_target.map(str::to_string),
        }
    }

    fn serve_one_reply(reply: Reply) -> (Client, std::thread::JoinHandle<String>) {
        let (client_stream, server_stream) = UnixStream::pair().expect("socket pair");
        let handle = std::thread::spawn(move || {
            let mut reader = BufReader::new(server_stream.try_clone().expect("clone"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read request");
            let mut writer = server_stream;
            writer
                .write_all(proto::encode(&reply).as_bytes())
                .expect("write reply");
            line
        });
        (Client { stream: client_stream }, handle)
    }

    #[test]
    fn join_client_validates_joined_target_confirmation() {
        let reply = Reply {
            session: Some(session_info("child", Some("primary"))),
            joined_target: Some("primary".into()),
            ..Reply::ok()
        };
        let (mut client, handle) = serve_one_reply(reply);
        let (session, _) = client
            .spawn_join_stdio(
                "child",
                "primary",
                "secret",
                vec!["true".into()],
                &[],
                None,
                None,
            )
            .expect("matching joined_target is accepted");
        assert_eq!(session.joined_target.as_deref(), Some("primary"));
        let line = handle.join().expect("server thread");
        let decoded = proto::decode_request(&line).expect("valid join request");
        assert!(matches!(
            decoded,
            Request::Join { session, target, join_token, .. }
                if session == "child" && target == "primary" && join_token == "secret"
        ));
    }

    #[test]
    fn join_client_rejects_mismatched_joined_target() {
        let reply = Reply {
            session: Some(session_info("child", Some("other"))),
            joined_target: Some("other".into()),
            ..Reply::ok()
        };
        let (mut client, handle) = serve_one_reply(reply);
        let error = client
            .spawn_join_stdio(
                "child",
                "primary",
                "secret",
                vec!["true".into()],
                &[],
                None,
                None,
            )
            .expect_err("mismatched joined_target must be rejected");
        assert!(error.message.contains("mismatch"), "{}", error.message);
        handle.join().expect("server thread");
    }

    #[test]
    fn join_client_rejects_missing_confirmation_fields() {
        let reply = Reply {
            session: Some(session_info("child", None)),
            joined_target: Some("primary".into()),
            ..Reply::ok()
        };
        let (mut client, handle) = serve_one_reply(reply);
        let error = client
            .spawn_join_stdio(
                "child",
                "primary",
                "secret",
                vec!["true".into()],
                &[],
                None,
                None,
            )
            .expect_err("missing session joined_target must be rejected");
        assert!(error.message.contains("mismatch"), "{}", error.message);
        handle.join().expect("server thread");
    }

    #[test]
    fn spawn_stdio_with_token_returns_reply_token_and_rejects_missing_one() {
        let reply = Reply {
            session: Some(session_info("primary", None)),
            join_token: Some("abc123".into()),
            ..Reply::ok()
        };
        let (mut client, handle) = serve_one_reply(reply);
        let (_, _, token) = client
            .spawn_stdio_with_token("primary", vec!["true".into()], &[], None, None)
            .expect("token returned");
        assert_eq!(token, "abc123");
        handle.join().expect("server thread");

        let reply = Reply {
            session: Some(session_info("primary", None)),
            join_token: None,
            ..Reply::ok()
        };
        let (mut client, handle) = serve_one_reply(reply);
        let error = client
            .spawn_stdio_with_token("primary", vec!["true".into()], &[], None, None)
            .expect_err("missing token must be rejected");
        assert_eq!(error.code, ErrorCode::Io);
        assert!(error.message.contains("join token"), "{}", error.message);
        handle.join().expect("server thread");
    }

    fn legacy_server(
        root: PathBuf,
        statuses: Vec<serde_json::Value>,
    ) -> std::thread::JoinHandle<Vec<serde_json::Value>> {
        std::fs::create_dir_all(&root).expect("root");
        let listener = std::os::unix::net::UnixListener::bind(root.join(NETD_SOCK))
            .expect("bind legacy socket");
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut seen: Vec<serde_json::Value> = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).expect("read") == 0 {
                    break;
                }
                let request: serde_json::Value =
                    serde_json::from_str(line.trim_end()).expect("request json");
                let op = request["op"].as_str().unwrap_or_default().to_string();
                seen.push(request);
                let reply = if op == "status" {
                    let index = seen.iter().filter(|r| r["op"] == "status").count() - 1;
                    let sessions = statuses.get(index).cloned().unwrap_or_else(|| serde_json::json!([]));
                    serde_json::json!({"ok": true, "status": {"sessions": sessions}})
                } else {
                    serde_json::json!({"ok": true})
                };
                writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .expect("write reply");
                if op == "shutdown" {
                    break;
                }
            }
            seen
        })
    }

    #[test]
    fn legacy_root_supervisor_is_stopped_only_after_two_idle_status_replies() {
        let base = std::env::temp_dir().join(format!("raydo-netd-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        let own = root.join("own-build");
        let handle = legacy_server(root.clone(), vec![serde_json::json!([]), serde_json::json!([])]);
        Client::stop_legacy_supervisor(&root, &own);
        let seen = handle.join().expect("server");
        let ops: Vec<&str> = seen.iter().filter_map(|r| r["op"].as_str()).collect();
        assert_eq!(ops, vec!["status", "status", "shutdown"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn legacy_root_supervisor_with_a_session_is_not_stopped() {
        let base = std::env::temp_dir().join(format!("raydo-netd-legacy-busy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        let own = root.join("own-build");
        let handle = legacy_server(
            root.clone(),
            vec![
                serde_json::json!([{"name": "live"}]),
                serde_json::json!([]),
            ],
        );
        Client::stop_legacy_supervisor(&root, &own);
        let seen = handle.join().expect("server");
        let ops: Vec<&str> = seen.iter().filter_map(|r| r["op"].as_str()).collect();
        assert_eq!(ops, vec!["status"]);
        let _ = std::fs::remove_dir_all(&base);

        let base = std::env::temp_dir().join(format!("raydo-netd-legacy-busy2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        let own = root.join("own-build");
        let handle = legacy_server(
            root.clone(),
            vec![
                serde_json::json!([]),
                serde_json::json!([{"name": "live"}]),
            ],
        );
        Client::stop_legacy_supervisor(&root, &own);
        let seen = handle.join().expect("server");
        let ops: Vec<&str> = seen.iter().filter_map(|r| r["op"].as_str()).collect();
        assert_eq!(ops, vec!["status", "status"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn legacy_root_supervisor_is_not_contacted_when_it_is_the_own_state_dir() {
        let base = std::env::temp_dir().join(format!("raydo-netd-legacy-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        Client::stop_legacy_supervisor(&base.join("missing-root"), &base.join("missing-root"));
        let _ = std::fs::remove_dir_all(&base);
    }
}
