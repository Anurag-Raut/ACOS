use super::*;
use acos_services::module::Profile;

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn restore_var(key: &str, value: Option<std::ffi::OsString>) {
    match value {
        Some(v) => std::env::set_var(key, v),
        None => std::env::remove_var(key),
    }
}

#[test]
fn secondary_command_joins_primary_network_only_when_network_is_real() {
    let _lock = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let keys = [
        "ACOS_SPIKE_NET",
        "ACOS_NET_ARM",
        "ACOS_NETD_BIN",
    ];
    let saved: Vec<(String, Option<std::ffi::OsString>)> = keys
        .iter()
        .map(|k| ((*k).to_string(), std::env::var_os(k)))
        .collect();
    let saved_profile = acos_services::network::profile();
    std::env::remove_var("ACOS_SPIKE_NET");
    std::env::remove_var("ACOS_NET_ARM");
    std::env::set_var("ACOS_NETD_BIN", "/bin/true");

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
    let shared = SecondaryShared {
        root,
        image: None,
        substrate: data.join("substrate.so"),
        art_shim: data.join("artshim.so"),
        driver: data.join("driver.so"),
        gralloc: data.join("gralloc.so"),
        native_lib_root: data.join("native"),
        sockets: root_dir.join("sockets"),
        sock: root_dir.join("peer.sock"),
        overlays: String::new(),
        resume_ms: 0,
        geometry: [
            ("ACOSLAUNCH_WIDTH".to_string(), 1080),
            ("ACOSLAUNCH_PANEL_HEIGHT".to_string(), 2400),
            ("ACOSLAUNCH_DENSITY".to_string(), 420),
            ("ACOSLAUNCH_STATUS_INSET".to_string(), 128),
            ("ACOSLAUNCH_NAV_INSET".to_string(), 63),
        ],
        screen_layout: 0,
        animations: "on",
        theme: "light",
        live_probe: false,
        session_apks: Vec::new(),
        keystore_env: None,
        media_shim: None,
        media_session_props: None,
        app_data: data.join("app-data"),
        net_session: Some("clientapp".to_string()),
        net_join_token_file: Some(run_root.join("session/net-join.token")),
        net_join_token_cache: Arc::new(Mutex::new(None)),
    };
    std::fs::create_dir_all(run_root.join("session")).unwrap();
    std::fs::write(run_root.join("session/net-join.token"), "join-token-123\n").unwrap();
    let spec = SecondarySpec {
        tag: 1,
        instance: 1,
        package: "dev.acos.fixtures.permprobe".to_string(),
        staged: data.join("extra.apk"),
        guest_apk: "/data/app/extra/base.apk".to_string(),
        lib_root: data.join("extra-lib"),
        guest_lib_root: "/data/app-lib/extra".to_string(),
        guest_lib_dir: "/data/app-lib/extra".to_string(),
        uid: Some(10192),
        internet: false,
        kind: SpawnKind::Service,
        service: String::new(),
        activity: String::new(),
        app_class: String::new(),
        theme: 0,
        app_flags: -1,
        config_changes: 0,
        app_label: (0, String::new()),
        activity_label: (0, String::new()),
        activity_target: String::new(),
        out_dir: run_root.join("out"),
        run_root: run_root.clone(),
    };

    acos_services::network::set_profile(Profile::Real);
    let joined = shared.command(&spec, "", "").expect("joined command");
    let program = joined.get_program().to_string_lossy().to_string();
    let args: Vec<String> = joined
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert_eq!(program, "/bin/true");
    assert_eq!(args[0], "join");
    assert_eq!(args[1], "acos-clientapp");
    assert_eq!(args[2], "--token-file");
    assert_eq!(
        args[3],
        run_root.join("session/net-join.token").to_string_lossy()
    );
    assert_eq!(args[4], "--");
    assert_eq!(args[5], "bwrap");
    assert!(!args.iter().any(|a| a.contains("join-token-123")));
    assert!(!args.iter().any(|a| a == "--unshare-net"));

    acos_services::network::clear();
    let direct = shared.command(&spec, "", "").expect("direct command");
    let program = direct.get_program().to_string_lossy().to_string();
    let args: Vec<String> = direct
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert_eq!(program, "unshare");
    assert!(args.iter().any(|a| a == "-Urn"));
    assert!(args.iter().any(|a| a.contains("ip link set lo up")));
    assert!(args.iter().any(|a| a == "bwrap"));
    assert_ne!(args.first().map(String::as_str), Some("join"));
    assert!(!args.iter().any(|a| a == "--unshare-net"));

    if saved_profile == Profile::Off {
        acos_services::network::clear();
    } else {
        acos_services::network::set_profile(saved_profile);
    }
    for (key, value) in saved {
        restore_var(&key, value);
    }
    drop(cleanup);
}

#[test]
fn offline_wrap_isolates_host_loopback_and_brings_lo_up() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("host listener");
    let port = listener.local_addr().expect("addr").port();
    let script = format!(
        "import socket; s=socket.socket(); s.settimeout(1.0); rc=s.connect_ex(('127.0.0.1', {port})); print(rc); raise SystemExit(0 if rc != 0 else 1)"
    );
    let argv: Vec<std::ffi::OsString> = vec![
        "-c".into(),
        script.into(),
    ];
    let out = crate::spike_net::offline_wrap_program("/usr/bin/python3", &argv)
        .output()
        .expect("run offline wrapper");
    assert!(out.status.success(), "guest reached host loopback: {:?}", out);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "111");

    let inner = "import socket; l=socket.socket(); l.bind(('127.0.0.1',0)); l.listen(1); p=l.getsockname()[1]; c=socket.socket(); c.connect(('127.0.0.1',p)); a,_=l.accept(); c.sendall(b'pong'); print(a.recv(4).decode())";
    let argv: Vec<std::ffi::OsString> = vec!["-c".into(), inner.into()];
    let out = crate::spike_net::offline_wrap_program("/usr/bin/python3", &argv)
        .output()
        .expect("run offline wrapper loopback");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "pong");
    drop(listener);
}
