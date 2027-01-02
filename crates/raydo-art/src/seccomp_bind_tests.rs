use super::{bind_guest_seccomp, zygote_network_refusal};
use crate::ArtRoot;
use std::fs;
use std::path::{Path, PathBuf};

struct TempTree(PathBuf);

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn test_root() -> (TempTree, ArtRoot) {
    let data = std::env::temp_dir().join(format!(
        "raydo-seccomp-bind-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(data.join("system/environ")).unwrap();
    fs::write(
        data.join("system/environ/classpath"),
        "export BOOTCLASSPATH /apex/a.jar:/system/framework/framework.jar\n\
         export DEX2OATBOOTCLASSPATH /apex/a.jar\n",
    )
    .unwrap();
    fs::create_dir_all(data.join("seccomp")).unwrap();
    for f in ["seccomp.bpf", "seccomp-inet.bpf", "libacos_seccomp_guest.so"] {
        fs::write(data.join("seccomp").join(f), b"x").unwrap();
    }
    let root = ArtRoot {
        repo_root: data.clone(),
        sysroot: data.join("sysroot"),
        data: data.clone(),
        modules: Vec::new(),
    };
    (TempTree(data), root)
}

fn ro_pairs(sb: &crate::Sandbox<'_>) -> Vec<(String, String)> {
    let argv: Vec<String> = sb
        .command("/system/bin/prog", &[])
        .expect("argv")
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    let mut pairs = Vec::new();
    let mut i = 0;
    while i + 2 < argv.len() {
        if argv[i] == "--ro-bind" {
            pairs.push((argv[i + 1].clone(), argv[i + 2].clone()));
            i += 3;
        } else {
            i += 1;
        }
    }
    pairs
}

fn has(pairs: &[(String, String)], src: &Path, dst: &str) -> bool {
    pairs
        .iter()
        .any(|(s, d)| Path::new(s) == src && d == dst)
}

struct NetProfile(raydo_services::module::Profile);

impl NetProfile {
    fn new(profile: raydo_services::module::Profile) -> Self {
        let prev = raydo_services::network::profile();
        raydo_services::network::set_profile(profile);
        Self(prev)
    }
}

impl Drop for NetProfile {
    fn drop(&mut self) {
        raydo_services::network::set_profile(self.0);
    }
}

fn zygote_dir(root: &ArtRoot) -> PathBuf {
    let dir = root.data.join("zygote");
    fs::create_dir_all(dir.join("lib")).unwrap();
    fs::write(dir.join("lib/libacos_seccomp_guest.so"), b"x").unwrap();
    dir
}

fn binds_inet(root: &ArtRoot, primary_internet: bool, zygote: bool) -> Vec<(String, String)> {
    let mut sb = root.sandbox();
    let dir = zygote.then(|| zygote_dir(root));
    bind_guest_seccomp(&mut sb, root, primary_internet, dir.as_deref());
    ro_pairs(&sb)
}

fn has_inet(root: &ArtRoot, pairs: &[(String, String)]) -> bool {
    has(
        pairs,
        &root.data.join("seccomp").join(crate::seccomp::GUEST_BLOB_INET_HOST),
        crate::seccomp::GUEST_BLOB,
    )
}

#[test]
fn seccomp_inet_blob_matrix() {
    use raydo_services::module::Profile;
    let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_guard, root) = test_root();

    let _off = NetProfile::new(Profile::Off);
    let pairs = binds_inet(&root, true, false);
    assert!(has(&pairs, &root.data.join("seccomp"), "/data/seccomp"));
    assert!(has_inet(&root, &pairs));
    assert!(!pairs
        .iter()
        .any(|(_, d)| d == "/data/seccomp/libacos_seccomp_guest.so"));

    let pairs = binds_inet(&root, true, true);
    assert!(has(&pairs, &root.data.join("seccomp"), "/data/seccomp"));
    assert!(has(
        &pairs,
        &zygote_dir(&root).join("lib/libacos_seccomp_guest.so"),
        "/data/seccomp/libacos_seccomp_guest.so",
    ));
    assert!(!has_inet(&root, &pairs));

    drop(_off);
    let _real = NetProfile::new(Profile::Real);
    let pairs = binds_inet(&root, true, false);
    assert!(has_inet(&root, &pairs));

    let pairs = binds_inet(&root, true, true);
    assert!(!has_inet(&root, &pairs));

    let pairs = binds_inet(&root, false, false);
    assert!(!has_inet(&root, &pairs));
}

#[test]
fn zygote_online_keeps_deny_blob() {
    use raydo_services::module::Profile;
    let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_guard, root) = test_root();
    let _real = NetProfile::new(Profile::Real);
    let pairs = binds_inet(&root, false, true);
    assert!(!has_inet(&root, &pairs));
}

#[test]
fn zygote_network_refusal_matrix() {
    assert!(!zygote_network_refusal(false, false));
    assert!(!zygote_network_refusal(false, true));
    assert!(!zygote_network_refusal(true, false));
    assert!(zygote_network_refusal(true, true));
}
