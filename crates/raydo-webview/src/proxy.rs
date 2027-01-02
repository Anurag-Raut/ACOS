//! Per-Session SOCKS5 proxy that applies the Session's network rules.

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::netpolicy::{host_blocked, NetworkMode, NetworkPolicy};
use crate::wire::code;

const SOCKS_VER: u8 = 5;
const CMD_CONNECT: u8 = 1;
const CMD_BIND: u8 = 2;
const CMD_UDP_ASSOCIATE: u8 = 3;
const REPLY_OK: u8 = 0;
const REPLY_NOT_ALLOWED: u8 = 2;
const REPLY_HOST_UNREACHABLE: u8 = 4;
const REPLY_CONNECTION_REFUSED: u8 = 5;
const REPLY_COMMAND_UNSUPPORTED: u8 = 7;
const REPLY_ADDRESS_UNSUPPORTED: u8 = 8;
const NS_GET_USERNS: libc::c_ulong = 0xb701;

#[derive(Default)]
pub(crate) struct ProxyFailures {
    dns: Mutex<HashSet<String>>,
    refused: Mutex<HashSet<String>>,
}

impl ProxyFailures {
    fn host_key(host: &str) -> String {
        host.trim_end_matches('.').to_ascii_lowercase()
    }

    fn record_dns(&self, host: &str) {
        self.dns
            .lock()
            .expect("proxy dns failures")
            .insert(Self::host_key(host));
    }

    fn record_refused(&self, host: &str) {
        self.refused
            .lock()
            .expect("proxy refused failures")
            .insert(Self::host_key(host));
    }

    fn clear(&self, host: &str) {
        let key = Self::host_key(host);
        self.dns.lock().expect("proxy dns failures").remove(&key);
        self.refused
            .lock()
            .expect("proxy refused failures")
            .remove(&key);
    }

    pub(crate) fn failed_dns(&self, host: &str) -> bool {
        self.dns
            .lock()
            .expect("proxy dns failures")
            .contains(&Self::host_key(host))
    }

    pub(crate) fn failed_refused(&self, host: &str) -> bool {
        self.refused
            .lock()
            .expect("proxy refused failures")
            .contains(&Self::host_key(host))
    }
}

struct OffHelper {
    child: Child,
    socket: PathBuf,
    ready: PathBuf,
}

impl Drop for OffHelper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_file(&self.ready);
    }
}

struct ProxyState {
    policy: NetworkPolicy,
    session: String,
    log: Option<PathBuf>,
    failures: Arc<ProxyFailures>,
    real_egress: Mutex<Option<PathBuf>>,
    off_helper: Mutex<Option<OffHelper>>,
    helper_seq: AtomicU64,
}

pub struct ProxyServer {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    failures: Arc<ProxyFailures>,
    _state: Arc<ProxyState>,
}

impl ProxyServer {
    pub fn start(
        policy: NetworkPolicy,
        session_id: String,
        unsupported_log: Option<PathBuf>,
    ) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(|e| Error::proto(code::INTERNAL, format!("webview proxy bind: {e}")))?;
        let port = listener
            .local_addr()
            .map_err(|e| Error::proto(code::INTERNAL, format!("webview proxy addr: {e}")))?
            .port();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let failures = Arc::new(ProxyFailures::default());
        let state = Arc::new(ProxyState {
            policy,
            session: session_id,
            log: unsupported_log,
            failures: Arc::clone(&failures),
            real_egress: Mutex::new(None),
            off_helper: Mutex::new(None),
            helper_seq: AtomicU64::new(0),
        });
        let thread_state = Arc::clone(&state);
        let thread = thread::Builder::new()
            .name("wv-proxy".into())
            .spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if thread_stop.load(Ordering::SeqCst) {
                                break;
                            }
                            let state = Arc::clone(&thread_state);
                            let _ = thread::Builder::new()
                                .name("wv-proxy-conn".into())
                                .spawn(move || {
                                    let _ = handle_client(stream, &state);
                                });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| Error::proto(code::INTERNAL, format!("webview proxy thread: {e}")))?;
        Ok(Self {
            port,
            stop,
            thread: Some(thread),
            failures,
            _state: state,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn failures(&self) -> Arc<ProxyFailures> {
        Arc::clone(&self.failures)
    }
}

impl Drop for ProxyServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn record_block(
    log: Option<&Path>,
    session: &str,
    mode: NetworkMode,
    host: &str,
    port: u16,
    reason: &str,
) {
    let Some(path) = log else {
        return;
    };
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    let mode = match mode {
        NetworkMode::Off => "off",
        NetworkMode::Real => "real",
    };
    let line = json!({
        "method": "network.block",
        "call": "network.block",
        "view": -1,
        "message": format!("WebView network connection to {host}:{port} blocked: {reason}"),
        "kind": "webview_network_block",
        "host": host,
        "port": port,
        "reason": reason,
        "mode": mode,
        "session": session,
    });
    let mut bytes = line.to_string().into_bytes();
    bytes.push(b'\n');
    let _ = file.write_all(&bytes);
}

fn reply_error(client: &mut TcpStream, reply: u8) -> std::io::Result<()> {
    let response = [SOCKS_VER, reply, 0, 1, 0, 0, 0, 0, 0, 0];
    client.write_all(&response)?;
    client.flush()
}

fn handle_client(mut client: TcpStream, state: &ProxyState) -> std::io::Result<()> {
    let policy = &state.policy;
    let session = state.session.as_str();
    let log = state.log.as_deref();
    let failures = state.failures.as_ref();
    let _ = client.set_nodelay(true);
    let _ = client.set_read_timeout(Some(Duration::from_secs(30)));
    let mut greeting = [0u8; 2];
    client.read_exact(&mut greeting)?;
    if greeting[0] != SOCKS_VER {
        return Ok(());
    }
    let mut methods = vec![0u8; usize::from(greeting[1])];
    client.read_exact(&mut methods)?;
    if !methods.contains(&0) {
        client.write_all(&[SOCKS_VER, 0xff])?;
        return Ok(());
    }
    client.write_all(&[SOCKS_VER, 0])?;
    client.flush()?;

    let mut header = [0u8; 4];
    client.read_exact(&mut header)?;
    if header[0] != SOCKS_VER {
        return Ok(());
    }
    let cmd = header[1];
    let atyp = header[3];
    let host = match atyp {
        1 => {
            let mut bytes = [0u8; 4];
            client.read_exact(&mut bytes)?;
            IpAddr::V4(Ipv4Addr::from(bytes)).to_string()
        }
        3 => {
            let mut len = [0u8; 1];
            client.read_exact(&mut len)?;
            let mut bytes = vec![0u8; usize::from(len[0])];
            client.read_exact(&mut bytes)?;
            String::from_utf8(bytes)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad domain"))?
        }
        4 => {
            let mut bytes = [0u8; 16];
            client.read_exact(&mut bytes)?;
            IpAddr::V6(Ipv6Addr::from(bytes)).to_string()
        }
        _ => {
            reply_error(&mut client, REPLY_ADDRESS_UNSUPPORTED)?;
            return Ok(());
        }
    };
    let mut port_bytes = [0u8; 2];
    client.read_exact(&mut port_bytes)?;
    let port = u16::from_be_bytes(port_bytes);
    let _ = client.set_read_timeout(None);

    if cmd == CMD_UDP_ASSOCIATE {
        failures.clear(&host);
        record_block(log, session, policy.mode, &host, port, "webrtc_udp");
        reply_error(&mut client, REPLY_COMMAND_UNSUPPORTED)?;
        return Ok(());
    }
    if cmd == CMD_BIND {
        reply_error(&mut client, REPLY_COMMAND_UNSUPPORTED)?;
        return Ok(());
    }
    if cmd != CMD_CONNECT {
        reply_error(&mut client, REPLY_COMMAND_UNSUPPORTED)?;
        return Ok(());
    }
    if host_blocked(&policy.block, &host) {
        failures.clear(&host);
        failures.record_dns(&host);
        record_block(log, session, policy.mode, &host, port, "block_list");
        reply_error(&mut client, REPLY_NOT_ALLOWED)?;
        return Ok(());
    }

    match policy.mode {
        NetworkMode::Off => {
            let Some(ip) = off_target(policy, &host) else {
                failures.clear(&host);
                failures.record_dns(&host);
                record_block(log, session, policy.mode, &host, port, "off");
                reply_error(&mut client, REPLY_NOT_ALLOWED)?;
                return Ok(());
            };
            failures.clear(&host);
            if host_port_opted_in(policy, port) {
                return connect_host_loopback(&mut client, ip, port, &host, failures);
            }
            let helper = match ensure_off_helper(state) {
                Ok(path) => path,
                Err(error) => {
                    eprintln!("raydo-webview: off loopback helper for {session}: {error}");
                    failures.record_refused(&host);
                    record_block(log, session, policy.mode, &host, port, "egress_unavailable");
                    reply_error(&mut client, REPLY_CONNECTION_REFUSED)?;
                    return Ok(());
                }
            };
            connect_guest(&mut client, &helper, ip, port, &host, failures)
        }
        NetworkMode::Real => {
            let Some(ip) = real_target(state, &host) else {
                failures.record_dns(&host);
                reply_error(&mut client, REPLY_HOST_UNREACHABLE)?;
                return Ok(());
            };
            failures.clear(&host);
            let egress = match ensure_real_egress(state) {
                Ok(path) => path,
                Err(error) => {
                    eprintln!("raydo-webview: session egress for {session}: {error}");
                    failures.record_refused(&host);
                    record_block(log, session, policy.mode, &host, port, "egress_unavailable");
                    reply_error(&mut client, REPLY_CONNECTION_REFUSED)?;
                    return Ok(());
                }
            };
            connect_guest(&mut client, &egress, ip, port, &host, failures)
        }
    }
}

fn literal_ip(host: &str) -> Option<IpAddr> {
    let name = host.trim_end_matches('.');
    let name = name
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(name);
    name.parse::<IpAddr>().ok()
}

fn localhost_ip(host: &str) -> Option<IpAddr> {
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") {
        return Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    None
}

fn loopback_ip(ip: IpAddr) -> Option<IpAddr> {
    match ip {
        IpAddr::V4(v4) if v4.is_loopback() => Some(ip),
        IpAddr::V4(v4) if v4.is_unspecified() => Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        IpAddr::V6(v6) if v6.is_loopback() => Some(ip),
        IpAddr::V6(v6) if v6.is_unspecified() => Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        _ => None,
    }
}

fn off_target(policy: &NetworkPolicy, host: &str) -> Option<IpAddr> {
    if !policy.is_loopback_host(host) {
        return None;
    }
    if let Some(ip) = localhost_ip(host) {
        return Some(ip);
    }
    literal_ip(host).and_then(loopback_ip)
}

fn real_target(state: &ProxyState, host: &str) -> Option<IpAddr> {
    if let Some(ip) = localhost_ip(host) {
        return Some(ip);
    }
    if let Some(ip) = literal_ip(host) {
        return Some(loopback_ip(ip).unwrap_or(ip));
    }
    if host.trim().is_empty() || host.chars().any(|c| c.is_whitespace() || c == '\0') {
        return None;
    }
    let dns = state.policy.dns.as_deref()?;
    let ip = resolve_via_dnsproxyd(dns, host)?;
    Some(loopback_ip(ip).unwrap_or(ip))
}

fn connect_host_loopback(
    client: &mut TcpStream,
    _ip: IpAddr,
    port: u16,
    host: &str,
    failures: &ProxyFailures,
) -> std::io::Result<()> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
        Ok(upstream) => {
            upstream.set_nodelay(true).ok();
            send_ok(client)?;
            relay_tcp(client, upstream)
        }
        Err(error) => {
            let reply = if error.kind() == std::io::ErrorKind::ConnectionRefused {
                failures.record_refused(host);
                REPLY_CONNECTION_REFUSED
            } else {
                REPLY_HOST_UNREACHABLE
            };
            reply_error(client, reply)
        }
    }
}

fn connect_guest(
    client: &mut TcpStream,
    egress: &Path,
    ip: IpAddr,
    port: u16,
    host: &str,
    failures: &ProxyFailures,
) -> std::io::Result<()> {
    match egress_connect(egress, ip, port) {
        Ok(upstream) => {
            send_ok(client)?;
            relay_unix_pair(client, upstream)
        }
        Err(error) => {
            let reply = if error.kind() == std::io::ErrorKind::ConnectionRefused {
                failures.record_refused(host);
                REPLY_CONNECTION_REFUSED
            } else {
                REPLY_HOST_UNREACHABLE
            };
            reply_error(client, reply)
        }
    }
}

fn ensure_real_egress(state: &ProxyState) -> std::result::Result<PathBuf, String> {
    if let Some(path) = state.policy.egress.as_ref() {
        return Ok(path.clone());
    }
    let mut guard = state.real_egress.lock().expect("proxy real egress");
    if let Some(path) = guard.as_ref() {
        return Ok(path.clone());
    }
    let socket = state
        .policy
        .netd_socket
        .as_deref()
        .ok_or_else(|| "no netd socket in the session policy".to_string())?;
    let session = state
        .policy
        .session
        .as_deref()
        .ok_or_else(|| "no relay session name in the session policy".to_string())?;
    let reply = netd_request(
        socket,
        &json!({"op": "session-proxy", "session": session}),
        Duration::from_secs(15),
    )?;
    if reply["ok"].as_bool() != Some(true) {
        let message = reply["error"]["message"]
            .as_str()
            .unwrap_or("session-proxy failed");
        return Err(message.to_string());
    }
    let path = reply["socket"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "session-proxy reply has no socket".to_string())?;
    let path = PathBuf::from(path);
    *guard = Some(path.clone());
    Ok(path)
}

fn host_port_opted_in(policy: &NetworkPolicy, port: u16) -> bool {
    let Some(socket) = policy.netd_socket.as_deref() else {
        return false;
    };
    let Ok(reply) = netd_request(socket, &json!({"op": "status"}), Duration::from_secs(2)) else {
        return false;
    };
    if reply["ok"].as_bool() != Some(true) {
        return false;
    }
    reply["status"]["host_ports"]
        .as_array()
        .is_some_and(|ports| ports.iter().any(|value| value.as_u64() == Some(u64::from(port))))
}

fn netd_request(socket: &Path, request: &Value, timeout: Duration) -> std::result::Result<Value, String> {
    let mut stream = UnixStream::connect(socket).map_err(|error| error.to_string())?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| error.to_string())?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|error| error.to_string())?;
    let mut line = request.to_string();
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|error| error.to_string())?;
    stream.flush().map_err(|error| error.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    let read = reader.read_line(&mut reply).map_err(|error| error.to_string())?;
    if read == 0 {
        return Err("netd closed the connection".to_string());
    }
    serde_json::from_str(reply.trim()).map_err(|error| error.to_string())
}

fn resolve_via_dnsproxyd(path: &Path, host: &str) -> Option<IpAddr> {
    let mut stream = UnixStream::connect(path).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok()?;
    let request = format!("getaddrinfo {host} ^ 1024 0 1 0 0\0");
    stream.write_all(request.as_bytes()).ok()?;
    stream.flush().ok()?;
    let mut head = [0u8; 4];
    stream.read_exact(&mut head).ok()?;
    if &head != b"222\0" {
        return None;
    }
    loop {
        let mut tag = [0u8; 4];
        stream.read_exact(&mut tag).ok()?;
        let tag = i32::from_be_bytes(tag);
        if tag == 0 {
            return None;
        }
        if tag != 1 {
            return None;
        }
        let mut fields = [0u8; 20];
        stream.read_exact(&mut fields).ok()?;
        let family = i32::from_be_bytes([
            fields[4],
            fields[5],
            fields[6],
            fields[7],
        ]);
        let addrlen = i32::from_be_bytes([
            fields[16],
            fields[17],
            fields[18],
            fields[19],
        ]);
        if !(0..=64).contains(&addrlen) {
            return None;
        }
        let mut addr = vec![0u8; addrlen as usize];
        stream.read_exact(&mut addr).ok()?;
        let mut name_len = [0u8; 4];
        stream.read_exact(&mut name_len).ok()?;
        let name_len = i32::from_be_bytes(name_len);
        if !(0..=1024).contains(&name_len) {
            return None;
        }
        if name_len > 0 {
            let mut name = vec![0u8; name_len as usize];
            stream.read_exact(&mut name).ok()?;
        }
        if family == libc::AF_INET && addr.len() >= 8 {
            return Some(IpAddr::V4(Ipv4Addr::new(
                addr[4], addr[5], addr[6], addr[7],
            )));
        }
    }
}

fn socket_base(state: &ProxyState) -> PathBuf {
    if let Some(parent) = state
        .policy
        .netd_socket
        .as_deref()
        .and_then(Path::parent)
        .filter(|parent| parent.is_dir())
    {
        return parent.to_path_buf();
    }
    std::env::temp_dir()
}

fn namespace_pid(pid: u32, host_net: &Path, depth: usize) -> Option<u32> {
    let net = std::fs::read_link(format!("/proc/{pid}/ns/net")).ok()?;
    if net != host_net {
        return Some(pid);
    }
    if depth == 0 {
        return None;
    }
    let children =
        std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).ok()?;
    for token in children.split_whitespace() {
        let Ok(child) = token.parse::<u32>() else {
            continue;
        };
        if let Some(found) = namespace_pid(child, host_net, depth - 1) {
            return Some(found);
        }
    }
    None
}

type OffHelperSpawn = Box<dyn FnOnce() + Send>;

fn off_helper_spawner() -> &'static std::sync::mpsc::Sender<OffHelperSpawn> {
    static SPAWNER: std::sync::OnceLock<std::sync::mpsc::Sender<OffHelperSpawn>> =
        std::sync::OnceLock::new();
    SPAWNER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<OffHelperSpawn>();
        let _ = thread::Builder::new()
            .name("wv-proxy-spawner".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    job();
                }
            });
        tx
    })
}

fn spawn_off_helper(
    exe: PathBuf,
    user: File,
    net: File,
    socket: PathBuf,
    ready: PathBuf,
) -> std::io::Result<Child> {
    let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel::<std::io::Result<Child>>(1);
    let job: OffHelperSpawn = Box::new(move || {
        let user_fd = user.as_raw_fd();
        let net_fd = net.as_raw_fd();
        let mut command = Command::new(&exe);
        command
            .arg("egress")
            .arg("--listen")
            .arg(&socket)
            .arg("--loopback-only")
            .arg("--ready")
            .arg(&ready)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        unsafe {
            command.pre_exec(move || {
                if libc::setns(user_fd, libc::CLONE_NEWUSER) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::setns(net_fd, libc::CLONE_NEWNET) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    libc::SIGKILL as libc::c_ulong,
                    0,
                    0,
                    0,
                ) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let result = command.spawn();
        drop(user);
        drop(net);
        let _ = reply_tx.send(result);
    });
    off_helper_spawner()
        .send(job)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::Other, "off helper spawner gone"))?;
    reply_rx
        .recv()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::Other, "off helper spawner closed"))?
}

fn ensure_off_helper(state: &ProxyState) -> std::result::Result<PathBuf, String> {
    let mut guard = state.off_helper.lock().expect("proxy off helper");
    if let Some(helper) = guard.as_mut() {
        if helper.socket.exists() && matches!(helper.child.try_wait(), Ok(None)) {
            return Ok(helper.socket.clone());
        }
        let _ = std::fs::remove_file(&helper.socket);
        let _ = std::fs::remove_file(&helper.ready);
    }
    let guest_pid = state
        .policy
        .guest_pid
        .ok_or_else(|| "no guest pid in the session policy".to_string())?;
    let host_net = std::fs::read_link("/proc/self/ns/net").map_err(|error| error.to_string())?;
    let target = namespace_pid(guest_pid, &host_net, 4)
        .ok_or_else(|| format!("guest pid {guest_pid} has no network namespace"))?;
    let net = File::open(format!("/proc/{target}/ns/net")).map_err(|error| error.to_string())?;
    let owner = unsafe { libc::ioctl(net.as_raw_fd(), NS_GET_USERNS) };
    if owner < 0 {
        return Err(format!(
            "owning user namespace for pid {target}: {}",
            std::io::Error::last_os_error()
        ));
    }
    let user = unsafe { File::from_raw_fd(owner) };
    let exe = state
        .policy
        .egress_bin
        .clone()
        .ok_or_else(|| "no egress binary in the session policy".to_string())?;
    let dir = socket_base(state);
    let seq = state.helper_seq.fetch_add(1, Ordering::SeqCst);
    let socket = dir.join(format!("wv-off-{}-{seq}.sock", std::process::id()));
    let ready = dir.join(format!("wv-off-{}-{seq}.ready", std::process::id()));
    let _ = std::fs::remove_file(&socket);
    let _ = std::fs::remove_file(&ready);
    let mut child = spawn_off_helper(exe.clone(), user, net, socket.clone(), ready.clone())
        .map_err(|error| format!("cannot start {}: {error}", exe.display()))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if ready.is_file() {
            let _ = std::fs::remove_file(&ready);
            let path = socket.clone();
            *guard = Some(OffHelper {
                child,
                socket,
                ready,
            });
            return Ok(path);
        }
        if let Ok(Some(status)) = child.try_wait() {
            let _ = std::fs::remove_file(&socket);
            let _ = std::fs::remove_file(&ready);
            return Err(format!("off loopback helper exited: {status}"));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&socket);
            let _ = std::fs::remove_file(&ready);
            return Err("off loopback helper did not become ready within 5s".to_string());
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn egress_connect(path: &Path, ip: IpAddr, port: u16) -> std::io::Result<UnixStream> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    stream.write_all(format!("CONNECT {ip} {port}\n").as_bytes())?;
    stream.flush()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while line.len() < 512 && Instant::now() < deadline {
        match stream.read(&mut byte) {
            Ok(1) if byte[0] == b'\n' => {
                let text = String::from_utf8_lossy(&line);
                if text == "OK" {
                    stream.set_read_timeout(None)?;
                    stream.set_write_timeout(None)?;
                    return Ok(stream);
                }
                let kind = if text.to_ascii_lowercase().contains("refused") {
                    std::io::ErrorKind::ConnectionRefused
                } else {
                    std::io::ErrorKind::Other
                };
                return Err(std::io::Error::new(kind, text.to_string()));
            }
            Ok(1) => line.push(byte[0]),
            Ok(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "egress closed before reply",
                ));
            }
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "egress reply timeout",
    ))
}

fn send_ok(client: &mut TcpStream) -> std::io::Result<()> {
    let response = [SOCKS_VER, REPLY_OK, 0, 1, 0, 0, 0, 0, 0, 0];
    client.write_all(&response)?;
    client.flush()
}

fn relay_tcp(client: &mut TcpStream, mut upstream: TcpStream) -> std::io::Result<()> {
    let mut from_client = client.try_clone()?;
    let mut from_upstream = upstream.try_clone()?;
    let up = thread::spawn(move || {
        let _ = std::io::copy(&mut from_client, &mut upstream);
        let _ = upstream.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut from_upstream, client);
    let _ = client.shutdown(Shutdown::Write);
    let _ = up.join();
    Ok(())
}

fn relay_unix_pair(client: &mut TcpStream, upstream: UnixStream) -> std::io::Result<()> {
    let mut from_client = client.try_clone()?;
    let mut from_upstream = upstream.try_clone()?;
    let mut to_upstream = upstream;
    let up = thread::spawn(move || {
        let _ = std::io::copy(&mut from_client, &mut to_upstream);
        let _ = to_upstream.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut from_upstream, client);
    let _ = client.shutdown(Shutdown::Write);
    let _ = up.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::AtomicU16;

    static SEQ: AtomicU16 = AtomicU16::new(0);

    #[test]
    fn dns_failures_track_hosts_case_insensitively() {
        let failures = ProxyFailures::default();
        failures.record_dns("Example.COM.");
        assert!(failures.failed_dns("example.com"));
        failures.clear("example.com");
        assert!(!failures.failed_dns("EXAMPLE.COM."));
        assert!(!failures.failed_dns("other.test"));
    }

    #[test]
    fn refused_failures_track_hosts_and_clear_separately() {
        let failures = ProxyFailures::default();
        failures.record_refused("Refused.TEST.");
        assert!(failures.failed_refused("refused.test"));
        assert!(!failures.failed_dns("refused.test"));
        failures.record_dns("dns.test");
        failures.clear("refused.test");
        assert!(!failures.failed_refused("REFUSED.TEST."));
        assert!(failures.failed_dns("dns.test"));
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "raydo-wv-proxy-{}-{}-{name}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn socks_request(port: u16, host: &str, target: u16, cmd: u8) -> (TcpStream, u8) {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(&[SOCKS_VER, 1, 0]).unwrap();
        let mut greeting = [0u8; 2];
        stream.read_exact(&mut greeting).unwrap();
        assert_eq!(greeting, [SOCKS_VER, 0]);
        let mut request = vec![SOCKS_VER, cmd, 0];
        if let Ok(ip) = host.parse::<Ipv4Addr>() {
            request.push(1);
            request.extend_from_slice(&ip.octets());
        } else {
            request.push(3);
            request.push(host.len() as u8);
            request.extend_from_slice(host.as_bytes());
        }
        request.extend_from_slice(&target.to_be_bytes());
        stream.write_all(&request).unwrap();
        let mut reply = [0u8; 10];
        stream.read_exact(&mut reply).unwrap();
        assert_eq!(reply[0], SOCKS_VER);
        (stream, reply[1])
    }

    fn records(path: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn off_blocks_non_loopback_with_a_network_record() {
        let dir = scratch("off-block");
        let log = dir.join("unsupported.jsonl");
        let proxy = ProxyServer::start(
            NetworkPolicy::off(),
            "s-off".to_string(),
            Some(log.clone()),
        )
        .unwrap();
        let (_client, reply) = socks_request(proxy.port(), "192.0.2.10", 80, CMD_CONNECT);
        assert_eq!(reply, REPLY_NOT_ALLOWED);
        let lines = records(&log);
        assert_eq!(lines.len(), 1);
        let row = &lines[0];
        assert_eq!(row["kind"], json!("webview_network_block"));
        assert_eq!(row["method"], json!("network.block"));
        assert_eq!(row["call"], json!("network.block"));
        assert_eq!(row["view"], json!(-1));
        assert_eq!(row["session"], json!("s-off"));
        assert_eq!(row["mode"], json!("off"));
        assert_eq!(row["reason"], json!("off"));
        assert_eq!(row["host"], json!("192.0.2.10"));
        assert_eq!(row["port"], json!(80));
        assert!(row["message"]
            .as_str()
            .unwrap()
            .contains("192.0.2.10:80 blocked: off"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deny_list_blocks_sent_hostname_without_connecting() {
        let dir = scratch("deny-list");
        let log = dir.join("unsupported.jsonl");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let policy = NetworkPolicy {
            mode: NetworkMode::Real,
            block: vec!["localhost".to_string()],
            ..NetworkPolicy::off()
        };
        let proxy = ProxyServer::start(policy, "s-deny".to_string(), Some(log.clone())).unwrap();
        let (_client, reply) = socks_request(proxy.port(), "localhost", port, CMD_CONNECT);
        assert_eq!(reply, REPLY_NOT_ALLOWED);
        assert!(listener.accept().is_err());
        let lines = records(&log);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["reason"], json!("block_list"));
        assert_eq!(lines[0]["host"], json!("localhost"));
        assert_eq!(lines[0]["mode"], json!("real"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_state(policy: NetworkPolicy) -> ProxyState {
        ProxyState {
            policy,
            session: "s-alias".to_string(),
            log: None,
            failures: Arc::new(ProxyFailures::default()),
            real_egress: Mutex::new(None),
            off_helper: Mutex::new(None),
            helper_seq: AtomicU64::new(0),
        }
    }

    #[test]
    fn loopback_aliases_stay_in_the_guest_loopback_in_both_modes() {
        let v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let off = NetworkPolicy::off();
        for host in ["localhost", "LOCALHOST.", "app.localhost", "127.0.0.1", "0.0.0.0"] {
            assert_eq!(off_target(&off, host), Some(v4), "off {host}");
        }
        assert_eq!(
            off_target(&off, "127.1.2.3"),
            Some("127.1.2.3".parse().unwrap())
        );
        for host in ["::1", "[::1]"] {
            assert_eq!(off_target(&off, host), Some(v6), "off {host}");
        }
        assert_eq!(off_target(&off, "localtest.me"), None);
        assert_eq!(off_target(&off, "192.0.2.1"), None);

        let real = test_state(NetworkPolicy {
            mode: NetworkMode::Real,
            ..NetworkPolicy::off()
        });
        for host in ["localhost", "app.localhost", "127.0.0.1", "0.0.0.0"] {
            assert_eq!(real_target(&real, host), Some(v4), "real {host}");
        }
        for host in ["::1", "[::1]"] {
            assert_eq!(real_target(&real, host), Some(v6), "real {host}");
        }
        assert_eq!(real_target(&real, "localtest.me"), None, "no resolver in the policy");
        assert_eq!(real_target(&real, "192.0.2.1"), Some("192.0.2.1".parse().unwrap()));
    }

    #[test]
    fn off_refuses_host_loopback_without_opt_in_and_records() {
        let dir = scratch("loopback-host");
        let log = dir.join("unsupported.jsonl");
        let target = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        target.set_nonblocking(true).unwrap();
        let target_port = target.local_addr().unwrap().port();
        let proxy =
            ProxyServer::start(NetworkPolicy::off(), "s-loop".to_string(), Some(log.clone()))
                .unwrap();
        let (_client, reply) = socks_request(proxy.port(), "localhost", target_port, CMD_CONNECT);
        assert_eq!(reply, REPLY_CONNECTION_REFUSED);
        assert!(proxy.failures().failed_refused("localhost"));
        assert!(target.accept().is_err(), "Host loopback must not be reached");
        let (_udp, reply) = socks_request(proxy.port(), "192.0.2.10", 5000, CMD_UDP_ASSOCIATE);
        assert_eq!(reply, REPLY_COMMAND_UNSUPPORTED);
        let lines = records(&log);
        assert_eq!(lines.len(), 2);
        assert!(lines
            .iter()
            .any(|row| row["reason"] == json!("egress_unavailable")
                && row["host"] == json!("localhost")
                && row["port"] == json!(target_port)));
        assert!(lines
            .iter()
            .any(|row| row["reason"] == json!("webrtc_udp")
                && row["host"] == json!("192.0.2.10")
                && row["port"] == json!(5000)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn off_opt_in_routes_loopback_to_the_host() {
        let dir = scratch("opt-in");
        let log = dir.join("unsupported.jsonl");
        let target = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let target_port = target.local_addr().unwrap().port();
        let echo = thread::spawn(move || {
            let (mut stream, _) = target.accept().unwrap();
            let mut buf = [0u8; 4];
            stream.read_exact(&mut buf).unwrap();
            stream.write_all(&buf).unwrap();
        });
        let netd_socket = dir.join("netd.sock");
        let netd_listener = UnixListener::bind(&netd_socket).unwrap();
        let netd = thread::spawn(move || {
            let (mut stream, _) = netd_listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            let value: Value = serde_json::from_str(request.trim()).unwrap();
            assert_eq!(value["op"], json!("status"));
            stream
                .write_all(
                    format!(
                        "{{\"ok\":true,\"status\":{{\"host_ports\":[{target_port}]}}}}\n"
                    )
                    .as_bytes(),
                )
                .unwrap();
        });
        let policy = NetworkPolicy {
            netd_socket: Some(netd_socket),
            ..NetworkPolicy::off()
        };
        let proxy =
            ProxyServer::start(policy, "s-opt".to_string(), Some(log.clone())).unwrap();
        let (mut client, reply) =
            socks_request(proxy.port(), "localhost", target_port, CMD_CONNECT);
        assert_eq!(reply, REPLY_OK);
        client.write_all(b"ping").unwrap();
        let mut buf = [0u8; 4];
        client.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
        echo.join().unwrap();
        netd.join().unwrap();
        assert!(records(&log).is_empty(), "{:?}", records(&log));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_connects_through_egress_and_missing_egress_fails_closed() {
        let dir = scratch("real-egress");
        let log = dir.join("unsupported.jsonl");
        let target_port = 45999;
        let egress_path = dir.join("egress.sock");
        let egress_listener = UnixListener::bind(&egress_path).unwrap();
        let egress = thread::spawn(move || {
            let (mut client, _) = egress_listener.accept().unwrap();
            let mut line = Vec::new();
            let mut byte = [0u8; 1];
            while byte[0] != b'\n' {
                client.read_exact(&mut byte).unwrap();
                line.push(byte[0]);
            }
            let expected = format!("CONNECT 127.0.0.1 {target_port}\n");
            assert_eq!(String::from_utf8(line).unwrap(), expected);
            client.write_all(b"OK\n").unwrap();
            let mut buf = [0u8; 4];
            client.read_exact(&mut buf).unwrap();
            client.write_all(&buf).unwrap();
        });
        let policy = NetworkPolicy {
            mode: NetworkMode::Real,
            block: Vec::new(),
            egress: Some(egress_path),
            ..NetworkPolicy::off()
        };
        let proxy =
            ProxyServer::start(policy, "s-real".to_string(), Some(log.clone())).unwrap();
        let (mut client, reply) = socks_request(proxy.port(), "localhost", target_port, CMD_CONNECT);
        assert_eq!(reply, REPLY_OK);
        client.write_all(b"pong").unwrap();
        let mut buf = [0u8; 4];
        client.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"pong");
        egress.join().unwrap();

        let missing = ProxyServer::start(
            NetworkPolicy {
                mode: NetworkMode::Real,
                block: Vec::new(),
                egress: None,
                ..NetworkPolicy::off()
            },
            "s-missing".to_string(),
            Some(log.clone()),
        )
        .unwrap();
        let (_client, reply) = socks_request(missing.port(), "192.0.2.20", 443, CMD_CONNECT);
        assert_eq!(reply, REPLY_CONNECTION_REFUSED);
        assert!(missing.failures().failed_refused("192.0.2.20"));
        let lines = records(&log);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["reason"], json!("egress_unavailable"));
        assert_eq!(lines[0]["session"], json!("s-missing"));
        assert_eq!(lines[0]["host"], json!("192.0.2.20"));
        assert_eq!(lines[0]["port"], json!(443));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn dns_answer(addr: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"222\0");
        out.extend_from_slice(&1i32.to_be_bytes());
        out.extend_from_slice(&0i32.to_be_bytes());
        out.extend_from_slice(&(libc::AF_INET as i32).to_be_bytes());
        out.extend_from_slice(&1i32.to_be_bytes());
        out.extend_from_slice(&0i32.to_be_bytes());
        out.extend_from_slice(&16i32.to_be_bytes());
        out.extend_from_slice(&[2u8, 0, 0, 0, addr[0], addr[1], addr[2], addr[3]]);
        out.extend_from_slice(&[0u8; 8]);
        out.extend_from_slice(&0i32.to_be_bytes());
        out.extend_from_slice(&0i32.to_be_bytes());
        out
    }

    fn read_line(stream: &mut impl Read) -> String {
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            stream.read_exact(&mut byte).unwrap();
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
        }
        String::from_utf8(line).unwrap()
    }

    fn echo_egress(listener: UnixListener, expected: String, rounds: usize) -> thread::JoinHandle<()> {
        thread::spawn(move || {
            for _ in 0..rounds {
                let (mut client, _) = listener.accept().unwrap();
                assert_eq!(read_line(&mut client), expected);
                client.write_all(b"OK\n").unwrap();
                let mut buf = [0u8; 4];
                client.read_exact(&mut buf).unwrap();
                client.write_all(&buf).unwrap();
            }
        })
    }

    #[test]
    fn real_lazily_requests_session_proxy_once_and_caches() {
        let dir = scratch("lazy-netd");
        let log = dir.join("unsupported.jsonl");
        let target_port = 45990;
        let egress_path = dir.join("egress.sock");
        let egress_listener = UnixListener::bind(&egress_path).unwrap();
        let egress = echo_egress(
            egress_listener,
            format!("CONNECT 127.0.0.1 {target_port}"),
            2,
        );
        let netd_socket = dir.join("netd.sock");
        let netd_listener = UnixListener::bind(&netd_socket).unwrap();
        netd_listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(AtomicU16::new(0));
        let server_stop = Arc::clone(&stop);
        let server_requests = Arc::clone(&requests);
        let reply_path = egress_path.clone();
        let netd = thread::spawn(move || {
            while !server_stop.load(Ordering::SeqCst) {
                match netd_listener.accept() {
                    Ok((mut stream, _)) => {
                        let line = read_line(&mut stream);
                        let value: Value = serde_json::from_str(&line).unwrap();
                        assert_eq!(value["op"], json!("session-proxy"));
                        assert_eq!(value["session"], json!("sess-lazy"));
                        server_requests.fetch_add(1, Ordering::SeqCst);
                        let reply = json!({
                            "ok": true,
                            "socket": reply_path.to_string_lossy(),
                        });
                        stream.write_all(reply.to_string().as_bytes()).unwrap();
                        stream.write_all(b"\n").unwrap();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        let policy = NetworkPolicy {
            mode: NetworkMode::Real,
            netd_socket: Some(netd_socket),
            session: Some("sess-lazy".to_string()),
            ..NetworkPolicy::off()
        };
        let proxy =
            ProxyServer::start(policy, "s-lazy".to_string(), Some(log.clone())).unwrap();
        for payload in [b"ping", b"pong"] {
            let (mut client, reply) =
                socks_request(proxy.port(), "localhost", target_port, CMD_CONNECT);
            assert_eq!(reply, REPLY_OK);
            client.write_all(payload).unwrap();
            let mut buf = [0u8; 4];
            client.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, payload);
        }
        egress.join().unwrap();
        drop(proxy);
        stop.store(true, Ordering::SeqCst);
        netd.join().unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert!(records(&log).is_empty(), "{:?}", records(&log));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_resolves_names_through_session_dnsproxyd() {
        let dir = scratch("session-dns");
        let log = dir.join("unsupported.jsonl");
        let target_port = 45991;
        let dns_path = dir.join("dnsproxyd");
        let dns_listener = UnixListener::bind(&dns_path).unwrap();
        let dns = thread::spawn(move || {
            let (mut stream, _) = dns_listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            loop {
                stream.read_exact(&mut byte).unwrap();
                if byte[0] == 0 {
                    break;
                }
                request.push(byte[0]);
            }
            assert_eq!(
                String::from_utf8(request).unwrap(),
                "getaddrinfo localtest.me ^ 1024 0 1 0 0"
            );
            stream.write_all(&dns_answer([127, 0, 0, 1])).unwrap();
        });
        let egress_path = dir.join("egress.sock");
        let egress_listener = UnixListener::bind(&egress_path).unwrap();
        let egress = echo_egress(
            egress_listener,
            format!("CONNECT 127.0.0.1 {target_port}"),
            1,
        );
        let policy = NetworkPolicy {
            mode: NetworkMode::Real,
            egress: Some(egress_path),
            dns: Some(dns_path),
            ..NetworkPolicy::off()
        };
        let proxy = ProxyServer::start(policy, "s-dns".to_string(), Some(log.clone())).unwrap();
        let (mut client, reply) =
            socks_request(proxy.port(), "localtest.me", target_port, CMD_CONNECT);
        assert_eq!(reply, REPLY_OK);
        client.write_all(b"ping").unwrap();
        let mut buf = [0u8; 4];
        client.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
        dns.join().unwrap();
        egress.join().unwrap();
        assert!(records(&log).is_empty(), "{:?}", records(&log));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_dns_failure_from_session_resolver_records_and_refuses() {
        let dir = scratch("session-dns-fail");
        let log = dir.join("unsupported.jsonl");
        let dns_path = dir.join("dnsproxyd");
        let dns_listener = UnixListener::bind(&dns_path).unwrap();
        let dns = thread::spawn(move || {
            let (mut stream, _) = dns_listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            loop {
                stream.read_exact(&mut byte).unwrap();
                if byte[0] == 0 {
                    break;
                }
                request.push(byte[0]);
            }
            assert_eq!(
                String::from_utf8(request).unwrap(),
                "getaddrinfo offline.test ^ 1024 0 1 0 0"
            );
            stream.write_all(b"500\0").unwrap();
            stream.write_all(b"000\0").unwrap();
        });
        let egress_path = dir.join("egress.sock");
        let egress_listener = UnixListener::bind(&egress_path).unwrap();
        egress_listener.set_nonblocking(true).unwrap();
        let policy = NetworkPolicy {
            mode: NetworkMode::Real,
            egress: Some(egress_path),
            dns: Some(dns_path),
            ..NetworkPolicy::off()
        };
        let proxy =
            ProxyServer::start(policy, "s-dns-fail".to_string(), Some(log.clone())).unwrap();
        let (_client, reply) =
            socks_request(proxy.port(), "offline.test", 443, CMD_CONNECT);
        assert_eq!(reply, REPLY_HOST_UNREACHABLE);
        assert!(proxy.failures().failed_dns("offline.test"));
        assert!(egress_listener.accept().is_err(), "DNS failure must not dial egress");
        dns.join().unwrap();
        assert!(records(&log).is_empty(), "{:?}", records(&log));
        let _ = std::fs::remove_dir_all(&dir);
    }

}
