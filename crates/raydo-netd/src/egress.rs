//! Per-session egress helper: dials TCP from inside the session netns.

use std::io::{copy, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

fn mark_ready(path: &Path) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, format!("{}\n", std::process::id()))?;
    std::fs::rename(&tmp, path)
}

pub fn serve_ready(
    listen: &Path,
    ready: Option<&Path>,
    loopback_only: bool,
) -> std::io::Result<()> {
    let _ = std::fs::remove_file(listen);
    let listener = UnixListener::bind(listen)?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(listen, std::fs::Permissions::from_mode(0o600))?;
    }
    if let Some(path) = ready {
        mark_ready(path)?;
    }
    eprintln!("raydo-netd: egress {}", listen.display());
    for conn in listener.incoming() {
        let Ok(client) = conn else { continue };
        std::thread::spawn(move || {
            if let Err(e) = handle(client, loopback_only) {
                eprintln!("raydo-netd: egress: {e}");
            }
        });
    }
    Ok(())
}

fn handle(mut client: UnixStream, loopback_only: bool) -> std::io::Result<()> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match client.read(&mut byte)? {
            0 => return Ok(()),
            _ if byte[0] == b'\n' => break,
            _ => {
                line.push(byte[0]);
                if line.len() > 256 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "egress request too long",
                    ));
                }
            }
        }
    }
    let text = String::from_utf8_lossy(&line);
    let mut parts = text.split_whitespace();
    let cmd = parts.next().unwrap_or_default();
    let ip = parts.next().and_then(|s| s.parse::<IpAddr>().ok());
    let port = parts.next().and_then(|s| s.parse::<u16>().ok());
    if cmd != "CONNECT" || ip.is_none() || port.is_none() {
        let _ = client.write_all(b"ERR bad request\n");
        return Ok(());
    }
    let ip = ip.expect("checked");
    if loopback_only && !ip.is_loopback() {
        let _ = client.write_all(b"ERR non-loopback\n");
        return Ok(());
    }
    let addr = SocketAddr::new(ip, port.expect("checked"));
    let upstream = match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
        Ok(stream) => stream,
        Err(e) => {
            let _ = client.write_all(format!("ERR {e}\n").as_bytes());
            return Ok(());
        }
    };
    let _ = upstream.set_nodelay(true);
    client.write_all(b"OK\n")?;
    client.flush()?;
    let mut from_client = client.try_clone()?;
    let mut to_client = client;
    let mut from_upstream = upstream.try_clone()?;
    let mut to_upstream = upstream;
    let up = std::thread::spawn(move || {
        let n = copy(&mut from_client, &mut to_upstream);
        let _ = to_upstream.shutdown(Shutdown::Write);
        n
    });
    let down = copy(&mut from_upstream, &mut to_client);
    let _ = to_client.shutdown(Shutdown::Write);
    let _ = up.join();
    down.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn egress_connects_and_forwards_both_directions() {
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_addr = target.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = target.accept().unwrap();
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"ping");
            s.write_all(b"pong").unwrap();
        });
        let root = std::env::temp_dir().join(format!(
            "raydo-netd-egress-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let listen = root.join("egress.sock");
        let ready = root.join("egress.ready");
        let listen_thread = listen.clone();
        let ready_thread = ready.clone();
        std::thread::spawn(move || serve_ready(&listen_thread, Some(&ready_thread), false).unwrap());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !ready.is_file() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(ready.is_file(), "egress helper never became ready");
        let mut client = UnixStream::connect(&listen).unwrap();
        client
            .write_all(format!("CONNECT {} {}\n", target_addr.ip(), target_addr.port()).as_bytes())
            .unwrap();
        let mut reply = Vec::new();
        while !reply.ends_with(b"\n") {
            let mut byte = [0u8; 1];
            client.read_exact(&mut byte).unwrap();
            reply.push(byte[0]);
        }
        assert_eq!(reply, b"OK\n");
        client.write_all(b"ping").unwrap();
        let mut buf = [0u8; 4];
        client.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"pong");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn loopback_only_helper_refuses_non_loopback_targets() {
        let root = std::env::temp_dir().join(format!(
            "raydo-netd-egress-loopback-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let listen = root.join("egress.sock");
        let ready = root.join("egress.ready");
        let listen_thread = listen.clone();
        let ready_thread = ready.clone();
        std::thread::spawn(move || {
            serve_ready(&listen_thread, Some(&ready_thread), true).unwrap()
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !ready.is_file() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(ready.is_file(), "egress helper never became ready");
        let mut client = UnixStream::connect(&listen).unwrap();
        client.write_all(b"CONNECT 192.0.2.1 80\n").unwrap();
        let mut reply = Vec::new();
        while !reply.ends_with(b"\n") {
            let mut byte = [0u8; 1];
            client.read_exact(&mut byte).unwrap();
            reply.push(byte[0]);
        }
        assert_eq!(reply, b"ERR non-loopback\n");
        let _ = std::fs::remove_dir_all(&root);
    }
}
