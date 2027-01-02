use super::*;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("raydo-relay-pid-{}-{label}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_private(path: &Path, text: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::write(path, text).expect("write pid file");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod pid file");
}

#[test]
fn wait_guest_pid_retries_while_the_file_is_absent() {
    let dir = TempDir::new("retry");
    let path = dir.0.join("net-guest.pid");
    let tmp = dir.0.join("net-guest.pid.tmp");
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            "umask 077; sleep 0.08; printf '4321\\n' > \"$1\"; mv \"$1\" \"$2\"; sleep 5",
            "sh",
        ])
        .arg(&tmp)
        .arg(&path)
        .spawn()
        .expect("spawn delayed publisher");
    let pid = wait_guest_pid(&mut child, &path).expect("delayed publication accepted");
    assert_eq!(pid, 4321);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn read_private_pid_file_rejects_symlinks_and_non_private_modes() {
    let dir = TempDir::new("mode");
    let target = dir.0.join("target");
    write_private(&target, "123\n", 0o600);
    let link = dir.0.join("link");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    assert!(
        matches!(read_private_pid_file(&link), PrivatePid::Invalid(_)),
        "symlink must be rejected without following it"
    );

    let public = dir.0.join("public");
    write_private(&public, "123\n", 0o644);
    assert!(
        matches!(read_private_pid_file(&public), PrivatePid::Invalid(_)),
        "group/world-readable pid file must be rejected"
    );
    write_private(&public, "123\n", 0o600);
    assert!(matches!(
        read_private_pid_file(&public),
        PrivatePid::Valid(123)
    ));
}

#[test]
fn remove_stale_guest_pid_fails_closed_on_non_not_found_errors() {
    let dir = TempDir::new("stale");
    let missing = dir.0.join("missing.pid");
    assert!(remove_stale_guest_pid(&missing).is_ok());

    let unexpected = dir.0.join("directory.pid");
    fs::create_dir_all(&unexpected).expect("directory in place of pid file");
    assert!(
        remove_stale_guest_pid(&unexpected).is_err(),
        "a directory at the pid path must not be ignored"
    );
}

#[test]
fn wait_guest_pid_rejects_a_valid_file_when_the_proxy_already_exited() {
    let dir = TempDir::new("exited");
    let path = dir.0.join("net-guest.pid");
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .expect("spawn exiting proxy");
    for _ in 0..100 {
        if child.try_wait().expect("poll child").is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    write_private(&path, "456\n", 0o600);
    let error = wait_guest_pid(&mut child, &path).expect_err("exited proxy must not be accepted");
    assert!(
        error.to_string().contains("exited before guest pid"),
        "unexpected error: {error}"
    );
}
