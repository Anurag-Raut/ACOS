//! `pm` and the device's package store.
//!
//! An installed APK is a Host file. A Session installs its whole package set when
//! it starts, so the store is read at `am start`.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use raydo_apk::manifest::Manifest;
use raydo_services::ams::ManifestDb;
use raydo_services::permissions::PermissionStore;
use serde_json::json;

use super::shell::{Output, Shell};
use super::{am, files, AdbBackend, Device};

/// The device's API level.
const SDK: u32 = 34;
/// `PackageManagerService.MIN_INSTALLABLE_TARGET_SDK` of API 34.
const MIN_TARGET_SDK: u32 = 23;
const MAX_APK_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// The uids are only names here: the Session gives its packages their own.
const FIRST_UID: i32 = 10_000;

/// One stored split APK belonging to an installed package.
#[derive(Debug, Clone)]
pub(super) struct StoredSplit {
    pub(super) name: String,
    pub(super) path: PathBuf,
    pub(super) guest_path: String,
}

/// One in-progress `pm install-create` staging session.
pub(super) struct InstallSession {
    pub(super) dir: PathBuf,
    pub(super) options: InstallOptions,
    pub(super) staged: Vec<(String, PathBuf)>,
}

/// One installed app.
pub(super) struct Package {
    pub(super) name: String,
    pub(super) apk: PathBuf,
    pub(super) splits: Vec<StoredSplit>,
    /// The APK belongs to this device's store, not to the agent that launched it.
    stored: bool,
    pub(super) manifest: Manifest,
    pub(super) primary_cpu_abi: Option<String>,
    signers: Vec<Vec<u8>>,
    /// Runtime permissions the next launch starts with.
    pub(super) granted: BTreeSet<String>,
    /// Runtime permissions taken back with `pm revoke`.
    pub(super) revoked: BTreeSet<String>,
}

impl Package {
    /// The path the guest sees.
    pub(super) fn guest_path(&self) -> String {
        let name = self.apk.file_name().unwrap_or_default().to_string_lossy();
        format!("/data/app/{name}")
    }

    pub(super) fn split_paths(&self) -> Vec<PathBuf> {
        self.splits.iter().map(|s| s.path.clone()).collect()
    }

    pub(super) fn all_guest_paths(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(1 + self.splits.len());
        out.push(self.guest_path());
        for split in &self.splits {
            out.push(split.guest_path.clone());
        }
        out
    }

    pub(super) fn debuggable(&self) -> bool {
        self.manifest.application.debuggable == Some(true)
    }

    pub(super) fn requests(&self, permission: &str) -> bool {
        self.manifest.uses_permissions.iter().any(|used| used.name == permission)
    }

    pub(super) fn signatures(&self) -> &[Vec<u8>] {
        &self.signers
    }
}

impl Device {
    /// Note a package the session was launched with.
    pub(super) fn record_package(&self, apk: &Path) -> Result<(), String> {
        self.record_package_with_splits(apk, &[])
    }

    /// Note a package (and any splits) the session was launched with.
    pub(super) fn record_package_with_splits(
        &self,
        apk: &Path,
        split_paths: &[PathBuf],
    ) -> Result<(), String> {
        let mut state = self.state();
        if state
            .packages
            .iter()
            .any(|package| package.apk == apk && package.split_paths() == split_paths)
        {
            return Ok(());
        }
        let opened = raydo_services::apk_facts::open_shared(apk)?;
        let mut manifest = opened.manifest().map_err(|e| e.to_string())?;
        raydo_apk::validate_package_name(&manifest.package)
            .map_err(|e| format!("Invalid manifest package: {e}"))?;
        if let Some(split) = manifest.split.as_deref() {
            raydo_apk::validate_split_name(split)
                .map_err(|e| format!("Invalid manifest split: {e}"))?;
        }
        let mut splits = Vec::with_capacity(split_paths.len());
        for split_path in split_paths {
            let split_opened = raydo_services::apk_facts::open_shared(split_path)?;
            let split_manifest = split_opened.manifest().map_err(|e| e.to_string())?;
            raydo_apk::validate_package_name(&split_manifest.package)
                .map_err(|e| format!("Invalid manifest package: {e}"))?;
            if let Some(split) = split_manifest.split.as_deref() {
                raydo_apk::validate_split_name(split)
                    .map_err(|e| format!("Invalid manifest split: {e}"))?;
            }
            let split_name = split_manifest
                .split
                .clone()
                .unwrap_or_else(|| {
                    split_path
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string()
                });
            merge_manifest_metadata(&mut manifest, &split_manifest);
            splits.push(StoredSplit {
                guest_path: format!("/data/app/split_{split_name}.apk"),
                name: split_name,
                path: split_path.clone(),
            });
        }
        let policy = crate::root::abi_policy();
        let mut abis: BTreeSet<String> = opened.native_abis().into_iter().collect();
        for split_path in split_paths {
            if let Ok(split_opened) = raydo_services::apk_facts::open_shared(split_path) {
                abis.extend(split_opened.native_abis());
            }
        }
        let abi_list: Vec<String> = abis.into_iter().collect();
        let primary_cpu_abi = policy.select(&abi_list);
        let package = Package {
            name: manifest.package.clone(),
            apk: apk.to_path_buf(),
            splits,
            stored: false,
            manifest,
            primary_cpu_abi,
            signers: opened.signing_certificates.clone(),
            granted: BTreeSet::new(),
            revoked: BTreeSet::new(),
        };
        state.packages.retain(|other| other.name != package.name);
        state.packages.push(package);
        Ok(())
    }

    /// Stop the running app and keep its log and data. `false` when none ran.
    pub(super) fn stop_guest(&self) -> Result<bool, String> {
        let engine = self.backend()?;
        let id = self.session_id();
        self.keep_granted_permissions(&engine, &id);
        let Some((token, log)) = engine.park_guest(&id)? else {
            return Ok(false);
        };
        self.state().log.archive(&token, log);
        Ok(true)
    }

    /// Carry the runtime permissions that were granted while the app ran (its
    /// permission dialog, an agent) over to the next launch, as a device does.
    fn keep_granted_permissions(&self, engine: &Arc<dyn AdbBackend>, id: &str) {
        let Ok(table) = engine.service_op(
            id,
            json!({
                "op": "ctl", "id": raydo_services::modules::permissions::MODULE_ID,
                "ctl_op": "state",
            }),
        ) else {
            return;
        };
        let granted: Vec<&str> = table["permissions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["granted"] == json!(true))
            .filter_map(|row| row["permission"].as_str())
            .filter(|name| PermissionStore::is_dangerous(name))
            .collect();
        for package in &mut self.state().packages {
            let wanted: Vec<String> = granted
                .iter()
                .filter(|name| package.requests(name))
                .map(|name| (*name).to_string())
                .collect();
            for name in wanted {
                package.revoked.remove(&name);
                package.granted.insert(name);
            }
        }
    }

    /// Whether the running guest was started with `package` installed.
    pub(super) fn runs(&self, package: &str) -> Result<bool, String> {
        let engine = self.backend()?;
        let id = self.session_id();
        let Some(guest) = engine.guest_view(&id) else {
            return Ok(false);
        };
        let state = self.state();
        Ok(state
            .packages
            .iter()
            .any(|known| known.name == package && guest.apks.contains(&known.apk)))
    }

    /// The manifests of every installed package, for intent resolution.
    pub(super) fn manifests(&self) -> Result<ManifestDb, String> {
        let packages: Vec<(PathBuf, Vec<PathBuf>)> = self
            .state()
            .packages
            .iter()
            .map(|package| (package.apk.clone(), package.split_paths()))
            .collect();
        let mut db = ManifestDb::new();
        for (index, (apk, splits)) in packages.iter().enumerate() {
            db.add_package_apks(apk, splits, FIRST_UID + index as i32)
                .map_err(|e| e.to_string())?;
        }
        Ok(db)
    }

    /// The Host directories that hold `package`'s data: its private data, and its
    /// view of shared storage.
    pub(super) fn data_dirs(&self, package: &str) -> Result<[PathBuf; 2], String> {
        raydo_art::session_data::validate_package_name(package).map_err(|e| e.to_string())?;
        let data = self.backend()?.data_dir(&self.session_id())?;
        let storage = raydo_art::session_data::storage_root_for(&data);
        Ok([data.join(package), storage.join(package)])
    }
}

pub(super) fn pm(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    match args {
        ["install", rest @ ..] => install(shell, rest),
        ["install-create", rest @ ..] => install_create(shell, rest),
        ["install-write", rest @ ..] => install_write(shell, rest),
        ["install-commit", rest @ ..] => install_commit(shell, rest),
        ["install-abandon", rest @ ..] => install_abandon(shell, rest),
        ["install-multiple", rest @ ..] => install_multiple(shell, rest),
        ["uninstall", rest @ ..] => uninstall(shell, rest),
        ["list", "packages" | "package", rest @ ..] => list_packages(shell, rest),
        ["path", rest @ ..] => with_package(shell, rest, |package| {
            let mut out = String::new();
            for path in package.all_guest_paths() {
                let _ = writeln!(out, "package:{path}");
            }
            Output::ok(out)
        }),
        ["clear", rest @ ..] => clear(shell, rest),
        ["grant", rest @ ..] => set_permission(shell, rest, true),
        ["revoke", rest @ ..] => set_permission(shell, rest, false),
        ["resolve-activity", rest @ ..] => am::resolve_activity(shell, rest),
        ["dump", name] => dump(shell, name),
        _ => Output::code(
            255,
            format!("raydo: `pm {}` is not supported by an Raydo session", args.join(" ")),
        ),
    }
}

/// Drop `--user <id>` for the one user a Session has.
fn without_user<'a>(args: &[&'a str]) -> Result<Vec<&'a str>, String> {
    let mut rest = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if *arg != "--user" {
            rest.push(*arg);
            continue;
        }
        match args.next() {
            Some(&("0" | "all" | "current" | "cur")) => {}
            other => return Err(format!("Error: user {} does not exist", other.unwrap_or(&""))),
        }
    }
    Ok(rest)
}

/// `f` on the one package `args` name; `pm`'s silent exit 1 when it is missing.
fn with_package(
    shell: &Shell<'_>,
    args: &[&str],
    f: impl FnOnce(&Package) -> Output,
) -> Output {
    match without_user(args).as_deref() {
        Ok([name]) => {
            let state = shell.device.state();
            match state.packages.iter().find(|package| package.name == *name) {
                Some(package) => f(package),
                None => Output::exit(1),
            }
        }
        Ok(_) => Output::fail("Error: no package specified"),
        Err(error) => Output::fail(error),
    }
}


#[derive(Default, Clone)]
pub(super) struct InstallOptions {
    size: Option<u64>,
    paths: Vec<String>,
    grant: bool,
    test_only: bool,
    downgrade: bool,
    no_replace: bool,
    old_target: bool,
    abi: Option<String>,
    inherit_package: Option<String>,
}

fn install_options(args: &[&str]) -> Result<InstallOptions, String> {
    let mut options = InstallOptions::default();
    let args = without_user(args)?;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match *arg {
            "-S" => {
                options.size = args
                    .next()
                    .and_then(|size| size.parse().ok())
                    .filter(|size| *size > 0 && *size <= MAX_APK_BYTES);
                if options.size.is_none() {
                    return Err("Error: -S needs the APK size in bytes".into());
                }
            }
            "-r" | "-f" | "--full" | "--dont-kill" | "--instant" => {}
            "-R" => options.no_replace = true,
            "-g" => options.grant = true,
            "-t" => options.test_only = true,
            "-d" => options.downgrade = true,
            "-i" | "--originating-uri" | "--referrer" | "--install-location" | "--install-reason" => {
                args.next();
            }
            "--abi" => {
                let abi = args
                    .next()
                    .ok_or_else(|| "Error: --abi needs an ABI name".to_string())?;
                options.abi = Some((*abi).to_string());
            }
            "-p" => {
                let pkg = args
                    .next()
                    .ok_or_else(|| "Error: -p needs a package name".to_string())?;
                options.inherit_package = Some((*pkg).to_string());
            }
            "--bypass-low-target-sdk-block" => options.old_target = true,
            "-" => {}
            option if option.starts_with('-') => {
                return Err(format!("Error: Unknown option {option}"));
            }
            path => options.paths.push((*path).to_string()),
        }
    }
    Ok(options)
}

/// `pm install`: from standard input (`adb install`) or from a pushed file.
fn install(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let options = match install_options(args) {
        Ok(options) => options,
        Err(error) => return Output::fail(error),
    };
    let abi_policy = crate::root::abi_policy();
    if let Some(abi) = options.abi.as_deref() {
        if !abi_policy.supports(abi) {
            return Output::fail_stdout(format!(
                "Failure [INSTALL_FAILED_NO_MATCHING_ABIS: Unsupported ABI {abi}]"
            ));
        }
    }
    let device = shell.device;
    let _ops = device.ops.lock().unwrap_or_else(|e| e.into_inner());
    let temp = device.dir.join("packages").join(".install.apk");
    let received = match (options.paths.last(), options.size) {
        (Some(path), _) => files::copy_out(shell, path, &temp),
        (None, Some(size)) => receive(shell, size, &temp).map(|_| ()),
        (None, None) => Err("Error: must either specify a package size or an APK file".into()),
    };
    if let Err(error) = received {
        let _ = std::fs::remove_file(&temp);
        return Output::fail(error);
    }
    match commit_install_set(device, std::slice::from_ref(&temp), &options) {
        Ok(()) => {
            let _ = std::fs::remove_file(&temp);
            Output::ok("Success\n")
        }
        Err(failure) => {
            let _ = std::fs::remove_file(&temp);
            Output::fail_stdout(format!("Failure [{failure}]"))
        }
    }
}

fn install_create(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let options = match install_options(args) {
        Ok(options) => options,
        Err(error) => return Output::fail(error),
    };
    let abi_policy = crate::root::abi_policy();
    if let Some(abi) = options.abi.as_deref() {
        if !abi_policy.supports(abi) {
            return Output::fail_stdout(format!(
                "Failure [INSTALL_FAILED_NO_MATCHING_ABIS: Unsupported ABI {abi}]"
            ));
        }
    }
    let device = shell.device;
    let mut state = device.state();
    state.next_install_session = state.next_install_session.wrapping_add(1).max(1);
    let session_id = state.next_install_session;
    let dir = device.dir.join("sessions").join(session_id.to_string());
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(e) = crate::serve::prepare_runtime_dir(&dir) {
        return Output::fail(format!("Error: cannot create install session dir: {e}"));
    }
    state.install_sessions.insert(
        session_id,
        InstallSession {
            dir,
            options,
            staged: Vec::new(),
        },
    );
    Output::ok(format!("Success: created install session [{session_id}]\n"))
}

fn install_write(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let mut size: Option<u64> = None;
    let mut positionals: Vec<&str> = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match *arg {
            "-S" => {
                size = iter
                    .next()
                    .and_then(|s| s.parse().ok())
                    .filter(|s| *s > 0 && *s <= MAX_APK_BYTES);
                if size.is_none() {
                    return Output::fail("Error: -S needs the APK size in bytes");
                }
            }
            option if option.starts_with('-') && option != "-" => {
                return Output::fail(format!("Error: Unknown option {option}"));
            }
            value => positionals.push(value),
        }
    }
    let (session_id, split_name, source) = match positionals.as_slice() {
        [id, name] => (*id, *name, None),
        [id, name, "-"] => (*id, *name, None),
        [id, name, path] => (*id, *name, Some(*path)),
        _ => {
            return Output::fail(
                "Error: usage: pm install-write [-S BYTES] SESSION_ID SPLIT_NAME [PATH|-]",
            );
        }
    };
    let Ok(session_id) = session_id.parse::<u32>() else {
        return Output::fail(format!("Error: invalid session id {session_id}"));
    };
    if split_name.is_empty()
        || split_name.contains('/')
        || split_name.contains('\\')
        || split_name.contains("..")
        || split_name.contains('\0')
    {
        return Output::fail(format!("Error: invalid split name {split_name:?}"));
    }
    let (session_dir, idx) = {
        let state = shell.device.state();
        let Some(session) = state.install_sessions.get(&session_id) else {
            return Output::fail(format!("Error: unknown session {session_id}"));
        };
        (session.dir.clone(), session.staged.len())
    };
    let sanitized: String = split_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect();
    let dest = session_dir.join(format!("{idx}_{sanitized}.apk"));
    let written = match (source, size) {
        (Some(path), _) => match files::copy_out(shell, path, &dest) {
            Ok(()) => std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0),
            Err(error) => {
                let _ = std::fs::remove_file(&dest);
                return Output::fail(error);
            }
        },
        (None, Some(bytes)) => match receive(shell, bytes, &dest) {
            Ok(n) => n,
            Err(error) => {
                let _ = std::fs::remove_file(&dest);
                return Output::fail(error);
            }
        },
        (None, None) => match receive_eof(shell, &dest) {
            Ok(n) => n,
            Err(error) => {
                let _ = std::fs::remove_file(&dest);
                return Output::fail(error);
            }
        },
    };
    let mut state = shell.device.state();
    let Some(session) = state.install_sessions.get_mut(&session_id) else {
        let _ = std::fs::remove_file(&dest);
        return Output::fail(format!("Error: unknown session {session_id}"));
    };
    if let Some((_, existing)) = session.staged.iter_mut().find(|(n, _)| n == split_name) {
        let _ = std::fs::remove_file(&*existing);
        *existing = dest;
    } else {
        session.staged.push((split_name.to_string(), dest));
    }
    Output::ok(format!("Success: streamed {written} bytes\n"))
}

fn install_commit(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let [session_id] = args else {
        return Output::fail("Error: usage: pm install-commit SESSION_ID");
    };
    let Ok(session_id) = session_id.parse::<u32>() else {
        return Output::fail(format!("Error: invalid session id {session_id}"));
    };
    let device = shell.device;
    let _ops = device.ops.lock().unwrap_or_else(|e| e.into_inner());
    let session = {
        let mut state = device.state();
        match state.install_sessions.remove(&session_id) {
            Some(s) => s,
            None => return Output::fail(format!("Error: unknown session {session_id}")),
        }
    };
    let mut paths: Vec<PathBuf> = session.staged.iter().map(|(_, p)| p.clone()).collect();
    if let Some(inherit_pkg) = session.options.inherit_package.as_deref() {
        let state = device.state();
        if let Some(existing) = state.packages.iter().find(|p| p.name == inherit_pkg) {
            let mut staged_splits = BTreeSet::new();
            let mut staged_has_base = false;
            for path in &paths {
                if let Ok(opened) = raydo_apk::Apk::open(path) {
                    if let Ok(manifest) = opened.manifest() {
                        match manifest.split {
                            Some(name) => {
                                staged_splits.insert(name);
                            }
                            None => staged_has_base = true,
                        }
                    }
                }
            }
            if !staged_has_base {
                paths.push(existing.apk.clone());
            }
            for split in &existing.splits {
                if !staged_splits.contains(&split.name) {
                    paths.push(split.path.clone());
                }
            }
        }
    }
    let result = if paths.is_empty() {
        Err("INSTALL_FAILED_INVALID_APK: no APKs staged in install session".to_string())
    } else {
        commit_install_set(device, &paths, &session.options)
    };
    let _ = std::fs::remove_dir_all(&session.dir);
    match result {
        Ok(()) => Output::ok("Success\n"),
        Err(failure) => Output::fail_stdout(format!("Failure [{failure}]")),
    }
}

fn install_abandon(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let [session_id] = args else {
        return Output::fail("Error: usage: pm install-abandon SESSION_ID");
    };
    let Ok(session_id) = session_id.parse::<u32>() else {
        return Output::fail(format!("Error: invalid session id {session_id}"));
    };
    let session = shell.device.state().install_sessions.remove(&session_id);
    if let Some(session) = session {
        let _ = std::fs::remove_dir_all(&session.dir);
        Output::ok("Success\n")
    } else {
        Output::fail(format!("Error: unknown session {session_id}"))
    }
}

fn install_multiple(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let options = match install_options(args) {
        Ok(options) => options,
        Err(error) => return Output::fail(error),
    };
    if options.paths.is_empty() {
        return Output::fail("Error: must specify at least one APK file");
    }
    let abi_policy = crate::root::abi_policy();
    if let Some(abi) = options.abi.as_deref() {
        if !abi_policy.supports(abi) {
            return Output::fail_stdout(format!(
                "Failure [INSTALL_FAILED_NO_MATCHING_ABIS: Unsupported ABI {abi}]"
            ));
        }
    }
    let device = shell.device;
    let _ops = device.ops.lock().unwrap_or_else(|e| e.into_inner());
    let staging = device
        .dir
        .join("sessions")
        .join(format!("multi-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    if let Err(e) = crate::serve::prepare_runtime_dir(&staging) {
        return Output::fail(format!("Error: cannot create staging dir: {e}"));
    }
    let mut staged = Vec::with_capacity(options.paths.len());
    for (idx, path) in options.paths.iter().enumerate() {
        let dest = staging.join(format!("{idx}.apk"));
        if let Err(error) = files::copy_out(shell, path, &dest) {
            let _ = std::fs::remove_dir_all(&staging);
            return Output::fail(error);
        }
        staged.push(dest);
    }
    let result = commit_install_set(device, &staged, &options);
    let _ = std::fs::remove_dir_all(&staging);
    match result {
        Ok(()) => Output::ok("Success\n"),
        Err(failure) => Output::fail_stdout(format!("Failure [{failure}]")),
    }
}

fn receive(shell: &mut Shell<'_>, size: u64, temp: &Path) -> Result<u64, String> {
    let store = |e: std::io::Error| format!("Error: {e}");
    let mut file = std::fs::File::create(temp).map_err(store)?;
    let mut left = size;
    while left > 0 {
        let Some(chunk) = shell.io.read_stdin().map_err(store)? else {
            return Err(format!("Error: the APK stream ended {left} bytes early"));
        };
        if chunk.len() as u64 > left {
            return Err("Error: the APK stream is longer than its -S size".into());
        }
        file.write_all(&chunk).map_err(store)?;
        left -= chunk.len() as u64;
    }
    Ok(size)
}

fn receive_eof(shell: &mut Shell<'_>, temp: &Path) -> Result<u64, String> {
    let store = |e: std::io::Error| format!("Error: {e}");
    let mut file = std::fs::File::create(temp).map_err(store)?;
    let mut total = 0u64;
    while let Some(chunk) = shell.io.read_stdin().map_err(store)? {
        total = total.saturating_add(chunk.len() as u64);
        if total > MAX_APK_BYTES {
            return Err("Error: APK stream exceeds size limit".into());
        }
        file.write_all(&chunk).map_err(store)?;
    }
    if total == 0 {
        return Err("Error: empty APK stream".into());
    }
    Ok(total)
}

fn merge_manifest_metadata(base: &mut Manifest, split: &Manifest) {
    for perm in &split.uses_permissions {
        if !base.uses_permissions.iter().any(|p| p.name == perm.name) {
            base.uses_permissions.push(perm.clone());
        }
    }
    for act in &split.activities {
        if !base.activities.iter().any(|a| a.name == act.name) {
            base.activities.push(act.clone());
        }
    }
    for svc in &split.services {
        if !base.services.iter().any(|s| s.name == svc.name) {
            base.services.push(svc.clone());
        }
    }
    for rcv in &split.receivers {
        if !base.receivers.iter().any(|r| r.name == rcv.name) {
            base.receivers.push(rcv.clone());
        }
    }
    for prv in &split.providers {
        if !base.providers.iter().any(|p| p.name == prv.name) {
            base.providers.push(prv.clone());
        }
    }
    for inst in &split.instrumentations {
        if !base.instrumentations.iter().any(|i| i.name == inst.name) {
            base.instrumentations.push(inst.clone());
        }
    }
    for lib in &split.uses_libraries {
        raydo_apk::manifest::UsesLibrary::declare(
            &mut base.uses_libraries,
            lib.name.clone(),
            lib.required,
        );
    }
    for lib in &split.uses_native_libraries {
        raydo_apk::manifest::UsesLibrary::declare(
            &mut base.uses_native_libraries,
            lib.name.clone(),
            lib.required,
        );
    }
}

fn map_split_error_to_install_failure(err: &raydo_apk::ApkError) -> String {
    match err.code() {
        raydo_apk::error::INSTALL_FAILED_MISSING_SPLIT => {
            format!("INSTALL_FAILED_MISSING_SPLIT: {}", err.message())
        }
        raydo_apk::error::UNSUPPORTED_ABI => {
            format!(
                "INSTALL_FAILED_NO_MATCHING_ABIS: Failed to extract native libraries, res=-113 ({})",
                err.message()
            )
        }
        raydo_apk::error::APK_SPLIT_SIGNER_MISMATCH => {
            format!("INSTALL_FAILED_UPDATE_INCOMPATIBLE: {}", err.message())
        }
        raydo_apk::error::APK_SPLIT_MISMATCH | raydo_apk::error::APK_SPLIT_INVALID => {
            format!("INSTALL_FAILED_INVALID_APK: {}", err.message())
        }
        _ => format!("INSTALL_PARSE_FAILED_NOT_APK: {}", err.message()),
    }
}

/// Check the APK (or base + split set) as `PackageManagerService` does and put it into the store.
fn commit_install_set(
    device: &Device,
    paths: &[PathBuf],
    options: &InstallOptions,
) -> Result<(), String> {
    let mut opened = Vec::with_capacity(paths.len());
    for path in paths {
        let apk = raydo_apk::Apk::open(path)
            .map_err(|e| format!("INSTALL_PARSE_FAILED_NOT_APK: Failed to parse APK: {e}"))?;
        let manifest = apk
            .manifest()
            .map_err(|e| format!("INSTALL_PARSE_FAILED_MANIFEST_MALFORMED: {e}"))?;
        raydo_apk::validate_package_name(&manifest.package).map_err(|e| {
            format!("INSTALL_PARSE_FAILED_BAD_PACKAGE_NAME: Invalid manifest package: {e}")
        })?;
        if let Some(split) = manifest.split.as_deref() {
            raydo_apk::validate_split_name(split).map_err(|e| {
                format!("INSTALL_PARSE_FAILED_BAD_PACKAGE_NAME: Invalid manifest split: {e}")
            })?;
        }
        opened.push((path.clone(), apk, manifest));
    }
    let refs: Vec<(PathBuf, &raydo_apk::Apk, Manifest)> = opened
        .iter()
        .map(|(p, a, m)| (p.clone(), a, m.clone()))
        .collect();
    let abi_policy = crate::root::abi_policy();
    let validated = raydo_apk::splits::validate_opened_apks_with_policy(&refs, &abi_policy)
        .map_err(|e| map_split_error_to_install_failure(&e))?;

    let base_idx = opened
        .iter()
        .position(|(p, _, _)| p == &validated.apks.base)
        .ok_or_else(|| "INSTALL_FAILED_INVALID_APK: missing base APK".to_string())?;
    let base_apk = &opened[base_idx].1;
    let mut manifest = opened[base_idx].2.clone();
    let name = manifest.package.clone();
    let dom = base_apk
        .manifest_dom()
        .map_err(|e| format!("INSTALL_PARSE_FAILED_MANIFEST_MALFORMED: {e}"))?;
    let flag = |node: &raydo_apk::axml::XmlNode, attribute: &str| {
        raydo_apk::manifest::bool_attr_resolved(node, attribute, None) == Some(true)
    };
    let test_only =
        dom.root.children_named("application").any(|application| flag(application, "testOnly"));
    if test_only && !options.test_only {
        return Err("INSTALL_FAILED_TEST_ONLY: Failed to install test-only apk. Did you forget \
                    to add -t?"
            .into());
    }
    for (_, apk, _) in &opened {
        let signed = apk.signing.v1 || apk.signing.v2 || apk.signing.v3 || apk.signing.v3_1;
        if !signed {
            return Err(format!(
                "INSTALL_PARSE_FAILED_NO_CERTIFICATES: Failed to collect certificates from {name}: \
                 the APK is not signed"
            ));
        }
    }
    if let Some(min) = manifest.min_sdk.filter(|min| *min > SDK) {
        return Err(format!(
            "INSTALL_FAILED_OLDER_SDK: Requires newer sdk version #{min} (current version is \
             #{SDK})"
        ));
    }
    let target = manifest.target_sdk.or(manifest.min_sdk).unwrap_or(1);
    if target < MIN_TARGET_SDK && !options.old_target {
        return Err(format!(
            "INSTALL_FAILED_DEPRECATED_SDK_VERSION: App package must target at least SDK version \
             {MIN_TARGET_SDK}, but found {target}"
        ));
    }
    let mut all_abis: BTreeSet<String> = BTreeSet::new();
    for (_, apk, _) in &opened {
        all_abis.extend(apk.native_abis());
    }
    let abi_list: Vec<String> = all_abis.into_iter().collect();
    let primary_cpu_abi = if abi_list.is_empty() {
        None
    } else if let Some(chosen) = abi_policy.select(&abi_list) {
        Some(chosen)
    } else {
        let mut msg = format!(
            "INSTALL_FAILED_NO_MATCHING_ABIS: Failed to extract native libraries, res=-113 (available: [{}], supported: [{}])",
            abi_list.join(", "),
            abi_policy.supported_abis().join(", ")
        );
        if let Some(missing) = abi_policy.arm64_missing_component() {
            msg.push_str(&format!("; arm64 translation unavailable: missing {missing}"));
        }
        return Err(msg);
    };

    for (idx, (_, _, split_manifest)) in opened.iter().enumerate() {
        if idx != base_idx {
            merge_manifest_metadata(&mut manifest, split_manifest);
        }
    }
    let libraries = raydo_services::shared_libraries::SystemLibraries::load(
        crate::root::sysroot().as_deref(),
    );
    raydo_services::shared_libraries::resolve(&manifest, &libraries, false)
        .map_err(|error| error.to_string())?;

    let version = |manifest: &Manifest| manifest.version_code.unwrap_or(0);
    let mut granted = {
        let state = device.state();
        match state.packages.iter().find(|package| package.name == name) {
            Some(_) if options.no_replace => {
                return Err(format!(
                    "INSTALL_FAILED_ALREADY_EXISTS: Attempt to re-install {name} without first \
                     uninstalling."
                ))
            }
            Some(old) if old.signers != base_apk.signing_certificates => {
                return Err(format!(
                    "INSTALL_FAILED_UPDATE_INCOMPATIBLE: Existing package {name} signatures do \
                     not match newer version; ignoring!"
                ))
            }
            Some(old) if version(&old.manifest) > version(&manifest) && !options.downgrade => {
                return Err(format!(
                    "INSTALL_FAILED_VERSION_DOWNGRADE: Downgrade detected: Update version code \
                     {} is older than current {}",
                    version(&manifest),
                    version(&old.manifest)
                ))
            }
            Some(old) => old.granted.clone(),
            None => BTreeSet::new(),
        }
    };
    if options.grant {
        granted.extend(
            manifest
                .uses_permissions
                .iter()
                .map(|used| used.name.clone())
                .filter(|name| PermissionStore::is_dangerous(name)),
        );
    }
    let internal = |e: String| format!("INSTALL_FAILED_INTERNAL_ERROR: {e}");
    if device.runs(&name).map_err(internal)? {
        device.stop_guest().map_err(internal)?;
    }

    let pkg_dir = device.dir.join("packages").join(&name);
    let staging_target = device.dir.join("packages").join(format!(".next-{name}"));
    let _ = std::fs::remove_dir_all(&staging_target);
    crate::serve::prepare_runtime_dir(&staging_target).map_err(|e| internal(e.to_string()))?;

    let (stored_base, stored_splits) = if validated.split_infos.is_empty() {
        let stored = device.dir.join("packages").join(format!("{name}.apk"));
        std::fs::copy(&validated.apks.base, &stored).map_err(|e| internal(e.to_string()))?;
        let _ = std::fs::remove_dir_all(&staging_target);
        let _ = std::fs::remove_dir_all(&pkg_dir);
        (stored, Vec::new())
    } else {
        let base_dest = staging_target.join("base.apk");
        std::fs::copy(&validated.apks.base, &base_dest).map_err(|e| internal(e.to_string()))?;
        let mut splits = Vec::with_capacity(validated.split_infos.len());
        for split_info in &validated.split_infos {
            let file_name = format!("split_{}.apk", split_info.split_name);
            let split_dest = staging_target.join(&file_name);
            std::fs::copy(&split_info.path, &split_dest).map_err(|e| internal(e.to_string()))?;
            splits.push(StoredSplit {
                name: split_info.split_name.clone(),
                path: pkg_dir.join(&file_name),
                guest_path: format!("/data/app/{file_name}"),
            });
        }
        let _ = std::fs::remove_file(device.dir.join("packages").join(format!("{name}.apk")));
        let _ = std::fs::remove_dir_all(&pkg_dir);
        std::fs::rename(&staging_target, &pkg_dir).map_err(|e| internal(e.to_string()))?;
        (pkg_dir.join("base.apk"), splits)
    };

    let package = Package {
        name: name.clone(),
        apk: stored_base,
        splits: stored_splits,
        stored: true,
        signers: base_apk.signing_certificates.clone(),
        manifest,
        primary_cpu_abi,
        granted,
        revoked: BTreeSet::new(),
    };
    let mut state = device.state();
    match state.packages.iter_mut().find(|other| other.name == name) {
        Some(old) => *old = package,
        None => state.packages.push(package),
    }
    Ok(())
}

fn uninstall(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let args = match without_user(args) {
        Ok(args) => args,
        Err(error) => return Output::fail(error),
    };
    let (keep, name) = match args.as_slice() {
        [name] => (false, *name),
        ["-k", name] => (true, *name),
        _ => return Output::fail("Error: package name not specified or an unknown option"),
    };
    let device = shell.device;
    let _ops = device.ops.lock().unwrap_or_else(|e| e.into_inner());
    if !device.state().packages.iter().any(|package| package.name == name) {
        return Output::fail_stdout("Failure [DELETE_FAILED_INTERNAL_ERROR]");
    }
    let removed = (|| {
        if device.runs(name)? {
            device.stop_guest()?;
        }
        if !keep {
            remove_data(device, name, true)?;
        }
        let mut state = device.state();
        for package in state.packages.iter().filter(|package| package.name == name) {
            if package.stored {
                if package.splits.is_empty() {
                    let _ = std::fs::remove_file(&package.apk);
                } else {
                    let pkg_dir = device.dir.join("packages").join(&package.name);
                    std::fs::remove_dir_all(&pkg_dir).map_err(|e| e.to_string())?;
                }
            }
        }
        state.packages.retain(|package| package.name != name);
        Ok::<(), String>(())
    })();
    match removed {
        Ok(()) => Output::ok("Success\n"),
        Err(error) => {
            Output::fail_stdout(format!("Failure [DELETE_FAILED_INTERNAL_ERROR: {error}]"))
        }
    }
}

/// Delete a package's private data and its directories on shared storage. The
/// whole storage view goes with an uninstall: no other package can see it.
fn remove_data(device: &Device, name: &str, uninstall: bool) -> Result<(), String> {
    if !device.backend()?.has_data(&device.session_id()) {
        return Ok(());
    }
    let [data, storage] = device.data_dirs(name)?;
    let storage = if uninstall { storage } else { storage.join("Android/data").join(name) };
    for dir in [data, storage] {
        raydo_art::session_data::remove_tree(&dir).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn clear(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let args = match without_user(args).as_deref() {
        Ok([name]) => name.to_string(),
        Ok(_) => return Output::fail("Error: no package specified"),
        Err(error) => return Output::fail(error),
    };
    let device = shell.device;
    let _ops = device.ops.lock().unwrap_or_else(|e| e.into_inner());
    if !device.state().packages.iter().any(|package| package.name == args) {
        return Output::fail_stdout("Failed");
    }
    let cleared = (|| {
        if device.runs(&args)? {
            device.stop_guest()?;
        }
        remove_data(device, &args, false)?;
        for package in &mut device.state().packages {
            if package.name == args {
                package.revoked = std::mem::take(&mut package.granted);
            }
        }
        Ok::<(), String>(())
    })();
    match cleared {
        Ok(()) => Output::ok("Success\n"),
        Err(error) => Output { stderr: format!("{error}\n").into(), ..Output::fail_stdout("Failed") },
    }
}


fn list_packages(shell: &Shell<'_>, args: &[&str]) -> Output {
    let args = match without_user(args) {
        Ok(args) => args,
        Err(error) => return Output::fail(error),
    };
    let (mut paths, mut versions, mut disabled) = (false, false, false);
    let mut filter = "";
    for arg in args {
        match arg {
            "-3" | "-e" => {}
            "-f" => paths = true,
            "-d" => disabled = true,
            "--show-versioncode" => versions = true,
            option if option.starts_with('-') => {
                return Output::code(
                    255,
                    format!("raydo: `pm list packages {option}` is not supported"),
                )
            }
            name => filter = name,
        }
    }
    let state = shell.device.state();
    let mut out = String::new();
    for package in state.packages.iter().filter(|p| !disabled && p.name.contains(filter)) {
        out.push_str("package:");
        if paths {
            let _ = write!(out, "{}=", package.guest_path());
        }
        out.push_str(&package.name);
        if versions {
            let _ = write!(out, " versionCode:{}", package.manifest.version_code.unwrap_or(0));
        }
        out.push('\n');
    }
    Output::ok(out)
}

/// `dumpsys package <name>`: the lines tools read a version, the SDK levels, the
/// flags and the permissions from.
pub(super) fn dump(shell: &mut Shell<'_>, name: &str) -> Output {
    let state = shell.device.state();
    let Some(package) = state.packages.iter().find(|package| package.name == name) else {
        return Output::ok(format!("Unable to find package: {name}\n"));
    };
    let manifest = &package.manifest;
    let primary_abi = package.primary_cpu_abi.as_deref().unwrap_or("null");
    let mut out = format!(
        "Packages:\n  Package [{name}] (0):\n    pkg=Package{{0 {name}}}\n    codePath={}\n    \
         primaryCpuAbi={primary_abi}\n    versionCode={} minSdk={} targetSdk={}\n    versionName={}\n    \
         flags=[ {}HAS_CODE ]\n",
        package.guest_path(),
        manifest.version_code.unwrap_or(0),
        manifest.min_sdk.unwrap_or(1),
        manifest.target_sdk.or(manifest.min_sdk).unwrap_or(1),
        manifest.version_name.as_deref().unwrap_or("null"),
        if package.debuggable() { "DEBUGGABLE " } else { "" },
    );
    if !manifest.uses_permissions.is_empty() {
        out.push_str("    requested permissions:\n");
        for used in &manifest.uses_permissions {
            let _ = writeln!(out, "      {}", used.name);
        }
    }
    Output::ok(out)
}


/// `pm grant` and `pm revoke`. The answer is remembered for the next launch and
/// set in the running app; a revoke stops that app, as on a device. A Session has
/// one table for all its packages.
fn set_permission(shell: &mut Shell<'_>, args: &[&str], grant: bool) -> Output {
    let args = match without_user(args) {
        Ok(args) => args,
        Err(error) => return Output::fail(error),
    };
    let [name, permission] = args.as_slice() else {
        return Output::fail("Error: no package or no permission specified");
    };
    let device = shell.device;
    let _ops = device.ops.lock().unwrap_or_else(|e| e.into_inner());
    {
        let state = device.state();
        let Some(package) = state.packages.iter().find(|package| package.name == *name) else {
            return Output::code(255, format!("Error: package {name} not found"));
        };
        if !package.requests(permission) {
            return Output::code(
                255,
                format!("Security exception: Package {name} has not requested permission {permission}"),
            );
        }
        if !PermissionStore::is_dangerous(permission) {
            return Output::code(
                255,
                format!(
                    "Security exception: Permission {permission} requested by {name} is not a \
                     changeable permission type"
                ),
            );
        }
    }
    let live = match device.runs(name) {
        Ok(live) => live,
        Err(error) => return Output::fail(error),
    };
    if live {
        let set = if grant {
            shell
                .engine
                .service_op(
                    &shell.session_id(),
                    json!({
                        "op": "ctl", "id": raydo_services::modules::permissions::MODULE_ID,
                        "ctl_op": "grant", "args": {"permission": permission},
                    }),
                )
                .map(|_| ())
        } else {
            device.stop_guest().map(|_| ())
        };
        if let Err(error) = set {
            return Output::code(255, error);
        }
    }
    for package in device.state().packages.iter_mut().filter(|package| package.name == *name) {
        if grant {
            package.granted.insert(permission.to_string());
            package.revoked.remove(*permission);
        } else {
            package.granted.remove(*permission);
            package.revoked.insert(permission.to_string());
        }
    }
    Output::default()
}
