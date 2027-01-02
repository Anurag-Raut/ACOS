//! SJ-fix-peer: launcher-authorized process identity across `Peer -> ServiceHost`.
//!
//! Negative controls prove that mismatched/missing handshakes and unverified
//! callers with forged frame sender uids cannot forge storage or shortcut
//! authority. The positive control runs two authorized packages through their
//! own listeners and verifies own-package success and cross-package denial.

use std::os::fd::RawFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use raydo_binder_peer::{
    frame_from_parcel, import_parcel_for, listen, read_frame, serve::serve, write_frame,
    AuthorizedListeners, Frame, Peer, ServeOutcome, F_REQ, F_RSP, NODE_TAG, TF_STATUS_CODE,
};
use raydo_parcel::Parcel;
use raydo_services::codec;
use raydo_services::exception::{EX_SECURITY, NO_EXCEPTION};
use raydo_services::extras::{
    register_storage_view, unregister_storage_view, ShortcutService, ShortcutState, StorageService,
};
use raydo_services::host::ServiceObject;
use raydo_services::pms::{PmsService, PmsState};
use raydo_services::value::Value;
use raydo_services::ServiceHost;

const STORAGE_IF: &str = "android.os.storage.IStorageManager";
const SHORTCUT_IF: &str = "android.content.pm.IShortcutService";
const CODE_DISABLE_SHORTCUTS: u32 = 8;

static NEXT: AtomicU64 = AtomicU64::new(1);
static TEST_SERIAL: Mutex<()> = Mutex::new(());

fn unique(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

struct Backend {
    _serial: std::sync::MutexGuard<'static, ()>,
    shortcuts: Arc<Mutex<ShortcutState>>,
    root: PathBuf,
    packages: Vec<String>,
    storage: u64,
    shortcut: u64,
}

impl Backend {
    fn new(packages: &[(&str, u32)], shortcuts: &[(&str, &str)]) -> (ServiceHost, Self) {
        let serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.cache")
            .join("sjfix-peer-tests")
            .join(unique("case"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&root)
            .expect("test root");
        let mut pms = PmsState::new();
        pms.uid_packages = packages
            .iter()
            .map(|(package, uid)| (*uid as i32, (*package).to_string()))
            .collect();
        let pms = Arc::new(Mutex::new(pms));
        let mut shortcut_state = ShortcutState::new();
        for (package, id) in shortcuts {
            shortcut_state
                .shortcuts
                .push(((*package).to_string(), (*id).to_string()));
        }
        let shortcuts = Arc::new(Mutex::new(shortcut_state));
        for (package, _) in packages {
            let view = root.join(format!("view-{package}"));
            for dir in [
                view.clone(),
                view.join("Android"),
                view.join("Android/data"),
                view.join("Android/data").join(package),
            ] {
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(dir)
                    .expect("view dir");
            }
            for leaf in ["files", "cache"] {
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(view.join("Android/data").join(package).join(leaf))
                    .expect("leaf dir");
            }
            register_storage_view(package, &view);
        }
        let mut host = ServiceHost::new();
        let pms_pkg = Arc::clone(&pms);
        host.register("package", "android.content.pm.IPackageManager", move |wiring| {
            Box::new(PmsService::new(Arc::clone(&pms_pkg), wiring)) as Box<dyn ServiceObject>
        });
        let pms_mount = Arc::clone(&pms);
        host.register("mount", STORAGE_IF, move |_w| {
            Box::new(StorageService::with_pms(Arc::clone(&pms_mount))) as Box<dyn ServiceObject>
        });
        let pms_shortcut = Arc::clone(&pms);
        let shortcuts_service = Arc::clone(&shortcuts);
        host.register("shortcut", SHORTCUT_IF, move |_w| {
            Box::new(ShortcutService::with_pms(
                Arc::clone(&shortcuts_service),
                Arc::clone(&pms_shortcut),
            )) as Box<dyn ServiceObject>
        });
        let storage = host
            .binder_for_descriptor(STORAGE_IF)
            .expect("storage binder")
            .0;
        let shortcut = host
            .binder_for_descriptor(SHORTCUT_IF)
            .expect("shortcut binder")
            .0;
        (
            host,
            Self {
                _serial: serial,
                shortcuts,
                root,
                packages: packages.iter().map(|(p, _)| (*p).to_string()).collect(),
                storage,
                shortcut,
            },
        )
    }

    fn shortcut_present(&self, package: &str, id: &str) -> bool {
        self.shortcuts
            .lock()
            .unwrap()
            .shortcuts
            .iter()
            .any(|(pkg, entry)| pkg == package && entry == id)
    }

    fn dir_for<'a>(&self, package: &'a str) -> PathBuf {
        self.root
            .join(format!("view-{package}"))
            .join("Android/data")
            .join(package)
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        for package in &self.packages {
            unregister_storage_view(package);
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn sock_dir() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    let dir = PathBuf::from(format!(
        "/run/user/{uid}/raydo-sjfix-peer-{}",
        std::process::id()
    ));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&dir)
        .expect("sock dir");
    dir
}

fn connect_seqpacket(path: &Path) -> RawFd {
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    assert!(fd >= 0, "socket: {}", std::io::Error::last_os_error());
    let mut sa: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    sa.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.to_string_lossy();
    for (i, b) in bytes.as_bytes().iter().enumerate() {
        sa.sun_path[i] = *b as libc::c_char;
    }
    let len = (std::mem::size_of::<libc::sa_family_t>() + bytes.len() + 1) as libc::socklen_t;
    let rc = unsafe { libc::connect(fd, &sa as *const _ as *const libc::sockaddr, len) };
    assert_eq!(rc, 0, "connect {}: {}", path.display(), std::io::Error::last_os_error());
    fd
}

fn read_exception(fd: RawFd, tag: u32) -> i32 {
    let reply = read_frame(fd).expect("reply frame");
    assert_eq!(reply.ty, F_RSP, "reply type");
    let mut parcel = import_parcel_for(tag, &reply);
    parcel.read_int32().expect("exception header")
}

fn hello(fd: RawFd, tag: u32, package: &str) {
    write_frame(fd, &Frame::hello(tag, package)).expect("hello");
}

fn service_call(
    fd: RawFd,
    tag: u32,
    binder: u64,
    descriptor: &str,
    method: &str,
    args: &[Value],
    seq: u32,
    forged: Option<(u32, u32)>,
) -> i32 {
    let info = raydo_aidl::lookup_by_name(descriptor, method)
        .unwrap_or_else(|| panic!("no AIDL entry for {descriptor}::{method}"));
    let parcel = codec::build_request(descriptor, info, args).expect("request parcel");
    let mut base = Frame {
        ty: F_REQ,
        seq,
        code: info.code,
        flags: 0,
        target: NODE_TAG | binder,
        ..Default::default()
    };
    if let Some((pid, uid)) = forged {
        base = base.sent_by(pid, uid);
    }
    let frame = frame_from_parcel(F_REQ, &base, &parcel);
    write_frame(fd, &frame).expect("request frame");
    read_exception(fd, tag)
}

fn disable_parcel(package: &str, id: &str) -> Parcel {
    let mut parcel = Parcel::new();
    parcel
        .write_interface_token(SHORTCUT_IF)
        .expect("interface token");
    parcel.write_string16(package).expect("package");
    parcel
        .write_string16_array_nullable(Some(&[Some(id)]))
        .expect("ids");
    parcel.write_int32(0);
    parcel.write_int32(0);
    parcel.write_int32(0);
    parcel.set_data_position(0);
    parcel
}

fn disable_shortcuts_call(
    fd: RawFd,
    tag: u32,
    shortcut_binder: u64,
    package: &str,
    id: &str,
    seq: u32,
    forged: Option<(u32, u32)>,
) -> i32 {
    let parcel = disable_parcel(package, id);
    let mut base = Frame {
        ty: F_REQ,
        seq,
        code: CODE_DISABLE_SHORTCUTS,
        flags: 0,
        target: NODE_TAG | shortcut_binder,
        ..Default::default()
    };
    if let Some((pid, uid)) = forged {
        base = base.sent_by(pid, uid);
    }
    let frame = frame_from_parcel(F_REQ, &base, &parcel);
    write_frame(fd, &frame).expect("disableShortcuts frame");
    read_exception(fd, tag)
}

type ServerResult = (ServeOutcome, Vec<u32>, Vec<Option<String>>);

fn start_authorized_server(
    host: ServiceHost,
    listeners: AuthorizedListeners,
) -> (
    Arc<AtomicBool>,
    AuthorizedListeners,
    std::thread::JoinHandle<ServerResult>,
) {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let listeners_thread = listeners.clone();
    let handle = std::thread::spawn(move || {
        let mut peer = Peer::with_host(host, None);
        peer.set_enforce_authorized_processes(true);
        let outcome = raydo_binder_peer::serve::serve_with_authorized_listeners(
            &mut peer,
            listeners_thread,
            &stop_thread,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("serve");
        let tags = peer.tags();
        let names = (0..4)
            .map(|tag| peer.process_name(tag).map(str::to_string))
            .collect();
        (outcome, tags, names)
    });
    (stop, listeners, handle)
}

fn stop_authorized_server(
    stop: &AtomicBool,
    listeners: &AuthorizedListeners,
    handle: std::thread::JoinHandle<ServerResult>,
) -> ServerResult {
    stop.store(true, Ordering::Release);
    listeners.unregister_tag(9999);
    handle.join().expect("server thread")
}

#[test]
fn mismatched_package_unregistered_tag_and_missing_handshake_are_refused() {
    let (host, backend) = Backend::new(
        &[("com.example.a", 10192), ("com.example.b", 10193)],
        &[],
    );
    let dir = sock_dir();
    let path0 = dir.join(format!("{}-l0.sock", unique("auth")));
    let listener0 = listen(&path0.to_string_lossy()).expect("listen tag0");
    let listeners = AuthorizedListeners::new().expect("listeners");
    let pid = std::process::id() as i32;
    listeners.register(listener0, 0, "com.example.a", 10192, Some(pid));
    let (stop, listeners, server) = start_authorized_server(host, listeners);

    // Mismatched package handshake on the tag-0 listener.
    let fd = connect_seqpacket(&path0);
    hello(fd, 0, "com.example.b");
    let refusal = read_frame(fd).expect("refusal");
    assert_eq!(refusal.ty, F_RSP);
    assert_ne!(refusal.flags & TF_STATUS_CODE, 0, "structured handshake refusal");
    assert!(
        String::from_utf8_lossy(&refusal.data).contains("com.example.a"),
        "refusal names the listener's authorized package"
    );
    unsafe { libc::close(fd) };

    // A forged tag on the same authorized listener.
    let fd = connect_seqpacket(&path0);
    hello(fd, 7, "com.example.b");
    let refusal = read_frame(fd).expect("tag refusal");
    assert_eq!(refusal.ty, F_RSP);
    assert_ne!(refusal.flags & TF_STATUS_CODE, 0);
    unsafe { libc::close(fd) };

    // A legacy driver that omits the handshake is refused, never promoted to
    // TAG_PRIMARY and never allowed to fall back to the placeholder connection.
    let fd = connect_seqpacket(&path0);
    let info = raydo_aidl::lookup_by_name(STORAGE_IF, "fixupAppDir").expect("fixupAppDir");
    let parcel = codec::build_request(
        STORAGE_IF,
        info,
        &[Value::Str(Some(
            "/storage/emulated/0/Android/data/com.example.a/files/x".into(),
        ))],
    )
    .expect("fixup request");
    let base = Frame {
        ty: F_REQ,
        seq: 99,
        code: info.code,
        flags: 0,
        target: NODE_TAG | backend.storage,
        ..Default::default()
    }
    .sent_by(4242, 1000);
    write_frame(fd, &frame_from_parcel(F_REQ, &base, &parcel)).expect("no-hello frame");
    let refusal = read_frame(fd).expect("no-hello refusal");
    assert_eq!(refusal.ty, F_RSP);
    assert_ne!(refusal.flags & TF_STATUS_CODE, 0);
    assert!(
        String::from_utf8_lossy(&refusal.data).contains("handshake"),
        "missing handshake is refused explicitly"
    );
    unsafe { libc::close(fd) };

    let (outcome, _tags, names) = stop_authorized_server(&stop, &listeners, server);
    assert_eq!(outcome.accepted, 0, "no handshake was accepted");
    assert!(outcome.refused >= 3, "three refusals recorded: {}", outcome.refused);
    assert_eq!(names[0].as_deref(), Some("primary"), "placeholder tag 0 not promoted");
    assert!(!backend.dir_for("com.example.a").join("files/x").exists());
}

#[test]
fn unverified_uid_with_forged_frame_euid_is_denied_and_state_is_unchanged() {
    let (host, backend) = Backend::new(
        &[
            ("com.example.a", 10192),
            ("com.example.b", 10193),
            ("com.example.c", 10194),
        ],
        &[
            ("com.example.a", "a1"),
            ("com.example.b", "b1"),
            ("com.example.c", "c1"),
        ],
    );
    let dir = sock_dir();
    let path = dir.join(format!("{}-legacy.sock", unique("legacy")));
    let listener = listen(&path.to_string_lossy()).expect("listen legacy");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let server = std::thread::spawn(move || {
        // Non-enforcing Peer still marks socket-backed connections as served;
        // a package missing from PMS yields no verified nonzero uid.
        let mut peer = Peer::with_host(host, None);
        let outcome = serve(&mut peer, listener, &stop_thread).expect("legacy serve");
        unsafe { libc::close(listener) };
        (outcome, peer.process_count())
    });

    let fd = connect_seqpacket(&path);
    // No package-manager mapping for this process: its uid stays unverified.
    hello(fd, 5, "com.example.unregistered");

    let existing = backend.dir_for("com.example.a").join("files/existing");
    std::fs::create_dir(&existing).expect("existing dir");
    std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let sibling = backend.dir_for("com.example.b").join("files/sibling");
    std::fs::create_dir(&sibling).expect("sibling dir");

    for forged_uid in [0u32, 1000u32] {
        let forged = Some((4242, forged_uid));
        let new_path = "/storage/emulated/0/Android/data/com.example.a/files/new-dir";
        assert_eq!(
            service_call(
                fd,
                5,
                backend.storage,
                STORAGE_IF,
                "mkdirs",
                &[
                    Value::Str(Some("com.example.a".into())),
                    Value::Str(Some(new_path.into())),
                ],
                20 + forged_uid,
                forged,
            ),
            EX_SECURITY,
            "mkdirs forged uid {forged_uid}"
        );
        assert!(
            !backend.dir_for("com.example.a").join("files/new-dir").exists(),
            "mkdirs must not create with forged uid {forged_uid}"
        );

        let fixup_path = "/storage/emulated/0/Android/data/com.example.a/files/existing";
        assert_eq!(
            service_call(
                fd,
                5,
                backend.storage,
                STORAGE_IF,
                "fixupAppDir",
                &[Value::Str(Some(fixup_path.into()))],
                40 + forged_uid,
                forged,
            ),
            EX_SECURITY,
            "fixupAppDir forged uid {forged_uid}"
        );
        assert_eq!(
            std::fs::metadata(&existing).unwrap().permissions().mode() & 0o777,
            0o755,
            "fixupAppDir must not chmod with forged uid {forged_uid}"
        );
        assert_eq!(
            disable_shortcuts_call(
                fd,
                5,
                backend.shortcut,
                "com.example.a",
                "a1",
                80 + forged_uid,
                forged,
            ),
            EX_SECURITY,
            "disableShortcuts wire forged uid {forged_uid}"
        );
    }
    assert!(backend.shortcut_present("com.example.a", "a1"));
    assert!(backend.shortcut_present("com.example.b", "b1"));
    assert!(backend.shortcut_present("com.example.c", "c1"));
    assert!(sibling.is_dir(), "sibling storage dir unchanged");

    unsafe { libc::close(fd) };
    stop.store(true, Ordering::Release);
    // Wake the legacy serve loop and let it observe stop with no connections.
    let wake = connect_seqpacket(&path);
    unsafe { libc::close(wake) };
    let (outcome, _closing_count) = server.join().expect("legacy server");
    assert!(outcome.accepted >= 1, "the served connection was tracked");
    assert!(outcome.frames_in >= 5, "requests were served: {}", outcome.frames_in);
}

#[test]
fn authorized_primary_and_secondary_are_isolated_through_peer_and_service_host() {
    let (host, backend) = Backend::new(
        &[("com.example.a", 10192), ("com.example.b", 10193)],
        &[
            ("com.example.a", "a1"),
            ("com.example.a", "a2"),
            ("com.example.b", "b1"),
            ("com.example.b", "b2"),
        ],
    );
    let dir = sock_dir();
    let path0 = dir.join(format!("{}-p0.sock", unique("two")));
    let path1 = dir.join(format!("{}-p1.sock", unique("two")));
    let listener0 = listen(&path0.to_string_lossy()).expect("listen tag0");
    let listener1 = listen(&path1.to_string_lossy()).expect("listen tag1");
    let listeners = AuthorizedListeners::new().expect("listeners");
    let pid = std::process::id() as i32;
    listeners.register(listener0, 0, "com.example.a", 10192, Some(pid));
    listeners.register(listener1, 1, "com.example.b", 10193, Some(pid));
    let (stop, listeners, server) = start_authorized_server(host, listeners);

    let fd_a = connect_seqpacket(&path0);
    let fd_b = connect_seqpacket(&path1);
    hello(fd_a, 0, "com.example.a");
    hello(fd_b, 1, "com.example.b");

    let own_a = "/storage/emulated/0/Android/data/com.example.a/files/own-a";
    let own_b = "/storage/emulated/0/Android/data/com.example.b/files/own-b";
    assert_eq!(
        service_call(
            fd_a,
            0,
            backend.storage,
            STORAGE_IF,
            "mkdirs",
            &[
                Value::Str(Some("com.example.a".into())),
                Value::Str(Some(own_a.into())),
            ],
            1,
            None,
        ),
        NO_EXCEPTION,
        "authorized A owns its storage"
    );
    assert!(backend.dir_for("com.example.a").join("files/own-a").is_dir());
    assert_eq!(
        service_call(
            fd_b,
            1,
            backend.storage,
            STORAGE_IF,
            "mkdirs",
            &[
                Value::Str(Some("com.example.b".into())),
                Value::Str(Some(own_b.into())),
            ],
            2,
            None,
        ),
        NO_EXCEPTION,
        "authorized B owns its storage"
    );
    assert!(backend.dir_for("com.example.b").join("files/own-b").is_dir());
    assert_eq!(
        service_call(
            fd_a,
            0,
            backend.storage,
            STORAGE_IF,
            "fixupAppDir",
            &[Value::Str(Some(own_a.into()))],
            3,
            None,
        ),
        NO_EXCEPTION
    );

    // Cross-package storage creation and chmod are denied.
    let cross_b = "/storage/emulated/0/Android/data/com.example.b/files/from-a";
    assert_eq!(
        service_call(
            fd_a,
            0,
            backend.storage,
            STORAGE_IF,
            "mkdirs",
            &[
                Value::Str(Some("com.example.b".into())),
                Value::Str(Some(cross_b.into())),
            ],
            4,
            None,
        ),
        EX_SECURITY
    );
    assert!(!backend.dir_for("com.example.b").join("files/from-a").exists());
    assert_eq!(
        service_call(
            fd_b,
            1,
            backend.storage,
            STORAGE_IF,
            "fixupAppDir",
            &[Value::Str(Some(own_a.into()))],
            5,
            None,
        ),
        EX_SECURITY
    );

    // Own shortcuts succeed; sibling shortcuts are denied and preserved.
    assert_eq!(
        disable_shortcuts_call(fd_a, 0, backend.shortcut, "com.example.a", "a1", 6, None),
        NO_EXCEPTION
    );
    assert_eq!(
        disable_shortcuts_call(fd_b, 1, backend.shortcut, "com.example.b", "b1", 7, None),
        NO_EXCEPTION
    );
    assert_eq!(
        disable_shortcuts_call(fd_a, 0, backend.shortcut, "com.example.b", "b2", 8, None),
        EX_SECURITY
    );
    assert_eq!(
        disable_shortcuts_call(fd_b, 1, backend.shortcut, "com.example.a", "a2", 9, None),
        EX_SECURITY
    );
    assert!(!backend.shortcut_present("com.example.a", "a1"));
    assert!(!backend.shortcut_present("com.example.b", "b1"));
    assert!(backend.shortcut_present("com.example.a", "a2"));
    assert!(backend.shortcut_present("com.example.b", "b2"));

    unsafe {
        libc::close(fd_a);
        libc::close(fd_b);
    }
    let (outcome, _tags, _) = stop_authorized_server(&stop, &listeners, server);
    assert_eq!(outcome.accepted, 2, "two authorized connections");
    assert_eq!(outcome.refused, 0);
}

const HELPER_SOCK_ENV: &str = "SJ_PEER_HELPER_SOCK";
const HELPER_TAG_ENV: &str = "SJ_PEER_HELPER_TAG";
const HELPER_PACKAGE_ENV: &str = "SJ_PEER_HELPER_PACKAGE";
const HELPER_STORAGE_ENV: &str = "SJ_PEER_HELPER_STORAGE";

/// Child-process helper: survives only when launched by a parent test with
/// `SJ_PEER_HELPER_SOCK`. It connects from a genuinely distinct PID, sends a
/// matching F_HELLO, and reports whether the listener refused or admitted it.
/// On admission it attempts a storage mutation so the parent proves state is
/// unchanged only because admission was refused.
#[test]
fn helper_child_connects_and_reports_admission() {
    let Ok(sock) = std::env::var(HELPER_SOCK_ENV) else {
        return;
    };
    let tag: u32 = std::env::var(HELPER_TAG_ENV)
        .expect("helper tag")
        .parse()
        .expect("numeric tag");
    let package = std::env::var(HELPER_PACKAGE_ENV).expect("helper package");
    let storage_binder: u64 = std::env::var(HELPER_STORAGE_ENV)
        .expect("helper storage binder")
        .parse()
        .expect("numeric storage binder");
    let fd = connect_seqpacket(Path::new(&sock));
    hello(fd, tag, &package);
    let tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 300_000,
    };
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&tv as *const libc::timeval).cast::<libc::c_void>(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
    match read_frame(fd) {
        Ok(frame) if frame.ty == F_RSP && frame.flags & TF_STATUS_CODE != 0 => {
            println!(
                "RESULT=REFUSED {}",
                String::from_utf8_lossy(&frame.data)
            );
        }
        Ok(_) => println!("RESULT=UNEXPECTED_FRAME"),
        Err(error)
            if error.kind() == std::io::ErrorKind::WouldBlock
                || error.kind() == std::io::ErrorKind::TimedOut =>
        {
            let path = format!(
                "/storage/emulated/0/Android/data/{package}/files/distinct-pid-mutation"
            );
            let rc = service_call(
                fd,
                tag,
                storage_binder,
                STORAGE_IF,
                "mkdirs",
                &[
                    Value::Str(Some(package.clone())),
                    Value::Str(Some(path)),
                ],
                9001,
                None,
            );
            println!("RESULT=ACCEPTED mkdirs={rc}");
        }
        Err(error) => println!("RESULT=ERROR {error}"),
    }
    unsafe { libc::close(fd) };
}

fn run_helper_connect(
    sock: &Path,
    tag: u32,
    package: &str,
    storage_binder: u64,
) -> String {
    let exe = std::env::current_exe().expect("current test executable");
    let output = std::process::Command::new(exe)
        .arg("--exact")
        .arg("helper_child_connects_and_reports_admission")
        .arg("--nocapture")
        .env(HELPER_SOCK_ENV, sock)
        .env(HELPER_TAG_ENV, tag.to_string())
        .env(HELPER_PACKAGE_ENV, package)
        .env(HELPER_STORAGE_ENV, storage_binder.to_string())
        .output()
        .expect("run helper child");
    assert!(
        output.status.success(),
        "helper failed: status={:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn expect_refusal(fd: RawFd, context: &str) {
    let tv = libc::timeval {
        tv_sec: 1,
        tv_usec: 0,
    };
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&tv as *const libc::timeval).cast::<libc::c_void>(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
    let refusal = match read_frame(fd) {
        Ok(frame) => frame,
        Err(error) => panic!("{context}: expected a refusal frame, got {error} (connection admitted?)"),
    };
    assert_eq!(refusal.ty, F_RSP, "{context}: refusal type");
    assert_ne!(
        refusal.flags & TF_STATUS_CODE,
        0,
        "{context}: structured status refusal"
    );
}

#[test]
fn distinct_pid_with_matching_hello_cannot_admit_or_mutate_when_primary_slot_is_vacant() {
    let (host, backend) = Backend::new(
        &[("com.example.a", 10192), ("com.example.b", 10193)],
        &[
            ("com.example.a", "a1"),
            ("com.example.b", "b1"),
        ],
    );
    let dir = sock_dir();
    let path0 = dir.join(format!("{}-zp0.sock", unique("zpid")));
    let listener0 = listen(&path0.to_string_lossy()).expect("listen tag0");
    let listeners = AuthorizedListeners::new().expect("listeners");
    // Host Zygote primary listener before the keeper-confirmed PID is bound.
    listeners.register(listener0, 0, "com.example.a", 10192, None);
    let existing = backend.dir_for("com.example.a").join("files/existing");
    std::fs::create_dir(&existing).expect("existing dir");
    std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o755))
        .expect("chmod");
    let (stop, listeners, server) = start_authorized_server(host, listeners);

    // A real distinct PID sends the correct package hello while tag 0 is vacant.
    let out = run_helper_connect(&path0, 0, "com.example.a", backend.storage);
    assert!(
        out.contains("RESULT=REFUSED"),
        "distinct PID with matching hello must be refused fail-closed, output: {out}"
    );
    assert!(
        !out.contains("RESULT=ACCEPTED"),
        "distinct PID must never reach a storage mutation: {out}"
    );
    assert!(
        !backend
            .dir_for("com.example.a")
            .join("files/distinct-pid-mutation")
            .exists(),
        "refused connection leaves storage unchanged"
    );
    assert_eq!(
        std::fs::metadata(&existing).unwrap().permissions().mode() & 0o777,
        0o755,
        "existing storage directory unchanged"
    );
    assert!(backend.shortcut_present("com.example.a", "a1"));
    assert!(backend.shortcut_present("com.example.b", "b1"));

    // Bound to a different positive PID: the same distinct-PID child is still refused.
    let wrong_pid = std::process::id() as i32 + 1_000_000;
    assert!(listeners.bind_expected_pid(0, wrong_pid));
    let out = run_helper_connect(&path0, 0, "com.example.a", backend.storage);
    assert!(
        out.contains("RESULT=REFUSED"),
        "a PID matching neither the bound PID nor its descendants must be refused: {out}"
    );
    assert!(
        !backend
            .dir_for("com.example.a")
            .join("files/distinct-pid-mutation")
            .exists()
    );
    assert!(backend.shortcut_present("com.example.a", "a1"));

    let (outcome, _tags, names) = stop_authorized_server(&stop, &listeners, server);
    assert_eq!(
        outcome.accepted, 0,
        "vacant primary slot never accepted the distinct PID"
    );
    assert!(outcome.refused >= 2, "both attempts refused: {}", outcome.refused);
    assert_eq!(names[0].as_deref(), Some("primary"));
}

#[test]
fn host_zygote_primary_admission_requires_bound_pid_lineage() {
    let (host, backend) = Backend::new(
        &[("com.example.a", 10192)],
        &[("com.example.a", "a1")],
    );
    let dir = sock_dir();
    let path0 = dir.join(format!("{}-zback.sock", unique("zbind")));
    let listener0 = listen(&path0.to_string_lossy()).expect("listen tag0");
    let listeners = AuthorizedListeners::new().expect("listeners");
    listeners.register(listener0, 0, "com.example.a", 10192, None);
    let (stop, listeners, server) = start_authorized_server(host, listeners);

    // (a) Before expected_pid is bound, even the same test process is refused.
    let fd = connect_seqpacket(&path0);
    hello(fd, 0, "com.example.a");
    expect_refusal(fd, "unbound primary");
    unsafe { libc::close(fd) };

    // (b) Bound to a different live PID: the parent test process is not a descendant.
    let mut sleeper = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn sleeper");
    let other_pid = sleeper.id() as i32;
    assert!(listeners.bind_expected_pid(0, other_pid));
    let fd = connect_seqpacket(&path0);
    hello(fd, 0, "com.example.a");
    expect_refusal(fd, "wrong pid");
    unsafe { libc::close(fd) };
    let _ = sleeper.kill();
    let _ = sleeper.wait();

    // (c) Bound to this test process PID: admission succeeds.
    let own_pid = std::process::id() as i32;
    assert!(listeners.bind_expected_pid(0, own_pid));
    let fd = connect_seqpacket(&path0);
    hello(fd, 0, "com.example.a");
    let own_path = "/storage/emulated/0/Android/data/com.example.a/files/admitted";
    assert_eq!(
        service_call(
            fd,
            0,
            backend.storage,
            STORAGE_IF,
            "mkdirs",
            &[
                Value::Str(Some("com.example.a".into())),
                Value::Str(Some(own_path.into())),
            ],
            1,
            None,
        ),
        NO_EXCEPTION,
        "connection from the bound PID is admitted"
    );
    assert!(backend.dir_for("com.example.a").join("files/admitted").is_dir());
    unsafe { libc::close(fd) };

    // (d) A descendant of the bound PID is also admitted.
    let out = run_helper_connect(&path0, 0, "com.example.a", backend.storage);
    assert!(
        out.contains("RESULT=ACCEPTED"),
        "descendant of the bound PID must be admitted: {out}"
    );
    assert!(
        backend
            .dir_for("com.example.a")
            .join("files/distinct-pid-mutation")
            .is_dir(),
        "admitted descendant storage mutation succeeds"
    );

    let (outcome, _tags, _names) = stop_authorized_server(&stop, &listeners, server);
    assert_eq!(
        outcome.accepted, 2,
        "bound PID and its descendant are admitted"
    );
    assert!(outcome.refused >= 2, "unbound and wrong-PID refused");
}

#[test]
fn refused_handshake_closes_incoming_scm_rights_descriptors() {
    let (host, _backend) = Backend::new(&[("com.example.a", 10192)], &[]);
    let dir = sock_dir();
    let path0 = dir.join(format!("{}-zfd.sock", unique("zfd")));
    let listener0 = listen(&path0.to_string_lossy()).expect("listen tag0");
    let listeners = AuthorizedListeners::new().expect("listeners");
    let own_pid = std::process::id() as i32;
    listeners.register(listener0, 0, "com.example.a", 10192, Some(own_pid));
    let (stop, listeners, server) = start_authorized_server(host, listeners);

    let fd = connect_seqpacket(&path0);
    let mut pipe = [0 as RawFd; 2];
    assert_eq!(unsafe { libc::pipe(pipe.as_mut_ptr()) }, 0);
    // A request without the required handshake carries one descriptor.
    let frame = Frame {
        fds: vec![pipe[1]],
        ..Frame::plain(F_REQ, 77, 1, 0, NODE_TAG | 1, vec![0u8; 16])
    };
    write_frame(fd, &frame).expect("send frame with fd");
    unsafe { libc::close(pipe[1]) };
    expect_refusal(fd, "no-hello frame with fd");
    unsafe { libc::close(fd) };

    // The peer owns its SCM_RIGHTS duplicate; refusal must close it, so the
    // read end sees EOF/HUP instead of an open writer in the peer process.
    let mut pfd = libc::pollfd {
        fd: pipe[0],
        events: libc::POLLIN | libc::POLLHUP,
        revents: 0,
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut saw_close = false;
    while std::time::Instant::now() < deadline {
        let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
        if rc > 0 && pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            let mut byte = 0u8;
            let n = unsafe { libc::read(pipe[0], (&mut byte as *mut u8).cast(), 1) };
            if n == 0 {
                saw_close = true;
            }
            break;
        }
    }
    unsafe { libc::close(pipe[0]) };
    let (outcome, _tags, _names) = stop_authorized_server(&stop, &listeners, server);
    assert_eq!(outcome.accepted, 0);
    assert!(outcome.refused >= 1);
    assert!(
        saw_close,
        "the incoming frame's SCM_RIGHTS descriptor leaked on refusal"
    );
}

/// Each new window buffer arrives as a descriptor. One that stayed open kept the
/// memory of every closed window.
#[test]
fn the_descriptors_of_a_handled_frame_are_closed() {
    use std::os::fd::AsRawFd;
    let path = sock_dir().join(format!("{}-fd.sock", unique("fd")));
    let listener = listen(&path.to_string_lossy()).expect("listen");
    let stop = AtomicBool::new(false);
    let closed = std::thread::scope(|scope| {
        scope.spawn(|| raydo_binder_peer::serve::serve(&mut Peer::new(), listener, &stop));
        let client = connect_seqpacket(&path);
        hello(client, 0, "app");
        let (sent, kept) = std::os::unix::net::UnixStream::pair().expect("socket pair");
        let mut request = Frame::plain(F_REQ, 1, 1, 0, 0, vec![0; 16]);
        request.fds = vec![sent.as_raw_fd()];
        write_frame(client, &request).expect("request");
        drop(sent);
        let mut poll = libc::pollfd {
            fd: kept.as_raw_fd(),
            events: 0,
            revents: 0,
        };
        let closed = unsafe { libc::poll(&mut poll, 1, 5000) };
        stop.store(true, Ordering::Release);
        unsafe { libc::close(client) };
        closed
    });
    assert_eq!(closed, 1, "the peer kept the descriptor open");
}
