//! PERF-REL3c acceptance: a launch opens its source APK once.
//!
//! The ART launch reads one APK for its native-library install, for the manifest
//! facts (launcher, labels, budget, config changes) and for the package and
//! activity managers. This test runs that sequence against the built `hello-jni`
//! fixture (x86_64 native code) and checks the open counter after each step.
//!
//! One `#[test]` on purpose: the open counter and the caches are process-wide.

use std::fs;
use std::path::{Path, PathBuf};

use raydo_services::apk_facts::{clear_cache, launch_facts, open_count, open_shared, prime_from};
use raydo_services::atms::AtmsService;
use raydo_services::manifest_resolve::{launch_budget, launcher_activity};
use raydo_services::native_libs::{install_from, NativeLibInstall};
use raydo_services::pms::manifest_labels;
use raydo_services::ServiceHost;

const HELLO_JNI: &str = "fixtures/build/apps/hello-jni.apk";

fn repo(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

/// Seed the activity manager's component table the way the launcher does.
fn seed_atms(host: &mut ServiceHost, apk: &Path) {
    host.ensure("android.app.IActivityTaskManager")
        .expect("activity task manager")
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<AtmsService>())
        .expect("AtmsService")
        .seed_manifest_from_apk(apk)
        .expect("seed the component table");
}

/// Scratch under the cargo target dir (never /tmp).
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("launch-one-open")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_launch_opens_its_source_apk_once() {
    // Required fixture: a missing file fails loudly, it is never a skip.
    let fixture = repo(HELLO_JNI);
    assert!(
        fixture.is_file(),
        "required fixture missing: {} (fixtures/build is not in git; build the fixtures)",
        fixture.display()
    );
    let dir = scratch("hello-jni");
    let apk = dir.join("app.apk");
    fs::copy(&fixture, &apk).unwrap();
    let mut host = ServiceHost::standard();
    let mut late_host = ServiceHost::standard();
    clear_cache();

    let before = open_count();

    // Step 1: the launch's one open of the source APK.
    let source = open_shared(&apk).expect("open");
    assert_eq!(open_count(), before + 1, "the open itself");

    // Step 2: native-library install reads that open, it does not open again.
    let dest = dir.join("app-lib");
    let installed = install_from(&source, &apk, &dest).expect("install");
    match &installed {
        NativeLibInstall::Installed { libs, .. } => {
            assert!(
                libs.iter().any(|l| l == "libhellojni.so"),
                "x86_64 lib: {libs:?}"
            );
        }
        other => panic!("hello-jni must install its x86_64 lib, got {other:?}"),
    }
    assert_eq!(
        open_count(),
        before + 1,
        "install_from does not re-open the APK"
    );

    // Step 3: the facts are derived from the same open and cached.
    prime_from(&apk, &source);
    let launcher = launcher_activity(&apk).expect("launcher");
    assert!(!launcher.component.is_empty());
    launch_budget(&apk).expect("budget");
    manifest_labels(&apk).expect("labels");
    launch_facts(&apk).expect("facts");
    assert_eq!(
        open_count(),
        before + 1,
        "the whole launch opened the APK once"
    );

    // Step 4: the package and activity managers install from the same open.
    host.install_package_from_apk_as(&apk, Some("/data/app/app.apk"))
        .expect("install into the package manager");
    seed_atms(&mut host, &apk);
    assert!(host.package_uid("dev.acos.fixtures.hellojni").is_some());
    assert_eq!(
        open_count(),
        before + 1,
        "PMS and ATMS do not re-open the APK"
    );

    // Step 5: the cache keeps facts, not bytes. Once the launch drops its open,
    // facts still answer without a read...
    drop(source);
    assert_eq!(launcher_activity(&apk).unwrap(), launcher);
    assert_eq!(open_count(), before + 1, "facts outlive the open");

    // ...and a new shared open after that reads the file again.
    let again = open_shared(&apk).expect("reopen");
    assert_eq!(
        open_count(),
        before + 2,
        "no bytes were retained by the cache"
    );
    drop(again);

    // Negative twin: with no open held, each manager's read is counted.
    late_host
        .install_package_from_apk_as(&apk, None)
        .expect("install without a held open");
    assert_eq!(open_count(), before + 3, "the package manager read the file");
    seed_atms(&mut late_host, &apk);
    assert_eq!(open_count(), before + 4, "the activity manager read the file");
}
