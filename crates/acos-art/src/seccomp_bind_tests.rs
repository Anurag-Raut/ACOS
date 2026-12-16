use super::bind_guest_seccomp;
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
        "acos-seccomp-bind-{}-{}",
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

#[test]
fn primary_session_gets_seccomp_dir_and_inet_override_only() {
    let (_guard, root) = test_root();
    let mut sb = root.sandbox();
    bind_guest_seccomp(&mut sb, &root, true, None);
    let pairs = ro_pairs(&sb);
    assert!(has(&pairs, &root.data.join("seccomp"), "/data/seccomp"));
    assert!(has(
        &pairs,
        &root.data.join("seccomp").join(crate::seccomp::GUEST_BLOB_INET_HOST),
        crate::seccomp::GUEST_BLOB,
    ));
    assert!(!pairs
        .iter()
        .any(|(_, d)| d == "/data/seccomp/libacos_seccomp_guest.so"));
}

#[test]
fn primary_without_internet_skips_inet_override() {
    let (_guard, root) = test_root();
    let mut sb = root.sandbox();
    bind_guest_seccomp(&mut sb, &root, false, None);
    let pairs = ro_pairs(&sb);
    assert!(has(&pairs, &root.data.join("seccomp"), "/data/seccomp"));
    assert!(!has(
        &pairs,
        &root.data.join("seccomp").join(crate::seccomp::GUEST_BLOB_INET_HOST),
        crate::seccomp::GUEST_BLOB,
    ));
}

#[test]
fn zygote_gets_seccomp_dir_and_loadable_so_without_inet_override() {
    let (_guard, root) = test_root();
    let zygote_dir = root.data.join("zygote");
    fs::create_dir_all(zygote_dir.join("lib")).unwrap();
    fs::write(zygote_dir.join("lib/libacos_seccomp_guest.so"), b"x").unwrap();
    let mut sb = root.sandbox();
    bind_guest_seccomp(&mut sb, &root, true, Some(&zygote_dir));
    let pairs = ro_pairs(&sb);
    assert!(has(&pairs, &root.data.join("seccomp"), "/data/seccomp"));
    assert!(has(
        &pairs,
        &zygote_dir.join("lib/libacos_seccomp_guest.so"),
        "/data/seccomp/libacos_seccomp_guest.so",
    ));
    assert!(!has(
        &pairs,
        &root.data.join("seccomp").join(crate::seccomp::GUEST_BLOB_INET_HOST),
        crate::seccomp::GUEST_BLOB,
    ));
}
