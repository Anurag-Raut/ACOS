//! Measured transfer proof for the `speed` caps: a real session downloads and
//! uploads through the relay while `tbf` is installed, then repeats after the
//! cap is cleared. The cap must hold within tolerance and be gone afterwards.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use raydo_netd::client::Client;

const DOWN_BYTES: usize = 384 * 1024;
const UP_BYTES: usize = 384 * 1024;
const CAP_KBPS: u32 = 800;

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn serve_connection(mut stream: TcpStream, payload: &[u8]) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(at) = find_bytes(&buf, b"\r\n\r\n") {
            break at;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let first = headers.lines().next().unwrap_or("");
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    let body_start = header_end + 4;
    let mut received = buf.len().saturating_sub(body_start);
    while received < content_length {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        received += n;
    }
    if first.starts_with("GET /blob ") {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        );
        stream.write_all(head.as_bytes())?;
        stream.write_all(payload)?;
    } else if first.starts_with("POST /upload ") {
        stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        )?;
    } else {
        stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
    }
    let _ = stream.flush();
    Ok(())
}

fn wait_file(path: &std::path::Path, timeout: Duration) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            if !text.trim().is_empty() {
                return Ok(text);
            }
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {}", path.display()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn parse_curl(text: &str) -> Result<(String, u64, f64), String> {
    let mut parts = text.split_whitespace();
    let code = parts.next().ok_or("curl: missing code")?.to_string();
    let size: u64 = parts
        .next()
        .ok_or("curl: missing size")?
        .parse()
        .map_err(|_| "curl: bad size")?;
    let time: f64 = parts
        .next()
        .ok_or("curl: missing time")?
        .parse()
        .map_err(|_| "curl: bad time")?;
    Ok((code, size, time))
}

/// The qdiscs the kernel really has on the session's relay veth (including the
/// default FIFO children `tc` hides).
fn relay_qdiscs(client: &mut Client, veth: &str) -> Result<String, String> {
    let status = client.status().map_err(|e| format!("status: {e:?}"))?;
    let pid = status.fabric_pid.ok_or("status has no fabric pid")?;
    let output = std::process::Command::new("nsenter")
        .args(["-t", &pid.to_string(), "-U", "-n", "--preserve-credentials", "--"])
        .args(["tc", "qdisc", "show", "invisible", "dev", veth])
        .output()
        .map_err(|e| format!("nsenter tc: {e}"))?;
    if !output.status.success() {
        return Err(format!("tc qdisc show {veth}: {output:?}"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn kbps(size: u64, seconds: f64) -> f64 {
    if seconds <= 0.0 {
        return f64::INFINITY;
    }
    size as f64 * 8.0 / seconds / 1000.0
}

fn run() -> Result<(), String> {
    let state = std::env::temp_dir().join(format!("raydo-netd-speed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&state);
    std::fs::create_dir_all(&state).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    std::env::set_var("RAYDO_NETD_STATE", &state);
    std::env::set_var("RAYDO_NETD_BIN", env!("CARGO_BIN_EXE_raydo-netd"));

    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    listener
        .set_nonblocking(true)
        .map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let stop = Arc::new(AtomicBool::new(false));
    let payload = vec![b'a'; DOWN_BYTES];
    let server = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nodelay(true);
                        let payload = payload.clone();
                        std::thread::spawn(move || {
                            let _ = serve_connection(stream, &payload);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        })
    };

    let upload = state.join("upload.bin");
    std::fs::write(&upload, vec![b'u'; UP_BYTES]).map_err(|e| e.to_string())?;
    let trigger = state.join("trigger");
    let done = state.join("done");
    let trigger1 = state.join("trigger1");
    let trigger2 = state.join("trigger2");
    let done1 = state.join("done1");
    let done2 = state.join("done2");
    let trigger3 = state.join("trigger3");
    let done3 = state.join("done3");
    let results = state.join("results");
    let trace = state.join("trace.log");
    std::fs::create_dir_all(&results).map_err(|e| e.to_string())?;
    let script = format!(
        "trigger={trigger}; done={done}; out={results}; port={port}; upload={upload}; \
         exec > {trace} 2>&1; set -x; \
         i=1; while [ \"$i\" -le 3 ]; do \
           while [ ! -f \"$trigger$i\" ]; do sleep 0.02; done; \
           curl -sS -o /dev/null -w '%{{http_code}} %{{size_download}} %{{time_total}}\\n' \
             \"http://127.0.0.1:$port/blob\" > \"$out/down$i.txt\"; \
           curl -sS -o /dev/null -w '%{{http_code}} %{{size_upload}} %{{time_total}}\\n' \
             -X POST --data-binary \"@$upload\" \"http://127.0.0.1:$port/upload\" \
             > \"$out/up$i.txt\"; \
           echo done > \"$done$i\"; i=$((i + 1)); \
         done",
        trigger = trigger.display(),
        done = done.display(),
        results = results.display(),
        upload = upload.display(),
        trace = trace.display(),
    );

    let mut client = Client::ensure_up().map_err(|e| format!("ensure_up: {e:?}"))?;
    let outcome = (|| -> Result<(), String> {
        client
            .spawn(
                "speed",
                vec!["/bin/sh".into(), "-c".into(), script],
                None,
                None,
            )
            .map_err(|e| format!("spawn: {e:?}"))?;
        client
            .host_port(port, true, Some("speed"))
            .map_err(|e| format!("host_port: {e:?}"))?;
        let capped = client
            .speed("speed", CAP_KBPS, CAP_KBPS)
            .map_err(|e| format!("speed cap: {e:?}"))?;
        if capped.down_kbps != CAP_KBPS || capped.up_kbps != CAP_KBPS {
            return Err(format!("status did not report the caps: {capped:?}"));
        }
        std::fs::write(&trigger1, b"1").map_err(|e| e.to_string())?;
        wait_file(&done1, Duration::from_secs(20)).map_err(|e| {
            format!(
                "{e}; trace={}",
                std::fs::read_to_string(&trace).unwrap_or_default()
            )
        })?;
        let (down_code, down_size, down_time) = parse_curl(
            &std::fs::read_to_string(results.join("down1.txt")).map_err(|e| e.to_string())?,
        )?;
        let (up_code, up_size, up_time) = parse_curl(
            &std::fs::read_to_string(results.join("up1.txt")).map_err(|e| e.to_string())?,
        )?;
        if down_code != "200" || down_size != DOWN_BYTES as u64 {
            return Err(format!("capped download: code={down_code} size={down_size}"));
        }
        if up_code != "200" || up_size != UP_BYTES as u64 {
            return Err(format!("capped upload: code={up_code} size={up_size}"));
        }
        let capped_down_kbps = kbps(down_size, down_time);
        let capped_up_kbps = kbps(up_size, up_time);
        let cap = CAP_KBPS as f64;
        if !(cap * 0.35..=cap * 1.15).contains(&capped_down_kbps) {
            return Err(format!(
                "downlink cap {cap} kbps not held: measured {capped_down_kbps:.1} kbps in {down_time:.3}s"
            ));
        }
        if !(cap * 0.35..=cap * 1.15).contains(&capped_up_kbps) {
            return Err(format!(
                "uplink cap {cap} kbps not held: measured {capped_up_kbps:.1} kbps in {up_time:.3}s"
            ));
        }
        let cleared = client
            .speed("speed", 0, 0)
            .map_err(|e| format!("speed clear: {e:?}"))?;
        if cleared.down_kbps != 0 || cleared.up_kbps != 0 {
            return Err(format!("status still has caps after clear: {cleared:?}"));
        }
        std::fs::write(&trigger2, b"2").map_err(|e| e.to_string())?;
        wait_file(&done2, Duration::from_secs(20)).map_err(|e| {
            format!(
                "{e}; trace={}",
                std::fs::read_to_string(&trace).unwrap_or_default()
            )
        })?;
        let (down_code, down_size, down_time) = parse_curl(
            &std::fs::read_to_string(results.join("down2.txt")).map_err(|e| e.to_string())?,
        )?;
        let (up_code, up_size, up_time) = parse_curl(
            &std::fs::read_to_string(results.join("up2.txt")).map_err(|e| e.to_string())?,
        )?;
        if down_code != "200" || down_size != DOWN_BYTES as u64 {
            return Err(format!("cleared download: code={down_code} size={down_size}"));
        }
        if up_code != "200" || up_size != UP_BYTES as u64 {
            return Err(format!("cleared upload: code={up_code} size={up_size}"));
        }
        let clear_down_kbps = kbps(down_size, down_time);
        let clear_up_kbps = kbps(up_size, up_time);
        if clear_down_kbps < cap * 3.0 {
            return Err(format!(
                "downlink cap was not removed: measured {clear_down_kbps:.1} kbps in {down_time:.3}s"
            ));
        }
        if clear_up_kbps < cap * 3.0 {
            return Err(format!(
                "uplink cap was not removed: measured {clear_up_kbps:.1} kbps in {up_time:.3}s"
            ));
        }
        let _ = client
            .speed("speed", CAP_KBPS, 0)
            .map_err(|e| format!("speed down only: {e:?}"))?;
        let both = client
            .delay("speed", 300, 0, 5)
            .map_err(|e| format!("delay with speed: {e:?}"))?;
        if both.delay_ms != 300 || both.down_kbps != CAP_KBPS {
            return Err(format!("delay and speed did not compose: {both:?}"));
        }
        let veth = both.veth.clone();
        let qdiscs = relay_qdiscs(&mut client, &veth)?;
        if !(qdiscs.contains("qdisc tbf 1: root") && qdiscs.contains("qdisc netem 10: parent 1:1")) {
            return Err(format!("cap and delay are not both installed: {qdiscs}"));
        }
        let delay_cleared = client
            .delay("speed", 0, 0, 0)
            .map_err(|e| format!("delay clear with speed: {e:?}"))?;
        if delay_cleared.delay_ms != 0 || delay_cleared.down_kbps != CAP_KBPS {
            return Err(format!("clearing delay lost the speed cap: {delay_cleared:?}"));
        }
        // `delay_ms: 0` must be true in the kernel, not only in the status row,
        // and the remaining cap must still pass traffic (a `tbf` that only lost
        // its child drops everything).
        let qdiscs = relay_qdiscs(&mut client, &veth)?;
        if qdiscs.contains("netem") || !qdiscs.contains("qdisc tbf 1: root") {
            return Err(format!("clearing delay left the wrong qdiscs: {qdiscs}"));
        }
        std::fs::write(&trigger3, b"3").map_err(|e| e.to_string())?;
        wait_file(&done3, Duration::from_secs(20)).map_err(|e| {
            format!(
                "{e}; qdiscs={qdiscs}; trace={}",
                std::fs::read_to_string(&trace).unwrap_or_default()
            )
        })?;
        let (down_code, down_size, down_time) = parse_curl(
            &std::fs::read_to_string(results.join("down3.txt")).map_err(|e| e.to_string())?,
        )?;
        let kept_down_kbps = kbps(down_size, down_time);
        if down_code != "200"
            || down_size != DOWN_BYTES as u64
            || !(cap * 0.35..=cap * 1.15).contains(&kept_down_kbps)
        {
            return Err(format!(
                "cap after the delay was cleared: code={down_code} size={down_size} measured {kept_down_kbps:.1} kbps"
            ));
        }
        let final_row = client
            .speed("speed", 0, 0)
            .map_err(|e| format!("final speed clear: {e:?}"))?;
        if final_row.down_kbps != 0 || final_row.up_kbps != 0 {
            return Err(format!("final clear left caps: {final_row:?}"));
        }
        Ok(())
    })();
    let _ = client.detach("speed");
    let _ = client.shutdown();
    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
    let _ = std::fs::remove_dir_all(&state);
    outcome
}

#[test]
fn speed_caps_downlink_and_uplink_then_clears() {
    if let Err(message) = run() {
        panic!("{message}");
    }
}
