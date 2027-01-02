use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{json, Value};

use crate::error::{Result, ServiceError};
use crate::host::ServiceHost;
use crate::job_bind::JobBindState;
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass,
};

pub const MODULE_ID: &str = "system.downloads";
pub const PACKAGE: &str = "com.android.providers.downloads";
pub const CONFIG_APK: &str = "apk";
pub const APK_ENV: &str = "RAYDO_DOWNLOAD_PROVIDER_APK";
const APK_IN_SYSROOT: &str = "system/priv-app/DownloadProvider/DownloadProvider.apk";

const CONTROL_OPS: [ControlOp; 1] = [ControlOp {
    name: "status",
    args: "none — the staged download provider APK and its waiting and running download jobs",
}];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "`DownloadManager` backed by the stock Android download provider (`com.android.providers.downloads`) from the locally extracted system image: the provider process starts on first use, and its download jobs run on their own as soon as their network and delay constraints hold",
        services: &[],
        replaces: &[],
        process_initializers: &[],
        features: &[],
        providers: &["downloads", "com.android.providers.downloads.documents"],
        broadcasts: &[],
        windows: &[],
        system_apps: &[PACKAGE],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Real],
        budget: Budget {
            ram_mib: 1,
            startup_ms: 5,
        },
        attach: AttachMode::AtLaunch,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

fn provider_apk(config: &ModuleConfig) -> PathBuf {
    if let Some(path) = config.string(CONFIG_APK).filter(|p| !p.is_empty()) {
        return PathBuf::from(path);
    }
    if let Some(path) = std::env::var_os(APK_ENV).filter(|p| !p.is_empty()) {
        return PathBuf::from(path);
    }
    if let Some(sysroot) = std::env::var_os("RAYDO_ART_SYSROOT").filter(|p| !p.is_empty()) {
        return PathBuf::from(sysroot).join(APK_IN_SYSROOT);
    }
    let rel = format!(".cache/art/sysroot/{APK_IN_SYSROOT}");
    crate::workspace_path(&rel).unwrap_or_else(|| PathBuf::from(rel))
}

#[must_use]
pub fn system_app_apk(module: &str, app: &str, config: &ModuleConfig) -> Option<PathBuf> {
    (module == MODULE_ID && app == PACKAGE).then(|| provider_apk(config))
}

pub struct DownloadsModule {
    profile: Profile,
    apk: Option<PathBuf>,
    jobs: Option<Arc<Mutex<JobBindState>>>,
}

impl DownloadsModule {
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
            apk: None,
            jobs: None,
        }
    }
}

impl Default for DownloadsModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for DownloadsModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if profile != Profile::Real {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("profile {profile} is not supported; use `real` or `off`"),
            });
        }
        if let Some(store) = host.permission_store() {
            store
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .set_all_files_access(PACKAGE, true);
        }
        let jobs = Arc::new(Mutex::new(JobBindState::new()));
        host.set_download_jobs(Some(Arc::clone(&jobs)));
        self.jobs = Some(jobs);
        self.apk = Some(provider_apk(config));
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, host: &mut ServiceHost) -> Result<()> {
        if let Some(jobs) = self.jobs.take() {
            crate::job_bind::cleanup_all(host, &jobs);
        }
        host.set_download_jobs(None);
        self.apk = None;
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, host: &mut ServiceHost, op: &str, _args: &Value) -> Result<Value> {
        let Some(jobs) = &self.jobs else {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("module is off, so {op:?} was not applied"),
            });
        };
        if op != "status" {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("unknown control op {op:?}; supported: status"),
            });
        }
        let running = jobs.lock().unwrap_or_else(PoisonError::into_inner).running_count();
        let scheduled = host.job_state().map_or(0, |state| {
            let state = state.lock().unwrap_or_else(PoisonError::into_inner);
            state.jobs.iter().filter(|job| is_download_job(job)).count()
        });
        Ok(json!({
            "attached": true,
            "package": PACKAGE,
            "apk": self.apk.as_ref().map(|path| path.display().to_string()),
            "running": running,
            "waiting": scheduled.saturating_sub(running),
        }))
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile.is_attached() {
            report.reason = Some(format!(
                "stock Android download provider `{PACKAGE}`; a download needs the session network, and with `network: off` it stays pending"
            ));
        }
        report
    }
}

#[must_use]
pub fn is_download_job(job: &crate::job_scheduler::JobRecord) -> bool {
    job.facts.service_package == PACKAGE
        && job.facts.service_class == "com.android.providers.downloads.DownloadJobService"
}
