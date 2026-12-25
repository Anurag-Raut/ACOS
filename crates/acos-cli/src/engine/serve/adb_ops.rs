//! What the adb endpoint (`crate::adb`) asks of a session.

use std::path::{Path, PathBuf};
use std::sync::MutexGuard;

use acos_art::session_data::SessionData;

use super::*;

/// A stopped adb session: its app data and the launch options of its last guest.
pub(super) struct ParkedGuest {
    pub(super) data: SessionData,
    pub(super) args: Value,
    /// The log of a guest that ended before its first frame.
    pub(super) failed_log: Option<LogBatch>,
}

/// The facts of a live guest that adb commands print.
#[derive(Debug, Clone)]
pub(crate) struct GuestView {
    pub(crate) package: String,
    pub(crate) apks: Vec<PathBuf>,
    pub(crate) splits: Vec<PathBuf>,
    pub(crate) natural: (u32, u32),
    pub(crate) display: (u32, u32),
    pub(crate) rotation: u8,
    pub(crate) density: u32,
    pub(crate) animations: &'static str,
    /// Changes when another guest process takes over the session.
    pub(crate) token: String,
}

/// Log entries and the number of entries their guest has written.
pub(crate) type LogBatch = (Vec<acos_art::LogEntry>, u64);

pub(crate) const NO_APP: &str =
    "no app is running in this ACOS session; start one with `am start -n <package>/<activity>`";

impl ServeEngine {
    pub(super) fn parked_guests(&self) -> MutexGuard<'_, HashMap<String, ParkedGuest>> {
        self.parked.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Publish the adb endpoints. Called once, before the first request.
    pub(crate) fn set_adb(&self, adb: Arc<crate::adb::AdbManager>) {
        let _ = self.adb.set(adb);
    }

    pub(crate) fn adb(&self) -> Option<&Arc<crate::adb::AdbManager>> {
        self.adb.get()
    }

    /// Run `f` on the live guest of `id`; a session without one is an error.
    pub(crate) fn with_guest<T>(
        &self,
        id: &str,
        f: impl FnOnce(&mut ArtSession) -> Result<T, BackendError>,
    ) -> Result<T, String> {
        let held = self.held(id).ok_or(NO_APP)?;
        let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
        if session.liveness().is_some() || session.task_finished() {
            return Err(NO_APP.to_string());
        }
        f(&mut session).map_err(|error| error.to_protocol_error().message)
    }

    /// The live guest of `id`, or `None` when no app runs.
    pub(crate) fn guest_view(&self, id: &str) -> Option<GuestView> {
        let token = self.held(id)?.guest_token();
        self.with_guest(id, |session| {
            Ok(GuestView {
                package: session.package().to_string(),
                apks: std::iter::once(session.apk_path().to_path_buf())
                    .chain(session.extra_apks().iter().cloned())
                    .collect(),
                splits: session.split_apks().to_vec(),
                natural: session.natural_display_size(),
                display: session.display_size(),
                rotation: session.rotation(),
                density: session.density(),
                animations: session.animations(),
                token,
            })
        })
        .ok()
    }

    /// The Host pid of the running app process of `package`, the one its log lines
    /// carry.
    pub(crate) fn app_pid(&self, id: &str, package: &str) -> Option<u32> {
        let roots = self
            .with_guest(id, |session| {
                let mut roots = Vec::new();
                if session.package() == package {
                    roots.extend(session.guest_pid());
                }
                let table = session.ctl("processes", "list", Value::Null)?;
                for row in table["processes"].as_array().into_iter().flatten() {
                    if row["package"].as_str() == Some(package) {
                        roots.extend(row["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok()));
                    }
                }
                Ok(roots)
            })
            .ok()?;
        roots.into_iter().find_map(dalvik_pid)
    }

    /// The Host directory of the session's app data: the live guest's, the parked
    /// one, or a new one that the first launch starts on.
    pub(crate) fn adb_data_dir(&self, id: &str) -> Result<PathBuf, String> {
        if let Some(held) = self.held(id) {
            let session = held.session.lock().unwrap_or_else(|e| e.into_inner());
            return session
                .app_data_dir()
                .map(Path::to_path_buf)
                .ok_or_else(|| "the session has no app data directory".to_string());
        }
        let mut parked = self.parked_guests();
        if !parked.contains_key(id) {
            let data = SessionData::create(id).map_err(|e| format!("create app data: {e}"))?;
            parked.insert(id.to_string(), ParkedGuest { data, args: json!({}), failed_log: None });
        }
        Ok(parked[id].data.path().to_path_buf())
    }

    /// Whether the session has app data a launch would start on.
    pub(crate) fn has_adb_data(&self, id: &str) -> bool {
        self.held(id).is_some() || self.parked_guests().contains_key(id)
    }

    /// Stop the guest of `id` and keep its app data and launch options for the
    /// next launch (`am force-stop`, a reinstall). Returns the ended guest's token
    /// and whole log; `None` when the session held no guest.
    pub(crate) fn park_guest(&self, id: &str) -> Option<(String, LogBatch)> {
        let held = self.art.lock().unwrap_or_else(|e| e.into_inner()).remove(id)?;
        let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(published) = held.published_guest_token() {
            let _ = self.live.remove_if_token(id, Some(&published));
        }
        held.set_published_guest_token(PublishedGuestToken::Gone);
        let data = session.take_app_data();
        let args = json!({
            "display": session.display_override().map(|display| display.spec()),
            "theme": session.theme(),
            "insets": session.insets(),
            "animations": session.animations(),
            "services": session.services(),
        });
        if let Err(error) = session.teardown() {
            eprintln!("acos serve: adb: stopping session {id}: {error}");
        }
        session.reap_leftovers();
        if let Some(data) = data {
            self.parked_guests()
                .insert(id.to_string(), ParkedGuest { data, args, failed_log: None });
        }
        Some((held.guest_token(), session.log_batch(0).unwrap_or_default()))
    }

    /// Take the log of a launch that failed. The token names no other guest.
    pub(crate) fn failed_launch_log(&self, id: &str) -> Option<(String, LogBatch)> {
        let log = self.parked_guests().get_mut(id)?.failed_log.take()?;
        Some((new_launch_token(), log))
    }

    /// The launch options of the session's last guest.
    pub(crate) fn parked_args(&self, id: &str) -> Value {
        self.parked_guests()
            .get(id)
            .map_or_else(|| json!({}), |parked| parked.args.clone())
    }

    /// `am start` with no guest running: launch `apk` with every other installed
    /// package beside it.
    pub(crate) fn adb_launch(
        &self,
        id: &str,
        apk: &Path,
        splits: &[PathBuf],
        others: &[PathBuf],
        other_splits: &std::collections::BTreeMap<String, Vec<PathBuf>>,
        intent: &acos_protocol::LaunchIntent,
        options: Value,
    ) -> Result<(), String> {
        let mut args = options;
        args["base"] = json!({"session_id": id});
        args["engine"] = json!(ENGINE_ART);
        args["apk"] = json!(apk);
        if !splits.is_empty() {
            args["splits"] = json!(splits);
        }
        args["extra_apks"] = json!(others);
        if !other_splits.is_empty() {
            args["_extra_package_splits"] = json!(other_splits);
        }
        args["_launch_intent"] = json!(intent);
        args["settle"] = json!("fast");
        let allowed_roots = std::iter::once(apk)
            .chain(splits.iter().map(PathBuf::as_path))
            .chain(others.iter().map(PathBuf::as_path))
            .chain(
                other_splits
                    .values()
                    .flat_map(|list| list.iter().map(PathBuf::as_path)),
            )
            .filter_map(|path| path.parent().and_then(|dir| dir.canonicalize().ok()))
            .collect();
        let ctx = CallContext {
            cancel: acos_mcp::CancelToken::new(),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(600),
            wall_budget_ms: 600_000,
            budget: acos_protocol::ResourceBudget::default(),
            allowed_roots,
            artifacts_dir: self.artifacts_root.clone(),
            max_arg_chars: 8 * 1024,
            max_output_bytes: 16 * 1024 * 1024,
        };
        let reply = self.call("acos_launch", &args, &ctx);
        match reply.error() {
            Some(error) => Err(format!("{}: {}", error.code.as_str(), error.message)),
            None if reply.status() == acos_protocol::Status::Pass => Ok(()),
            None => Err(format!("the launch answered {:?}", reply.status())),
        }
    }

    /// The log entries after `since` of the session's guest, running or ended, with
    /// the guest's token. `None` when the session holds no guest.
    pub(crate) fn adb_logs(
        &self,
        id: &str,
        token: &str,
        since: u64,
    ) -> Option<(String, Result<LogBatch, String>)> {
        let held = self.held(id)?;
        let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
        let current = held.guest_token();
        let since = if current == token { since } else { 0 };
        let batch = session
            .log_batch(since)
            .map_err(|error| error.to_protocol_error().message);
        Some((current, batch))
    }
}

/// The `dalvikvm` process at or below `root`: the sandbox around a Guest App
/// Process has a pid of its own.
fn dalvik_pid(root: u32) -> Option<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse::<u32>().ok());
        if let Some(parent) = parent {
            children.entry(parent).or_default().push(pid);
        }
    }
    let mut queue = std::collections::VecDeque::from([root]);
    while let Some(pid) = queue.pop_front() {
        let is_sandbox = std::fs::read_link(format!("/proc/{pid}/exe"))
            .is_ok_and(|exe| exe.file_name().is_some_and(|name| name == "bwrap"));
        // Match the executable, not the whole command line: a relay proxy's
        // argv contains the bwrap command and `dalvikvm64`, but is not the guest.
        let command = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let first = command.split(|b| *b == 0).next().unwrap_or_default();
        let first = String::from_utf8_lossy(first);
        let exe_name = std::path::Path::new(first.as_ref())
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if !is_sandbox && matches!(exe_name, "dalvikvm64" | "dalvikvm" | "app_process64" | "app_process") {
            return Some(pid);
        }
        queue.extend(children.remove(&pid).unwrap_or_default());
    }
    None
}
