//! Split APK parcelable, PMS, AMS, and native-library tests.

use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use raydo_parcel::Parcel;
use raydo_services::ams::ManifestDb;
use raydo_services::native_libs::{install_package_paths, NativeLibInstall};
use raydo_services::parcelable;
use raydo_services::pms::{
    AppInfo, PmsState, GET_ACTIVITIES, GET_PROVIDERS, GET_RECEIVERS, GET_SERVICES,
};
use raydo_services::value::Value;

#[test]
fn application_info_split_fields_and_sparse_array_round_trip() {
    let mut app = AppInfo::hello_views_fallback(Path::new("/data/app/base.apk"));
    app.split_names = vec!["config.x86_64".into(), "feature_a".into()];
    app.split_source_dirs = vec![
        "/data/app/split_config.x86_64.apk".into(),
        "/data/app/split_feature_a.apk".into(),
    ];
    app.split_public_source_dirs = app.split_source_dirs.clone();
    app.split_dependencies = Some(vec![(0, vec![-1, 1]), (2, vec![0])]);
    app.split_class_loader_names = Some(vec![None, None]);
    app.primary_cpu_abi = Some("x86_64".into());
    app.private_flags |= raydo_apk::manifest::PRIVATE_FLAG_ISOLATED_SPLIT_LOADING;

    let encoded = app.to_parcelable();
    let mut parcel = Parcel::new();
    parcelable::write_payload(&mut parcel, &encoded).expect("write ApplicationInfo with splits");
    parcel.set_data_position(0);
    let decoded = parcelable::read_payload("android.content.pm.ApplicationInfo", &mut parcel)
        .expect("read ApplicationInfo with splits");
    parcel.enforce_no_data_avail().expect("full payload consumed");

    let rt = AppInfo::from_parcelable(&decoded).expect("AppInfo::from_parcelable");
    assert_eq!(rt.split_names, app.split_names);
    assert_eq!(rt.split_source_dirs, app.split_source_dirs);
    assert_eq!(rt.split_public_source_dirs, app.split_public_source_dirs);
    assert_eq!(rt.split_dependencies, app.split_dependencies);
    assert_eq!(rt.split_class_loader_names, app.split_class_loader_names);
    assert_eq!(rt.primary_cpu_abi, app.primary_cpu_abi);
    assert_ne!(
        rt.private_flags & raydo_apk::manifest::PRIVATE_FLAG_ISOLATED_SPLIT_LOADING,
        0
    );
}

#[derive(Clone)]
enum Val {
    Str(&'static str),
    Int(i32),
    Bool(bool),
}

struct Node {
    tag: &'static str,
    attrs: Vec<(&'static str, Val)>,
    children: Vec<Node>,
}

fn build_axml_tree(root: &Node) -> Vec<u8> {
    let mut strings: Vec<String> = Vec::new();
    let mut add = |s: &str| -> u32 {
        if let Some(p) = strings.iter().position(|x| x == s) {
            return p as u32;
        }
        strings.push(s.to_string());
        (strings.len() - 1) as u32
    };
    fn collect_strings(node: &Node, add: &mut impl FnMut(&str) -> u32) {
        add(node.tag);
        for (k, v) in &node.attrs {
            add(k);
            if let Val::Str(s) = v {
                add(s);
            }
        }
        for c in &node.children {
            collect_strings(c, add);
        }
    }
    collect_strings(root, &mut add);

    let mut offsets = Vec::new();
    let mut data = Vec::new();
    for s in &strings {
        offsets.push(data.len() as u32);
        let b = s.as_bytes();
        data.push(b.len() as u8);
        data.push(b.len() as u8);
        data.extend_from_slice(b);
        data.push(0);
    }
    while data.len() % 4 != 0 {
        data.push(0);
    }
    let strings_start = 28u32 + (strings.len() as u32) * 4;
    let sp_size = strings_start + data.len() as u32;
    let mut body = Vec::new();
    body.extend_from_slice(&0x0001u16.to_le_bytes());
    body.extend_from_slice(&28u16.to_le_bytes());
    body.extend_from_slice(&sp_size.to_le_bytes());
    body.extend_from_slice(&(strings.len() as u32).to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&(1u32 << 8).to_le_bytes());
    body.extend_from_slice(&strings_start.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    for o in offsets {
        body.extend_from_slice(&o.to_le_bytes());
    }
    body.extend_from_slice(&data);

    fn emit_node(node: &Node, strings: &[String], out: &mut Vec<u8>) {
        let idx = |s: &str| strings.iter().position(|x| x == s).unwrap() as u32;
        let tag_idx = idx(node.tag);
        let chunk_size = 36 + node.attrs.len() * 20;
        out.extend_from_slice(&0x0102u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(&(chunk_size as u32).to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out.extend_from_slice(&tag_idx.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&(node.attrs.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        for (k, v) in &node.attrs {
            let name_idx = idx(k);
            let (raw, ty, val) = match v {
                Val::Str(s) => {
                    let i = idx(s);
                    (i, 0x03u8, i)
                }
                Val::Int(n) => (0xFFFF_FFFF, 0x10u8, *n as u32),
                Val::Bool(b) => (0xFFFF_FFFF, 0x12u8, if *b { 0xFFFF_FFFF } else { 0 }),
            };
            out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            out.extend_from_slice(&name_idx.to_le_bytes());
            out.extend_from_slice(&raw.to_le_bytes());
            out.extend_from_slice(&8u16.to_le_bytes());
            out.push(0);
            out.push(ty);
            out.extend_from_slice(&val.to_le_bytes());
        }
        for c in &node.children {
            emit_node(c, strings, out);
        }
        out.extend_from_slice(&0x0103u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(&24u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out.extend_from_slice(&tag_idx.to_le_bytes());
    }
    emit_node(root, &strings, &mut body);

    let mut doc = Vec::new();
    doc.extend_from_slice(&0x0003u16.to_le_bytes());
    doc.extend_from_slice(&8u16.to_le_bytes());
    doc.extend_from_slice(&((8 + body.len()) as u32).to_le_bytes());
    doc.extend_from_slice(&body);
    doc
}

fn write_apk(path: &Path, root: &Node, extra: &[(&str, &[u8])]) {
    let f = File::create(path).unwrap();
    let mut z = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored);
    z.start_file("AndroidManifest.xml", opts).unwrap();
    z.write_all(&build_axml_tree(root)).unwrap();
    for (name, bytes) in extra {
        z.start_file(*name, opts).unwrap();
        z.write_all(bytes).unwrap();
    }
    z.finish().unwrap();
}

#[test]
fn pms_ams_and_native_libs_merge_feature_and_abi_splits() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.cache/test-services-splits")
        .join(format!("pms-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let base_p = dir.join("base.apk");
    let abi_p = dir.join("split_config.x86_64.apk");
    let feat_p = dir.join("split_feat.apk");

    write_apk(
        &base_p,
        &Node {
            tag: "manifest",
            attrs: vec![
                ("package", Val::Str("dev.raydo.splitpkg")),
                ("versionCode", Val::Int(4)),
                ("revisionCode", Val::Int(1)),
                ("isolatedSplits", Val::Bool(true)),
            ],
            children: vec![Node {
                tag: "application",
                attrs: vec![],
                children: vec![Node {
                    tag: "activity",
                    attrs: vec![("name", Val::Str(".MainActivity")), ("exported", Val::Bool(true))],
                    children: vec![],
                }],
            }],
        },
        &[],
    );
    write_apk(
        &abi_p,
        &Node {
            tag: "manifest",
            attrs: vec![
                ("package", Val::Str("dev.raydo.splitpkg")),
                ("versionCode", Val::Int(4)),
                ("split", Val::Str("config.x86_64")),
                ("revisionCode", Val::Int(2)),
            ],
            children: vec![],
        },
        &[("lib/x86_64/libsplitdemo.so", b"\x7fELF\x02\x01\x01\x00")],
    );
    write_apk(
        &feat_p,
        &Node {
            tag: "manifest",
            attrs: vec![
                ("package", Val::Str("dev.raydo.splitpkg")),
                ("versionCode", Val::Int(4)),
                ("split", Val::Str("feat_one")),
                ("isFeatureSplit", Val::Bool(true)),
                ("revisionCode", Val::Int(3)),
            ],
            children: vec![Node {
                tag: "application",
                attrs: vec![],
                children: vec![
                    Node {
                        tag: "activity",
                        attrs: vec![
                            ("name", Val::Str(".FeatureActivity")),
                            ("exported", Val::Bool(true)),
                        ],
                        children: vec![],
                    },
                    Node {
                        tag: "service",
                        attrs: vec![
                            ("name", Val::Str(".FeatureService")),
                            ("exported", Val::Bool(false)),
                        ],
                        children: vec![],
                    },
                    Node {
                        tag: "receiver",
                        attrs: vec![
                            ("name", Val::Str(".FeatureReceiver")),
                            ("exported", Val::Bool(true)),
                        ],
                        children: vec![],
                    },
                    Node {
                        tag: "provider",
                        attrs: vec![
                            ("name", Val::Str(".FeatureProvider")),
                            ("authorities", Val::Str("dev.raydo.splitpkg.featprovider")),
                            ("exported", Val::Bool(false)),
                        ],
                        children: vec![],
                    },
                ],
            }],
        },
        &[],
    );

    let splits = vec![
        (abi_p.clone(), "/data/app/split_config.x86_64.apk".to_string()),
        (feat_p.clone(), "/data/app/split_feat.apk".to_string()),
    ];
    let state = PmsState::from_apks(&base_p, &splits).expect("PmsState::from_apks");
    let primary = state.primary();
    assert_eq!(primary.app.split_names, vec!["config.x86_64", "feat_one"]);
    assert_eq!(primary.package.split_names, vec!["config.x86_64", "feat_one"]);
    assert_eq!(primary.package.base_revision_code, 1);
    assert_eq!(primary.package.split_revision_codes, vec![2, 3]);
    assert_eq!(primary.app.primary_cpu_abi.as_deref(), Some("x86_64"));
    assert_eq!(
        primary.app.split_dependencies,
        Some(vec![(0, vec![-1, 1]), (2, vec![0])])
    );

    let feat_act = primary
        .package
        .activities
        .iter()
        .find(|a| a.name == "dev.raydo.splitpkg.FeatureActivity")
        .expect("feature activity merged");
    assert_eq!(feat_act.declared.split_name.as_deref(), Some("feat_one"));
    assert_eq!(
        primary
            .manifest
            .component_splits
            .get("dev.raydo.splitpkg.FeatureService")
            .map(String::as_str),
        Some("feat_one")
    );
    assert_eq!(
        primary
            .manifest
            .component_splits
            .get("dev.raydo.splitpkg.FeatureReceiver")
            .map(String::as_str),
        Some("feat_one")
    );
    assert_eq!(
        primary
            .manifest
            .component_splits
            .get("dev.raydo.splitpkg.FeatureProvider")
            .map(String::as_str),
        Some("feat_one")
    );

    let pkg_parcel = primary.package.to_parcelable_with_flags_and_splits(
        GET_ACTIVITIES | GET_RECEIVERS | GET_SERVICES | GET_PROVIDERS,
        &primary.manifest.component_splits,
    );
    assert_eq!(
        pkg_parcel.field(1),
        Some(&Value::StringArray(Some(vec![
            Some("config.x86_64".into()),
            Some("feat_one".into())
        ])))
    );
    assert_eq!(pkg_parcel.field(5), Some(&Value::Int(1)));
    assert_eq!(pkg_parcel.field(6), Some(&Value::IntArray(Some(vec![2, 3]))));

    let mut db = ManifestDb::new();
    db.add_package_apks(&base_p, &[abi_p.clone(), feat_p.clone()], 10192)
        .expect("ManifestDb::add_package_apks");
    let rec = db.packages.first().unwrap();
    assert!(rec
        .activities
        .iter()
        .any(|a| a.class == "dev.raydo.splitpkg.FeatureActivity"));
    assert!(rec
        .services
        .iter()
        .any(|s| s.class == "dev.raydo.splitpkg.FeatureService"));
    assert!(rec
        .receivers
        .iter()
        .any(|r| r.class == "dev.raydo.splitpkg.FeatureReceiver"));
    assert!(rec
        .providers
        .iter()
        .any(|p| p.authority == "dev.raydo.splitpkg.featprovider"));

    let lib_root = dir.join("libs");
    match install_package_paths(&base_p, &[abi_p, feat_p], &lib_root).unwrap() {
        NativeLibInstall::Installed { libs, .. } => {
            assert_eq!(libs, vec!["libsplitdemo.so"]);
        }
        other => panic!("expected Installed, got {other:?}"),
    }

    let _ = fs::remove_dir_all(&dir);
}
