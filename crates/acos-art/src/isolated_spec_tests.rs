use super::*;

fn scratch(tag: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.cache/isolated-spec-tests")
        .join(format!("{}-{tag}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn base_spec(root: &Path) -> SecondarySpec {
    SecondarySpec {
        tag: 0,
        instance: 0,
        package: "dev.acos.fixtures.arm64probe".to_string(),
        process_name: "dev.acos.fixtures.arm64probe".to_string(),
        isolated: false,
        staged: root.join("probe.apk"),
        guest_apk: "/data/app/probe/base.apk".to_string(),
        lib_root: root.join("lib"),
        layout: acos_services::native_libs::NativeLibLayout::extra_no_native(
            "dev.acos.fixtures.arm64probe",
        ),
        uid: Some(10192),
        internet: true,
        kind: SpawnKind::Service,
        service: String::new(),
        activity: String::new(),
        app_class: String::new(),
        theme: 0,
        target_sdk: 34,
        app_flags: -1,
        config_changes: 0,
        soft_input_mode: 0,
        activity_soft_input_modes: String::new(),
        activity_themes: String::new(),
        app_label: (0, String::new()),
        activity_label: (0, String::new()),
        activity_target: String::new(),
        shared_library_infos: String::new(),
        shared_library_files: String::new(),
        split_names: Vec::new(),
        split_source_dirs: Vec::new(),
        out_dir: root.join("out"),
        run_root: root.join("run"),
    }
}

fn service(name: &str, flags: i32) -> acos_services::pms::ServiceInfo {
    acos_services::pms::ServiceInfo {
        name: name.to_string(),
        package_name: "dev.acos.fixtures.arm64probe".to_string(),
        process_name: "dev.acos.fixtures.arm64probe".to_string(),
        permission: String::new(),
        exported: false,
        enabled: true,
        flags,
        foreground_service_type: 0,
        meta_data: Vec::new(),
    }
}

#[test]
fn isolated_services_get_own_tag_uid_and_no_internet() {
    let root = scratch("isolated");
    let base = base_spec(&root);
    let services = [
        service("dev.acos.fixtures.arm64probe.IsolatedService", acos_services::pms::FLAG_ISOLATED_PROCESS),
        service("dev.acos.fixtures.arm64probe.NormalService", 0),
    ];
    let out_base = root.join("out");
    let mut next_tag = 3;
    let specs = isolated_service_specs(
        &base,
        &services,
        &mut next_tag,
        &root.join("run"),
        &out_base,
    );
    assert_eq!(next_tag, 4);
    assert_eq!(specs.len(), 1);
    let spec = &specs[0];
    assert_eq!(spec.tag, 3);
    assert!(spec.isolated);
    assert_eq!(
        spec.process_name,
        "dev.acos.fixtures.arm64probe:dev.acos.fixtures.arm64probe.IsolatedService"
    );
    assert_eq!(spec.uid, Some(99003));
    assert!(!spec.internet);
    assert_eq!(spec.kind, SpawnKind::Service);
    assert_eq!(spec.service, "dev.acos.fixtures.arm64probe.IsolatedService");
    assert!(spec.activity.is_empty());
    assert_eq!(spec.run_root, root.join("run/secondary/tag-3"));
    assert_eq!(spec.out_dir, out_base.join("process-3"));
    assert!(spec.out_dir.is_dir());
    assert_eq!(base.uid, Some(10192));
    assert!(!base.isolated);
    assert!(base.internet);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn isolated_tags_skip_existing_extra_tags() {
    let root = scratch("tags");
    let base = base_spec(&root);
    let services = [
        service("dev.acos.fixtures.arm64probe.IsolatedA", acos_services::pms::FLAG_ISOLATED_PROCESS),
        service("dev.acos.fixtures.arm64probe.IsolatedB", acos_services::pms::FLAG_ISOLATED_PROCESS),
    ];
    let mut next_tag = 4;
    let specs = isolated_service_specs(
        &base,
        &services,
        &mut next_tag,
        &root.join("run"),
        &root.join("out"),
    );
    assert_eq!(next_tag, 6);
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].tag, 4);
    assert_eq!(specs[0].uid, Some(99004));
    assert_eq!(specs[1].tag, 5);
    assert_eq!(specs[1].uid, Some(99005));
    assert_ne!(specs[0].process_name, specs[1].process_name);
    assert_ne!(specs[0].run_root, specs[1].run_root);
    assert_ne!(specs[0].out_dir, specs[1].out_dir);
    let _ = fs::remove_dir_all(&root);
}
