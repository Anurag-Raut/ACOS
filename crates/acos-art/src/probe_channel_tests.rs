//! ZPROD3b: the demand-probe channel of a zygote child.
//!
//! The exec path's `PROBE` wake goes to the guest's own stdin. A zygote child
//! cannot use that fd: the keeper is spawned with `Stdio::null()`
//! (`zygote_prod::PersistentZygote::start`), so the forked app's fd 0 is
//! `/dev/null` while the session launcher's stub owns the pipe. On real ART
//! that produced a post-tap capture that never settled
//! (`capture: strict settle timed out (probe-floor)`, the newest event-driven
//! sample staying 1.6 s old) even though the tap itself passed.
//!
//! These tests prove the replacement channel and its contract with the guest:
//!
//! * every `PROBE` written through `GuestProbeChannel::Fifo` is readable from
//!   the child's side, in order, with no loss;
//! * the FIFO is private (`0600`) and opened read-write by the host, so a
//!   reader that goes away cannot turn the next wake into `EPIPE`/EOF;
//! * the guest source opens `<sessions>/<tag>/probe.fifo` and sets it as
//!   `System.in` **before** `spawnSession`, i.e. before any namespace,
//!   seccomp or Landlock rule can deny the path, and the name matches the
//!   host's `GUEST_PROBE_FIFO`.

use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;
use std::sync::mpsc;
use std::time::Duration;

/// The guest source that is compiled into the zygote build
/// (`research/zygote-proto/z3/build.sh`); read as text so the two halves of
/// the contract cannot drift silently.
const ZYGOTE_GUEST_SRC: &str =
    include_str!("../../../research/zygote-proto/z3/java/dev/acos/art/ZygoteApp.java");

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "acos-zprod3b-{}-{}-{name}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// The host writer can be created before any reader exists, and every wake is
/// delivered to the reader the guest would open — in order, nothing dropped.
#[test]
fn every_probe_wake_reaches_the_zygote_child_side_of_the_fifo() {
    let dir = scratch_dir("deliver");
    let mut channel = Some(GuestProbeChannel::fifo(
        open_guest_probe_fifo(&dir).expect("create the session probe FIFO"),
    ));
    let path = dir.join(GUEST_PROBE_FIFO);
    assert_eq!(GUEST_PROBE_FIFO, "probe.fifo");
    let mode = std::fs::metadata(&path)
        .expect("fifo metadata")
        .permissions()
        .mode();
    assert_eq!(
        mode & 0o777,
        0o600,
        "the probe FIFO stays private: {mode:o}"
    );

    let (tx, rx) = mpsc::channel();
    let reader_path = path.clone();
    let reader = std::thread::spawn(move || {
        // This is the child's open: blocking is fine (the host holds the FIFO
        // read-write), and it must yield exactly the wake lines.
        let file = std::fs::File::open(&reader_path).expect("child-side open");
        let mut lines = Vec::new();
        for line in BufReader::new(file).lines() {
            match line {
                Ok(line) => lines.push(line),
                Err(_) => break,
            }
            if lines.len() == 3 {
                break;
            }
        }
        let _ = tx.send(lines);
    });

    // Two wakes at settle entry and one during the wait: all three must arrive.
    let state = std::sync::Arc::new(std::sync::Mutex::new(ProbeState::default()));
    request_guest_probe(&mut channel, &state);
    request_guest_probe(&mut channel, &state);
    std::thread::sleep(Duration::from_millis(20));
    request_guest_probe(&mut channel, &state);
    assert_eq!(
        state.lock().unwrap().wakes_sent,
        3,
        "every wake that reached the FIFO is counted"
    );

    let seen = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the child side received the wakes");
    assert_eq!(seen, vec!["PROBE", "PROBE", "PROBE"]);
    reader.join().expect("reader thread");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The host side is read-write: when the child's reader is gone (a reset, or a
/// child that died mid-settle) a wake is still written without error, so a
/// demand probe can never poison the launcher's command loop.
#[test]
fn a_vanished_reader_cannot_break_the_next_wake() {
    let dir = scratch_dir("reader-gone");
    let mut channel = Some(GuestProbeChannel::fifo(
        open_guest_probe_fifo(&dir).expect("create the session probe FIFO"),
    ));
    let path = dir.join(GUEST_PROBE_FIFO);
    {
        let file = std::fs::File::open(&path).expect("reader opens");
        drop(file);
    }
    // Writes must still succeed (this process is also a reader, so no EPIPE).
    let writer = channel.as_mut().expect("expected the FIFO channel");
    assert!(writeln!(writer, "PROBE").is_ok());
    assert!(writer.flush().is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The guest half of the contract, checked on the source that is compiled into
/// the zygote build: the FIFO is opened and installed as stdin in the child's
/// pre-sandbox window (before `spawnSession`), so it needs no new Landlock
/// grant, and the name is the one the host creates.
#[test]
fn the_forked_child_installs_the_probe_fifo_as_stdin_before_its_sandbox() {
    assert!(
        ZYGOTE_GUEST_SRC.contains("\"/\" + tag + \"/probe.fifo\""),
        "the guest opens the session's probe.fifo"
    );
    assert!(
        ZYGOTE_GUEST_SRC.contains("System.setIn(in)"),
        "the guest makes the FIFO its stdin, which the launch guest's PROBE reader uses"
    );
    let fork_body = ZYGOTE_GUEST_SRC
        .split("private static int z4ForkOne")
        .nth(1)
        .expect("z4ForkOne exists");
    let probe_at = fork_body
        .find("z4ProbeStdin(sessions, tag);")
        .expect("the persistent fork path installs the probe channel");
    let sandbox_at = fork_body
        .find("spawnSession(tag)")
        .expect("the persistent fork path installs its sandbox");
    assert!(
        probe_at < sandbox_at,
        "the probe FIFO is opened before the mount/seccomp chain"
    );
    // The non-persistent Z4 cohort takes the same channel.
    let cohort = ZYGOTE_GUEST_SRC
        .split("private static void z4Main")
        .nth(1)
        .expect("z4Main exists");
    assert!(
        cohort.contains("z4ProbeStdin(sessions, k);"),
        "the Z4 cohort path installs the probe channel too"
    );
}

/// A Host Zygote keeper initialises `LaunchMain` before it forks, so the
/// protocol duplicates must be made in `main` (which runs in the child, on the
/// session's own fd 1 / fd 2) and before any app code can `dup2` over them.
#[test]
fn the_launch_guest_duplicates_its_protocol_streams_after_the_fork_and_before_app_code() {
    let src = include_str!("../guest/java/dev/acos/art/LaunchMain.java");
    assert!(src.contains("static java.io.PrintStream sOrigOut = System.out;"));
    assert!(src.contains("static java.io.PrintStream sOrigErr = System.err;"));
    assert_eq!(src.matches(" = dupProtocolStream(").count(), 2);
    let main_body = src
        .split("public static void main(String[] args) {")
        .nth(1)
        .expect("LaunchMain.main exists");
    let run_at = main_body.find("run(t0);").expect("main calls run");
    for call in [
        "sOrigOut = dupProtocolStream(java.io.FileDescriptor.out, sOrigOut);",
        "sOrigErr = dupProtocolStream(java.io.FileDescriptor.err, sOrigErr);",
    ] {
        let at = main_body.find(call).expect("main duplicates the stream");
        assert!(at < run_at, "`{call}` runs before app code");
    }
}

/// CW-6: a finish over a dead predecessor schedules no resume, waits for nothing
/// and never moves `sCurrentToken` to the dead token; a finish over a live one
/// keeps the ROT8 order Pause -> Resume(previous) -> Stop -> Destroy. The
/// behaviour is driven by `scenarios/finish-cleared-previous.yaml` and
/// `scenarios/multi-activity-finish.yaml`; this pins the source order.
#[test]
fn finish_sequence_skips_only_a_dead_previous_activity() {
    let src = include_str!("../guest/java/dev/acos/art/LaunchMain.java");
    let body = src
        .split("static void runFinishSequence(")
        .nth(1)
        .and_then(|rest| rest.split("static Object obtainItem(").next())
        .expect("runFinishSequence exists");
    let (dead, live) = body
        .split_once("if (!live[0]) {")
        .and_then(|(_, rest)| rest.split_once("sPendingResumeTokens.add(previous);"))
        .expect("the dead path comes before the live one");

    for forbidden in ["obtainResume", "sCurrentToken = previous", "Thread.sleep"] {
        assert!(!dead.contains(forbidden), "dead path has `{forbidden}`");
        assert!(live.contains(forbidden), "live path lost `{forbidden}`");
    }
    assert!(dead.contains("if (sCurrentToken == token) sCurrentToken = null;"));

    let in_order = |text: &str, steps: &[&str]| {
        let mut from = 0;
        for step in steps {
            let at = text[from..].find(step).unwrap_or_else(|| panic!("`{step}` out of order"));
            from += at + step.len();
        }
    };
    in_order(dead, &["(pauseCls", "(stopCls", "(destroyCls"]);
    in_order(live, &["(pauseCls", "obtainResume(resumeCls)", "(stopCls", "(destroyCls"]);
    assert!(live.contains("order=Pause(finished)->Resume(previous)->Stop->Destroy"));
}

fn identity_sample(seq: u64, session: &str, tag: u32, generation: u64) -> ProbeSample {
    ProbeSample {
        seq,
        tree: serde_json::json!({"nodes": []}),
        at_ms: 1,
        generation: 0,
        session: Some(session.to_string()),
        process_tag: Some(tag),
        process_generation: Some(generation),
        draw_ms: 0,
        draw_seq: 0,
        settled: false,
        pending: Vec::new(),
        infinite_animators: Vec::new(),
        active_view_animations: Vec::new(),
        changing_regions: Vec::new(),
        window_gone: false,
        animations_on: None,
        window_cmd: None,
        time_cmd: None,
        rotation: Some(0),
        rotation_cmd: Some(RotationCmdCounters {
            done: 1,
            failed: 0,
            error: String::new(),
        }),
    }
}

fn pipe_echo_channel() -> (
    GuestProbeChannel,
    std::process::Child,
    std::process::ChildStdout,
) {
    let mut child = std::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn cat");
    let stdin = child.stdin.take().expect("cat stdin");
    let stdout = child.stdout.take().expect("cat stdout");
    (GuestProbeChannel::pipe(stdin), child, stdout)
}

/// U2: a ROTATE line reaches only the selected secondary's owned pipe; the
/// primary control channel receives nothing.
#[test]
fn rotate_control_delivers_only_to_the_selected_secondary_channel() {
    let (primary, mut primary_child, primary_out) = pipe_echo_channel();
    let (mut secondary, mut secondary_child, secondary_out) = pipe_echo_channel();
    let (primary_tx, primary_rx) = mpsc::channel();
    let primary_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = BufReader::new(primary_out).read_to_string(&mut text);
        let _ = primary_tx.send(text);
    });
    let (secondary_tx, secondary_rx) = mpsc::channel();
    let secondary_reader = std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(secondary_out).read_line(&mut line);
        let _ = secondary_tx.send((result.is_ok(), line));
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    deliver_rotate_control(Some(&mut secondary), 1, deadline)
        .expect("secondary rotate delivered");
    drop(primary);

    drop(secondary);
    let (ok, line) = secondary_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("secondary reader returned");
    assert!(ok, "secondary read succeeded");
    assert_eq!(line, "ROTATE 1\n", "the secondary received the rotate line");
    let primary_text = primary_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("primary reader returned");
    assert!(primary_text.is_empty(), "primary received nothing: {primary_text:?}");
    let _ = primary_child.kill();
    let _ = primary_child.wait();
    let _ = secondary_child.kill();
    let _ = secondary_child.wait();
    let _ = primary_reader.join();
    let _ = secondary_reader.join();
}

/// U2: a primary sample cannot satisfy a secondary rotate even when sequence
/// numbers collide, and the drain rejects a line whose process tag disagrees
/// with the process that printed it.
#[test]
fn primary_and_secondary_tag_collision_cannot_mix_rotate_identity() {
    let identity = RotateIdentity {
        session: "session-u2".to_string(),
        tag: 1,
        generation: 7,
    };
    let primary = identity_sample(10, "session-u2", 0, 0);
    let secondary = identity_sample(10, "session-u2", 1, 7);
    assert!(!rotate_ack_sample(&primary, &identity, Some(0), 0));
    assert!(rotate_ack_sample(&secondary, &identity, Some(7), 0));
    assert!(!rotate_ack_sample(&secondary, &identity, Some(8), 0));

    let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
    {
        let mut guard = state.lock().unwrap();
        guard.session_id = "session-u2".to_string();
        guard.process_instances.insert(1, 7);
    }
    let wrong_tag = "ACOSPROBE {\"seq\":1,\"tree\":{\"nodes\":[]},\"session\":\"session-u2\",\
                     \"process_tag\":0,\"generation\":0}\n";
    drain_tee_lines(
        wrong_tag.as_bytes(),
        4096,
        &PathBuf::new(),
        Arc::clone(&state),
        None,
        1,
        7,
    );
    let guard = state.lock().unwrap();
    assert!(guard.by_process.get(&1).is_none(), "wrong process tag dropped");
    assert_eq!(guard.identity_rejects, 1);
}

/// U2: stale acknowledgements (old seq or old instance) never satisfy the
/// wait; a fresh sample from the intended session/tag/generation does.
#[test]
fn stale_rotate_acknowledgement_is_rejected() {
    let identity = RotateIdentity {
        session: "session-u2".to_string(),
        tag: 1,
        generation: 7,
    };
    let stale = identity_sample(10, "session-u2", 1, 7);
    assert!(!rotate_ack_sample(&stale, &identity, Some(7), 10));
    let old_instance = identity_sample(11, "session-u2", 1, 6);
    assert!(!rotate_ack_sample(&old_instance, &identity, Some(7), 10));
    let wrong_session = identity_sample(11, "other-session", 1, 7);
    assert!(!rotate_ack_sample(&wrong_session, &identity, Some(7), 10));
    let fresh = identity_sample(11, "session-u2", 1, 7);
    assert!(rotate_ack_sample(&fresh, &identity, Some(7), 10));

    let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
    {
        let mut guard = state.lock().unwrap();
        guard.session_id = "session-u2".to_string();
        guard.process_instances.insert(1, 7);
        guard.by_process.insert(1, stale);
    }
    let expectation = RotateExpectation {
        identity: identity.clone(),
        rotation: 0,
        after_seq: 10,
        after_done: 0,
        after_failed: 0,
    };
    let result = wait_for_rotate_sample(
        &state,
        &expectation,
        Instant::now() + Duration::from_millis(60),
        || None,
    );
    assert!(matches!(result, RotateWait::Timeout), "stale sample timed out");

    let drain = "ACOSPROBE {\"seq\":11,\"tree\":{\"nodes\":[]},\"session\":\"session-u2\",\
                 \"process_tag\":1,\"generation\":7,\"rotation\":0,\
                 \"rotation_cmd\":{\"done\":1,\"failed\":0,\"error\":\"\"}}\n";
    drain_tee_lines(
        drain.as_bytes(),
        4096,
        &PathBuf::new(),
        Arc::clone(&state),
        None,
        1,
        7,
    );
    let result = wait_for_rotate_sample(
        &state,
        &expectation,
        Instant::now() + Duration::from_millis(60),
        || None,
    );
    match result {
        RotateWait::Fresh(sample) => {
            assert_eq!(sample.seq, 11);
            assert_eq!(sample.process_generation, Some(7));
            assert_eq!(sample.session.as_deref(), Some("session-u2"));
        }
        other => panic!("expected fresh sample, got {other:?}"),
    }
}

/// U3: a fresh identity sample only acknowledges the requested rotation when
/// the guest's rotation matches, its done counter advanced, and no new failure
/// was recorded. A stale rotation, an un-incremented done counter, or a guest
/// failure can never satisfy the ack.
#[test]
fn rotation_ack_requires_new_rotation_done_counter_and_no_guest_failure() {
    let identity = RotateIdentity {
        session: "session-u3".to_string(),
        tag: 0,
        generation: 0,
    };
    let expectation = RotateExpectation {
        identity,
        rotation: 1,
        after_seq: 10,
        after_done: 3,
        after_failed: 0,
    };
    let mut sample = identity_sample(11, "session-u3", 0, 0);
    // Stale rotation (same seq/done): pending, never applied.
    sample.rotation = Some(0);
    sample.rotation_cmd = Some(RotationCmdCounters {
        done: 4,
        failed: 0,
        error: String::new(),
    });
    assert_eq!(
        rotate_ack_result(&sample, &expectation, Some(0)),
        RotateAck::Pending
    );
    // Correct rotation but the command counter did not advance: pending.
    sample.rotation = Some(1);
    sample.rotation_cmd = Some(RotationCmdCounters {
        done: 3,
        failed: 0,
        error: String::new(),
    });
    assert_eq!(
        rotate_ack_result(&sample, &expectation, Some(0)),
        RotateAck::Pending
    );
    // A new guest failure is reported with its own detail.
    sample.rotation = Some(0);
    sample.rotation_cmd = Some(RotationCmdCounters {
        done: 4,
        failed: 1,
        error: "relaunch failed".to_string(),
    });
    assert_eq!(
        rotate_ack_result(&sample, &expectation, Some(0)),
        RotateAck::Failed("relaunch failed".to_string())
    );
    // Matching rotation, incremented done, no failed increment: applied.
    sample.rotation = Some(1);
    sample.rotation_cmd = Some(RotationCmdCounters {
        done: 4,
        failed: 0,
        error: String::new(),
    });
    assert_eq!(
        rotate_ack_result(&sample, &expectation, Some(0)),
        RotateAck::Applied
    );
    // A sample that is not newer than the request cannot ack it at all.
    sample.seq = 10;
    assert_eq!(
        rotate_ack_result(&sample, &expectation, Some(0)),
        RotateAck::Pending
    );
}

/// U3: a same-rotation no-op still completes the guest command and produces a
/// fresh sample at the requested rotation, so it is a valid acknowledgement.
#[test]
fn same_rotation_noop_acknowledges_with_advanced_done_counter() {
    let identity = RotateIdentity {
        session: "session-u3".to_string(),
        tag: 0,
        generation: 0,
    };
    let expectation = RotateExpectation {
        identity,
        rotation: 1,
        after_seq: 5,
        after_done: 2,
        after_failed: 0,
    };
    let mut sample = identity_sample(6, "session-u3", 0, 0);
    sample.rotation = Some(1);
    sample.rotation_cmd = Some(RotationCmdCounters {
        done: 3,
        failed: 0,
        error: String::new(),
    });
    assert_eq!(
        rotate_ack_result(&sample, &expectation, Some(0)),
        RotateAck::Applied
    );
}

/// U3: stale or wrong-size C1 frames are rejected as rotation binding; only a
/// newer generation whose newest frame matches the rotated display bounds
/// counts as the bound frame.
#[test]
fn stale_or_wrong_size_frame_is_rejected_for_rotation() {
    assert!(!rotated_frame_bound(4, Some((1080, 2400)), 4, (2400, 1080)));
    assert!(!rotated_frame_bound(5, Some((1080, 2400)), 4, (2400, 1080)));
    assert!(!rotated_frame_bound(5, None, 4, (2400, 1080)));
    assert!(!rotated_frame_bound(4, Some((2400, 1080)), 4, (2400, 1080)));
    assert!(rotated_frame_bound(5, Some((2400, 1080)), 4, (2400, 1080)));
}

/// U2: missing and closed writers are refused before the WMS action runs.
#[test]
fn missing_or_closed_rotate_writer_is_refused_before_wms_changes() {
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut applied = false;
    let missing = rotate_after_control(None, 1, deadline, || {
        applied = true;
    });
    assert_eq!(missing, Err(RotateControlError::MissingWriter));
    assert!(!applied, "WMS action did not run without a writer");

    let mut fds = [0i32; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    let read_end = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    let write_end = unsafe { std::fs::File::from_raw_fd(fds[1]) };
    drop(read_end);
    let mut channel = GuestProbeChannel::fifo(write_end);
    let mut applied = false;
    let closed = rotate_after_control(Some(&mut channel), 1, deadline, || {
        applied = true;
    });
    assert!(
        matches!(closed, Err(RotateControlError::Closed(_))),
        "expected closed writer refusal, got {closed:?}"
    );
    assert!(!applied, "WMS action did not run with a closed writer");
}

/// U2: child death before a fresh rotated sample is reported as Exited, not
/// mislabeled as a timeout or a fresh acknowledgement.
#[test]
fn rotate_wait_reports_child_death_without_a_fresh_sample() {
    let identity = RotateIdentity {
        session: "session-u2".to_string(),
        tag: 1,
        generation: 7,
    };
    let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
    state.lock().unwrap().process_instances.insert(1, 7);
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg("exit 3")
        .spawn()
        .expect("spawn exiting child");
    let expectation = RotateExpectation {
        identity: identity.clone(),
        rotation: 1,
        after_seq: 0,
        after_done: 0,
        after_failed: 0,
    };
    let result = wait_for_rotate_sample(
        &state,
        &expectation,
        Instant::now() + Duration::from_secs(2),
        || child.try_wait().ok().flatten(),
    );
    match result {
        RotateWait::Exited(status) => assert_eq!(status.code(), Some(3)),
        other => panic!("expected child exit, got {other:?}"),
    }
}

/// U2: drain keeps legacy lines without identity fields, rejects mismatched
/// session/tag/generation and an old drain instance, and records the rejects.
#[test]
fn probe_drain_rejects_mismatched_or_old_instance_identity() {
    let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
    {
        let mut guard = state.lock().unwrap();
        guard.session_id = "session-u2".to_string();
        guard.process_instances.insert(1, 7);
    }
    let lines = concat!(
        "ACOSPROBE {\"seq\":1,\"tree\":{\"nodes\":[]},\"session\":\"session-u2\",\"process_tag\":1,\"generation\":7}\n",
        "ACOSPROBE {\"seq\":2,\"tree\":{\"nodes\":[]},\"session\":\"bad-session\",\"process_tag\":1,\"generation\":7}\n",
        "ACOSPROBE {\"seq\":3,\"tree\":{\"nodes\":[]},\"session\":\"session-u2\",\"process_tag\":1,\"generation\":6}\n",
        "ACOSPROBE {\"seq\":4,\"tree\":{\"nodes\":[]}}\n"
    );
    drain_tee_lines(
        lines.as_bytes(),
        4096,
        &PathBuf::new(),
        Arc::clone(&state),
        None,
        1,
        7,
    );
    let guard = state.lock().unwrap();
    assert_eq!(guard.identity_rejects, 2);
    let sample = guard.by_process.get(&1).expect("legacy line accepted");
    assert_eq!(sample.seq, 4);
    assert!(sample.session.is_none());
    drop(guard);

    // An old drain thread (instance 6) is rejected even if its line is legacy.
    let old_thread = "ACOSPROBE {\"seq\":5,\"tree\":{\"nodes\":[]}}\n";
    drain_tee_lines(
        old_thread.as_bytes(),
        4096,
        &PathBuf::new(),
        Arc::clone(&state),
        None,
        1,
        6,
    );
    let guard = state.lock().unwrap();
    assert_eq!(guard.identity_rejects, 3);
    assert_eq!(guard.by_process.get(&1).unwrap().seq, 4);
}

#[test]
fn the_probe_reset_wake_reaches_the_guest_and_the_launch_main_clears_dirty_regions() {
    let dir = scratch_dir("reset");
    let mut channel = Some(GuestProbeChannel::fifo(
        open_guest_probe_fifo(&dir).expect("create the session probe FIFO"),
    ));
    let path = dir.join(GUEST_PROBE_FIFO);
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let file = std::fs::File::open(&path).expect("child-side open");
        let mut lines = Vec::new();
        for line in BufReader::new(file).lines().take(2) {
            lines.push(line.expect("probe line"));
        }
        let _ = tx.send(lines);
    });
    let state = std::sync::Arc::new(std::sync::Mutex::new(ProbeState::default()));
    request_guest_probe(&mut channel, &state);
    request_guest_probe_reset(&mut channel, &state);
    assert_eq!(state.lock().unwrap().wakes_sent, 2);
    let seen = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("child received the wakes");
    assert_eq!(seen, vec!["PROBE", "PROBE RESET"]);
    reader.join().expect("reader thread");
    let _ = std::fs::remove_dir_all(&dir);

    let src = include_str!("../guest/java/dev/acos/art/LaunchMain.java");
    assert!(src.contains("word.equalsIgnoreCase(\"PROBE RESET\")"));
    assert!(src.contains("sDirtyWindowReset = true;"));
    assert!(src.contains("int[] loc = occluded.tmpLoc;"));
    assert!(src.contains("if (occluded == null) occluded = new OcclusionWalk();"));
    let emit = src.split("static void emitProbe(").nth(1).expect("emitProbe");
    let reset = emit.find("sRecentDirtyRegions.clear();").expect("dirty reset");
    let walk = emit.find("final long windowCmdDone").expect("tree walk");
    assert!(reset < walk, "dirty regions are cleared at sample start");
    let anim = src
        .split("static void collectAnimatorDiagnostics(")
        .nth(1)
        .expect("collectAnimatorDiagnostics");
    let infinite = anim.find("if (infinite) addDiag(s.infiniteAnimators").expect("filtered infinite animators");
    assert!(infinite > 0);
}
