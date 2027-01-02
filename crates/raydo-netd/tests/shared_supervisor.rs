//! The relay supervisor is shared, and every guest dies with it. So it must not
//! live in the cgroup of the session that started it, and a client of another
//! build must not stop it while a session is attached.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use raydo_netd::client::{self, Client};
use raydo_netd::proto::{self, ErrorCode, Reply, Request, SupervisorInfo};

static ENV: Mutex<()> = Mutex::new(());

fn state(name: &str) -> (MutexGuard<'static, ()>, PathBuf) {
    let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("raydo-netd-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("state dir");
    std::env::set_var("RAYDO_NETD_STATE", &dir);
    std::env::set_var("RAYDO_NETD_BIN", env!("CARGO_BIN_EXE_raydo-netd"));
    (guard, dir)
}

/// A supervisor of another build with one session: it records every request and
/// refuses to stop while it is in use.
fn busy_supervisor() -> std::thread::JoinHandle<Vec<String>> {
    let listener = UnixListener::bind(client::socket_path()).expect("bind");
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("client");
        let mut seen = Vec::new();
        for line in BufReader::new(stream.try_clone().expect("clone")).lines() {
            let line = line.expect("request");
            let reply = match proto::decode_request(&line).expect("known request") {
                Request::Identity => Reply {
                    identity: Some(SupervisorInfo {
                        pid: -1,
                        exe: env!("CARGO_BIN_EXE_raydo-netd").to_string(),
                        build_id: Some("another-build".to_string()),
                        version: "0.0.0".to_string(),
                        started_ms: 0,
                    }),
                    ..Reply::ok()
                },
                Request::ShutdownIdle { .. } => {
                    Reply::fail(ErrorCode::SupervisorBusy, "it serves 1 live session(s)")
                }
                _ => Reply::ok(),
            };
            seen.push(line);
            stream
                .write_all(proto::encode(&reply).as_bytes())
                .expect("reply");
        }
        seen
    })
}

#[test]
fn a_supervisor_of_another_build_with_a_session_is_never_stopped() {
    let (_guard, dir) = state("busy");
    let supervisor = busy_supervisor();
    let started = Instant::now();
    let error = Client::ensure_up().err().expect("the supervisor stays");
    assert_eq!(error.code, ErrorCode::SupervisorBusy, "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(5), "no start is tried");
    let seen = supervisor.join().expect("supervisor");
    assert!(
        !seen.iter().any(|line| line.contains("\"shutdown\"")),
        "an unconditional shutdown kills the sessions: {seen:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_supervisor_leaves_the_cgroup_of_its_starter() {
    let scope = ["--user", "--scope", "--quiet", "--collect", "--", "true"];
    let present = Command::new("systemd-run")
        .args(scope)
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    let test = "the_supervisor_leaves_the_cgroup_of_its_starter";
    if raydo_test_support::require_prereq(present, test, "systemd --user").is_none() {
        return;
    }
    let (_guard, dir) = state("scope");
    let _ = Client::ensure_up();
    let mut client = Client::connect_raw().expect("the supervisor answers");
    let pid = client.identity().expect("identity").pid;
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).expect("cgroup");
    let environ = std::fs::read(format!("/proc/{pid}/environ")).expect("environ");
    let own = client::own_cgroup().expect("own cgroup");
    client.shutdown().expect("shutdown");
    assert!(
        environ.split(|b| *b == 0).any(|e| e == b"RAYDO_HOST_DAEMON=1"),
        "a session teardown would kill the shared supervisor"
    );
    assert!(
        !cgroup.lines().any(|line| line == format!("0::{own}")),
        "the end of this process's scope {own} would kill the shared supervisor"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A rebuild or an upgrade replaces the file while the supervisor runs. Its host
/// port forwarder and its joined processes still have to start.
#[test]
fn a_replaced_binary_does_not_break_the_running_supervisor() {
    let (_guard, dir) = state("replaced");
    let binary = dir.join("raydo-netd");
    std::fs::copy(env!("CARGO_BIN_EXE_raydo-netd"), &binary).expect("copy");
    std::env::set_var("RAYDO_NETD_BIN", &binary);
    let mut client = Client::ensure_up().expect("the supervisor starts");
    std::fs::remove_file(&binary).expect("replace the binary");
    let port = client.host_port(18_081, true, None).map(|_| ());
    let attached = client.spawn("s", vec!["/bin/sleep".into(), "30".into()], None, None);
    let _ = client.shutdown();
    port.expect("host port");
    attached.expect("a session with a host port attaches");
    let _ = std::fs::remove_dir_all(dir);
}

/// A killed app process leaves its session attached until the supervisor looks
/// again. The restart uses the same name and must not be refused.
#[test]
fn a_restart_right_after_a_kill_attaches_under_the_same_name() {
    let (_guard, dir) = state("restart");
    let mut client = Client::ensure_up().expect("the supervisor starts");
    let run = |argv: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_raydo-netd"))
            .args(["run", "s", "--"])
            .args(argv)
            .stderr(Stdio::piped())
            .spawn()
            .expect("run")
    };
    let mut results = Vec::new();
    for _ in 0..3 {
        let mut first = run(&["/bin/sleep", "30"]);
        let line = BufReader::new(first.stderr.take().expect("stderr"))
            .lines()
            .map_while(Result::ok)
            .find(|line| line.contains(" attached "));
        first.kill().expect("kill");
        first.wait().expect("wait");
        let second = run(&["/bin/true"]).wait_with_output().expect("second");
        results.push((line, second));
    }
    let _ = client.shutdown();
    for (line, second) in results {
        assert!(line.is_some(), "the first run attaches");
        assert!(second.status.success(), "{second:?}");
    }
    let _ = std::fs::remove_dir_all(dir);
}
