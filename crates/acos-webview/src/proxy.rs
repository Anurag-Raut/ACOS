//! Per-Session SOCKS5 proxy that applies the Session's network rules.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::error::{Error, Result};
use crate::netpolicy::{host_blocked, NetworkMode, NetworkPolicy};
use crate::wire::code;

const SOCKS_VER: u8 = 5;
const CMD_CONNECT: u8 = 1;
const CMD_BIND: u8 = 2;
const CMD_UDP_ASSOCIATE: u8 = 3;
const REPLY_OK: u8 = 0;
const REPLY_GENERAL_FAILURE: u8 = 1;
const REPLY_NOT_ALLOWED: u8 = 2;
const REPLY_HOST_UNREACHABLE: u8 = 4;
const REPLY_CONNECTION_REFUSED: u8 = 5;
const REPLY_COMMAND_UNSUPPORTED: u8 = 7;
const REPLY_ADDRESS_UNSUPPORTED: u8 = 8;

#[derive(Default)]
pub(crate) struct ProxyFailures {
    dns: Mutex<HashSet<String>>,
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

    fn clear(&self, host: &str) {
        self.dns
            .lock()
            .expect("proxy dns failures")
            .remove(&Self::host_key(host));
    }

    pub(crate) fn failed_dns(&self, host: &str) -> bool {
        self.dns
            .lock()
            .expect("proxy dns failures")
            .contains(&Self::host_key(host))
    }
}

pub struct ProxyServer {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    failures: Arc<ProxyFailures>,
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
        let policy = Arc::new(policy);
        let log = Arc::new(unsupported_log);
        let session = Arc::new(session_id);
        let failures = Arc::new(ProxyFailures::default());
        let thread_failures = Arc::clone(&failures);
        let thread = thread::Builder::new()
            .name("wv-proxy".into())
            .spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if thread_stop.load(Ordering::SeqCst) {
                                break;
                            }
                            let policy = Arc::clone(&policy);
                            let log = Arc::clone(&log);
                            let session = Arc::clone(&session);
                            let failures = Arc::clone(&thread_failures);
                            let _ = thread::Builder::new()
                                .name("wv-proxy-conn".into())
                                .spawn(move || {
                                    let _ = handle_client(
                                        stream,
                                        &policy,
                                        &session,
                                        log.as_deref(),
                                        &failures,
                                    );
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

fn handle_client(
    mut client: TcpStream,
    policy: &NetworkPolicy,
    session: &str,
    log: Option<&Path>,
    failures: &ProxyFailures,
) -> std::io::Result<()> {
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
        record_block(log, session, policy.mode, &host, port, "block_list");
        reply_error(&mut client, REPLY_NOT_ALLOWED)?;
        return Ok(());
    }

    match policy.mode {
        NetworkMode::Off => {
            if !policy.is_loopback_host(&host) {
                failures.clear(&host);
                record_block(log, session, policy.mode, &host, port, "off");
                reply_error(&mut client, REPLY_NOT_ALLOWED)?;
                return Ok(());
            }
            let Some(ip) = resolve_host(&host, port, true) else {
                reply_error(&mut client, REPLY_HOST_UNREACHABLE)?;
                return Ok(());
            };
            failures.clear(&host);
            let addr = SocketAddr::new(ip, port);
            let upstream = match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
                Ok(stream) => stream,
                Err(e) => {
                    let reply = if e.kind() == std::io::ErrorKind::ConnectionRefused {
                        REPLY_CONNECTION_REFUSED
                    } else {
                        REPLY_HOST_UNREACHABLE
                    };
                    reply_error(&mut client, reply)?;
                    return Ok(());
                }
            };
            upstream.set_nodelay(true).ok();
            send_ok(&mut client)?;
            relay_tcp(client, upstream)
        }
        NetworkMode::Real => {
            let Some(ip) = resolve_host(&host, port, false) else {
                failures.record_dns(&host);
                reply_error(&mut client, REPLY_HOST_UNREACHABLE)?;
                return Ok(());
            };
            failures.clear(&host);
            let Some(egress) = policy.egress.as_deref() else {
                record_block(log, session, policy.mode, &host, port, "egress_unavailable");
                reply_error(&mut client, REPLY_GENERAL_FAILURE)?;
                return Ok(());
            };
            let upstream = match egress_connect(egress, ip, port) {
                Ok(stream) => stream,
                Err(e) => {
                    eprintln!("acos-webview: egress {host}:{port}: {e}");
                    reply_error(&mut client, REPLY_GENERAL_FAILURE)?;
                    return Ok(());
                }
            };
            send_ok(&mut client)?;
            relay_unix(client, upstream)
        }
    }
}

fn resolve_host(host: &str, port: u16, loopback_only: bool) -> Option<IpAddr> {
    let name = host.trim_end_matches('.');
    if let Ok(ip) = name.parse::<IpAddr>() {
        return Some(ip);
    }
    if name.eq_ignore_ascii_case("localhost") {
        return Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    if loopback_only {
        return None;
    }
    (name, port)
        .to_socket_addrs()
        .ok()?
        .map(|addr| addr.ip())
        .find(|ip| ip.is_ipv4())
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
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    text.to_string(),
                ));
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

fn relay_tcp(mut client: TcpStream, mut upstream: TcpStream) -> std::io::Result<()> {
    let mut from_client = client.try_clone()?;
    let mut from_upstream = upstream.try_clone()?;
    let up = thread::spawn(move || {
        let _ = std::io::copy(&mut from_client, &mut upstream);
        let _ = upstream.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut from_upstream, &mut client);
    let _ = client.shutdown(Shutdown::Write);
    let _ = up.join();
    Ok(())
}

fn relay_unix(mut client: TcpStream, mut upstream: UnixStream) -> std::io::Result<()> {
    let mut from_client = client.try_clone()?;
    let mut from_upstream = upstream.try_clone()?;
    let up = thread::spawn(move || {
        let _ = std::io::copy(&mut from_client, &mut upstream);
        let _ = upstream.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut from_upstream, &mut client);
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

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "acos-wv-proxy-{}-{}-{name}",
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
            egress: None,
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

    #[test]
    fn off_allows_loopback_relay_and_refuses_webrtc_udp() {
        let dir = scratch("loopback-udp");
        let log = dir.join("unsupported.jsonl");
        let target = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let target_port = target.local_addr().unwrap().port();
        let echo = thread::spawn(move || {
            let (mut stream, _) = target.accept().unwrap();
            let mut buf = [0u8; 4];
            stream.read_exact(&mut buf).unwrap();
            stream.write_all(&buf).unwrap();
        });
        let proxy =
            ProxyServer::start(NetworkPolicy::off(), "s-loop".to_string(), Some(log.clone()))
                .unwrap();
        let (mut client, reply) = socks_request(proxy.port(), "localhost", target_port, CMD_CONNECT);
        assert_eq!(reply, REPLY_OK);
        client.write_all(b"ping").unwrap();
        let mut buf = [0u8; 4];
        client.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
        echo.join().unwrap();
        let (_udp, reply) = socks_request(proxy.port(), "192.0.2.10", 5000, CMD_UDP_ASSOCIATE);
        assert_eq!(reply, REPLY_COMMAND_UNSUPPORTED);
        let lines = records(&log);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["reason"], json!("webrtc_udp"));
        assert_eq!(lines[0]["host"], json!("192.0.2.10"));
        assert_eq!(lines[0]["port"], json!(5000));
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
            },
            "s-missing".to_string(),
            Some(log.clone()),
        )
        .unwrap();
        let (_client, reply) = socks_request(missing.port(), "192.0.2.20", 443, CMD_CONNECT);
        assert_eq!(reply, REPLY_GENERAL_FAILURE);
        let lines = records(&log);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["reason"], json!("egress_unavailable"));
        assert_eq!(lines[0]["session"], json!("s-missing"));
        assert_eq!(lines[0]["host"], json!("192.0.2.20"));
        assert_eq!(lines[0]["port"], json!(443));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
