//! Deferred Landlock filesystem confinement for the ART guest (S6).
//!
//! `results/art-runtime/S1-sandbox-review.md` §5 #6 asked for a Landlock
//! ruleset applied to the guest *after* bwrap's mounts. S5 deferred it because
//! there was no in-guest hook and no exported policy. S6 closes both:
//!
//! * the policy is assembled by **`raydo-sandbox`** (`landlock_guest_plan`), so
//!   there is still exactly one Landlock policy in the tree (ADR-0022);
//! * the plan is written next to the seccomp guard artefacts in
//!   `<data>/seccomp/`, which every filtered run already binds read-only at
//!   `/data/seccomp`;
//! * the freestanding preload constructor in [`crate::seccomp`] applies it with
//!   the raw syscalls (`landlock_create_ruleset` → `landlock_add_rule` →
//!   `landlock_restrict_self`) *before* it installs the seccomp filter, i.e.
//!   after bionic has loaded and before ART's `main` or any JNI code runs.
//!
//! ## What the ruleset says
//!
//! * `handled_access_fs` is the full ABI mask from `raydo-sandbox`, so every
//!   write-class right (`WRITE_FILE`, `REMOVE_*`, `MAKE_*`, `REFER`,
//!   `TRUNCATE`, `IOCTL_DEV`) is handled — a right that is handled and not
//!   granted is **denied**.
//! * The only read-only root is `/` (the guest's own mount view): ART needs to
//!   read `/system`, `/apex`, `/data/system`, `/data/app`, `/data/img`,
//!   `/linkerconfig`, `/proc`, `/sys` and `/dev` and there is nothing host-side
//!   under it — bwrap already made that view minimal and read-only where it
//!   matters.
//! * Writes are granted **only** on the per-run root's writable binds plus the
//!   device nodes a process legitimately writes (`/dev/null`, `/dev/zero`,
//!   `/dev/*random`, `/dev/full`, `/dev/tty`) and `/dev/socket` (logd). Writing
//!   anywhere else in the guest — `/data` itself, `/data/system`,
//!   `/data/local/tmp`, `/linkerconfig`, `/system`, `/` — now returns `EACCES`
//!   even though DAC would have allowed it.
//!
//! ## Fail closed, with one documented fallback
//!
//! The kernel Landlock ABI is probed on the **host** (`raydo_sandbox::landlock_abi`)
//! and again inside the guest by the applier:
//!
//! * ABI present ⇒ the plan is mandatory. A missing/unreadable plan, a failed
//!   `create_ruleset`/`add_rule`/`restrict_self`, or a constructor that exits
//!   before logging `OK landlock=active` **fails the run**
//!   (`Error::LandlockUnavailable`, stable code `LANDLOCK_UNAVAILABLE`). The
//!   layer ships in the same guard bundle as the seccomp filter, but it is a
//!   distinct failure: filesystem confinement, not syscall filtering.
//! * ABI absent (kernel < 5.13 or Landlock not in the LSM list) ⇒ no plan is
//!   written; the applier logs `SKIP landlock=kernel-unsupported` and the run
//!   proceeds on the S2–S4 namespace/mount view, whose write surface is already
//!   per-run. This is the documented fallback: the report says the layer is
//!   inactive rather than pretending it was applied.
//!
//! Denials are `EACCES`, like the seccomp filter's: Landlock has no audit
//! channel without `CAP_SYS_ADMIN` in the initial user namespace. The applied
//! ruleset (paths and masks) is in the run's evidence file, and the audit
//! procedure in `results/art-runtime/S6.md` establishes that a normal run never
//! needs a denied path.
//!
//! Scopes (ABI ≥ 6 signal/abstract-socket confinement) are deliberately *not*
//! enabled for the guest: bionic installs its own signal handlers after
//! constructors, and the guest pid namespace plus the seccomp `kill`/`tkill`
//! denial already bound signalling. Recorded as a residual in S6.md.

use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// File name of the plan inside `<data>/seccomp` (also `/data/seccomp` in the
/// guest, which every filtered run already binds read-only).
pub const PLAN_FILE: &str = "landlock.plan";

/// Guest path the applier reads.
pub const GUEST_PLAN: &str = "/data/seccomp/landlock.plan";

/// Read roots: the guest's whole mount view. ART's boot classpath, APEX
/// payloads, boot image, linkerconfig, `/proc`, `/sys` and `/dev` are all read
/// from here; bwrap has already removed everything host-side that is not part
/// of this view.
pub const READ_ONLY_ROOTS: &[&str] = &["/"];

/// The only writable roots: the per-run `/data` binds (S4) and the device
/// nodes a process writes.
pub const READ_WRITE_ROOTS: &[&str] = &[
    "/data/dalvik-cache",
    "/data/misc",
    "/data/tmp",
    "/data/out",
    "/data/task",
    "/data/app-data",
    "/data/session",
    "/dev/socket",
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
    "/dev/tty",
];

/// Write (or, on a kernel without Landlock, remove) the guest plan in
/// `dir` (the `<data>/seccomp` directory).
///
/// Returns `Ok(false)` when Landlock is absent on this kernel: the caller
/// records the documented fallback. Any other failure is an error — a kernel
/// that supports Landlock must get the layer.
pub fn write_plan(dir: &Path) -> Result<bool> {
    let plan_path = dir.join(PLAN_FILE);
    if raydo_sandbox::landlock_abi().is_none() {
        // Kernel without Landlock: remove a stale plan so a run never claims a
        // layer the kernel cannot enforce (the applier also checks itself).
        match std::fs::remove_file(&plan_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(Error::Io(e));
            }
        }
        return Ok(false);
    }
    let bytes =
        raydo_sandbox::landlock_guest_plan(READ_ONLY_ROOTS, READ_WRITE_ROOTS).map_err(|e| {
            Error::LandlockUnavailable(format!("cannot assemble the guest ruleset: {e}"))
        })?;
    // H17: this file is bind-mounted read-only into every guest of the cohort and
    // read by the guard constructor at start. Rewriting it in place could hand a
    // starting guest an empty file (`ERR landlock=plan-missing`, exit 126), so it
    // is published atomically.
    crate::publish_atomic(&plan_path, &bytes)?;
    Ok(true)
}

/// Validate one extra read-write guest path added by a scoped per-run plan.
///
/// A per-run plan may only widen the default root list with the package's
/// `files`/`cache` directories under `/storage/emulated/0/Android/data/<pkg>`,
/// the FUSE mount of shared storage, whose server checks every operation, or one
/// DRM render node. Anything else is refused rather than silently
/// granting a broader writable root.
fn validate_scoped_root(root: &str) -> Result<()> {
    if root == "/storage/emulated/0" {
        return Ok(());
    }
    if root.starts_with("/storage/emulated/0/Android/data/") {
        let rest = &root["/storage/emulated/0/Android/data/".len()..];
        let mut parts = rest.split('/');
        let package = parts.next().unwrap_or("");
        let leaf = parts.next().unwrap_or("");
        let extra = parts.next();
        let package_ok = !package.is_empty()
            && package != "."
            && package != ".."
            && package
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if package_ok && matches!(leaf, "files" | "cache") && extra.is_none() {
            return Ok(());
        }
        return Err(Error::Layout(format!(
            "{root:?} is not a package files/cache storage root; refusing to widen the guest's Landlock plan"
        )));
    }
    if crate::gles::valid_render_node(root) {
        return Ok(());
    }
    Err(Error::Layout(format!(
        "{root:?} is not an allowed per-run Landlock root; refusing to widen the guest's Landlock plan"
    )))
}

fn write_scoped_plan_named(
    dir: &Path,
    name: &str,
    extra_rw: &[String],
    render_node: Option<&Path>,
) -> Result<Option<PathBuf>> {
    if raydo_sandbox::landlock_abi().is_none() {
        return Ok(None);
    }
    let mut rw: Vec<String> = READ_WRITE_ROOTS.iter().map(|s| (*s).to_string()).collect();
    for root in extra_rw {
        validate_scoped_root(root)?;
        rw.push(root.clone());
    }
    if let Some(render_node) = render_node {
        let node = render_node.to_string_lossy().to_string();
        validate_scoped_root(&node)?;
        rw.push(node);
    }
    let rw_refs: Vec<&str> = rw.iter().map(String::as_str).collect();
    let bytes = raydo_sandbox::landlock_guest_plan(READ_ONLY_ROOTS, &rw_refs)
        .map_err(|e| Error::LandlockUnavailable(format!("cannot assemble the scoped ruleset: {e}")))?;
    std::fs::create_dir_all(dir)?;
    let path = dir.join(name);
    crate::publish_atomic(&path, &bytes)?;
    Ok(Some(path))
}

/// Write a per-run Landlock plan that adds only the package-scoped storage
/// roots and/or one render node on top of the default policy.
///
/// The plan is published atomically in `dir` and bound over
/// `/data/seccomp/landlock.plan` for that run only. `Ok(None)` on a kernel
/// without Landlock (nothing to widen).
pub fn write_scoped_plan(
    dir: &Path,
    extra_rw: &[String],
    render_node: Option<&Path>,
) -> Result<Option<PathBuf>> {
    write_scoped_plan_named(dir, "landlock.run.plan", extra_rw, render_node)
}

/// GPUSPIKE: the plan for a run that opted into a host-GPU provider, written
/// next to the default plan as `landlock.gpu.<node>.plan` and bound over
/// `/data/seccomp/landlock.plan` for **that run only**.
///
/// It is the default plan plus exactly one extra read-write root, the DRM
/// render node (`/dev/dri/renderD<N>`): `WRITE_FILE` + `IOCTL_DEV` are what
/// `open(O_RDWR)` and every `DRM_IOCTL_*` need, and without them the guest's
/// Mesa logs `failed to open /dev/dri/renderD129: Permission denied` and falls
/// back to llvmpipe (measured, `results/handoff/GPUSPIKE/p1`). The default
/// plan, and therefore every run without the flag, is unchanged.
///
/// `Ok(None)` when this kernel has no Landlock (nothing to widen).
pub fn write_gpu_plan(dir: &Path, render_node: &Path) -> Result<Option<PathBuf>> {
    if raydo_sandbox::landlock_abi().is_none() {
        return Ok(None);
    }
    let node = render_node.to_string_lossy().to_string();
    if !crate::gles::valid_render_node(&node) {
        return Err(Error::Layout(format!(
            "{node:?} is not /dev/dri/renderD<N>; refusing to widen the guest's Landlock plan"
        )));
    }
    let base = node.rsplit('/').next().unwrap_or("renderD").to_string();
    write_scoped_plan_named(
        dir,
        &format!("landlock.gpu.{base}.plan"),
        &[],
        Some(render_node),
    )
}

/// Require the applier's evidence in a finished run's guard log.
///
/// `OK landlock=active abi=N rules=M` means the kernel accepted the ruleset;
/// `SKIP landlock=kernel-unsupported` is the only accepted absence (the
/// documented fallback for a kernel without Landlock). Anything else fails the
/// run, because on a kernel that supports Landlock the layer is mandatory.
pub fn require_from_log(text: &str, log_path: &Path) -> Result<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("OK landlock=active") || line.starts_with("SKIP landlock=") {
            return Ok(line.to_string());
        }
    }
    Err(Error::LandlockUnavailable(format!(
        "the guest Landlock ruleset is not proven in {}; \
         a kernel with Landlock must apply it or the run is refused",
        log_path.display()
    )))
}

/// The plan text, for diagnostics/tests (empty when Landlock is unsupported).
pub fn plan_preview() -> Result<String> {
    if raydo_sandbox::landlock_abi().is_none() {
        return Ok(String::new());
    }
    let bytes = raydo_sandbox::landlock_guest_plan(READ_ONLY_ROOTS, READ_WRITE_ROOTS)
        .map_err(|e| Error::LandlockUnavailable(e.to_string()))?;
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gpu_plan_adds_exactly_the_render_node_and_nothing_else() {
        if raydo_test_support::require_prereq(
            raydo_sandbox::landlock_abi().is_some(),
            "the_gpu_plan_adds_exactly_the_render_node_and_nothing_else",
            "this kernel has no Landlock (landlock_abi() is None)",
        )
        .is_none()
        {
            return;
        }
        let dir = std::env::temp_dir().join(format!("raydo-gpu-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = write_gpu_plan(&dir, Path::new("/dev/dri/renderD129"))
            .expect("plan")
            .expect("landlock present");
        assert!(path.ends_with("landlock.gpu.renderD129.plan"), "{path:?}");
        let gpu = std::fs::read_to_string(&path).expect("read");
        let base = plan_preview().expect("default plan");
        let rw = |t: &str| -> Vec<String> {
            t.lines()
                .filter_map(|l| l.strip_prefix("rw "))
                .map(|l| l.splitn(2, ' ').nth(1).unwrap_or("").to_string())
                .collect()
        };
        let (g, b) = (rw(&gpu), rw(&base));
        assert!(g.contains(&"/dev/dri/renderD129".to_string()), "{g:?}");
        assert_eq!(g.len(), b.len() + 1, "exactly one extra root: {g:?} vs {b:?}");
        assert!(!b.contains(&"/dev/dri/renderD129".to_string()), "default plan must not grant it");
        // Never a card node (modesetting), never a directory.
        assert!(write_gpu_plan(&dir, Path::new("/dev/dri/card0")).is_err());
        assert!(write_gpu_plan(&dir, Path::new("/dev/dri")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_grants_writes_only_on_the_per_run_roots() {
        if raydo_sandbox::landlock_abi().is_none() {
            raydo_test_support::require_prereq(
                false,
                "landlock plan test",
                "this kernel has no Landlock — run on a kernel with Landlock, or set \
                 RAYDO_ALLOW_ART_SKIP=1 for a counted skip",
            );
            return;
        }
        let text = plan_preview().expect("plan");
        assert!(text.starts_with("raydo-landlock 1\n"), "{text}");
        assert!(text.contains("ro "), "there is a read-only root: {text}");
        let rw: Vec<&str> = text
            .lines()
            .filter_map(|l| l.strip_prefix("rw ").and_then(|r| r.splitn(2, ' ').nth(1)))
            .collect();
        assert!(
            rw.contains(&"/data/out"),
            "the run's out dir is writable: {rw:?}"
        );
        assert!(rw.contains(&"/data/task"), "{rw:?}");
        // The escape targets are *not* writable roots.
        for forbidden in [
            "/",
            "/data",
            "/data/system",
            "/data/local/tmp",
            "/linkerconfig",
            "/system",
            "/proc",
        ] {
            assert!(
                !rw.contains(&forbidden),
                "{forbidden} must not be writable: {rw:?}"
            );
        }
    }

    /// E1: a Landlock failure carries `LANDLOCK_UNAVAILABLE`, not the seccomp
    /// family's `SECCOMP_UNAVAILABLE`; the two layers are distinguishable.
    #[test]
    fn landlock_failure_has_its_own_code() {
        let err = Error::LandlockUnavailable("plan missing".into());
        assert_eq!(err.to_string(), "LANDLOCK_UNAVAILABLE: plan missing");
        assert!(!err.to_string().contains("SECCOMP_UNAVAILABLE"));
    }

    #[test]
    fn fallback_is_only_accepted_as_an_explicit_skip() {
        let p = Path::new("/nonexistent/landlock.log");
        assert!(require_from_log("OK landlock=active abi=10 rules=9\n", p).is_ok());
        assert!(require_from_log("SKIP landlock=kernel-unsupported\n", p).is_ok());
        assert!(require_from_log("OK guard=active insns=82\n", p).is_err());
        assert!(require_from_log("ERR landlock=restrict errno=1\n", p).is_err());
        assert!(require_from_log("", p).is_err());
    }

    #[test]
    fn scoped_plan_grants_only_package_storage_roots() {
        if raydo_test_support::require_prereq(
            raydo_sandbox::landlock_abi().is_some(),
            "scoped_plan_grants_only_package_storage_roots",
            "this kernel has no Landlock (landlock_abi() is None)",
        )
        .is_none()
        {
            return;
        }
        let dir = std::env::temp_dir().join(format!("raydo-scoped-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let files = "/storage/emulated/0/Android/data/com.example.a/files".to_string();
        let cache = "/storage/emulated/0/Android/data/com.example.a/cache".to_string();
        let path = write_scoped_plan(&dir, &[files.clone(), cache.clone()], None)
            .expect("plan")
            .expect("landlock present");
        let text = std::fs::read_to_string(&path).expect("read plan");
        let rw: Vec<&str> = text
            .lines()
            .filter_map(|l| l.strip_prefix("rw ").and_then(|r| r.splitn(2, ' ').nth(1)))
            .collect();
        assert!(rw.contains(&files.as_str()), "{rw:?}");
        assert!(rw.contains(&cache.as_str()), "{rw:?}");
        assert!(rw.contains(&"/data/out"), "{rw:?}");
        assert!(
            !rw.iter().any(|r| r.contains("com.example.b")),
            "sibling package must never be granted: {rw:?}"
        );
        assert!(
            !rw.contains(&"/storage"),
            "the volume parent must never be writable: {rw:?}"
        );
        assert!(
            write_scoped_plan(&dir, &["/storage/emulated/0".into()], None).is_ok(),
            "the shared storage mount is allowed: its server checks every operation"
        );
        for bad in [
            "/storage",
            "/storage/emulated",
            "/storage/emulated/0/Download",
            "/storage/emulated/0/Android/data/com.example.a",
            "/storage/emulated/0/Android/data/com.example.a/other",
            "/storage/emulated/0/Android/data/../files",
            "/data/../storage",
            "/dev/dri/card0",
        ] {
            assert!(
                write_scoped_plan(&dir, &[bad.to_string()], None).is_err(),
                "{bad} must be refused"
            );
        }
        // A render node is allowed only in its exact renderD<N> form.
        let gpu = write_scoped_plan(&dir, &[files.clone()], Some(Path::new("/dev/dri/renderD129")))
            .expect("gpu plan")
            .expect("landlock present");
        let gpu_text = std::fs::read_to_string(gpu).expect("read gpu plan");
        assert!(gpu_text.contains("rw "), "{gpu_text}");
        assert!(gpu_text.contains(" /dev/dri/renderD129\n"), "{gpu_text}");
        assert!(write_scoped_plan(&dir, &[], Some(Path::new("/dev/dri/card0"))).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn landlock_enforcement_child_helper() {
        if std::env::var_os("RAYDO_LL_CHILD").is_none() {
            return;
        }
        use std::io::Write as _;
        use std::path::PathBuf;

        let env_path = |key: &str| {
            PathBuf::from(
                std::env::var_os(key)
                    .unwrap_or_else(|| panic!("child env {key} missing")),
            )
        };
        let view_a = env_path("RAYDO_LL_VIEW_A");
        let files_a = env_path("RAYDO_LL_FILES_A");
        let cache_a = env_path("RAYDO_LL_CACHE_A");
        let parent_a = env_path("RAYDO_LL_PARENT_A");
        let sibling = env_path("RAYDO_LL_SIBLING");
        let session_b = env_path("RAYDO_LL_SESSION_B");

        let mut profile = raydo_sandbox::ConfineProfile::default();
        profile.read_only_paths = vec![view_a.clone()];
        profile.read_write_paths = vec![files_a.clone(), cache_a.clone()];
        profile.required = vec![
            raydo_sandbox::Layer::NoNewPrivs,
            raydo_sandbox::Layer::Landlock,
        ];
        if let Err(error) = raydo_sandbox::confine(&profile) {
            println!("confine=error:{error}");
            let _ = std::io::stdout().flush();
            std::process::exit(2);
        }

        let mut failed = false;
        let mut check = |name: &str, expected_ok: bool, result: std::io::Result<()>| {
            match (result, expected_ok) {
                (Ok(()), true) => println!("{name}=ok"),
                (Ok(()), false) => {
                    println!("{name}=unexpected-ok");
                    failed = true;
                }
                (Err(error), true) => {
                    println!("{name}=unexpected-error:{error:?}");
                    failed = true;
                }
                (Err(error), false) => {
                    let denied = error.raw_os_error() == Some(libc::EACCES);
                    println!(
                        "{name}={}:{}",
                        if denied { "denied" } else { "unexpected-error" },
                        error.raw_os_error().unwrap_or(-1)
                    );
                    if !denied {
                        failed = true;
                    }
                }
            }
        };

        check(
            "allowed_read",
            true,
            std::fs::read(files_a.join("allowed.txt"))
                .and_then(|b| {
                    if b == b"allowed" {
                        Ok(())
                    } else {
                        Err(std::io::Error::other("unexpected content"))
                    }
                }),
        );
        check(
            "allowed_write_files",
            true,
            std::fs::write(files_a.join("written.txt"), b"ok"),
        );
        check(
            "allowed_write_cache",
            true,
            std::fs::write(cache_a.join("written.txt"), b"ok"),
        );
        check(
            "parent_write",
            false,
            std::fs::write(parent_a.join("parent.txt"), b"no"),
        );
        check("sibling_read", false, {
            std::fs::read(sibling.join("secret.txt")).map(|_| ())
        });
        check("sibling_list", false, {
            std::fs::read_dir(&sibling).and_then(|mut it| {
                it.next().transpose().map(|_| ())
            })
        });
        check("link_read", false, {
            std::fs::read(files_a.join("escape_sibling.txt")).map(|_| ())
        });
        check("link_write", false, {
            std::fs::write(files_a.join("escape_parent.txt").join("parent.txt"), b"no")
        });
        check("cross_session_read", false, {
            std::fs::read(session_b.join("secret.txt")).map(|_| ())
        });
        check("cross_session_write", false, {
            std::fs::write(session_b.join("pwned.txt"), b"no")
        });

        let _ = std::io::stdout().flush();
        std::process::exit(if failed { 1 } else { 0 });
    }

    #[test]
    fn real_landlock_denies_parent_sibling_link_and_cross_session_access() {
        if raydo_test_support::require_prereq(
            raydo_sandbox::landlock_abi().is_some(),
            "real_landlock_denies_parent_sibling_link_and_cross_session_access",
            "this kernel has no Landlock (landlock_abi() is None)",
        )
        .is_none()
        {
            return;
        }
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        use std::os::unix::fs::symlink;
        use std::process::Command;

        let root = std::env::temp_dir().join(format!(
            "raydo-landlock-enforce-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let make_private = |path: &Path| {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(path)
                .unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        let app_a = root.join("session-a/app-data");
        make_private(&app_a);
        let storage_a = crate::session_data::provision_package_storage(&app_a, "com.example.a")
            .expect("provision package a")
            .commit();
        let sibling =
            crate::session_data::provision_package_storage(&app_a, "com.example.sibling")
                .expect("provision sibling")
                .commit();
        let app_b = root.join("session-b/app-data");
        make_private(&app_b);
        let storage_b = crate::session_data::provision_package_storage(&app_b, "com.example.a")
            .expect("provision session b")
            .commit();

        std::fs::write(storage_a.files.join("allowed.txt"), b"allowed").unwrap();
        std::fs::write(sibling.files.join("secret.txt"), b"sibling-secret").unwrap();
        std::fs::write(storage_b.files.join("secret.txt"), b"session-b-secret").unwrap();
        let parent_a = storage_a.view_root.join("Android/data/com.example.a");
        symlink(
            sibling.files.join("secret.txt"),
            storage_a.files.join("escape_sibling.txt"),
        )
        .unwrap();
        symlink(&parent_a, storage_a.files.join("escape_parent.txt")).unwrap();

        // DAC permits writes in every directory the confined child will probe;
        // only the Landlock profile is expected to deny them.
        std::fs::write(parent_a.join("dac-probe"), b"x").unwrap();
        std::fs::remove_file(parent_a.join("dac-probe")).unwrap();
        std::fs::write(sibling.files.join("dac-probe"), b"x").unwrap();
        std::fs::remove_file(sibling.files.join("dac-probe")).unwrap();

        let exe = std::env::current_exe().expect("current test binary");
        let output = Command::new(exe)
            .arg("--exact")
            .arg("landlock::tests::landlock_enforcement_child_helper")
            .arg("--nocapture")
            .arg("--test-threads=1")
            .env("RAYDO_LL_CHILD", "1")
            .env("RAYDO_LL_VIEW_A", &storage_a.view_root)
            .env("RAYDO_LL_FILES_A", &storage_a.files)
            .env("RAYDO_LL_CACHE_A", &storage_a.cache)
            .env("RAYDO_LL_PARENT_A", &parent_a)
            .env("RAYDO_LL_SIBLING", &sibling.files)
            .env("RAYDO_LL_SESSION_B", &storage_b.files)
            .output()
            .expect("spawn confined child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "confined child failed: status={:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        );
        for expected in [
            "allowed_read=ok",
            "allowed_write_files=ok",
            "allowed_write_cache=ok",
            "parent_write=denied:13",
            "sibling_read=denied:13",
            "sibling_list=denied:13",
            "link_read=denied:13",
            "link_write=denied:13",
            "cross_session_read=denied:13",
            "cross_session_write=denied:13",
        ] {
            assert!(
                stdout.contains(expected),
                "missing {expected:?} in child output:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        assert!(!parent_a.join("parent.txt").exists(), "parent write leaked");
        assert!(
            !sibling.files.join("parent.txt").exists(),
            "sibling write leaked"
        );
        assert!(
            !storage_b.files.join("pwned.txt").exists(),
            "cross-session write leaked"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
