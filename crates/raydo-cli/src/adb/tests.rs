use std::fs;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::files::{self, Location, Scope};
use super::jdwp;
use super::wire::{parse_service, Framing, Service};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache/adb-unit-tests");
    let dir = root.join(format!(
        "{}-{}-{name}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn path(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_string()).collect()
}

#[test]
fn path_components_reject_traversal_and_keep_plain_names() {
    assert_eq!(files::components("/sdcard//a/./b").unwrap(), path(&["sdcard", "a", "b"]));
    assert_eq!(files::components("x").unwrap(), path(&["x"]));
    for bad in ["", "/a/../b", "..", "a/..", "a\0b"] {
        assert!(files::components(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn sync_send_spec_splits_at_last_comma_and_parses_modes() {
    assert_eq!(
        files::sync_send_spec("/data/local/tmp/a,b,420"),
        Some(("/data/local/tmp/a,b", 0o644))
    );
    assert_eq!(files::sync_send_spec("x,0644"), Some(("x", 0o644)));
    assert_eq!(files::sync_send_spec("x,0x1a4"), Some(("x", 0o644)));
    assert_eq!(files::sync_send_spec("x"), None);
    assert_eq!(files::sync_send_spec("x,not"), None);
}

#[test]
fn location_write_read_list_copy_and_remove_stay_under_the_root() {
    let base = scratch("roundtrip");
    let root = base.join("tmp");
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let dir = Location::new(root.clone(), path(&["dir"]), Scope::Tmp, "/data/local/tmp/dir".into());
    dir.create_dir(true).expect("create dir");
    assert!(dir.create_dir(false).is_err());
    let file = dir.child("file.txt");
    file.write_bytes(b"hello", 0o644, Some(1_234), false).expect("write file");
    assert_eq!(file.read_bytes(64).expect("read file"), b"hello");
    let stat = file.lstat().expect("stat").expect("file exists");
    assert!(stat.is_file());
    assert_eq!(stat.size, 5);
    assert_eq!(stat.mode & 0o777, 0o644);
    assert_eq!(stat.mtime, 1_234);
    let root_location = Location::new(root.clone(), vec![], Scope::Tmp, "/data/local/tmp".into());
    let names: Vec<String> =
        root_location.list_entries().unwrap().into_iter().map(|entry| entry.name).collect();
    assert_eq!(names, ["dir"]);
    assert_eq!(dir.list_entries().unwrap()[0].name, "file.txt");

    let copy = dir.child("copy.txt");
    file.copy_to(&copy).expect("copy file");
    assert_eq!(copy.read_bytes(64).unwrap(), b"hello");
    file.write_bytes(b"replaced", 0o600, None, false).expect("replace file");
    assert_eq!(file.read_bytes(64).unwrap(), b"replaced");

    dir.remove(true, false).expect("remove tree");
    assert!(root_location.lstat().unwrap().is_some());
    assert!(root_location.list_entries().unwrap().is_empty());
    assert_eq!(dir.lstat().unwrap(), None);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn symlinks_are_never_followed_and_writes_replace_only_the_link() {
    let base = scratch("symlink");
    let root = base.join("tmp");
    let outside = base.join("outside");
    for dir in [&root, &outside] {
        fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
    }
    fs::write(outside.join("secret.txt"), b"secret").unwrap();
    symlink(&outside, root.join("linkdir")).unwrap();
    let through = Location::new(root.clone(), path(&["linkdir", "secret.txt"]), Scope::Tmp, "/x".into());
    assert!(through.read_bytes(64).is_err());
    assert!(through.write_bytes(b"bad", 0o644, None, true).is_err());
    assert_eq!(fs::read(outside.join("secret.txt")).unwrap(), b"secret");

    symlink(outside.join("secret.txt"), root.join("linkfile")).unwrap();
    let link = Location::new(root.clone(), path(&["linkfile"]), Scope::Tmp, "/x".into());
    assert!(link.read_bytes(64).is_err());
    link.write_bytes(b"new", 0o600, None, false).expect("replace link");
    assert_eq!(fs::read(outside.join("secret.txt")).unwrap(), b"secret");
    assert_eq!(fs::read(root.join("linkfile")).unwrap(), b"new");
    assert!(!fs::symlink_metadata(root.join("linkfile")).unwrap().file_type().is_symlink());

    symlink(outside.join("secret.txt"), root.join("rmlink")).unwrap();
    let rm_link = Location::new(root.clone(), path(&["rmlink"]), Scope::Tmp, "/x".into());
    rm_link.remove(false, false).expect("remove symlink");
    assert!(!root.join("rmlink").exists());
    assert_eq!(fs::read(outside.join("secret.txt")).unwrap(), b"secret");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn storage_is_writable_only_in_the_running_packages_files_and_cache() {
    let base = scratch("storage");
    let root = base.join("view");
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let scope = Scope::Storage { package: "com.example.app".into() };
    let location = |parts: &[&str]| {
        Location::new(root.clone(), path(parts), scope.clone(), "/storage/emulated/0".into())
    };
    assert!(!location(&["Android", "data", "com.example.app", "files"]).writable());
    assert!(location(&["Android", "data", "com.example.app", "files"]).child("x").writable());
    assert!(location(&["Android", "data", "com.example.app", "cache"]).child("x").writable());
    assert!(!location(&["Android", "data", "other.app", "files", "x"]).writable());
    assert!(!location(&["Download", "x.txt"]).writable());
    assert!(Location::new(root.clone(), vec![], Scope::Private { package: "p".into() }, "/p".into()).writable());

    let denied = location(&["Download", "x.txt"]);
    let error = denied.write_bytes(b"x", 0o644, None, true).unwrap_err();
    assert!(error.contains("Read-only file system"), "{error}");
    assert!(!root.join("Download").exists());

    let allowed = location(&["Android", "data", "com.example.app", "files", "out.txt"]);
    allowed.write_bytes(b"ok", 0o600, None, true).expect("write allowed file");
    assert_eq!(allowed.read_bytes(16).unwrap(), b"ok");
    fs::create_dir_all(root.join("Download")).unwrap();
    let error = location(&["Download"]).remove(true, false).unwrap_err();
    assert!(error.contains("Read-only file system"), "{error}");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn a_change_of_shared_storage_reaches_media_store() {
    use raydo_services::shared_storage::{SharedStorage, StorageCaller};
    let base = scratch("shared");
    let state = SharedStorage::for_session(&base);
    let volume = state.lock().unwrap().volume().unwrap();
    let location = |parts: &[&str]| {
        let scope = Scope::Shared { root: base.clone() };
        Location::new(volume.clone(), path(parts), scope, "/storage/emulated/0".into())
    };
    let rows = || {
        let rows = state.lock().unwrap().all_rows().unwrap();
        rows.into_iter().map(|row| (row.rel, row.size)).collect::<Vec<_>>()
    };
    location(&["Download", "a.txt"]).write_bytes(b"hello", 0o644, None, false).unwrap();
    location(&["Download", "a.txt"])
        .copy_to(&location(&["Documents", "b.txt"]))
        .unwrap();
    assert_eq!(rows(), [("Download/a.txt".into(), 5), ("Documents/b.txt".into(), 5)]);
    assert!(state.lock().unwrap().stat(&StorageCaller::shell(), "Download/a.txt").is_ok());
    location(&["Download", "a.txt"]).remove(false, false).unwrap();
    location(&["Documents"]).remove(true, false).unwrap();
    assert_eq!(rows(), []);
    let other = location(&["Android", "data", "com.example.b", "x.txt"]);
    let error = other.write_bytes(b"x", 0o644, None, true).unwrap_err();
    assert!(error.contains("Read-only file system"), "{error}");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn service_router_serves_embedded_services_and_refuses_unknown_ones() {
    assert!(matches!(
        parse_service("shell,v2,raw:echo hi"),
        Some(Service::Shell { command, framing: Framing::ShellV2 }) if command == "echo hi"
    ));
    assert!(matches!(
        parse_service("shell:ls"),
        Some(Service::Shell { command, framing: Framing::Raw }) if command == "ls"
    ));
    assert!(matches!(
        parse_service("exec:echo hi"),
        Some(Service::Shell { command, framing: Framing::Raw }) if command == "echo hi"
    ));
    assert!(matches!(parse_service("sync:"), Some(Service::Sync)));
    assert!(matches!(parse_service("reverse:forward:tcp:1;tcp:1"), Some(Service::Reverse(_))));
    assert!(matches!(parse_service("root:"), Some(Service::Text(text)) if text.contains("root")));
    assert!(matches!(parse_service("remount:"), Some(Service::Text(text)) if text.contains("remount")));
    for unknown in ["shell", "mdns:", "jdwp:", "jdwp:x", "track-jdwp:1", "track-app:"] {
        assert!(parse_service(unknown).is_none(), "{unknown}");
    }
    assert!(matches!(parse_service("jdwp"), Some(Service::JdwpList)));
    assert!(matches!(parse_service("jdwp:42"), Some(Service::Jdwp(42))));
    assert!(matches!(parse_service("track-jdwp"), Some(Service::TrackJdwp)));
    assert!(matches!(parse_service("track-app"), Some(Service::TrackApp)));
}

#[test]
fn jdwp_lists_and_track_app_protobuf_carry_host_pids() {
    let processes = vec![
        jdwp::ProcessInfo {
            host_pid: 111,
            debuggable: true,
            profileable: false,
            arch: "x86_64".into(),
        },
        jdwp::ProcessInfo {
            host_pid: 222,
            debuggable: false,
            profileable: true,
            arch: "arm64".into(),
        },
    ];
    assert_eq!(jdwp::jdwp_pid_list(&processes), b"111\n");
    let proto = jdwp::app_processes_proto(&processes);
    // Field 1 (AppProcesses.process), length-delimited; entry 1 starts with
    // pid 111 (field 1 varint 0x6f), debuggable=true (field 2 varint 1), and
    // architecture "x86_64" (field 4 bytes).
    assert!(proto.starts_with(&[0x0a, 0x0c, 0x08, 0x6f, 0x10, 0x01]));
    assert!(proto.windows(6).any(|w| w == b"x86_64"));
    assert!(proto.windows(5).any(|w| w == b"arm64"));
}
