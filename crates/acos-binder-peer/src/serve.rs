//! The peer's serve loop: **N** tagged driver connections, one per app process.
//!
//! Before MPROC2 the loop accepted exactly one connection and handed every
//! frame to [`Peer::handle`]. A session now has a primary process and (lazily)
//! secondary ones, each with its own driver, its own wire-handle space and its
//! own `acos.launch` handshake, all talking to the same `ServiceHost`. The loop
//! is single-threaded and poll-driven: one `ServiceHost` means no lock, no
//! cross-thread ordering question, and reverse deliveries keep their order.
//!
//! The connection handshake ([`F_HELLO`]) names the process *before* the first
//! transaction. A connection that never sends one is the primary process (tag
//! 0) — the exact one-guest behaviour that existed before, so an older driver
//! cannot be mis-addressed by a newer peer.

use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::peer::{Peer, TagRefusal};
use crate::protocol::{
    accept, close_frame_fds, peer_cred, read_frame, write_frame, Frame, F_RSP, MAX_PROCESSES,
    TAG_PRIMARY,
};

/// One live driver connection.
#[derive(Debug)]
struct Conn {
    fd: RawFd,
    /// The process tag, once the handshake named it. Until then the connection
    /// is a candidate primary process.
    tag: Option<u32>,
    /// Name from the handshake (diagnostics only).
    name: String,
    /// BINDERPID: the peer's pid in **this** pid namespace, from `SO_PEERCRED`
    /// on the accepted socket. The guest's own `getpid()` is namespace-local
    /// (the sandbox unshares pid), so this is the only number that names the
    /// process the way `ps` and `ProcessRecord.pid` do. `0` = the credential
    /// could not be read.
    pid: i32,
    /// Launcher-bound tag of the listener that accepted this connection.
    listener_tag: Option<u32>,
    /// Launcher-bound package of that listener.
    listener_package: Option<String>,
    /// Launcher-bound app uid of that listener.
    listener_uid: Option<u32>,
    /// Spawned child pid the connection's pid must match or descend from.
    expected_pid: Option<i32>,
    /// Generation of that listener at accept time.
    listener_generation: u64,
}

/// One launcher-authorized listener entry.
#[derive(Debug, Clone)]
struct ListenerEntry {
    fd: RawFd,
    tag: u32,
    package: String,
    uid: u32,
    expected_pid: Option<i32>,
    generation: u64,
}

#[derive(Debug, Default)]
struct ListenerState {
    next_generation: u64,
    entries: Vec<ListenerEntry>,
    pending_close: Vec<RawFd>,
}

/// Shared registry of per-process listeners bound to `(tag, package, uid)`.
///
/// The launcher creates a host-only listener before spawning each child, then
/// registers it here (with the spawned pid) after the spawn. The serve loop
/// polls the registered listener and stamps every accepted connection with
/// that listener's identity; a handshake that disagrees is refused closed.
#[derive(Clone)]
pub struct AuthorizedListeners {
    inner: Arc<Mutex<ListenerState>>,
    wake_read: Arc<OwnedFd>,
    wake_write: Arc<OwnedFd>,
}

impl std::fmt::Debug for AuthorizedListeners {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorizedListeners")
            .field("read_fd", &self.read_fd())
            .finish()
    }
}

impl AuthorizedListeners {
    /// Create an empty registry with its own wake pipe.
    pub fn new() -> io::Result<Self> {
        let mut fds = [0 as RawFd; 2];
        let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        let wake_read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let wake_write = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        Ok(Self {
            inner: Arc::new(Mutex::new(ListenerState::default())),
            wake_read: Arc::new(wake_read),
            wake_write: Arc::new(wake_write),
        })
    }

    /// Register `listener` for process `(tag, package, uid)`.
    pub fn register(
        &self,
        listener: RawFd,
        tag: u32,
        package: impl Into<String>,
        uid: u32,
        expected_pid: Option<i32>,
    ) {
        let package = package.into();
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.next_generation = state.next_generation.wrapping_add(1).max(1);
        let generation = state.next_generation;
        if let Some(position) = state.entries.iter().position(|entry| entry.tag == tag) {
            let old = state.entries.remove(position);
            state.pending_close.push(old.fd);
        }
        state.entries.push(ListenerEntry {
            fd: listener,
            tag,
            package,
            uid,
            expected_pid,
            generation,
        });
        drop(state);
        self.wake();
    }

    /// Bind the expected spawned PID for `tag`'s existing listener.
    ///
    /// Host Zygote sessions know the child PID only after the keeper forks, so
    /// their primary listener is registered before the PID exists. This updates
    /// that entry atomically and wakes the serve loop; it returns `false` when
    /// no listener is registered for `tag` or `pid` is not positive.
    pub fn bind_expected_pid(&self, tag: u32, pid: i32) -> bool {
        if pid <= 0 {
            return false;
        }
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(position) = state.entries.iter().position(|entry| entry.tag == tag) else {
            return false;
        };
        state.next_generation = state.next_generation.wrapping_add(1).max(1);
        let generation = state.next_generation;
        state.entries[position].expected_pid = Some(pid);
        state.entries[position].generation = generation;
        drop(state);
        self.wake();
        true
    }

    /// Stop accepting on `tag` and close its listener on the next loop turn.
    pub fn unregister_tag(&self, tag: u32) {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(position) = state.entries.iter().position(|entry| entry.tag == tag) {
            let old = state.entries.remove(position);
            state.pending_close.push(old.fd);
        }
        drop(state);
        self.wake();
    }

    /// Read end of the registry wake pipe (polled by the serve loop).
    #[must_use]
    pub fn read_fd(&self) -> RawFd {
        self.wake_read.as_raw_fd()
    }

    fn wake(&self) {
        let byte = 1u8;
        unsafe {
            libc::write(
                self.wake_write.as_raw_fd(),
                (&byte as *const u8).cast::<libc::c_void>(),
                1,
            );
        }
    }

    fn sync(&self) -> (Vec<ListenerEntry>, Vec<RawFd>) {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entries = state.entries.clone();
        let closed = std::mem::take(&mut state.pending_close);
        (entries, closed)
    }
}

/// What one serve run did (evidence, never a silent outcome).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ServeOutcome {
    /// Highest number of connections served at once.
    pub peak_connections: usize,
    /// Handshakes refused (out of range, duplicate, or table full).
    pub refused: usize,
    /// Handshakes accepted.
    pub accepted: usize,
    /// Frames read from the driver.
    pub frames_in: u64,
    /// Frames written to the driver.
    pub frames_out: u64,
    /// Deliveries dropped because the owning process had no connection.
    pub unroutable: u64,
    /// Connections closed by the driver (each dropped that process's binders).
    pub closed: usize,
    /// Death notifications written to a holder whose node's owner died.
    pub deaths: u64,
    /// MPROC4 step 3b: spawn requests handed to the launcher (a component of a
    /// package with no process resolved).
    pub spawns_requested: u64,
}

/// Where a spawn request goes: the launcher owns the processes, so the peer
/// hands the request over instead of starting anything itself.
pub type SpawnSink<'a> = &'a mut dyn FnMut(acos_services::ams::ProcessSpawnRequest);

/// The launcher's live-control channel (ADR-0029 item 4: module attach/detach
/// and `ctl` ops are requests to the thread that owns the service table).
///
/// The loop polls `fd` (a wake pipe) beside the driver connections; when it is
/// readable the pump runs — the launcher drains its pending requests, applies
/// them with the `&mut Peer` it is handed, and returns the `system -> app`
/// frames they produced (routed by tag, like every other delivery). One loop
/// serves both directions, so a live op can never race a binder transaction.
pub type ControlPump<'a> = &'a mut dyn FnMut(&mut Peer) -> Vec<(u32, Frame)>;

/// Serve driver connections on `listener` until `stop` is set or every
/// connection is gone and the session is stopping.
///
/// `ACOS_PEER_DEBUG=1` traces every frame in and out, exactly like the
/// per-connection loop did.
pub fn serve(peer: &mut Peer, listener: RawFd, stop: &AtomicBool) -> io::Result<ServeOutcome> {
    serve_with_spawns(peer, listener, stop, None)
}

/// [`serve`] with a sink the launcher provides for spawn requests (MPROC4 step
/// 3b). Without a sink the requests stay in the activity manager state: a
/// session that cannot start processes says so in its reply instead of
/// pretending the component was launched.
pub fn serve_with_spawns(
    peer: &mut Peer,
    listener: RawFd,
    stop: &AtomicBool,
    spawns: Option<SpawnSink<'_>>,
) -> io::Result<ServeOutcome> {
    serve_with_control(peer, listener, stop, spawns, None, None, None, None)
}

/// [`serve_with_spawns`] plus the launcher's live-control channel.
pub fn serve_with_control(
    peer: &mut Peer,
    listener: RawFd,
    stop: &AtomicBool,
    spawns: Option<SpawnSink<'_>>,
    control_fd: Option<RawFd>,
    control: Option<ControlPump<'_>>,
    delivery_fd: Option<RawFd>,
    change: Option<&dyn Fn()>,
) -> io::Result<ServeOutcome> {
    serve_inner(
        peer,
        listener,
        None,
        stop,
        spawns,
        control_fd,
        control,
        delivery_fd,
        change,
    )
}

/// [`serve_with_control`] with launcher-authorized per-process listeners.
#[allow(clippy::too_many_arguments)]
pub fn serve_with_authorized_listeners(
    peer: &mut Peer,
    listeners: AuthorizedListeners,
    stop: &AtomicBool,
    spawns: Option<SpawnSink<'_>>,
    control_fd: Option<RawFd>,
    control: Option<ControlPump<'_>>,
    delivery_fd: Option<RawFd>,
    change: Option<&dyn Fn()>,
) -> io::Result<ServeOutcome> {
    serve_inner(
        peer,
        -1,
        Some(listeners),
        stop,
        spawns,
        control_fd,
        control,
        delivery_fd,
        change,
    )
}

#[allow(clippy::too_many_arguments)]
fn serve_inner(
    peer: &mut Peer,
    listener: RawFd,
    listeners: Option<AuthorizedListeners>,
    stop: &AtomicBool,
    mut spawns: Option<SpawnSink<'_>>,
    control_fd: Option<RawFd>,
    mut control: Option<ControlPump<'_>>,
    delivery_fd: Option<RawFd>,
    change: Option<&dyn Fn()>,
) -> io::Result<ServeOutcome> {
    let dbg = std::env::var_os("ACOS_PEER_DEBUG").is_some();
    let enforcing = peer.enforce_authorized_processes();
    if !enforcing && listener < 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "serve needs a listener",
        ));
    }
    if !enforcing {
        unsafe {
            let flags = libc::fcntl(listener, libc::F_GETFL);
            if flags < 0 || libc::fcntl(listener, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    let mut outcome = ServeOutcome::default();
    let mut conns: Vec<Conn> = Vec::new();
    let mut delayed_replies: Vec<(std::time::Instant, u32, Frame)> = Vec::new();
    let mut active_listeners: Vec<ListenerEntry> = Vec::new();
    // The listener is closed by the caller (it owns the fd); a `close` here
    // would be a use-after-close for the accept loop below.
    loop {
        if stop.load(Ordering::Acquire) && conns.is_empty() {
            if let Some(registry) = &listeners {
                let (_, closed) = registry.sync();
                for fd in closed {
                    unsafe { libc::close(fd) };
                }
            }
            return Ok(outcome);
        }
        if let Some(registry) = &listeners {
            let (entries, closed) = registry.sync();
            for fd in closed {
                unsafe { libc::close(fd) };
            }
            active_listeners = entries;
            if enforcing {
                for entry in &active_listeners {
                    if let Err(reason) =
                        peer.authorize_process(entry.tag, entry.package.clone(), entry.uid)
                    {
                        eprintln!(
                            "acos-binder-peer: listener for tag {} refused: {reason}",
                            entry.tag
                        );
                    }
                }
            }
        }
        // The poll set: the optional legacy listener, wake pipes (control,
        // delivery, listener registry), the shared storage mounts, authorized
        // listeners, then one entry per connection.
        let mut wake_fds: Vec<RawFd> = [control_fd, delivery_fd].into_iter().flatten().collect();
        if let Some(registry) = &listeners {
            wake_fds.push(registry.read_fd());
        }
        let legacy_listener_index = if !enforcing && listener >= 0 {
            Some(0)
        } else {
            None
        };
        let mounts_index = 1 + wake_fds.len();
        let listener_base = mounts_index + 1;
        let conn_base = listener_base + if enforcing { active_listeners.len() } else { 0 };
        let mut fds: Vec<libc::pollfd> = Vec::with_capacity(conn_base + conns.len());
        if !enforcing && listener >= 0 {
            fds.push(libc::pollfd {
                fd: listener,
                events: libc::POLLIN,
                revents: 0,
            });
        } else {
            fds.push(libc::pollfd {
                fd: -1,
                events: 0,
                revents: 0,
            });
        }
        for fd in &wake_fds {
            fds.push(libc::pollfd {
                fd: *fd,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        fds.push(libc::pollfd {
            fd: peer.shared_mounts().map_or(-1, |mounts| mounts.poll_fd()),
            events: libc::POLLIN,
            revents: 0,
        });
        if enforcing {
            for entry in &active_listeners {
                fds.push(libc::pollfd {
                    fd: entry.fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
        }
        for c in &conns {
            fds.push(libc::pollfd {
                fd: c.fd,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let base = conn_base;
        // The idle turn is deadline-driven: a module with a timed feed (a
        // scripted location track, a sensor/camera feed) publishes the instant
        // its next `system -> app` delivery is due, and the loop sleeps exactly
        // that long — or until the guest speaks, a producer wakes it, or the
        // launcher stops the session. With nothing queued the wait is
        // **unbounded** (REL3I3): an idle session has zero wakeups, instead of
        // the fixed poll tick that used to be its only drain.
        let earliest_delayed = delayed_replies.iter().map(|(due, _, _)| *due).min();
        let next_deadline = match (peer.next_timed_deadline(), earliest_delayed) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let timeout = match next_deadline {
            None => -1,
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                let ms = remaining.as_micros().saturating_add(999) / 1000;
                i32::try_from(ms).unwrap_or(i32::MAX)
            }
        };
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            for c in &conns {
                unsafe { libc::close(c.fd) };
            }
            return Err(e);
        }
        if !delayed_replies.is_empty() {
            let now = std::time::Instant::now();
            let mut ready = Vec::new();
            let mut keep = Vec::new();
            for item in delayed_replies.drain(..) {
                if item.0 <= now {
                    ready.push((item.1, item.2));
                } else {
                    keep.push(item);
                }
            }
            delayed_replies = keep;
            if !ready.is_empty() {
                let mut dummy_index = 0usize;
                deliver_outs(
                    peer,
                    &mut conns,
                    &mut fds,
                    base,
                    &mut dummy_index,
                    ready,
                    &mut outcome,
                    dbg,
                );
            }
        }
        if fds[mounts_index].revents & libc::POLLIN != 0 {
            if let Some(mounts) = peer.shared_mounts() {
                mounts.pump();
            }
        }
        // A wake is the launcher (stop, or a live-control request) or a
        // producer that queued a `system -> app` delivery no transaction will
        // carry (the in-process IME's insets, REL3I3). The queue is the state,
        // the byte is only the edge: drain it, then serve the queue.
        let woke = wake_fds.iter().any(|fd| {
            fds.iter()
                .find(|p| p.fd == *fd)
                .is_some_and(|p| p.revents & libc::POLLIN != 0)
        });
        if woke {
            for fd in &wake_fds {
                let mut byte = 0u8;
                loop {
                    let r = unsafe {
                        libc::read(*fd, (&mut byte as *mut u8).cast::<libc::c_void>(), 1)
                    };
                    if r <= 0 {
                        break;
                    }
                }
            }
            if stop.load(Ordering::Acquire) {
                for c in &conns {
                    unsafe { libc::close(c.fd) };
                }
                return Ok(outcome);
            }
            // A live-control request (ADR-0029 item 4) is served before any
            // guest frame of this turn: the request mutates the service table,
            // and a transaction must never run against a table that is
            // mid-attach.
            if let (Some(fd), Some(pump)) = (control_fd, control.as_mut()) {
                let ready = fds
                    .iter()
                    .find(|p| p.fd == fd)
                    .is_some_and(|p| p.revents & libc::POLLIN != 0);
                if ready {
                    let frames = pump(peer);
                    write_tagged(peer, &conns, frames, &mut outcome, dbg);
                }
            }
            let flushed = peer.flush_deliveries();
            write_tagged(peer, &conns, flushed, &mut outcome, dbg);
            let ticked = peer.tick();
            write_tagged(peer, &conns, ticked, &mut outcome, dbg);
            drain_spawns(peer, spawns.as_mut(), &mut outcome);
            if let Some(notify) = change {
                notify();
            }
            continue;
        }
        if n == 0 {
            // The deadline expired: hand out whatever the modules produced
            // while the guest was quiet.
            let flushed = peer.flush_deliveries();
            write_tagged(peer, &conns, flushed, &mut outcome, dbg);
            let ticked = peer.tick();
            write_tagged(peer, &conns, ticked, &mut outcome, dbg);
            drain_spawns(peer, spawns.as_mut(), &mut outcome);
            if let Some(notify) = change {
                notify();
            }
            continue;
        }

        // New connections first, so a frame the guest already sent is not read
        // before its handshake.
        let listeners_to_poll: Vec<(RawFd, Option<ListenerEntry>)> = if enforcing {
            active_listeners
                .iter()
                .enumerate()
                .filter(|(i, _)| {
                    fds[listener_base + *i].revents & libc::POLLIN != 0
                })
                .map(|(_, entry)| (entry.fd, Some(entry.clone())))
                .collect()
        } else if let Some(idx) = legacy_listener_index {
            if fds[idx].revents & libc::POLLIN != 0 {
                vec![(listener, None)]
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        for (listen_fd, entry) in listeners_to_poll {
            loop {
                if conns.len() >= MAX_PROCESSES {
                    // Refuse rather than block the session's other processes.
                    outcome.refused += 1;
                    eprintln!(
                        "acos-binder-peer: PROCESS_TABLE_FULL: refusing a connection \
                         ({MAX_PROCESSES} processes already served)"
                    );
                    break;
                }
                match accept(listen_fd) {
                    Ok(fd) => {
                        unsafe {
                            let tv = libc::timeval {
                                tv_sec: 1,
                                tv_usec: 0,
                            };
                            libc::setsockopt(
                                fd,
                                libc::SOL_SOCKET,
                                libc::SO_RCVTIMEO,
                                &tv as *const _ as *const libc::c_void,
                                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
                            );
                            let send_tv = libc::timeval {
                                tv_sec: 5,
                                tv_usec: 0,
                            };
                            libc::setsockopt(
                                fd,
                                libc::SOL_SOCKET,
                                libc::SO_SNDTIMEO,
                                &send_tv as *const _ as *const libc::c_void,
                                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
                            );
                        }
                        // BINDERPID: the kernel's answer for who this is. It is
                        // read once, at accept, because that is the only moment
                        // a `SO_PEERCRED` is guaranteed to describe the guest
                        // (the credential is fixed for the socket's lifetime, but
                        // a failed accept is not a silence).
                        let cred = match peer_cred(fd) {
                            Ok(cred) => cred,
                            Err(e) => {
                                eprintln!(
                                    "acos-binder-peer: SO_PEERCRED on the accepted driver \
                                     connection failed ({e}); callers on it report pid 0"
                                );
                                crate::protocol::PeerCred::default()
                            }
                        };
                        if dbg {
                            eprintln!(
                                "peer-trace: driver connected (fd {fd}, pid {}, uid {})",
                                cred.pid, cred.uid
                            );
                        }
                        conns.push(Conn {
                            fd,
                            tag: None,
                            name: String::new(),
                            pid: cred.pid,
                            listener_tag: entry.as_ref().map(|e| e.tag),
                            listener_package: entry.as_ref().map(|e| e.package.clone()),
                            listener_uid: entry.as_ref().map(|e| e.uid),
                            expected_pid: entry.as_ref().and_then(|e| e.expected_pid),
                            listener_generation: entry.as_ref().map(|e| e.generation).unwrap_or(0),
                        });
                        outcome.peak_connections = outcome.peak_connections.max(conns.len());
                        // Re-poll before touching the new connection: this poll
                        // set does not describe it yet. A second pending
                        // connection is accepted on the next iteration.
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => {
                        // A dead listener with live connections must not tear
                        // the session down; the connections keep it alive.
                        if conns.is_empty() {
                            return Err(e);
                        }
                        eprintln!("acos-binder-peer: accept: {e}");
                        break;
                    }
                }
            }
        }

        let mut index = 0;
        while index < conns.len() && index + base < fds.len() {
            let ready = fds[index + base].revents;
            index += 1;
            if ready & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 {
                continue;
            }
            // A connection accepted on a listener that has since been replaced
            // or unregistered is stale and must not be allowed to register.
            if enforcing {
                if let Some(conn) = conns.get(index - 1) {
                    if let Some(tag) = conn.listener_tag {
                        let generation = conn.listener_generation;
                        if !active_listeners
                            .iter()
                            .any(|entry| entry.tag == tag && entry.generation == generation)
                        {
                            drop_conn(
                                peer,
                                &mut conns,
                                &mut fds,
                                base,
                                index - 1,
                                &mut index,
                                &mut outcome,
                            );
                            continue;
                        }
                    }
                }
            }
            let fd = conns[index - 1].fd;
            let frame = match read_frame(fd) {
                Ok(f) => f,
                Err(e)
                    if e.kind() == io::ErrorKind::UnexpectedEof
                        || e.kind() == io::ErrorKind::ConnectionReset =>
                {
                    drop_conn(
                        peer,
                        &mut conns,
                        &mut fds,
                        base,
                        index - 1,
                        &mut index,
                        &mut outcome,
                    );
                    continue;
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(e) => {
                    eprintln!("acos-binder-peer: read_frame: {e}");
                    drop_conn(
                        peer,
                        &mut conns,
                        &mut fds,
                        base,
                        index - 1,
                        &mut index,
                        &mut outcome,
                    );
                    continue;
                }
            };
            outcome.frames_in += 1;
            if dbg {
                eprintln!(
                    "peer-trace: in ty={} seq={} code={} flags={:#x} target={:#x} data={} offs={} fds={}",
                    frame.ty,
                    frame.seq,
                    frame.code,
                    frame.flags,
                    frame.target,
                    frame.data.len(),
                    frame.offs.len(),
                    frame.fds.len()
                );
            }
            let tag = match conns[index - 1].tag {
                Some(tag) => tag,
                None => match resolve_tag(peer, &mut conns[index - 1], &frame) {
                    Ok(tag) => {
                        outcome.accepted += 1;
                        tag
                    }
                    Err(reason) => {
                        outcome.refused += 1;
                        eprintln!(
                            "acos-binder-peer: {}: {reason} \u{2014} refusing the connection",
                            reason.code()
                        );
                        let refusal = refuse_frame(frame.code, &reason);
                        let _ = write_frame(conns[index - 1].fd, &refusal);
                        close_frame_fds(&refusal);
                        // protocol.rs transferred ownership of the incoming
                        // frame's SCM_RIGHTS descriptors to `frame`; close them
                        // on every refusal path (including missing-hello).
                        close_frame_fds(&frame);
                        drop_conn(
                            peer,
                            &mut conns,
                            &mut fds,
                            base,
                            index - 1,
                            &mut index,
                            &mut outcome,
                        );
                        continue;
                    }
                },
            };
            let received = Frame {
                fds: frame.fds.clone(),
                ..Frame::default()
            };
            let outs = peer.handle_tagged(tag, frame);
            close_frame_fds(&received);
            // PERF4: a guest transaction may have changed live state — a
            // `Surface` transaction is the C1 store a settle binds, and a
            // service call can move window/insets state. Signal the
            // settle/observation waiters after every handled frame so they read
            // the new state now rather than on their next poll. With no waiter
            // this is one uncontended mutex and a futex wake with no waiters,
            // inside a binder call that just parsed a parcel.
            if let Some(notify) = change {
                notify();
            }
            // MPROC4 step 3b: a resolution to a package with no process is a
            // spawn request. The launcher decides (it owns the processes and
            // their tags), so nothing is started from here.
            if let Some(sink) = spawns.as_mut() {
                for request in peer.take_spawn_requests() {
                    outcome.spawns_requested += 1;
                    eprintln!(
                        "acos-binder-peer: process {tag}: {} needs a process for {} ({})",
                        request.package, request.component, request.reason
                    );
                    sink(request);
                }
            }
            if dbg {
                eprintln!("peer-trace: process {tag}: handle -> {} frames", outs.len());
            }
            let has_config_change = outs.iter().any(|(_, f)| {
                f.ty == crate::protocol::F_TXN
                    && f.code == 54
                    && f.data
                        .windows(b"C\0o\0n\0f\0i\0g\0u\0r\0a\0t\0i\0o\0n\0C\0h\0a\0n\0g\0e\0I\0t\0e\0m\0".len())
                        .any(|w| w == b"C\0o\0n\0f\0i\0g\0u\0r\0a\0t\0i\0o\0n\0C\0h\0a\0n\0g\0e\0I\0t\0e\0m\0")
            });
            if has_config_change && outs.iter().any(|(_, f)| f.ty == crate::protocol::F_RSP) {
                let (replies, deliveries): (Vec<_>, Vec<_>) = outs
                    .into_iter()
                    .partition(|(_, f)| f.ty == crate::protocol::F_RSP);
                deliver_outs(
                    peer,
                    &mut conns,
                    &mut fds,
                    base,
                    &mut index,
                    deliveries,
                    &mut outcome,
                    dbg,
                );
                let due = std::time::Instant::now() + std::time::Duration::from_millis(20);
                for (rtag, rframe) in replies {
                    delayed_replies.push((due, rtag, rframe));
                }
            } else {
                deliver_outs(
                    peer,
                    &mut conns,
                    &mut fds,
                    base,
                    &mut index,
                    outs,
                    &mut outcome,
                    dbg,
                );
            }
            let _ = std::io::stderr().flush();
        }
    }
}

fn drain_spawns(peer: &mut Peer, spawns: Option<&mut SpawnSink<'_>>, outcome: &mut ServeOutcome) {
    let Some(sink) = spawns else {
        return;
    };
    for request in peer.take_spawn_requests() {
        outcome.spawns_requested += 1;
        eprintln!(
            "acos-binder-peer: {} needs a process for {} ({})",
            request.package, request.component, request.reason
        );
        sink(request);
    }
}

fn write_tagged(
    peer: &mut Peer,
    conns: &[Conn],
    frames: Vec<(u32, crate::protocol::Frame)>,
    outcome: &mut ServeOutcome,
    dbg: bool,
) {
    for (dest, mut frame) in frames {
        peer.stamp_sender(&mut frame);
        let Some(target_fd) = conns.iter().find(|c| c.tag == Some(dest)).map(|c| c.fd) else {
            outcome.unroutable += 1;
            eprintln!(
                "acos-binder-peer: UNSUPPORTED_ANDROID_API: idle delivery to process {dest} \
                 dropped (no such connection)"
            );
            close_frame_fds(&frame);
            continue;
        };
        if let Err(e) = write_frame(target_fd, &frame) {
            eprintln!("acos-binder-peer: write_frame FAILED for process {dest}: {e}");
            close_frame_fds(&frame);
            continue;
        }
        outcome.frames_out += 1;
        if dbg {
            eprintln!(
                "peer-trace: process {dest}: idle out ty={} seq={} code={} data={}",
                frame.ty,
                frame.seq,
                frame.code,
                frame.data.len()
            );
        }
        close_frame_fds(&frame);
    }
}

/// The tag of a connection whose first frame just arrived.
///
/// A handshake claims its tag; anything else is the primary process (the
/// pre-MPROC2 behaviour, kept so an older driver is never mis-addressed).
fn pid_descends_from(pid: i32, ancestor: i32) -> bool {
    if pid <= 0 || ancestor <= 0 {
        return false;
    }
    if pid == ancestor {
        return true;
    }
    let mut current = pid;
    for _ in 0..64 {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{current}/stat")) else {
            return false;
        };
        let Some(close) = stat.rfind(')') else {
            return false;
        };
        let mut fields = stat[close + 1..].split_whitespace();
        let _state = fields.next();
        let ppid = fields
            .next()
            .and_then(|value| value.parse::<i32>().ok())
            .unwrap_or(0);
        if ppid <= 1 || ppid == current {
            return false;
        }
        if ppid == ancestor {
            return true;
        }
        current = ppid;
    }
    false
}

fn resolve_tag(peer: &mut Peer, conn: &mut Conn, frame: &Frame) -> Result<u32, TagRefusal> {
    if peer.enforce_authorized_processes() {
        let Some(listener_tag) = conn.listener_tag else {
            return Err(TagRefusal::Unauthorized(0));
        };
        let Some(package) = conn.listener_package.clone() else {
            return Err(TagRefusal::Unauthorized(listener_tag));
        };
        let Some(uid) = conn.listener_uid else {
            return Err(TagRefusal::Unauthorized(listener_tag));
        };
        if conn.pid <= 0 {
            return Err(TagRefusal::PidMismatch {
                expected: conn.expected_pid.unwrap_or(0),
                observed: conn.pid,
            });
        }
        // Strict authorization never admits a connection before the launcher
        // or Host Zygote keeper has bound the spawned child PID. A missing or
        // non-positive expected PID is a refusal, never a skip.
        let expected = conn.expected_pid.ok_or(TagRefusal::PidMismatch {
            expected: 0,
            observed: conn.pid,
        })?;
        if expected <= 0 || !pid_descends_from(conn.pid, expected) {
            return Err(TagRefusal::PidMismatch {
                expected,
                observed: conn.pid,
            });
        }
        let Some((hello_tag, name)) = frame.hello_of() else {
            return Err(TagRefusal::HandshakeRequired);
        };
        if hello_tag != listener_tag {
            return Err(TagRefusal::ListenerMismatch {
                listener_tag,
                claimed_tag: hello_tag,
            });
        }
        if name != package {
            return Err(TagRefusal::PackageMismatch {
                tag: listener_tag,
                claimed: name,
                authorized: package,
            });
        }
        peer.authorize_process(listener_tag, package.clone(), uid)?;
        peer.register_process_with_pid(listener_tag, &name, conn.pid)?;
        peer.mark_process_served(listener_tag);
        conn.tag = Some(listener_tag);
        conn.name = name;
        return Ok(listener_tag);
    }
    let (tag, name) = match frame.hello_of() {
        Some((tag, name)) => {
            // The pid comes from the accepted socket, never from the guest: a
            // process must not be able to claim another process's pid in its
            // handshake (BINDERPID).
            peer.register_process_with_pid(tag, &name, conn.pid)?;
            (tag, name)
        }
        None => {
            // Legacy driver: no handshake at all. That is the primary process,
            // which is what every connection was before MPROC2.
            (
                TAG_PRIMARY,
                peer.process_name(TAG_PRIMARY).unwrap_or("").to_string(),
            )
        }
    };
    peer.mark_process_served(tag);
    conn.tag = Some(tag);
    conn.name = name;
    Ok(tag)
}

/// Close one connection and drop what its process owned.
fn drop_conn(
    peer: &mut Peer,
    conns: &mut Vec<Conn>,
    fds: &mut Vec<libc::pollfd>,
    base: usize,
    position: usize,
    index: &mut usize,
    outcome: &mut ServeOutcome,
) {
    close_conn(peer, conns, position, outcome);
    if base + position < fds.len() {
        fds.remove(base + position);
    }
    if position < *index {
        *index -= 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn deliver_outs(
    peer: &mut Peer,
    conns: &mut Vec<Conn>,
    fds: &mut Vec<libc::pollfd>,
    base: usize,
    index: &mut usize,
    outs: Vec<(u32, crate::protocol::Frame)>,
    outcome: &mut ServeOutcome,
    dbg: bool,
) {
    for (dest, out) in outs {
        let Some(target_fd) = conns.iter().find(|c| c.tag == Some(dest)).map(|c| c.fd) else {
            outcome.unroutable += 1;
            eprintln!(
                "acos-binder-peer: UNSUPPORTED_ANDROID_API: delivery to process {dest} \
                 dropped (no such connection)"
            );
            close_frame_fds(&out);
            continue;
        };
        let mut out = out;
        peer.stamp_sender(&mut out);
        if let Err(e) = write_frame(target_fd, &out) {
            eprintln!(
                "peer-trace: write_frame FAILED for process {dest}: {e} \
                 (ty={} seq={} code={})",
                out.ty, out.seq, out.code
            );
            close_frame_fds(&out);
            if let Some(position) = conns.iter().position(|c| c.tag == Some(dest)) {
                drop_conn(peer, conns, fds, base, position, index, outcome);
            }
            continue;
        }
        outcome.frames_out += 1;
        if out.ty == crate::protocol::F_DEATH {
            outcome.deaths += 1;
        }
        if dbg {
            eprintln!(
                "peer-trace: process {dest}: out ty={} seq={} code={} data={} offs={}",
                out.ty,
                out.seq,
                out.code,
                out.data.len(),
                out.offs.len()
            );
        }
        close_frame_fds(&out);
    }
}

fn close_conn(peer: &mut Peer, conns: &mut Vec<Conn>, index: usize, outcome: &mut ServeOutcome) {
    let conn = conns.remove(index);
    unsafe { libc::close(conn.fd) };
    outcome.closed += 1;
    if let Some(tag) = conn.tag {
        // The driver that owned this process's nodes is gone with the
        // connection, so the host must not keep a reference table for it
        // (`F_REF` releases for a dead driver are suppressed, not sent).
        let released = peer.release_process_refs(tag);
        if !released.is_empty() {
            eprintln!(
                "acos-binder-peer: process {tag} connection closed: \
                 {} host-held binder reference(s) released",
                released.len()
            );
        }
        let (binders, owners) = peer.disconnect_process(tag);
        eprintln!(
            "acos-binder-peer: process {tag} connection closed ({binders} java binders, \
             {owners} host binder records dropped)"
        );
    }
    // The process's binders that other processes hold as synthetic nodes are
    // dead now: every holder must get its `linkToDeath` callback (MPROC3 step
    // 3c). The peer queued those frames while dropping the process's state.
    flush_deaths(peer, conns, outcome);
    let flushed = peer.flush_deliveries();
    write_tagged(peer, conns, flushed, outcome, false);
    // MPROC8: the teardown also queued the `onServiceDisconnected` deliveries
    // for callers bound to the dead process's services; write them now instead
    // of waiting for the idle turn (a caller may assert the disconnect at once).
    let queued = peer.tick();
    write_tagged(peer, conns, queued, outcome, false);
}

/// Write the death notifications (and the structured refusals for transactions
/// that were waiting on a dead owner) the peer queued.
///
/// A holder that is no longer connected is not an error: it can never receive a
/// callback again, and its own close already released its nodes.
fn flush_deaths(peer: &mut Peer, conns: &mut Vec<Conn>, outcome: &mut ServeOutcome) {
    for (dest, frame) in peer.take_death_frames() {
        let Some(target_fd) = conns.iter().find(|c| c.tag == Some(dest)).map(|c| c.fd) else {
            outcome.unroutable += 1;
            close_frame_fds(&frame);
            continue;
        };
        if let Err(e) = write_frame(target_fd, &frame) {
            eprintln!(
                "acos-binder-peer: write_frame FAILED for process {dest} (ty={}): {e}",
                frame.ty
            );
            close_frame_fds(&frame);
            continue;
        }
        outcome.frames_out += 1;
        if frame.ty == crate::protocol::F_DEATH {
            outcome.deaths += 1;
            eprintln!(
                "acos-binder-peer: process {dest}: binder died (node {:#x}) \u{2014} \
                 F_DEATH written",
                frame.target
            );
        }
        close_frame_fds(&frame);
    }
}

/// Write a refusal reply on a connection and close it.
///
/// A refused handshake must not be silent: the driver gets a status-bearing
/// reply (which it can surface) and the socket is closed, so nothing it sends
/// afterwards can be attributed to a process that was never admitted.
pub fn refuse_frame(tag: u32, reason: &TagRefusal) -> Frame {
    let mut f = Frame::plain(
        F_RSP,
        0,
        0,
        crate::protocol::TF_STATUS_CODE,
        0,
        reason.to_string().into_bytes(),
    );
    f.code = tag;
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{read_frame, Frame, F_TXN};

    fn pair() -> (RawFd, RawFd) {
        let mut fds = [0 as RawFd; 2];
        let rc = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        };
        assert_eq!(rc, 0);
        (fds[0], fds[1])
    }

    fn frame(seq: u32) -> Frame {
        Frame::plain(F_TXN, seq, 1, 0, 0, vec![seq as u8; 16])
    }

    #[test]
    fn a_write_failure_to_one_destination_still_delivers_the_others_and_keeps_the_poll_set_aligned()
    {
        let mut peer = Peer::new();
        let (host0, guest0) = pair();
        let (host1, guest1) = pair();
        let (host2, guest2) = pair();
        let mut conns = vec![
            Conn {
                fd: host0,
                tag: Some(0),
                name: String::new(),
                pid: 0,
                listener_tag: None,
                listener_package: None,
                listener_uid: None,
                expected_pid: None,
                listener_generation: 0,
            },
            Conn {
                fd: host1,
                tag: Some(1),
                name: String::new(),
                pid: 0,
                listener_tag: None,
                listener_package: None,
                listener_uid: None,
                expected_pid: None,
                listener_generation: 0,
            },
            Conn {
                fd: host2,
                tag: Some(2),
                name: String::new(),
                pid: 0,
                listener_tag: None,
                listener_package: None,
                listener_uid: None,
                expected_pid: None,
                listener_generation: 0,
            },
        ];
        let base = 1;
        let mut fds: Vec<libc::pollfd> = std::iter::once(libc::pollfd {
            fd: -1,
            events: 0,
            revents: 0,
        })
        .chain(conns.iter().map(|c| libc::pollfd {
            fd: c.fd,
            events: libc::POLLIN,
            revents: 0,
        }))
        .collect();
        unsafe { libc::close(guest1) };
        let mut outcome = ServeOutcome::default();
        let mut index = 3;
        let outs = vec![
            (2, frame(1)),
            (1, frame(2)),
            (0, frame(3)),
            (1, frame(4)),
            (2, frame(5)),
        ];
        let started = std::time::Instant::now();
        deliver_outs(
            &mut peer,
            &mut conns,
            &mut fds,
            base,
            &mut index,
            outs,
            &mut outcome,
            false,
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(1));

        assert_eq!(
            conns.iter().map(|c| c.tag).collect::<Vec<_>>(),
            vec![Some(0), Some(2)]
        );
        assert_eq!(fds.len(), base + conns.len());
        for (position, conn) in conns.iter().enumerate() {
            assert_eq!(
                fds[base + position].fd,
                conn.fd,
                "poll entry {position} follows its connection"
            );
        }
        assert_eq!(index, 2);
        assert_eq!(outcome.frames_out, 3);
        assert_eq!(
            outcome.unroutable, 1,
            "the later frame for the closed process is dropped"
        );
        assert_eq!(outcome.closed, 1);

        assert_eq!(read_frame(guest2).expect("first frame for 2").seq, 1);
        assert_eq!(read_frame(guest2).expect("last frame for 2").seq, 5);
        assert_eq!(read_frame(guest0).expect("frame for 0").seq, 3);
        unsafe {
            libc::close(guest0);
            libc::close(guest2);
            libc::close(host0);
            libc::close(host2);
        }
    }
}
