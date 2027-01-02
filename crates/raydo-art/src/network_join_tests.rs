use super::*;
use raydo_services::module::Profile;

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Puts the network profile and variables back when a test ends, also after a panic.
struct RestoreNetwork {
    vars: Vec<(&'static str, Option<std::ffi::OsString>)>,
    profile: Profile,
}
impl Drop for RestoreNetwork {
    fn drop(&mut self) {
        if self.profile == Profile::Off {
            raydo_services::network::clear();
        } else {
            raydo_services::network::set_profile(self.profile);
        }
        for (key, value) in &self.vars {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn bwrap_mount_sources(args: &[String]) -> Vec<PathBuf> {
    let start = args
        .iter()
        .position(|arg| arg == "bwrap")
        .map(|index| index + 1)
        .unwrap_or(0);
    let mut sources = Vec::new();
    let mut index = start;
    while index < args.len() {
        if matches!(args[index].as_str(), "--bind" | "--ro-bind" | "--dev-bind") {
            if let Some(source) = args.get(index + 1) {
                sources.push(PathBuf::from(source));
            }
            index += 3;
        } else {
            index += 1;
        }
    }
    sources
}

fn assert_relay_files_outside_mounts(args: &[String], relay_files: &[&Path]) {
    let sources = bwrap_mount_sources(args);
    assert!(!sources.is_empty(), "no bwrap mount sources in {args:?}");
    for file in relay_files {
        for source in &sources {
            assert!(
                !file.starts_with(source),
                "relay control file {} is inside guest mount source {}",
                file.display(),
                source.display()
            );
        }
    }
}

#[test]
fn secondary_command_joins_primary_network_only_when_network_is_real() {
    let _lock = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = RestoreNetwork {
        vars: ["RAYDO_SPIKE_NET", "RAYDO_NET_ARM", "RAYDO_NETD_BIN"]
            .map(|key| (key, std::env::var_os(key)))
            .to_vec(),
        profile: raydo_services::network::profile(),
    };
    std::env::remove_var("RAYDO_SPIKE_NET");
    std::env::remove_var("RAYDO_NET_ARM");
    std::env::set_var("RAYDO_NETD_BIN", "/bin/true");

    let root_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.cache")
        .join(format!("art-network-join-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root_dir);
    let cleanup = Cleanup(root_dir.clone());
    let data = root_dir.join("data");
    for dir in [
        "system/environ",
        "seccomp",
        "app",
        "overlay",
        "lib",
        "shim",
        "linkerconfig",
    ] {
        std::fs::create_dir_all(data.join(dir)).unwrap();
    }
    std::fs::write(
        data.join("system/environ/classpath"),
        "export BOOTCLASSPATH /apex/a.jar:/system/framework/framework.jar\n\
         export DEX2OATBOOTCLASSPATH /apex/a.jar\n",
    )
    .unwrap();
    std::fs::write(data.join("seccomp/seccomp.bpf"), "x").unwrap();
    std::fs::write(data.join("seccomp/libacos_seccomp_guest.so"), "x").unwrap();
    let run_root = root_dir.join("run");
    for dir in ["out/launch", "dalvik-cache", "misc", "tmp"] {
        std::fs::create_dir_all(run_root.join(dir)).unwrap();
    }
    let root = ArtRoot {
        repo_root: root_dir.clone(),
        sysroot: root_dir.join("sysroot"),
        data: data.clone(),
        modules: Vec::new(),
    };
    let run = root.new_run_dir("relay-isolation").expect("run dir");
    let relay_dir = run.relay_dir().to_path_buf();
    assert!(
        !relay_dir.starts_with(run.path()),
        "relay dir must be outside the guest-visible run root"
    );
    let relay_mode =
        std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&relay_dir).unwrap().permissions())
            & 0o777;
    assert_eq!(relay_mode, 0o700, "relay dir must be owner-only");
    let root_for_session = root.clone();
    let relay_root = root_dir.join("relay");
    crate::secure_private_dir(&relay_root).expect("relay root");
    let shared = SecondaryShared {
        shared_mounts: None,
        root,
        image: None,
        art_boot: None,
        substrate: data.join("substrate.so"),
        art_shim: data.join("artshim.so"),
        driver: data.join("driver.so"),
        guest_dex: data.join("classes.dex"),
        gralloc: data.join("gralloc.so"),
        sockets: root_dir.join("sockets"),
        listeners: raydo_binder_peer::AuthorizedListeners::new().expect("listeners"),
        overlays: String::new(),
        resume_ms: 0,
        geometry: [
            ("RAYDOLAUNCH_WIDTH".to_string(), 1080),
            ("RAYDOLAUNCH_PANEL_HEIGHT".to_string(), 2400),
            ("RAYDOLAUNCH_DENSITY".to_string(), 420),
            ("RAYDOLAUNCH_STATUS_INSET".to_string(), 128),
            ("RAYDOLAUNCH_NAV_INSET".to_string(), 63),
        ],
        screen_layout: 0,
        animations: "on",
        theme: "light",
        live_probe: false,
        session_apks: Vec::new(),
        keystore_env: None,
        control_session: String::new(),
        rotation: Arc::new(AtomicU8::new(0)),
        media_bridge: None,
        session_props: None,
        app_data: data.join("app-data"),
        app_stage: data.join("app-stage"),
        app_installed: data.join("app-installed"),
        net_session: Some("shared-net".to_string()),
        net_join_token_file: Some(crate::spike_net::join_token_file(&relay_root)),
        net_join_token_cache: Arc::new(Mutex::new(None)),
        relay_root: relay_root.clone(),
        webview_dir: root_dir.join("webview"),
        locale: Arc::new(Mutex::new(raydo_services::extras::LocaleState::new())),
        wms: Arc::new(Mutex::new(raydo_services::wms::WmsState::new())),
    };
    std::fs::create_dir_all(run_root.join("session")).unwrap();
    std::fs::write(
        crate::spike_net::join_token_file(&relay_root),
        "join-token-123\n",
    )
    .unwrap();
    let spec = SecondarySpec {
        tag: 1,
        instance: 1,
        package: "dev.acos.fixtures.permprobe".to_string(),
        process_name: "dev.acos.fixtures.permprobe".to_string(),
        isolated: false,
        staged: data.join("extra.apk"),
        guest_apk: "/data/app/extra/base.apk".to_string(),
        lib_root: data.join("extra-lib"),
        layout: raydo_services::native_libs::NativeLibLayout::extra_no_native("dev.acos.fixtures.permprobe"),
        uid: Some(10192),
        internet: false,
        kind: SpawnKind::Service,
        service: String::new(),
        activity: String::new(),
        app_class: String::new(),
        theme: 0,
        target_sdk: 34,
        app_flags: -1,
        network_security_config_res: 0,
        config_changes: 0,
        soft_input_mode: 0,
        activity_soft_input_modes: String::new(),
        activity_themes: "dev.acos.fixtures.permprobe.Main=305419896".to_string(),
        app_label: (0, String::new()),
        activity_label: (0, String::new()),
        activity_target: String::new(),
        shared_library_infos: String::new(),
        shared_library_files: String::new(),
        split_names: Vec::new(),
        split_source_dirs: Vec::new(),
        out_dir: run_root.join("out"),
        run_root: run_root.clone(),
    };

    raydo_services::network::set_profile(Profile::Real);
    let peer_sock = root_dir.join("peer.sock");
    let joined = shared
        .command(&spec, "", "", &peer_sock)
        .expect("joined command");
    let program = joined.get_program().to_string_lossy().to_string();
    let args: Vec<String> = joined
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert_eq!(program, "/bin/true");
    assert_eq!(args[0], "join");
    assert_eq!(args[1], crate::spike_net::net_session_name("shared-net"));
    assert_eq!(args[2], "--token-file");
    assert_eq!(
        args[3],
        crate::spike_net::join_token_file(&relay_root).to_string_lossy()
    );
    assert_eq!(args[4], "--pid-file");
    assert_eq!(
        args[5],
        crate::spike_net::guest_pid_file(&shared.relay_dir(1)).to_string_lossy()
    );
    assert_eq!(args[6], "--");
    assert_eq!(args[7], "bwrap");
    assert!(!args.iter().any(|a| a.contains("join-token-123")));
    assert!(!args.iter().any(|a| a == "--unshare-net"));
    let secondary_token = crate::spike_net::join_token_file(&relay_root);
    let secondary_pid = crate::spike_net::guest_pid_file(&shared.relay_dir(1));
    assert_relay_files_outside_mounts(&args, &[&secondary_token, &secondary_pid]);
    let secondary_relay = shared.relay_dir(1);
    assert!(!secondary_relay.starts_with(&run_root));
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(&secondary_relay).unwrap().permissions()
        ) & 0o777,
        0o700
    );

    let mut session_sb = root_for_session.sandbox();
    session_sb.run_root(run.path());
    session_sb.net_session(Some("shared-net"));
    session_sb.net_pid_file(Some(&crate::spike_net::guest_pid_file(run.relay_dir())));
    session_sb.net_join_token_file(Some(&crate::spike_net::join_token_file(run.relay_dir())));
    session_sb.rw_bind(run.path(), "/data/session/session-test");
    let session_cmd = session_sb
        .command("/system/bin/prog", &[])
        .expect("session relay command");
    let session_args: Vec<String> = session_cmd
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    let session_pid = crate::spike_net::guest_pid_file(run.relay_dir());
    let session_token = crate::spike_net::join_token_file(run.relay_dir());
    assert_relay_files_outside_mounts(&session_args, &[&session_pid, &session_token]);

    raydo_services::network::clear();
    let direct = shared
        .command(&spec, "", "", &peer_sock)
        .expect("direct command");
    let program = direct.get_program().to_string_lossy().to_string();
    let args: Vec<String> = direct
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert_eq!(program, "bwrap");
    assert_ne!(args.first().map(String::as_str), Some("join"));
    assert!(args.iter().any(|a| a == "--unshare-net"));
    assert!(args.windows(3).any(|w| {
        w[0] == "--setenv"
            && w[1] == "RAYDOLAUNCH_ACTIVITY_THEMES"
            && w[2] == "dev.acos.fixtures.permprobe.Main=305419896"
    }));

    drop(cleanup);
}

#[test]
fn offline_netns_isolates_host_loopback_and_keeps_its_own_loopback() {
    use std::net::TcpListener;
    use std::process::Command;

    assert!(crate::SANDBOX_FLAGS.contains(&"--unshare-net"));
    let listener = TcpListener::bind("127.0.0.1:0").expect("host listener");
    let port = listener.local_addr().expect("addr").port();
    let probe = format!(
        "import socket\ns=socket.socket(); s.settimeout(1.0)\nrc=s.connect_ex(('127.0.0.1', {port}))\nl=socket.socket(); l.bind(('127.0.0.1',0)); l.listen(1)\nc=socket.create_connection(('127.0.0.1', l.getsockname()[1]), timeout=1.0)\nprint(rc)"
    );
    let out = Command::new("bwrap")
        .args(["--dev-bind", "/", "/", "--unshare-user", "--unshare-net", "--"])
        .args(["/usr/bin/python3", "-c", &probe])
        .output()
        .expect("run bwrap probe");
    assert!(out.status.success(), "{out:?}");
    let rc: i32 = String::from_utf8_lossy(&out.stdout).trim().parse().expect("rc");
    assert_ne!(rc, 0, "the offline guest reached a Host loopback listener");
    drop(listener);
}
