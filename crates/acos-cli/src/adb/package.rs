//! `pm` and the device's package store.
//!
//! An installed APK is a Host file. A Session installs its whole package set when
//! it starts, so the store is read at `am start`.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use acos_apk::manifest::Manifest;
use acos_services::ams::ManifestDb;
use acos_services::permissions::PermissionStore;
use serde_json::json;

use super::shell::{Output, Shell};
use super::{am, files, Device};
use crate::engine::serve::ServeEngine;

/// The device's API level.
const SDK: u32 = 34;
/// `PackageManagerService.MIN_INSTALLABLE_TARGET_SDK` of API 34.
const MIN_TARGET_SDK: u32 = 23;
const MAX_APK_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// The uids are only names here: the Session gives its packages their own.
const FIRST_UID: i32 = 10_000;

/// One installed app.
pub(super) struct Package {
    pub(super) name: String,
    pub(super) apk: PathBuf,
    /// The APK belongs to this device's store, not to the agent that launched it.
    stored: bool,
    pub(super) manifest: Manifest,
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
        let mut state = self.state();
        if state.packages.iter().any(|package| package.apk == apk) {
            return Ok(());
        }
        let opened = acos_services::apk_facts::open_shared(apk)?;
        let manifest = opened.manifest().map_err(|e| e.to_string())?;
        let package = Package {
            name: manifest.package.clone(),
            apk: apk.to_path_buf(),
            stored: false,
            manifest,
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
        let engine = self.engine()?;
        let id = self.session_id();
        self.keep_granted_permissions(&engine, &id);
        let Some((token, log)) = engine.park_guest(&id) else {
            return Ok(false);
        };
        self.state().log.archive(&token, log);
        Ok(true)
    }

    /// Carry the runtime permissions that were granted while the app ran (its
    /// permission dialog, an agent) over to the next launch, as a device does.
    fn keep_granted_permissions(&self, engine: &ServeEngine, id: &str) {
        let Ok(table) = engine.with_guest(id, |session| {
            session.service_op(json!({
                "op": "ctl", "id": acos_services::modules::permissions::MODULE_ID,
                "ctl_op": "state",
            }))
        }) else {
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
        let engine = self.engine()?;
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
        let apks: Vec<PathBuf> =
            self.state().packages.iter().map(|package| package.apk.clone()).collect();
        let mut db = ManifestDb::new();
        for (index, apk) in apks.iter().enumerate() {
            db.add_apk(apk, FIRST_UID + index as i32).map_err(|e| e.to_string())?;
        }
        Ok(db)
    }

    /// The Host directories that hold `package`'s data: its private data, and its
    /// view of shared storage.
    pub(super) fn data_dirs(&self, package: &str) -> Result<[PathBuf; 2], String> {
        acos_art::session_data::validate_package_name(package).map_err(|e| e.to_string())?;
        let data = self.engine()?.adb_data_dir(&self.session_id())?;
        let storage = acos_art::session_data::storage_root_for(&data);
        Ok([data.join(package), storage.join(package)])
    }
}

pub(super) fn pm(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    match args {
        ["install", rest @ ..] => install(shell, rest),
        ["install-create" | "install-write" | "install-commit" | "install-multiple", ..] => {
            Output::fail_stdout(
                "Failure [INSTALL_FAILED_INVALID_APK: ACOS installs one universal APK; split \
                 APKs are not supported]",
            )
        }
        ["uninstall", rest @ ..] => uninstall(shell, rest),
        ["list", "packages" | "package", rest @ ..] => list_packages(shell, rest),
        ["path", rest @ ..] => with_package(shell, rest, |package| {
            Output::ok(format!("package:{}\n", package.guest_path()))
        }),
        ["clear", rest @ ..] => clear(shell, rest),
        ["grant", rest @ ..] => set_permission(shell, rest, true),
        ["revoke", rest @ ..] => set_permission(shell, rest, false),
        ["resolve-activity", rest @ ..] => am::resolve_activity(shell, rest),
        ["dump", name] => dump(shell, name),
        _ => Output::code(
            255,
            format!("acos: `pm {}` is not supported by an ACOS session", args.join(" ")),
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


#[derive(Default)]
struct InstallOptions {
    size: Option<u64>,
    path: Option<String>,
    grant: bool,
    test_only: bool,
    downgrade: bool,
    no_replace: bool,
    old_target: bool,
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
            "-r" | "-f" | "--full" | "--dont-kill" => {}
            "-R" => options.no_replace = true,
            "-g" => options.grant = true,
            "-t" => options.test_only = true,
            "-d" => options.downgrade = true,
            "-i" => {
                args.next();
            }
            "--bypass-low-target-sdk-block" => options.old_target = true,
            "-" => {}
            option if option.starts_with('-') => {
                return Err(format!("Error: Unknown option {option}"));
            }
            path => options.path = Some(path.to_string()),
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
    let device = shell.device;
    let _ops = device.ops.lock().unwrap_or_else(|e| e.into_inner());
    let temp = device.dir.join("packages").join(".install.apk");
    let received = match (&options.path, options.size) {
        (Some(path), _) => files::copy_out(shell, path, &temp),
        (None, Some(size)) => receive(shell, size, &temp),
        (None, None) => Err("Error: must either specify a package size or an APK file".into()),
    };
    if let Err(error) = received {
        let _ = std::fs::remove_file(&temp);
        return Output::fail(error);
    }
    match commit_install(device, &temp, &options) {
        Ok(()) => Output::ok("Success\n"),
        Err(failure) => {
            let _ = std::fs::remove_file(&temp);
            Output::fail_stdout(format!("Failure [{failure}]"))
        }
    }
}

fn receive(shell: &mut Shell<'_>, size: u64, temp: &Path) -> Result<(), String> {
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
    Ok(())
}

/// Check the APK as `PackageManagerService` does and put it into the store.
fn commit_install(device: &Device, temp: &Path, options: &InstallOptions) -> Result<(), String> {
    let apk = acos_apk::Apk::open(temp)
        .map_err(|e| format!("INSTALL_PARSE_FAILED_NOT_APK: Failed to parse APK: {e}"))?;
    let bad_manifest = |e: String| format!("INSTALL_PARSE_FAILED_MANIFEST_MALFORMED: {e}");
    let manifest = apk.manifest().map_err(|e| bad_manifest(e.to_string()))?;
    let name = manifest.package.clone();
    acos_art::session_data::validate_package_name(&name).map_err(|e| bad_manifest(e.to_string()))?;
    let dom = apk.manifest_dom().map_err(|e| bad_manifest(e.to_string()))?;
    let flag = |node: &acos_apk::axml::XmlNode, attribute: &str| {
        acos_apk::manifest::bool_attr_resolved(node, attribute, None) == Some(true)
    };
    let has = |attribute: &str| dom.root.attributes.iter().any(|a| a.name == attribute);
    if has("split") || has("requiredSplitTypes") || flag(&dom.root, "isSplitRequired") {
        return Err("INSTALL_FAILED_MISSING_SPLIT: ACOS installs one universal APK; split APKs \
                    are not supported"
            .into());
    }
    let test_only =
        dom.root.children_named("application").any(|application| flag(application, "testOnly"));
    if test_only && !options.test_only {
        return Err("INSTALL_FAILED_TEST_ONLY: Failed to install test-only apk. Did you forget \
                    to add -t?"
            .into());
    }
    let signed = apk.signing.v1 || apk.signing.v2 || apk.signing.v3 || apk.signing.v3_1;
    if !signed {
        return Err(format!(
            "INSTALL_PARSE_FAILED_NO_CERTIFICATES: Failed to collect certificates from {name}: \
             the APK is not signed"
        ));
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
    let has_native = apk.native_libs.values().any(|libs| !libs.is_empty());
    if has_native && !apk.native_libs.contains_key("x86_64") {
        return Err("INSTALL_FAILED_NO_MATCHING_ABIS: Failed to extract native libraries, \
                    res=-113"
            .into());
    }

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
            Some(old) if old.signers != apk.signing_certificates => {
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
    let stored = device.dir.join("packages").join(format!("{name}.apk"));
    std::fs::rename(temp, &stored).map_err(|e| internal(e.to_string()))?;
    let package = Package {
        name: name.clone(),
        apk: stored,
        stored: true,
        signers: apk.signing_certificates.clone(),
        manifest,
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
                std::fs::remove_file(&package.apk).map_err(|e| e.to_string())?;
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
    if !device.engine()?.has_adb_data(&device.session_id()) {
        return Ok(());
    }
    let [data, storage] = device.data_dirs(name)?;
    let storage = if uninstall { storage } else { storage.join("Android/data").join(name) };
    for dir in [data, storage] {
        acos_art::session_data::remove_tree(&dir).map_err(|e| e.to_string())?;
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
                    format!("acos: `pm list packages {option}` is not supported"),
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
    let mut out = format!(
        "Packages:\n  Package [{name}] (0):\n    pkg=Package{{0 {name}}}\n    codePath={}\n    \
         primaryCpuAbi=x86_64\n    versionCode={} minSdk={} targetSdk={}\n    versionName={}\n    \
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
                .with_guest(&shell.session_id(), |session| {
                    session.service_op(json!({
                        "op": "ctl", "id": acos_services::modules::permissions::MODULE_ID,
                        "ctl_op": "grant", "args": {"permission": permission},
                    }))
                })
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
