//! `/storage/emulated/0` as a FUSE mount: `raydo-art storage-exec`.
//!
//! The helper runs directly before `bwrap`, inside every wrapper (cgroup scope,
//! network namespace), and becomes `bwrap` with `exec`. It takes no privilege:
//!
//! 1. It enters a new user namespace, which maps only its own ids, and a new
//!    mount namespace.
//! 2. It mounts FUSE in a private tmpfs. The kernel accepts a FUSE descriptor
//!    only from the user namespace of the mount, so the Session Controller
//!    cannot open it for the helper.
//! 3. It binds the package's own directory at `Android/data/<package>`, so that
//!    directory stays a native file system, as on a device.
//! 4. A child process answers the kernel during these steps and then sends the
//!    FUSE descriptor to the Session Controller. The child is the only owner of
//!    the descriptor and never touches the mount. A process that does both can
//!    wait for itself when it is killed, and then it never ends.
//! 5. It starts `bwrap`, which binds the tmpfs at `/storage/emulated`. The guest
//!    is in a child user namespace with no capabilities, as without the helper.
//!
//! When the Host allows no FUSE mount, `bwrap` starts with the arguments it had:
//! the read-only package view, which shows less and never more.

use std::ffi::{CString, OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use raydo_services::shared_storage::fuse::{self, MountIds};

/// The hidden `raydo-art` command.
pub const COMMAND: &str = "storage-exec";
/// The socket name in the private directory of one process.
pub const SOCKET: &str = "storage.sock";
/// The mount point in the same directory.
const MOUNT_POINT: &str = "storage";

/// The binary that can run [`COMMAND`], when this Host has `/dev/fuse`.
pub fn helper() -> Option<&'static Path> {
    static HELPER: OnceLock<Option<PathBuf>> = OnceLock::new();
    HELPER
        .get_or_init(|| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/fuse")
                .ok()?;
            if let Some(path) = std::env::var_os("RAYDO_ART_BIN") {
                return Some(PathBuf::from(path)).filter(|path| path.is_file());
            }
            let exe = std::env::current_exe().ok()?;
            [exe.clone(), exe.with_file_name("raydo-art")]
                .into_iter()
                .find(|path| path.file_name() == Some(OsStr::new("raydo-art")) && path.is_file())
        })
        .as_deref()
}

/// The `bwrap` arguments of the package view without FUSE: the parent is
/// read-only and only the package's `files` and `cache` are writable.
pub fn view_args(view_root: &Path, package: &str) -> Vec<OsString> {
    let guest = format!("/storage/emulated/0/Android/data/{package}");
    let host = view_root.join("Android/data").join(package);
    vec![
        "--ro-bind".into(),
        view_root.into(),
        "/storage/emulated/0".into(),
        "--bind".into(),
        host.join("files").into(),
        format!("{guest}/files").into(),
        "--bind".into(),
        host.join("cache").into(),
        format!("{guest}/cache").into(),
    ]
}

/// Put the helper in front of the `bwrap` of a finished command.
pub fn wrap(command: &Command, helper: &Path, dir: &Path, view_root: &Path, package: &str) -> Command {
    let mut argv: Vec<OsString> = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(OsStr::to_os_string)
        .collect();
    let at = argv.iter().position(|arg| arg == "bwrap").unwrap_or(0);
    argv.splice(
        at..at,
        [
            helper.into(),
            COMMAND.into(),
            dir.into(),
            view_root.into(),
            package.into(),
        ],
    );
    let mut wrapped = Command::new(&argv[0]);
    wrapped.args(&argv[1..]);
    wrapped
}

/// Run `storage-exec <dir> <view root> <package> <program> <args...>`. Returns
/// only when the program cannot start.
pub fn exec(args: &[OsString]) -> io::Error {
    let [dir, view_root, package, program, rest @ ..] = args else {
        return io::Error::other(
            "usage: raydo-art storage-exec <dir> <view root> <package> <program> [args]",
        );
    };
    let (dir, view_root) = (Path::new(dir), Path::new(view_root));
    let package = package.to_string_lossy();
    let mut rest = rest.to_vec();
    match mount(dir, view_root, &package) {
        Ok(()) => {
            let view = view_args(view_root, &package);
            if let Some(at) = rest.windows(view.len()).position(|args| args == view) {
                rest.splice(
                    at..at + view.len(),
                    [
                        "--bind".into(),
                        dir.join(MOUNT_POINT).into(),
                        "/storage/emulated".into(),
                    ],
                );
            }
            Command::new(program).args(rest).exec()
        }
        Err(error) => {
            // The guest sees `dir`; it must not find a socket that waits.
            let _ = std::fs::remove_file(dir.join(SOCKET));
            eprintln!(
                "raydo-art: shared storage has no FUSE mount on this Host ({error}); \
                 the app sees only its own directory"
            );
            Command::new(program).args(rest).exec()
        }
    }
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn c_path(path: &Path) -> io::Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

fn mount_at(source: &CString, target: &Path, kind: &CString, flags: libc::c_ulong, data: &str) -> io::Result<()> {
    let target = c_path(target)?;
    let data = CString::new(data)?;
    // SAFETY: `mount(2)` with NUL-terminated strings that live over the call.
    check(unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            kind.as_ptr(),
            flags,
            data.as_ptr().cast(),
        )
    })
    .map(|_| ())
}

fn mount(dir: &Path, view_root: &Path, package: &str) -> io::Result<()> {
    let point = dir.join(MOUNT_POINT);
    let own = view_root.join("Android/data").join(package);
    // SAFETY: plain id getters.
    let ids = unsafe {
        MountIds {
            uid: libc::geteuid(),
            gid: libc::getegid(),
        }
    };
    if !point.is_dir() {
        std::fs::create_dir(&point)?;
    }
    // SAFETY: the helper has one thread, which `CLONE_NEWUSER` needs.
    check(unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) })?;
    std::fs::write("/proc/self/setgroups", "deny")?;
    std::fs::write("/proc/self/uid_map", format!("{0} {0} 1", ids.uid))?;
    std::fs::write("/proc/self/gid_map", format!("{0} {0} 1", ids.gid))?;

    let base = libc::MS_NOSUID | libc::MS_NODEV;
    let tmpfs = CString::new("tmpfs")?;
    mount_at(&tmpfs, &point, &tmpfs, base, "mode=0755,size=64k")?;
    let volume = point.join("0");
    std::fs::create_dir(&volume)?;
    // SAFETY: a fresh descriptor that this function owns.
    let device = unsafe {
        OwnedFd::from_raw_fd(check(libc::open(
            c"/dev/fuse".as_ptr(),
            libc::O_RDWR | libc::O_CLOEXEC,
        ))?)
    };
    mount_at(
        &CString::new("/dev/fuse")?,
        &volume,
        &CString::new("fuse")?,
        base | libc::MS_NOEXEC | libc::MS_NOATIME,
        &format!(
            "fd={},rootmode=40000,user_id={},group_id={}",
            device.as_raw_fd(),
            ids.uid,
            ids.gid
        ),
    )?;
    let mut server = start_server(device, dir, package, ids)?;
    // The kernel keeps the answer, so a later `stat` of the root is no request.
    std::fs::metadata(&volume)?;
    let target = volume.join("Android/data").join(package);
    let none = CString::new("none")?;
    mount_at(&c_path(&own)?, &target, &none, libc::MS_BIND, "")?;
    mount_at(
        &none,
        &point,
        &none,
        libc::MS_REMOUNT | libc::MS_BIND | libc::MS_RDONLY | base,
        "",
    )?;
    let mut sent = [0];
    server.write_all(&[1])?;
    server.read_exact(&mut sent)?;
    // SAFETY: the only child of this process, which ends after its answer.
    check(unsafe { libc::waitpid(-1, std::ptr::null_mut(), 0) })?;
    if sent[0] == 0 {
        return Err(io::Error::other("the mount did not reach the Session Controller"));
    }
    Ok(())
}

/// Move `device` to a child process that serves the mount setup. A byte on the
/// returned socket ends the setup: the child sends the descriptor to the Session
/// Controller, answers with 1 (or 0 when that failed) and ends. It also ends when
/// this process is gone.
fn start_server(device: OwnedFd, dir: &Path, package: &str, ids: MountIds) -> io::Result<UnixStream> {
    let (ours, mut theirs) = UnixStream::pair()?;
    // SAFETY: the helper has one thread, so the child can use the whole library.
    // `_exit` keeps the child out of the code of the parent.
    if check(unsafe { libc::fork() })? != 0 {
        return Ok(ours);
    }
    drop(ours);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> io::Result<()> {
        let setup = device.try_clone()?;
        let name = package.to_string();
        std::thread::Builder::new().spawn(move || fuse::serve_setup(&setup, &name, ids))?;
        theirs.read_exact(&mut [0])?;
        let sent = fuse::send_mount(&dir.join(SOCKET), &device, ids).is_ok();
        theirs.write_all(&[u8::from(sent)])
    }));
    unsafe { libc::_exit(0) }
}
