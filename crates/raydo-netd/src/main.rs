//! `raydo-netd` CLI: the control surface the session API (CLI/MCP `serve` verbs)
//! wraps today.
//!
//! ```text
//! raydo-netd up [--pasta PATH]      start/ensure the relay, print status
//! raydo-netd status                 relay + session table (JSON)
//! raydo-netd spawn NAME -- CMD...   new session netns + veth, run CMD in it
//! raydo-netd run   NAME -- CMD...   spawn, then wait for the guest to exit
//! raydo-netd detach NAME            remove veth, rules, guest
//! raydo-netd offline NAME | online NAME
//! raydo-netd delay NAME --ms N [--jitter N] [--loss PCT] | clear NAME
//! raydo-netd speed NAME [--down KBPS] [--up KBPS]
//! raydo-netd hostport add PORT [--session NAME] | hostport del PORT
//! raydo-netd forward --listen 127.0.0.1:P --target ADDR:P   (inside a netns)
//! raydo-netd kill-pasta             fail-closed proof hook
//! raydo-netd pasta [--json]         where the pinned `pasta` is (exit 1: missing)
//! raydo-netd shutdown               stop the supervisor and the relay netns
//! raydo-netd serve | fabric --socket P   internal
//! ```

use std::process::ExitCode;
use std::time::Duration;

use raydo_netd::client::Client;
use raydo_netd::proto::{ErrorCode, ProtoError, Request};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(255)),
        Err(e) => {
            eprintln!(
                "raydo-netd: {}",
                serde_json::json!({"ok": false, "error": {"code": e.code, "message": e.message}})
            );
            ExitCode::from(1)
        }
    }
}

fn run(args: &[String]) -> Result<i32, ProtoError> {
    let Some(cmd) = args.first().map(String::as_str) else {
        usage();
        return Err(invalid("missing command"));
    };
    let rest = &args[1..];
    match cmd {
        "serve" => raydo_netd::serve().map(|()| 0).map_err(io),
        "fabric" => {
            let sock = flag_value(rest, "--socket").ok_or_else(|| invalid("--socket"))?;
            raydo_netd::supervisor::run_fabric(std::path::Path::new(&sock))
                .map(|()| 0)
                .map_err(io)
        }
        // The loopback forwarder of a host-port opt-in. Started by the
        // supervisor inside the session's netns (`unshare --net=…`), never by a
        // user: it binds the session's own `127.0.0.1`.
        "forward" => {
            let listen = flag_value(rest, "--listen").ok_or_else(|| invalid("--listen"))?;
            let target = flag_value(rest, "--target").ok_or_else(|| invalid("--target"))?;
            let ready = flag_value(rest, "--ready");
            raydo_netd::forward::serve_ready(
                &listen,
                &target,
                ready.as_deref().map(std::path::Path::new),
            )
            .map(|()| 0)
            .map_err(io)
        }
        // The device side of `adb forward tcp:N tcp:M`: a Unix socket in the
        // supervisor's state directory that dials the guest's `127.0.0.1:<port>`
        // from inside the session netns.
        "guest-forward" => {
            let listen = flag_value(rest, "--listen").ok_or_else(|| invalid("--listen"))?;
            let target = flag_value(rest, "--target").ok_or_else(|| invalid("--target"))?;
            let ready = flag_value(rest, "--ready");
            raydo_netd::forward::serve_unix_ready(
                std::path::Path::new(&listen),
                &target,
                ready.as_deref().map(std::path::Path::new),
            )
            .map(|()| 0)
            .map_err(io)
        }
        // The session egress helper: started by the supervisor inside the
        // session netns; each connection sends `CONNECT <ip> <port>`.
        "egress" => {
            let listen = flag_value(rest, "--listen").ok_or_else(|| invalid("--listen"))?;
            let ready = flag_value(rest, "--ready");
            let loopback_only = rest.iter().any(|arg| arg == "--loopback-only");
            raydo_netd::egress::serve_ready(
                std::path::Path::new(&listen),
                ready.as_deref().map(std::path::Path::new),
                loopback_only,
            )
            .map(|()| 0)
            .map_err(io)
        }
        "up" => {
            let pasta = flag_value(rest, "--pasta");
            let mut c = Client::ensure_up()?;
            let status = if let Some(p) = pasta {
                let r = c.request(&Request::Up { pasta: Some(p) })?;
                r.status.ok_or_else(|| invalid("no status"))?
            } else {
                c.status()?
            };
            println!("{}", pretty(&status)?);
            Ok(0)
        }
        "identity" => {
            let mut c = Client::connect()?;
            println!("{}", pretty(&c.identity()?)?);
            Ok(0)
        }
        "status" => {
            let mut c = Client::connect()?;
            println!("{}", pretty(&c.status()?)?);
            Ok(0)
        }
        // `run` is the launcher's stdio proxy: the guest inherits this process's
        // own stdin/stdout/stderr (passed as SCM_RIGHTS), so logcat capture and
        // the interaction protocol are byte-identical to spawning the guest
        // directly. It exits with the guest's own status.
        "run" => {
            let token_file = flag_value(rest, "--token-file");
            let pid_file = flag_value(rest, "--pid-file");
            let (name, argv) = name_and_argv(rest)?;
            // Fail closed: an attached session on a down relay reports the
            // network unavailable instead of restarting the relay.
            let mut c = Client::attach_client()?;
            let fds = stdio_fds();
            // The run's own cgroup scope rides along: the guest is charged to
            // the scope `guarded.sh` created, so `--mem` bounds the guest on the
            // relay arm exactly as it does on the direct path.
            let cgroup = raydo_netd::client::own_cgroup();
            // After a restart the proxy of the previous guest can still be ending
            // under the same name.
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let (s, ms, token) = loop {
                let owner = Some(std::process::id());
                match c.spawn_stdio_with_token(&name, argv.clone(), &fds, owner, cgroup.clone()) {
                    Err(e)
                        if e.message.ends_with("is already attached")
                            && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    result => break result?,
                }
            };
            if let Some(path) = token_file {
                if let Err(e) = write_private_atomic(std::path::Path::new(&path), token.as_bytes()) {
                    let _ = c.detach(&name);
                    return Err(e);
                }
            }
            if let Some(path) = pid_file {
                if let Err(e) = publish_guest_pid(&name, &path, s.pid) {
                    let _ = c.detach(&name);
                    return Err(e);
                }
            }
            eprintln!(
                "raydo-netd: session {name} attached idx={} addr={} gw={} pid={:?} attach_ms={ms:.1}",
                s.index, s.address, s.gateway, s.pid
            );
            // The guest's status is the only status this proxy may report. A
            // control-plane hiccup is not the guest exiting: re-connect and ask
            // again, and if the session is really gone say so instead of
            // pretending the guest died with the proxy's own failure code. (A
            // launcher reads this process's exit status as the guest's, so a
            // proxy error used to surface as `GUEST_EXITED … status 1`.)
            let code = wait_exit(&name, s.pid, &mut c);
            // The proxy owns the session's end: veth, rules, guest. Best effort:
            // the supervisor detaches a session whose owner died anyway.
            if let Err(e) = c.detach(&name) {
                eprintln!("raydo-netd: detach {name}: {}", e.message);
            }
            Ok(code)
        }
        "join" => {
            let token_path = flag_value(rest, "--token-file").ok_or_else(|| invalid("--token-file"))?;
            let pid_file = flag_value(rest, "--pid-file");
            let token = std::fs::read_to_string(&token_path)
                .map_err(|e| ProtoError {
                    code: ErrorCode::Io,
                    message: format!("cannot read token file {token_path}: {e}"),
                })?
                .trim()
                .to_string();
            if token.is_empty() {
                return Err(invalid("--token-file"));
            }
            let (target, argv) = name_and_argv(rest)?;
            let name = format!("{target}#{}", std::process::id());
            let mut c = Client::attach_client()?;
            let fds = stdio_fds();
            let cgroup = raydo_netd::client::own_cgroup();
            let (s, ms) = c.spawn_join_stdio(
                &name,
                &target,
                &token,
                argv,
                &fds,
                Some(std::process::id()),
                cgroup,
            )?;
            if let Some(path) = pid_file {
                if let Err(e) = publish_guest_pid(&name, &path, s.pid) {
                    let _ = c.detach(&name);
                    return Err(e);
                }
            }
            eprintln!(
                "raydo-netd: session {name} joined {target} idx={} addr={} gw={} pid={:?} attach_ms={ms:.1}",
                s.index, s.address, s.gateway, s.pid
            );
            let code = wait_exit(&name, s.pid, &mut c);
            if let Err(e) = c.detach(&name) {
                eprintln!("raydo-netd: detach {name}: {}", e.message);
            }
            Ok(code)
        }
        "spawn" => {
            let (name, argv) = name_and_argv(rest)?;
            let stdout = flag_value(rest, "--stdout");
            let stderr = flag_value(rest, "--stderr");
            let mut c = Client::attach_client()?;
            let (s, ms) = c.spawn_with(&name, argv, stdout, stderr, int_value(rest, "--index"))?;
            eprintln!(
                "raydo-netd: session {name} attached idx={} addr={} gw={} pid={:?} attach_ms={ms:.1}",
                s.index, s.address, s.gateway, s.pid
            );
            println!("{}", pretty(&c.status()?)?);
            Ok(0)
        }
        "detach" => {
            let name = positional(rest, 0)?;
            let mut c = Client::connect()?;
            c.detach(&name)?;
            println!("{}", pretty(&c.status()?)?);
            Ok(0)
        }
        "offline" | "online" => {
            let name = positional(rest, 0)?;
            let mut c = Client::connect()?;
            println!("{}", pretty(&c.offline(&name, cmd == "offline")?)?);
            Ok(0)
        }
        "delay" => {
            let name = positional(rest, 0)?;
            let ms = int_value(rest, "--ms").unwrap_or(0);
            let jitter = int_value(rest, "--jitter").unwrap_or(0);
            let loss = int_value(rest, "--loss").unwrap_or(0);
            let mut c = Client::connect()?;
            println!("{}", pretty(&c.delay(&name, ms, jitter, loss)?)?);
            Ok(0)
        }
        "clear" => {
            let name = positional(rest, 0)?;
            let mut c = Client::connect()?;
            println!("{}", pretty(&c.delay(&name, 0, 0, 0)?)?);
            Ok(0)
        }
        "speed" => {
            let name = positional(rest, 0)?;
            let down = int_value(rest, "--down").unwrap_or(0);
            let up = int_value(rest, "--up").unwrap_or(0);
            let mut c = Client::connect()?;
            println!("{}", pretty(&c.speed(&name, down, up)?)?);
            Ok(0)
        }
        "hostport" => {
            let on = match positional(rest, 0)?.as_str() {
                "add" => true,
                "del" => false,
                other => return Err(invalid(&format!("hostport {other}: expected add|del"))),
            };
            let port: u16 = positional(rest, 1)?.parse().map_err(|_| invalid("port"))?;
            let session = flag_value(rest, "--session");
            let mut c = Client::ensure_up()?;
            println!("{}", pretty(&c.host_port(port, on, session.as_deref())?)?);
            Ok(0)
        }
        "kill-pasta" => {
            let hold = rest.iter().any(|a| a == "--hold");
            let mut c = Client::connect()?;
            c.kill_pasta(hold)?;
            eprintln!(
                "raydo-netd: pasta killed; the relay is down until the supervisor restarts it"
            );
            Ok(0)
        }
        // Where the pinned transport is (the same rule `raydo doctor`, the
        // supervisor and `tools/release/install.sh` use). Scripts resolve a
        // scenario's `needs_env: [pasta]` with this instead of re-implementing
        // the search; the exit code is 1 when nothing was found, so `if
        // raydo-netd pasta` is a valid capability test.
        "pasta" => {
            let (found, looked) = raydo_netd_ctl::pasta::resolve();
            let json = rest.iter().any(|a| a == "--json");
            let searched = raydo_netd_ctl::pasta::searched(&looked);
            match found {
                Some(resolution) => {
                    let version = raydo_netd_ctl::pasta::version(&resolution.path);
                    if json {
                        println!(
                            "{}",
                            pretty(&serde_json::json!({
                                "ok": true,
                                "path": resolution.path,
                                "source": resolution.source.as_str(),
                                "version": version,
                                "expected": raydo_netd_ctl::pasta::TAG,
                                "pinned": raydo_netd_ctl::pasta::is_pinned(version.as_deref()),
                                "searched": searched,
                            }))?
                        );
                    } else {
                        println!(
                            "{} ({}, {})",
                            resolution.path.display(),
                            version.as_deref().unwrap_or("version unknown"),
                            resolution.source.as_str()
                        );
                    }
                    Ok(0)
                }
                None => {
                    if json {
                        println!(
                            "{}",
                            pretty(&serde_json::json!({
                                "ok": false,
                                "path": null,
                                "version": null,
                                "expected": raydo_netd_ctl::pasta::TAG,
                                "pinned": false,
                                "searched": searched,
                            }))?
                        );
                    } else {
                        println!("missing (searched: {searched})");
                    }
                    Ok(1)
                }
            }
        }
        "shutdown" => {
            let mut c = Client::connect()?;
            c.shutdown().map(|()| 0)
        }
        "joined-exec" => joined_exec(rest),
        other => {
            usage();
            Err(invalid(&format!("unknown command {other}")))
        }
    }
}

fn joined_exec(args: &[String]) -> Result<i32, ProtoError> {
    let netns_fd: i32 = flag_value(args, "--netns-fd")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| invalid("--netns-fd"))?;
    let sync_fd: i32 = flag_value(args, "--sync-fd")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| invalid("--sync-fd"))?;
    let sep = args
        .iter()
        .position(|a| a == "--")
        .ok_or_else(|| invalid("expected `-- CMD...`"))?;
    let argv = &args[sep + 1..];
    if argv.is_empty() {
        return Err(invalid("missing command"));
    }
    raydo_netd::supervisor::await_join_barrier(sync_fd).map_err(|message| ProtoError {
        code: ErrorCode::Io,
        message,
    })?;
    let rc = unsafe { libc::setns(netns_fd, libc::CLONE_NEWNET) };
    let err = std::io::Error::last_os_error();
    unsafe {
        libc::close(sync_fd);
        libc::close(netns_fd);
    }
    if rc != 0 {
        return Err(io(err));
    }
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .exec();
    Err(io(err))
}

/// Publish the supervisor's guest PID for the launcher's strict PID binding.
/// A missing or non-positive PID fails closed: no pid file is written and the
/// caller detaches the session.
fn publish_guest_pid(name: &str, path: &str, pid: Option<i32>) -> Result<(), ProtoError> {
    let Some(pid) = pid.filter(|pid| *pid > 0) else {
        return Err(ProtoError {
            code: ErrorCode::Invalid,
            message: format!("session {name} has no guest pid to publish to {path}"),
        });
    };
    write_private_atomic(std::path::Path::new(path), format!("{pid}\n").as_bytes())
}

fn write_private_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<(), ProtoError> {
    use std::io::Write as _;
    use std::os::unix::fs::DirBuilderExt as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    if let Some(parent) = path.parent() {
        match std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
        {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io(error)),
        }
        let meta = std::fs::symlink_metadata(parent).map_err(io)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(invalid(&format!(
                "pid/token parent {} is not a real directory",
                parent.display()
            )));
        }
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(io)?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(e));
    }
    drop(file);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(e));
    }
    Ok(())
}

/// This process's stdin/stdout/stderr, when they are real descriptors. The
/// launcher sets them to pipes (or a log file); passing them on is what makes
/// the guest's stdio identical to a directly spawned guest. A closed slot is
/// sent as `-1` and the supervisor's per-session log file takes its place.
fn stdio_fds() -> Vec<std::os::unix::io::RawFd> {
    use std::os::unix::io::AsRawFd;
    // `stdin`/`stdout`/`stderr` are distinct types, so the three calls stay
    // explicit; `-1` marks a closed slot (the supervisor's log file replaces it).
    let mut fds = Vec::new();
    for fd in [
        std::io::stdin().as_raw_fd(),
        std::io::stdout().as_raw_fd(),
        std::io::stderr().as_raw_fd(),
    ] {
        if unsafe { libc::fcntl(fd, libc::F_GETFD) } >= 0 {
            fds.push(fd);
        } else {
            fds.push(-1);
        }
    }
    fds
}

/// The guest's exit code, asked over a connection that is re-established when
/// the control plane hiccups. `137` (128 + `SIGKILL`) when the session is gone
/// without a recorded status: a proxy that cannot answer must not invent a
/// guest status, and it must not turn its own failure into one. A guest dies with
/// its supervisor, so a dead `guest` behind a closed socket ends the wait at once.
fn wait_exit(name: &str, guest: Option<i32>, c: &mut Client) -> i32 {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut last = String::new();
    while std::time::Instant::now() < deadline {
        match c.wait_exit(name, Duration::from_millis(20)) {
            Ok(Some(code)) => return code,
            Ok(None) => {
                eprintln!("raydo-netd: session {name} ended without a recorded status");
                return 137;
            }
            Err(e) => {
                last = e.message;
                // Reconnect: the supervisor may still be alive with this
                // session attached (a dropped connection is not a dead guest).
                std::thread::sleep(Duration::from_millis(50));
                match Client::connect_raw() {
                    Ok(fresh) => *c = fresh,
                    Err(e) => {
                        last = e.message;
                        if guest.is_some_and(|pid| unsafe { libc::kill(pid, 0) } != 0) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
    }
    eprintln!("raydo-netd: session {name}: no exit status ({last})");
    137
}

fn pretty<T: serde::Serialize>(v: &T) -> Result<String, ProtoError> {
    serde_json::to_string_pretty(v).map_err(|e| ProtoError {
        code: ErrorCode::Io,
        message: e.to_string(),
    })
}

fn io(e: std::io::Error) -> ProtoError {
    ProtoError {
        code: ErrorCode::Io,
        message: e.to_string(),
    }
}

fn invalid(msg: &str) -> ProtoError {
    ProtoError {
        code: ErrorCode::Invalid,
        message: msg.to_string(),
    }
}

fn usage() {
    eprintln!(
        "usage: raydo-netd <up|status|identity|spawn|run|join|detach|offline|online|delay|clear|speed|hostport|pasta|kill-pasta|shutdown|serve|fabric|forward|guest-forward|egress> [args]"
    );
}

fn positional(args: &[String], n: usize) -> Result<String, ProtoError> {
    args.iter()
        .filter(|a| !a.starts_with("--"))
        .nth(n)
        .cloned()
        .ok_or_else(|| invalid(&format!("missing argument {n}")))
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let proxy_args = &args[..end];
    proxy_args
        .iter()
        .position(|a| a == flag)
        .and_then(|i| proxy_args.get(i + 1))
        .cloned()
}

fn int_value(args: &[String], flag: &str) -> Option<u32> {
    flag_value(args, flag).and_then(|v| v.parse().ok())
}

/// `NAME -- CMD...`
fn name_and_argv(args: &[String]) -> Result<(String, Vec<String>), ProtoError> {
    let sep = args
        .iter()
        .position(|a| a == "--")
        .ok_or_else(|| invalid("expected `NAME -- CMD...`"))?;
    let name = args
        .first()
        .filter(|n| !n.starts_with("--"))
        .cloned()
        .ok_or_else(|| invalid("missing session name"))?;
    let argv = args[sep + 1..].to_vec();
    if argv.is_empty() {
        return Err(invalid("missing command"));
    }
    Ok((name, argv))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_value_parses_only_before_the_command_separator() {
        let args = |values: &[&str]| -> Vec<String> {
            values.iter().map(|value| (*value).to_string()).collect()
        };
        assert_eq!(
            flag_value(&args(&["name", "--pid-file", "/a", "--", "cmd", "--pid-file", "/b"]), "--pid-file"),
            Some("/a".to_string())
        );
        assert_eq!(
            flag_value(&args(&["name", "--", "cmd", "--pid-file", "/b"]), "--pid-file"),
            None
        );
        assert_eq!(
            flag_value(&args(&["name", "--pid-file", "--", "cmd"]), "--pid-file"),
            None
        );
    }

    #[test]
    fn write_private_atomic_creates_an_owner_only_parent_and_private_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = std::env::temp_dir().join(format!(
            "raydo-netd-private-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let parent = root.join("relay");
        let path = parent.join("net-guest.pid");
        write_private_atomic(&path, b"123\n").expect("write private file");
        let parent_mode = std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777;
        assert_eq!(parent_mode, 0o700);
        let file_meta = std::fs::metadata(&path).unwrap();
        assert_eq!(file_meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "123\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_private_atomic_rejects_a_symlink_parent() {
        let root = std::env::temp_dir().join(format!(
            "raydo-netd-symlink-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let real = root.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let error = write_private_atomic(&link.join("guest.pid"), b"123\n")
            .expect_err("symlink parent must be rejected");
        assert_eq!(error.code, ErrorCode::Invalid);
        let _ = std::fs::remove_dir_all(&root);
    }
}
