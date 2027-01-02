use super::*;

fn scratch(tag: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.cache/arm64-auxv-tests")
        .join(format!("{}-{tag}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn write_cpuinfo(root: &Path, features: &str) {
    let etc = root.join("system/etc");
    fs::create_dir_all(&etc).unwrap();
    fs::write(
        etc.join("cpuinfo.arm64.txt"),
        format!("processor\t: 0\nFeatures\t: {features}\n"),
    )
    .unwrap();
}

fn auxv_pairs(path: &Path) -> Vec<(u64, u64)> {
    let data = fs::read(path).unwrap();
    data.chunks_exact(16)
        .map(|chunk| {
            (
                u64::from_ne_bytes(chunk[..8].try_into().unwrap()),
                u64::from_ne_bytes(chunk[8..].try_into().unwrap()),
            )
        })
        .collect()
}

#[test]
fn arm64_auxv_carries_hwcaps_and_omits_cpuid_when_absent() {
    let root = scratch("without-cpuid");
    write_cpuinfo(
        &root,
        "fp asimd evtstrm aes pmull sha1 sha2 crc32 atomics fphp asimdhp",
    );
    let path = write_arm64_auxv(&root, &root.join("run")).unwrap();
    let pairs = auxv_pairs(&path);
    assert_eq!(pairs.last(), Some(&(0, 0)));
    let value = |kind: u64| pairs.iter().find(|(k, _)| *k == kind).unwrap().1;
    assert_eq!(value(6), 4096);
    assert_eq!(value(16), 0x7ff);
    assert_eq!(value(16) & (1 << 11), 0);
    assert_eq!(value(17), 100);
    assert_eq!(value(26), 0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn arm64_auxv_sets_cpuid_when_cpuinfo_reports_it() {
    let root = scratch("with-cpuid");
    write_cpuinfo(&root, "fp asimd cpuid asimdrdm");
    let path = write_arm64_auxv(&root, &root.join("run")).unwrap();
    let pairs = auxv_pairs(&path);
    let hwcap = pairs.iter().find(|(k, _)| *k == 16).unwrap().1;
    assert_eq!(hwcap, (1 << 0) | (1 << 1) | (1 << 11) | (1 << 12));
    let _ = fs::remove_dir_all(&root);
}
