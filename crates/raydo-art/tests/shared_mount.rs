//! The hard limits of the shared storage mount: no path of a guest leaves the
//! volume, and a dead or slow server is a clean error that leaves nothing behind.
//!
//! The guest is `/bin/sh` with the Host's `/usr`, in the same helper and the same
//! `bwrap` storage arguments as an app process. No ART and no sysroot is needed.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use raydo_art::shared_mount;
use raydo_services::permissions::PermissionStore;
use raydo_services::shared_storage::{SharedMounts, SharedStorage};
use raydo_services::DeliveryWake;

const PACKAGE: &str = "com.example.app";
const UID: i32 = 10_192;
const VOLUME: &str = "/storage/emulated/0";

struct Session {
    root: PathBuf,
    mounts: Option<Arc<SharedMounts>>,
    pump: Arc<AtomicBool>,
}

impl Session {
    /// A Session with all-files access for its app, or `None` on a Host that
    /// allows no FUSE mount.
    fn new() -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let usable = Path::new("/dev/fuse").exists()
            && Command::new("bwrap")
                .args(["--unshare-user", "--ro-bind", "/", "/", "true"])
                .status()
                .is_ok_and(|status| status.success());
        raydo_test_support::require_prereq(usable, "shared_mount", "/dev/fuse and user namespaces")?;
        let root = raydo_test_support::short_scratch_root("RAYDO_TEST_SCRATCH", &[], "raydo-mount")
            .join(format!(
                "{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["files", "cache"] {
            std::fs::create_dir_all(root.join("view/Android/data").join(PACKAGE).join(dir)).unwrap();
        }
        std::fs::create_dir_all(root.join("run")).unwrap();
        std::fs::write(root.join("secret.txt"), "host-secret").unwrap();
        let mut permissions = PermissionStore::new();
        permissions.set_uid_grants(vec![(UID, PACKAGE.into(), Vec::new())]);
        permissions.set_storage_targets(vec![(PACKAGE.into(), 34, false)]);
        permissions.set_all_files_access(PACKAGE, true);
        let mounts = SharedMounts::new(
            SharedStorage::for_session(&root.join("data.storage")),
            Arc::new(Mutex::new(permissions)),
            Arc::new(DeliveryWake::new().unwrap()),
        )
        .unwrap();
        Some(Self {
            root,
            mounts: Some(Arc::new(mounts)),
            pump: Arc::default(),
        })
    }

    /// Let the peer loop of the Session Controller run, on a thread.
    fn run_controller(&self) {
        self.pump.store(true, Ordering::Relaxed);
        let (pump, mounts) = (Arc::clone(&self.pump), self.mounts.clone().unwrap());
        std::thread::spawn(move || {
            while pump.load(Ordering::Relaxed) {
                mounts.pump();
                std::thread::sleep(Duration::from_millis(1));
            }
        });
    }

    fn volume(&self) -> PathBuf {
        self.root.join("data.storage/@shared/volume")
    }

    fn guest(&self, script: &str) -> Child {
        let dir = self.root.join("run");
        let mounts = self.mounts.as_ref().unwrap();
        mounts
            .expect(&dir.join(shared_mount::SOCKET), PACKAGE, UID as u32)
            .unwrap();
        let mut command = Command::new("bwrap");
        command
            .args(["--unshare-user", "--unshare-pid", "--unshare-ipc", "--die-with-parent"])
            .args(["--cap-drop", "ALL", "--ro-bind", "/usr", "/usr"])
            .args(["--symlink", "usr/bin", "/bin", "--symlink", "usr/lib", "/lib"])
            .args(["--symlink", "usr/lib64", "/lib64"])
            .args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"])
            .args(shared_mount::view_args(&self.root.join("view"), PACKAGE))
            .args(["--chdir", "/", "/bin/sh", "-c", script]);
        let helper = Path::new(env!("CARGO_BIN_EXE_raydo-art"));
        shared_mount::wrap(&command, helper, &dir, &self.root.join("view"), PACKAGE)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap()
    }

    fn run(&self, script: &str) -> String {
        finish(self.guest(script), Duration::from_secs(20))
    }

    /// No mount of the guest is in the mount namespace of the Host.
    fn assert_no_host_mount(&self) {
        let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        let root = self.root.canonicalize().unwrap();
        assert!(!mounts.contains(root.to_str().unwrap()), "{mounts}");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.pump.store(false, Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The output of a guest that must end in time.
fn finish(mut child: Child, limit: Duration) -> String {
    let end = Instant::now() + limit;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the guest did not end");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut text = String::new();
    child.stdout.take().unwrap().read_to_string(&mut text).unwrap();
    text
}

#[test]
fn no_path_of_the_guest_reaches_a_host_folder() {
    let Some(session) = Session::new() else {
        return;
    };
    session.run_controller();
    assert_eq!(
        session.run(&format!("echo hello > {VOLUME}/Download/a.txt; cat {VOLUME}/Download/a.txt")),
        "hello\n",
        "the mount works, so the refusals below come from its rules"
    );
    let secret = session.root.join("secret.txt");
    let download = session.volume().join("Download");
    std::os::unix::fs::symlink(&secret, download.join("planted.txt")).unwrap();
    std::os::unix::fs::symlink(&session.root, download.join("planted")).unwrap();
    let own = format!("{VOLUME}/Android/data/{PACKAGE}/files");
    let script = format!(
        "exec 2>/dev/null
         cd {VOLUME}/Download
         t() {{ name=$1; shift; if \"$@\" >/tmp/out; then echo $name=$(cat /tmp/out); else echo $name=refused; fi; }}
         echo own > {own}/own.txt
         t dotdot cat {VOLUME}/../../..{secret}
         t dotdot_volume cat ../../index.db
         t dotdot_list ls {VOLUME}/..
         t symlink ln -s {secret} link.txt
         t hard_link ln a.txt hard.txt
         t hard_link_own ln {own}/own.txt hard.txt
         t planted_file cat planted.txt
         t planted_dir ls planted
         t planted_walk cat planted/secret.txt
         t planted_write sh -c 'echo x > planted.txt'
         t list ls
         ln -s {secret} {own}/link.txt
         t own_symlink cat {own}/link.txt
         t rename_across python3 -c 'import os; os.rename(\"{own}/own.txt\", \"{VOLUME}/Download/own.txt\")'
         t copy_across cp {own}/own.txt own.txt
         exec 3< a.txt
         t fd_reopen cat /proc/self/fd/3
         t fd_walk cat /proc/self/fd/3/../../../secret.txt
         t root_walk cat /proc/1/root{secret}
         t cwd_walk cat /proc/self/cwd/../../../..{secret}
         t fuse_fd sh -c 'ls -l /proc/[0-9]*/fd | grep fuse'
         t mount mount -t tmpfs none {VOLUME}/Download
         t umount umount {VOLUME}
         t socket test -S {dir}/run/storage.sock",
        secret = secret.display(),
        dir = session.root.display(),
    );
    assert_eq!(
        session.run(&script).lines().collect::<Vec<_>>(),
        [
            "dotdot=refused",
            "dotdot_volume=refused",
            "dotdot_list=0",
            "symlink=refused",
            "hard_link=refused",
            "hard_link_own=refused",
            "planted_file=refused",
            "planted_dir=refused",
            "planted_walk=refused",
            "planted_write=refused",
            "list=a.txt",
            "own_symlink=refused",
            "rename_across=refused",
            "copy_across=",
            "fd_reopen=hello",
            "fd_walk=refused",
            "root_walk=refused",
            "cwd_walk=refused",
            "fuse_fd=refused",
            "mount=refused",
            "umount=refused",
            "socket=refused",
        ]
    );
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "host-secret");
    session.assert_no_host_mount();
}

#[test]
fn a_dead_server_is_an_error_and_leaves_nothing() {
    let Some(mut session) = Session::new() else {
        return;
    };
    let guest = session.guest(&format!(
        "grep -c ' {VOLUME} .*fuse' /proc/self/mountinfo; sleep 1; \
         ls {VOLUME}/Download 2>/dev/null; echo first=$?; error=$(ls {VOLUME} 2>&1); echo then=$?; \
         echo \"$error\" | grep -o 'Transport endpoint is not connected'"
    ));
    let taken = Instant::now() + Duration::from_millis(700);
    while Instant::now() < taken {
        session.mounts.as_ref().unwrap().pump();
        std::thread::sleep(Duration::from_millis(1));
    }
    session.assert_no_host_mount();
    session.mounts = None;
    let text = finish(guest, Duration::from_secs(5));
    assert_eq!(
        text,
        "1\nfirst=2\nthen=2\nTransport endpoint is not connected\n"
    );
    session.assert_no_host_mount();
    std::fs::remove_dir_all(session.root.join("run")).unwrap();
}

#[test]
fn a_slow_server_does_not_keep_a_killed_guest() {
    let Some(session) = Session::new() else {
        return;
    };
    let mut guest = session.guest(&format!("cat {VOLUME}/Download/a.txt"));
    std::thread::sleep(Duration::from_millis(700));
    assert!(guest.try_wait().unwrap().is_none(), "the request waits for an answer");
    guest.kill().unwrap();
    let start = Instant::now();
    guest.wait().unwrap();
    let mut text = String::new();
    guest.stdout.take().unwrap().read_to_string(&mut text).unwrap();
    assert!(start.elapsed() < Duration::from_secs(2), "every process of the guest is gone");
    session.assert_no_host_mount();
}

/// How the controller process of [`a_controller_that_holds_a_file_of_its_mount_ends`]
/// ends.
const ENDINGS: [&str; 3] = ["killed", "exits", "terminated"];
const CONTROLLER: &str = "RAYDO_TEST_MOUNT_CONTROLLER";

/// Not a test: the process that the test below stops. It serves a mount and holds
/// files of the same mount, as a Session Controller does when an app sends a
/// descriptor in a binder call. Other files are read and written all the time.
#[test]
fn controller_process() {
    let Ok(ending) = std::env::var(CONTROLLER) else {
        return;
    };
    let session = Session::new().unwrap();
    session.run_controller();
    let guest = session.guest(&format!(
        "cd {VOLUME}/Download; echo old > read; exec 7<read 8<>write; echo new >&8; \
         while :; do head -c 33554432 /dev/zero > big; cat big > /dev/null; done & \
         sleep 1000"
    ));
    let held = descriptors_named(&guest, &format!("{VOLUME}/Download/"), 2);
    let device = {
        use std::os::unix::fs::MetadataExt;
        libc::minor(held[0].metadata().unwrap().dev())
    };
    std::thread::sleep(Duration::from_millis(300));
    println!("ready {device} {}", session.root.display());
    if ending == "exits" {
        std::process::exit(0);
    }
    loop {
        std::thread::park();
    }
}

/// Copies of the descriptors 7 and 8 of the first process that has them below
/// `prefix`, the way they arrive in a binder call: the same open file.
fn descriptors_named(guest: &Child, prefix: &str, count: usize) -> Vec<std::fs::File> {
    use std::os::fd::FromRawFd;
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        for entry in std::fs::read_dir("/proc").unwrap().flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
                continue;
            };
            let named = [7, 8].iter().all(|fd| {
                std::fs::read_link(format!("/proc/{pid}/fd/{fd}"))
                    .is_ok_and(|path| path.starts_with(prefix))
            });
            if !named || !is_descendant(pid, guest.id() as i32) {
                continue;
            }
            // SAFETY: plain system calls; each result is checked and then owned.
            let files: Vec<_> = unsafe {
                let process = libc::syscall(libc::SYS_pidfd_open, pid, 0);
                [7, 8]
                    .iter()
                    .map(|fd| libc::syscall(libc::SYS_pidfd_getfd, process, *fd, 0))
                    .filter(|fd| *fd >= 0)
                    .map(|fd| std::fs::File::from_raw_fd(fd as i32))
                    .collect()
            };
            if files.len() == count {
                return files;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("no guest process has a file below {prefix}");
}

fn is_descendant(mut pid: i32, ancestor: i32) -> bool {
    while pid > 1 {
        if pid == ancestor {
            return true;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        pid = stat
            .rsplit(')')
            .next()
            .and_then(|rest| rest.split_whitespace().nth(1))
            .and_then(|parent| parent.parse().ok())
            .unwrap_or(0);
    }
    false
}

/// A Session Controller serves the mount and can hold files of it. When it ends,
/// the kernel closes the files before it releases `/dev/fuse`, so a close that
/// waits for the server would wait forever.
#[test]
fn a_controller_that_holds_a_file_of_its_mount_ends() {
    use std::io::{BufRead, BufReader};
    let Some(probe) = Session::new() else {
        return;
    };
    drop(probe);
    for ending in ENDINGS {
        let mut controller = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "controller_process", "--nocapture"])
            .env(CONTROLLER, ending)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let ready = BufReader::new(controller.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .find_map(|line| line.split_once("ready ").map(|(_, rest)| rest.to_string()))
            .expect("the controller process starts");
        let (device, root) = ready.split_once(' ').unwrap();
        let connection = PathBuf::from("/sys/fs/fuse/connections").join(device);
        let signal = match ending {
            "killed" => libc::SIGKILL,
            "terminated" => libc::SIGTERM,
            _ => 0,
        };
        let start = Instant::now();
        // SAFETY: a signal to the child, which is not reaped yet.
        unsafe { libc::kill(controller.id() as i32, signal) };
        let mut ended = false;
        while !ended && start.elapsed() < Duration::from_secs(5) {
            ended = controller.try_wait().unwrap().is_some() && !process_with(root);
            std::thread::sleep(Duration::from_millis(5));
        }
        while ended && connection.exists() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let waiting = std::fs::read_to_string(connection.join("waiting")).unwrap_or_default();
        let _ = std::fs::write(connection.join("abort"), "1");
        let _ = controller.wait();
        let _ = std::fs::remove_dir_all(root);
        assert!(
            ended,
            "{ending}: the controller waits for itself, open requests: {waiting}"
        );
        assert!(waiting.is_empty(), "{ending}: the mount is still there");
    }
}

/// Whether a process still has `text` in its arguments.
fn process_with(text: &str) -> bool {
    std::fs::read_dir("/proc").unwrap().flatten().any(|entry| {
        std::fs::read(entry.path().join("cmdline"))
            .is_ok_and(|args| String::from_utf8_lossy(&args).contains(text))
    })
}

/// The helper waits for the server of its own mount during the setup, so a kill at
/// that moment must not leave it behind.
#[test]
fn a_helper_that_is_killed_during_the_setup_ends() {
    let Some(session) = Session::new() else {
        return;
    };
    let dir = session.root.join("run");
    let _listener = std::os::unix::net::UnixListener::bind(dir.join(shared_mount::SOCKET)).unwrap();
    for step in 0..400 {
        let mut helper = Command::new(env!("CARGO_BIN_EXE_raydo-art"))
            .arg(shared_mount::COMMAND)
            .args([dir.as_path(), &session.root.join("view"), Path::new(PACKAGE)])
            .arg("true")
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_micros(step * 5));
        helper.kill().unwrap();
        let end = Instant::now() + Duration::from_secs(2);
        while helper.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "step {step}: the helper waits for itself");
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    let end = Instant::now() + Duration::from_secs(2);
    while process_with(session.root.to_str().unwrap()) {
        assert!(Instant::now() < end, "a child of a helper is still there");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The mount sends no `FLUSH` at a close, so the pages that an app wrote through a
/// shared map must reach the volume when the app removes the map.
#[test]
fn a_write_through_a_shared_map_is_in_the_volume_after_the_unmap() {
    use std::os::fd::AsRawFd;
    let Some(session) = Session::new() else {
        return;
    };
    session.run_controller();
    let mut guest = session.guest(&format!(
        "cd {VOLUME}/Download; echo old > read; echo old > write; exec 7<read 8<>write; sleep 1000"
    ));
    let mut held = descriptors_named(&guest, &format!("{VOLUME}/Download/"), 2);
    let file = held.pop().unwrap();
    // SAFETY: one page of a file that is longer than the write below.
    unsafe {
        let page = libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        );
        assert_ne!(page, libc::MAP_FAILED);
        std::ptr::copy_nonoverlapping(b"new".as_ptr(), page.cast(), 3);
        drop(file);
        assert_eq!(libc::munmap(page, 4096), 0);
    }
    assert_eq!(
        std::fs::read_to_string(session.volume().join("Download/write")).unwrap(),
        "new\n"
    );
    guest.kill().unwrap();
    guest.wait().unwrap();
}
