//! The loopback forwarder of a host-port opt-in.
//!
//! One `raydo-netd forward` process runs **inside a session's netns** and binds
//! `127.0.0.1:<port>` there. An app in the session that connects to `localhost`
//! (Metro's `ws://localhost:8081`, anything an `adb reverse` would serve) reaches
//! it, and it dials the relay's host-loopback map address — the only path from a
//! session netns to the host's own `127.0.0.1` (`plan::host_loopback_map`).
//!
//! It exists only for the ports a session opted in to ([`crate::plan::hostport_allow_rule`]
//! opens the matching relay rule), it is a child of the supervisor, and the
//! supervisor kills it when the session detaches. No opt-in, no listener: a
//! connection to `127.0.0.1:<port>` is then refused, exactly as on a phone that
//! has no `adb reverse` for it.

use std::io::copy;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

/// Serve `listen` until killed: accept, dial `target`, copy both ways.
pub fn serve(listen: &str, target: &str) -> std::io::Result<()> {
    serve_ready(listen, target, None)
}

/// Write the ready file atomically after a listener is bound.
fn mark_ready(path: &Path) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, format!("{}\n", std::process::id()))?;
    std::fs::rename(&tmp, path)
}

/// Serve `listen` until killed, writing `ready` atomically right after
/// `TcpListener::bind` succeeds so the supervisor knows `127.0.0.1:<port>` is
/// listening before returning from `host_port`.
pub fn serve_ready(
    listen: &str,
    target: &str,
    ready: Option<&std::path::Path>,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(listen)?;
    if let Some(path) = ready {
        mark_ready(path)?;
    }
    eprintln!("raydo-netd: forward {listen} -> {target}");
    for conn in listener.incoming() {
        let Ok(client) = conn else { continue };
        let target = target.to_string();
        std::thread::spawn(move || {
            if let Err(e) = proxy(client, &target) {
                eprintln!("raydo-netd: forward {target}: {e}");
            }
        });
    }
    Ok(())
}

/// Serve a Host Unix socket inside a session netns: each accepted connection
/// dials `127.0.0.1:<port>` in that netns. This is the device side of
/// `adb forward tcp:N tcp:M`; the socket stays in the supervisor's private
/// state directory and the forwarder dies with the session.
pub fn serve_unix_ready(
    listen: &Path,
    target: &str,
    ready: Option<&Path>,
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
    eprintln!("raydo-netd: guest-forward {} -> {target}", listen.display());
    for conn in listener.incoming() {
        let Ok(client) = conn else { continue };
        let target = target.to_string();
        std::thread::spawn(move || {
            if let Err(e) = proxy_unix(client, &target) {
                eprintln!("raydo-netd: guest-forward {target}: {e}");
            }
        });
    }
    Ok(())
}

/// One Unix-socket connection bridged to the guest's TCP port, half-closes
/// propagated and both threads reaped.
fn proxy_unix(client: UnixStream, target: &str) -> std::io::Result<()> {
    let upstream = TcpStream::connect(target)?;
    let _ = upstream.set_nodelay(true);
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

/// One connection: two directions, half-close propagated, both threads reaped.
fn proxy(client: TcpStream, target: &str) -> std::io::Result<()> {
    let upstream = TcpStream::connect(target)?;
    // A dev server's traffic is small and latency-sensitive (a websocket
    // handshake); Nagle would add tens of milliseconds to each small frame.
    let _ = client.set_nodelay(true);
    let _ = upstream.set_nodelay(true);
    let mut from_client = client.try_clone()?;
    let mut to_client = client;
    let mut from_upstream = upstream.try_clone()?;
    let mut to_upstream = upstream;
    let up = std::thread::spawn(move || {
        let n = copy(&mut from_client, &mut to_upstream);
        // EOF from the client must reach the server (an HTTP request ends with
        // a half-close in some clients).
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
    use std::io::{Read, Write};

    /// The forwarder really moves bytes both ways and closes the connection when
    /// the upstream does (a control-plane proof, no netns needed).
    #[test]
    fn forwards_both_directions_and_propagates_eof() {
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_addr = target.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = target.accept().unwrap();
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"ping");
            s.write_all(b"pong").unwrap();
            drop(s);
        });
        // A free port for the forwarder: bind, read the port, drop.
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let listen = probe.local_addr().unwrap();
        drop(probe);
        let ready = std::env::temp_dir().join(format!(
            "raydo-netd-forward-ready-{}.ready",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&ready);
        let l = listen.to_string();
        let t = target_addr.to_string();
        let r = ready.clone();
        std::thread::spawn(move || serve_ready(&l, &t, Some(&r)).unwrap());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ready.is_file() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(ready.is_file(), "ready file was not created after bind");
        let _ = std::fs::remove_file(&ready);
        let mut c = TcpStream::connect(listen).expect("forwarder accepts as soon as ready exists");
        c.write_all(b"ping").unwrap();
        let mut buf = [0u8; 4];
        c.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"pong");
        // The upstream dropped the connection: the client sees EOF, not a hang.
        let mut rest = Vec::new();
        c.read_to_end(&mut rest).unwrap();
        server.join().unwrap();
    }
}
