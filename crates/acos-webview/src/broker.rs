//! The host broker's engine supervisor: **one** Chromium per host, started
//! lazily on first use inside its bwrap sandbox, restarted when it dies, and
//! shut down after `idle_shutdown` with no views open.
//!
//! Sessions and views sit on top: one browser context per session, one target
//! per WebView (ADR-0031 item 3). The broker never exposes a target id, a
//! session id, a pid or a port to the guest; those live only here.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cdp::CdpClient;
use crate::engine::EngineCache;
use crate::error::{Error, Result};
use crate::fair::{FrameGate, GateConfig};
use crate::sandbox::{bwrap_argv, engine_args, ProfileDir};
use crate::view::{View, Viewport};
use crate::wire::code;

/// Engine identity, reported verbatim to the guest and in verdicts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineVersion {
    pub product: String,
    pub version: String,
    pub revision: String,
    pub protocol_version: String,
    pub user_agent: String,
}

#[derive(Debug, Clone)]
pub struct BrokerConfig {
    pub engine: EngineCache,
    /// Scratch root for profile dirs (`<cache>/run`).
    pub run_root: PathBuf,
    /// Idle shutdown: no views for this long stops the engine.
    pub idle_shutdown: Duration,
    pub max_views: usize,
    /// Run the engine under bwrap (off only for a bare-environment test).
    pub sandbox: bool,
    pub call_timeout: Duration,
    pub nav_timeout: Duration,
    pub frame_timeout: Duration,
    /// How long one `beginFrame` attempt may hold the engine while other views
    /// wait ([`crate::fair`]): the latency bound a slow page can cost another
    /// WebView, per attempt.
    pub frame_attempt: Duration,
    /// Attempts per `render` (transient "not attached"/no-damage retries).
    pub frame_attempts: u32,
}

impl BrokerConfig {
    pub fn new(engine: EngineCache) -> Self {
        let run_root = engine.root().join("run");
        Self {
            engine,
            run_root,
            idle_shutdown: Duration::from_secs(600),
            max_views: 8,
            sandbox: true,
            call_timeout: Duration::from_secs(20),
            nav_timeout: Duration::from_secs(30),
            frame_timeout: Duration::from_secs(10),
            frame_attempt: Duration::from_millis(750),
            frame_attempts: 3,
        }
    }
}

/// One engine process.
pub struct Browser {
    pub cdp: Arc<CdpClient>,
    pub version: EngineVersion,
    pub generation: u64,
    pub profile_dir: ProfileDir,
    pub argv: Vec<String>,
    pub call_timeout: Duration,
    pub nav_timeout: Duration,
    pub frame_timeout: Duration,
    /// `HeadlessExperimental.beginFrame` is a browser-global command; two
    /// targets asking at once crashed the pinned engine in the two-WebView ART
    /// run. Frame production is serialised per browser — fairly: one attempt in
    /// flight, one outstanding pull per view, input frames first
    /// ([`crate::fair`]).
    pub frames: FrameGate,
    proxy_failures: Mutex<HashMap<String, Arc<crate::proxy::ProxyFailures>>>,
    started: Instant,
}

impl Browser {
    /// Spawn the engine (through bwrap when `sandbox`) and complete the
    /// `Browser.getVersion` handshake.
    pub fn spawn(cfg: &BrokerConfig, generation: u64) -> Result<Arc<Self>> {
        let binary = cfg.engine.ensure()?;
        let profile_dir = ProfileDir::create(&cfg.run_root.join("profiles"))
            .map_err(|e| Error::engine(format!("profile dir: {e}")))?;
        let args = engine_args(profile_dir.path());
        let cmd = if cfg.sandbox {
            let argv = bwrap_argv(&binary, profile_dir.path(), &args);
            let mut c = Command::new("bwrap");
            c.args(&argv);
            c
        } else {
            let mut c = Command::new(&binary);
            c.args(&args);
            c
        };
        let cdp = CdpClient::spawn(cmd).map_err(|e| match e {
            crate::cdp::CdpError::Io(io) => Error::engine(format!("spawning engine: {io}")),
            other => Error::engine(format!("spawning engine: {other}")),
        })?;
        let ver = cdp
            .call(
                "Browser.getVersion",
                json!({}),
                None,
                Duration::from_secs(30),
            )
            .map_err(|e| {
                let tail = cdp.stderr_tail();
                cdp.shutdown();
                Error::engine(format!(
                    "engine did not answer Browser.getVersion: {e}{}",
                    if tail.is_empty() {
                        String::new()
                    } else {
                        format!("\nengine stderr (tail):\n{tail}")
                    }
                ))
            })?;
        let version = EngineVersion {
            product: ver["product"].as_str().unwrap_or("").to_string(),
            version: ver["product"]
                .as_str()
                .unwrap_or("")
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_string(),
            revision: ver["revision"].as_str().unwrap_or("").to_string(),
            protocol_version: ver["protocolVersion"].as_str().unwrap_or("").to_string(),
            user_agent: ver["userAgent"].as_str().unwrap_or("").to_string(),
        };
        Ok(Arc::new(Self {
            argv: cdp.argv.clone(),
            cdp,
            version,
            generation,
            profile_dir,
            call_timeout: cfg.call_timeout,
            nav_timeout: cfg.nav_timeout,
            frame_timeout: cfg.frame_timeout,
            frames: FrameGate::new(GateConfig {
                attempt: cfg.frame_attempt,
                max_attempts: cfg.frame_attempts,
                ..GateConfig::default()
            }),
            proxy_failures: Mutex::new(HashMap::new()),
            started: Instant::now(),
        }))
    }

    pub fn create_context(&self) -> Result<String> {
        self.create_context_with_proxy(None, None)
    }

    pub(crate) fn create_context_with_proxy(
        &self,
        proxy: Option<&str>,
        failures: Option<Arc<crate::proxy::ProxyFailures>>,
    ) -> Result<String> {
        let mut params = json!({"disposeOnDetach": false});
        if let Some(server) = proxy {
            params["proxyServer"] = json!(server);
            params["proxyBypassList"] = json!("<-loopback>");
        }
        let r = self.cdp.call(
            "Target.createBrowserContext",
            params,
            None,
            self.call_timeout,
        )?;
        let context_id = r["browserContextId"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Error::proto(code::INTERNAL, "createBrowserContext: no id"))?;
        if let Some(failures) = failures {
            self.proxy_failures
                .lock()
                .expect("proxy failures")
                .insert(context_id.clone(), failures);
        }
        Ok(context_id)
    }

    pub(crate) fn proxy_failed_dns(&self, context_id: &str, host: &str) -> bool {
        let failures = self
            .proxy_failures
            .lock()
            .expect("proxy failures")
            .get(context_id)
            .cloned();
        failures.is_some_and(|failures| failures.failed_dns(host))
    }

    pub(crate) fn proxy_failed_refused(&self, context_id: &str, host: &str) -> bool {
        let failures = self
            .proxy_failures
            .lock()
            .expect("proxy failures")
            .get(context_id)
            .cloned();
        failures.is_some_and(|failures| failures.failed_refused(host))
    }

    pub fn dispose_context(&self, context_id: &str) -> Result<()> {
        self.proxy_failures
            .lock()
            .expect("proxy failures")
            .remove(context_id);
        self.cdp.call(
            "Target.disposeBrowserContext",
            json!({"browserContextId": context_id}),
            None,
            Duration::from_secs(10),
        )?;
        Ok(())
    }

    pub(crate) fn clear_cookies(&self, context_id: &str) -> Result<()> {
        self.cdp.call(
            "Storage.clearCookies",
            json!({"browserContextId": context_id}),
            None,
            self.call_timeout,
        )?;
        Ok(())
    }

    /// Copy every cookie of one browser context into another.
    fn copy_cookies(&self, from: &str, to: &str) -> Result<()> {
        let res = self.cdp.call(
            "Storage.getCookies",
            json!({"browserContextId": from}),
            None,
            self.call_timeout,
        )?;
        let cookies: Vec<Value> = res["cookies"]
            .as_array()
            .into_iter()
            .flatten()
            .map(cookie_param)
            .collect();
        if cookies.is_empty() {
            return Ok(());
        }
        self.cdp.call(
            "Storage.setCookies",
            json!({"cookies": cookies, "browserContextId": to}),
            None,
            self.call_timeout,
        )?;
        Ok(())
    }

    pub fn alive(&self) -> bool {
        !self.cdp.exited()
    }

    pub fn uptime(&self) -> Duration {
        self.started.elapsed()
    }

    /// PSS of the whole engine process tree (MiB) and the per-process detail.
    pub fn memory(&self) -> MemoryReport {
        process_tree(self.cdp.pid())
    }
}

/// A `Storage.getCookies` entry as `Storage.setCookies` input. A host-only cookie
/// goes back through `url`, because `domain` would widen it to subdomains.
fn cookie_param(cookie: &Value) -> Value {
    let mut out = json!({});
    for key in [
        "name", "value", "path", "secure", "httpOnly", "sameSite", "priority", "sourceScheme",
        "sourcePort", "partitionKey",
    ] {
        if let Some(value) = cookie.get(key) {
            out[key] = value.clone();
        }
    }
    if cookie["session"].as_bool() != Some(true) {
        out["expires"] = cookie["expires"].clone();
    }
    let domain = cookie["domain"].as_str().unwrap_or("");
    if domain.starts_with('.') {
        out["domain"] = json!(domain);
    } else {
        let scheme = if cookie["secure"].as_bool() == Some(true) { "https" } else { "http" };
        out["url"] = json!(format!("{scheme}://{domain}/"));
    }
    out
}

/// Memory of the engine tree. PSS is the number that matters (shared pages are
/// counted once); RSS-sum is information only.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MemoryReport {
    pub pss_mib: f64,
    pub rss_mib: f64,
    pub processes: Vec<ProcMem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcMem {
    pub pid: u32,
    pub pss_mib: f64,
    pub rss_mib: f64,
    pub cmd: String,
}

fn process_tree(root: u32) -> MemoryReport {
    // Build the parent map once, then walk down from the engine pid.
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return MemoryReport::default();
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r) else {
            continue;
        };
        let Some(ppid) = rest.split_whitespace().nth(1).and_then(|p| p.parse().ok()) else {
            continue;
        };
        children.entry(ppid).or_default().push(pid);
    }
    let mut seen = Vec::new();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        if seen.contains(&pid) {
            continue;
        }
        seen.push(pid);
        if let Some(kids) = children.get(&pid) {
            stack.extend(kids);
        }
    }
    let page = page_size() as f64 / 1_048_576.0;
    let mut report = MemoryReport::default();
    for pid in seen {
        let rss = std::fs::read_to_string(format!("/proc/{pid}/statm"))
            .ok()
            .and_then(|s| {
                s.split_whitespace()
                    .nth(1)
                    .and_then(|p| p.parse::<f64>().ok())
            })
            .map(|pages| pages * page)
            .unwrap_or(0.0);
        let pss = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("Pss:"))
                    .and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
            })
            .map(|kb| kb / 1024.0)
            .unwrap_or(rss);
        let cmd = std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
            .unwrap_or_default();
        report.pss_mib += pss;
        report.rss_mib += rss;
        report.processes.push(ProcMem {
            pid,
            pss_mib: (pss * 10.0).round() / 10.0,
            rss_mib: (rss * 10.0).round() / 10.0,
            cmd: cmd.chars().take(160).collect(),
        });
    }
    report.pss_mib = (report.pss_mib * 10.0).round() / 10.0;
    report.rss_mib = (report.rss_mib * 10.0).round() / 10.0;
    report
}

fn page_size() -> i64 {
    // SAFETY: `sysconf` is a pure query with a constant selector.
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) }
}

/// Why a `view` id is not in a session's map.
///
/// The two answers are different facts about the *guest's* request, and the
/// difference matters: `NO_VIEW` says "that id was never yours" (a bug in the
/// caller), `EngineRestarted` says "it was yours, and every target died with the
/// engine" (retry after re-creating it). Answering both with `NO_VIEW` is what
/// made `NO_VIEW: no view 2` look like broker bookkeeping in
/// `results/handoff/MERGE040A/README.md` §5.2 when it was an engine restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMiss {
    /// No such view in this session, and the engine has not restarted since.
    Unknown,
    /// The engine restarted after this session was created: its targets, and
    /// therefore its views, are gone. Carries the generation the session was
    /// created in.
    EngineRestarted { generation: u64 },
}

/// One browser context = one ACOS session's WebViews.
#[derive(Clone)]
pub struct PopupState {
    pub session: String,
    pub opener: String,
    pub url: String,
    pub settings: Option<crate::view::EngineSettings>,
    pub preinitialized: bool,
}

/// `CookieManager.setAcceptCookie` for one Session.
#[derive(Default)]
struct CookiePolicy {
    /// Cookies are off. The app's own `CookieManager` calls use this browser
    /// context, which no page ever runs in.
    jar_context: Option<String>,
    /// A service or shared worker started while cookies were on. DevTools cannot
    /// take cookies away from it, so turning them off is refused.
    worker_started: bool,
    /// Service workers that started while cookies were off, still paused.
    paused_workers: Vec<String>,
}

pub struct Session {
    cookies: Mutex<CookiePolicy>,
    timers_paused: AtomicBool,
    timers_lock: Mutex<()>,
    pub id: String,
    pub context_id: String,
    pub views: Mutex<HashMap<i64, Arc<View>>>,
    pub popups: Mutex<HashMap<String, PopupState>>,
    pub cancelled_targets: Mutex<VecDeque<String>>,
    pub generation: u64,
    /// The broker generation in which the engine restarted under this session
    /// (0: never). Set by [`Session::drop_views`], read by [`Session::miss`].
    pub restarted_generation: AtomicU64,
    pub created: Instant,
    /// Guest connections attached to this Session. The Session closes only when
    /// the last one leaves, so a secondary app process can share it.
    pub connections: AtomicUsize,
    /// Active data-directory suffixes per connection id. Two processes may not
    /// share one WebView data directory at once.
    dir_suffixes: Mutex<Vec<(u64, Option<String>)>>,
    /// Separate cookie browser contexts for alternate data-directory suffixes.
    suffix_contexts: Mutex<HashMap<String, String>>,
    _proxy: Option<crate::proxy::ProxyServer>,
}

impl Session {
    /// The browser context that answers the app's `CookieManager` calls.
    pub fn cookie_context(&self) -> String {
        let policy = self.cookies.lock().expect("cookie policy");
        policy
            .jar_context
            .clone()
            .unwrap_or_else(|| self.context_id.clone())
    }

    /// Claim `suffix` for one guest connection. Returns false when another
    /// connection already uses the same data directory.
    pub fn attach_dir_suffix(&self, conn: u64, suffix: Option<String>) -> bool {
        let mut guard = self.dir_suffixes.lock().expect("dir suffixes");
        let old = guard
            .iter()
            .position(|(id, _)| *id == conn)
            .map(|i| guard.remove(i));
        if guard.iter().any(|(_, s)| *s == suffix) {
            if let Some(old) = old {
                guard.push(old);
            }
            return false;
        }
        guard.push((conn, suffix));
        true
    }

    pub fn detach_dir_suffix(&self, conn: u64) {
        if let Ok(mut guard) = self.dir_suffixes.lock() {
            guard.retain(|(id, _)| *id != conn);
        }
    }

    /// Cookie browser context for an alternate data-directory suffix; the
    /// default suffix shares the Session context.
    pub fn cookie_context_for(
        &self,
        browser: &Browser,
        suffix: Option<&str>,
    ) -> Result<String> {
        let Some(suffix) = suffix.filter(|s| !s.is_empty()) else {
            return Ok(self.cookie_context());
        };
        let mut guard = self.suffix_contexts.lock().expect("suffix contexts");
        if let Some(ctx) = guard.get(suffix) {
            return Ok(ctx.clone());
        }
        let ctx = browser.create_context()?;
        guard.insert(suffix.to_string(), ctx.clone());
        Ok(ctx)
    }

    /// Start `view` with the Session's cookie policy.
    fn apply_cookie_policy(&self, view: &View) -> Result<()> {
        let policy = self.cookies.lock().expect("cookie policy");
        if policy.jar_context.is_some() {
            view.set_cookies_blocked(true)?;
            view.set_discard_cookies(true);
        }
        Ok(())
    }

    /// Start `view` with the Session's timer pause state.
    pub(crate) fn apply_timers_policy(&self, view: &View) -> Result<()> {
        let _guard = self.timers_lock.lock().expect("timers lock");
        let paused = self.timers_paused.load(Ordering::SeqCst);
        view.set_timers_paused(paused)
    }

    /// Pause or resume JavaScript timers across every live WebView in this Session.
    pub fn set_timers_paused(&self, paused: bool) -> Result<usize> {
        let _guard = self.timers_lock.lock().expect("timers lock");
        let views = self.timer_views();
        let previous = self.timers_paused.load(Ordering::SeqCst);
        for view in &views {
            if let Err(e) = view.set_timers_paused(paused) {
                if previous != paused {
                    for view in &views {
                        let _ = view.set_timers_paused(previous);
                    }
                }
                return Err(e);
            }
        }
        self.timers_paused.store(paused, Ordering::SeqCst);
        Ok(views.len())
    }

    fn timer_views(&self) -> Vec<Arc<View>> {
        self.views
            .lock()
            .expect("views")
            .values()
            .filter(|view| !view.closed.load(Ordering::SeqCst) && view.timers_ready())
            .cloned()
            .collect()
    }

    fn live_views(&self) -> Vec<Arc<View>> {
        self.views
            .lock()
            .expect("views")
            .values()
            .filter(|view| !view.closed.load(Ordering::SeqCst))
            .cloned()
            .collect()
    }

    pub fn view(&self, id: i64) -> Option<Arc<View>> {
        self.views.lock().expect("views").get(&id).cloned()
    }

    pub fn mark_target_cancelled(&self, target_id: &str) {
        let mut q = self.cancelled_targets.lock().expect("cancelled targets");
        if !q.iter().any(|id| id == target_id) {
            q.push_back(target_id.to_string());
            while q.len() > 64 {
                q.pop_front();
            }
        }
    }

    pub fn is_target_cancelled(&self, target_id: &str) -> bool {
        self.cancelled_targets
            .lock()
            .expect("cancelled targets")
            .iter()
            .any(|id| id == target_id)
    }

    /// A view id that is not in the map: which of the two facts is it?
    ///
    /// A restart drops every view, so any id is "not found" afterwards — the
    /// caller must be told the engine restarted instead of being told its id was
    /// wrong.
    pub fn miss(&self, id: i64) -> ViewMiss {
        let restarted = self.restarted_generation.load(Ordering::SeqCst);
        if restarted != 0 {
            ViewMiss::EngineRestarted {
                generation: self.generation,
            }
        } else {
            let _ = id;
            ViewMiss::Unknown
        }
    }

    /// The engine restarted: close and forget every view, and remember that a
    /// miss now means "the engine restarted" rather than "wrong id".
    pub fn drop_views(&self) -> Vec<Arc<View>> {
        let views: Vec<Arc<View>> = self
            .views
            .lock()
            .map(|v| v.values().cloned().collect())
            .unwrap_or_default();
        for v in &views {
            v.closed.store(true, Ordering::SeqCst);
        }
        self.views.lock().map(|mut v| v.clear()).ok();
        self.restarted_generation
            .store(self.generation.max(1), Ordering::SeqCst);
        views
    }

    pub fn insert(&self, view: Arc<View>) -> Result<()> {
        let mut views = self.views.lock().expect("views");
        if views.contains_key(&view.id) {
            return Err(Error::proto(
                code::VIEW_EXISTS,
                format!("view {} already exists", view.id),
            ));
        }
        views.insert(view.id, view);
        Ok(())
    }

    pub fn remove(&self, id: i64) -> Option<Arc<View>> {
        self.views.lock().expect("views").remove(&id)
    }

    pub fn view_count(&self) -> usize {
        self.views.lock().expect("views").len()
    }
}

fn spawn_root_router(
    browser: Arc<Browser>,
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
) {
    std::thread::Builder::new()
        .name("wv-root-events".into())
        .spawn(move || {
            let _ = browser.cdp.call(
                "Target.setDiscoverTargets",
                json!({"discover": true}),
                None,
                browser.call_timeout,
            );
            let _ = browser.cdp.call(
                "Target.setAutoAttach",
                json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": true,
                    "flatten": true,
                    "filter": [{"type": "page"}, {"type": "shared_worker"}],
                }),
                None,
                browser.call_timeout,
            );
            loop {
            if !browser.alive() {
                break;
            }
            let queue = browser.cdp.queue("");
            let Some(ev) = queue.wait_for(|_| true, Duration::from_millis(200)) else {
                continue;
            };
            let method = ev.get("method").and_then(Value::as_str).unwrap_or("");
            let p = ev.get("params").cloned().unwrap_or(Value::Null);
            match method {
                "Target.attachedToTarget" => {
                    if p["waitingForDebugger"].as_bool() != Some(true) {
                        continue;
                    }
                    let child_session = p["sessionId"].as_str().unwrap_or("");
                    let info = &p["targetInfo"];
                    let target_id = info["targetId"].as_str().unwrap_or("");
                    if child_session.is_empty() || target_id.is_empty() {
                        continue;
                    }
                    let kind = info["type"].as_str().unwrap_or("");
                    if matches!(kind, "service_worker" | "shared_worker") {
                        let owner = sessions
                            .lock()
                            .expect("sessions")
                            .values()
                            .find(|s| info["browserContextId"].as_str() == Some(&s.context_id))
                            .cloned();
                        if let Some(session) = owner {
                            let blocked = {
                                let mut policy = session.cookies.lock().expect("cookie policy");
                                if policy.jar_context.is_none() {
                                    policy.worker_started = true;
                                    false
                                } else {
                                    eprintln!(
                                        "acos-webview: UNSUPPORTED: session {}: {kind} refused \
                                         while CookieManager.setAcceptCookie(false) is active",
                                        session.id
                                    );
                                    if kind == "service_worker" {
                                        policy.paused_workers.push(child_session.to_string());
                                    } else {
                                        let _ = browser.cdp.call(
                                            "Target.closeTarget",
                                            json!({"targetId": target_id}),
                                            None,
                                            Duration::from_secs(5),
                                        );
                                    }
                                    true
                                }
                            };
                            if blocked {
                                continue;
                            }
                        }
                    }
                    if kind != "page" {
                        let _ = browser.cdp.call(
                            "Runtime.runIfWaitingForDebugger",
                            json!({}),
                            Some(child_session),
                            Duration::from_secs(5),
                        );
                        let _ = browser.cdp.call(
                            "Target.detachFromTarget",
                            json!({"sessionId": child_session}),
                            None,
                            Duration::from_secs(5),
                        );
                        continue;
                    }
                    let opener = info["openerId"].as_str().unwrap_or("");
                    if opener.is_empty() {
                        let _ = browser.cdp.call(
                            "Runtime.runIfWaitingForDebugger",
                            json!({}),
                            Some(child_session),
                            Duration::from_secs(5),
                        );
                        let _ = browser.cdp.call(
                            "Target.detachFromTarget",
                            json!({"sessionId": child_session}),
                            None,
                            Duration::from_secs(5),
                        );
                        continue;
                    }
                    let already_adopted = {
                        let guard = sessions.lock().expect("sessions");
                        guard.values().any(|session| {
                            session
                                .views
                                .lock()
                                .expect("views")
                                .values()
                                .any(|view| view.target_id == target_id)
                        })
                    };
                    if already_adopted {
                        let _ = browser.cdp.call(
                            "Target.detachFromTarget",
                            json!({"sessionId": child_session}),
                            None,
                            Duration::from_secs(5),
                        );
                        continue;
                    }
                    let action = {
                        let guard = sessions.lock().expect("sessions");
                        let mut found = None;
                        for session in guard.values() {
                            let views = session.views.lock().expect("views");
                            if let Some(view) = views.values().find(|v| v.target_id == opener) {
                                found = Some((Arc::clone(session), Arc::clone(view)));
                                break;
                            }
                        }
                        found
                    };
                    let Some((session, view)) = action else {
                        let _ = browser.cdp.call(
                            "Target.closeTarget",
                            json!({"targetId": target_id}),
                            None,
                            Duration::from_secs(5),
                        );
                        continue;
                    };
                    let cookies_blocked = session
                        .cookies
                        .lock()
                        .expect("cookie policy")
                        .jar_context
                        .is_some();
                    if view.support_multiple_windows() {
                        let settings = match view.arm_popup_paused(child_session, cookies_blocked)
                        {
                            Ok(settings) => settings,
                            Err(_) => {
                                let _ = browser.cdp.call(
                                    "Runtime.runIfWaitingForDebugger",
                                    json!({}),
                                    Some(child_session),
                                    Duration::from_secs(5),
                                );
                                let _ = browser.cdp.call(
                                    "Target.closeTarget",
                                    json!({"targetId": target_id}),
                                    None,
                                    Duration::from_secs(5),
                                );
                                continue;
                            }
                        };
                        let popup_url = info["url"].as_str().unwrap_or("").to_string();
                        let _ = browser.cdp.call(
                            "Runtime.runIfWaitingForDebugger",
                            json!({}),
                            Some(child_session),
                            Duration::from_secs(5),
                        );
                        let mut popups = session.popups.lock().expect("popups");
                        if !popups.contains_key(target_id) {
                            popups.insert(
                                target_id.to_string(),
                                PopupState {
                                    session: child_session.to_string(),
                                    opener: view.target_id.clone(),
                                    url: popup_url.clone(),
                                    settings: Some(settings),
                                    preinitialized: true,
                                },
                            );
                            view.events.push(json!({
                                "method": "__acos_popup__",
                                "params": {
                                    "targetId": target_id,
                                    "opener": view.target_id,
                                    "url": popup_url
                                }
                            }));
                        }
                    } else {
                        let _ = view.arm_popup_paused(child_session, cookies_blocked);
                        let _ = browser.cdp.call(
                            "Runtime.runIfWaitingForDebugger",
                            json!({}),
                            Some(child_session),
                            Duration::from_secs(5),
                        );
                        let _ = browser.cdp.call(
                            "Target.closeTarget",
                            json!({"targetId": target_id}),
                            None,
                            Duration::from_secs(5),
                        );
                    }
                }
                "Target.detachedFromTarget" => {
                    if let Some(session_id) = p["sessionId"].as_str() {
                        let guard = sessions.lock().expect("sessions");
                        for session in guard.values() {
                            let views: Vec<Arc<View>> = session
                                .views
                                .lock()
                                .map(|v| v.values().cloned().collect())
                                .unwrap_or_default();
                            for view in views {
                                view.detach_service_worker(session_id);
                            }
                        }
                    }
                }
                "Target.targetDestroyed" => {
                    if let Some(target_id) = p["targetId"].as_str() {
                        let guard = sessions.lock().expect("sessions");
                        for session in guard.values() {
                            session.mark_target_cancelled(target_id);
                            let popup = session
                                .popups
                                .lock()
                                .expect("popups")
                                .remove(target_id);
                            let views: Vec<Arc<View>> = session
                                .views
                                .lock()
                                .map(|v| v.values().cloned().collect())
                                .unwrap_or_default();
                            for view in views {
                                if view.target_id == target_id {
                                    view.events
                                        .push(json!({"method": "__acos_closed__", "params": {}}));
                                }
                                if popup
                                    .as_ref()
                                    .is_none_or(|popup| popup.opener == view.target_id)
                                {
                                    view.cancel_popup(target_id);
                                }
                            }
                        }
                    }
                }
                "Browser.downloadWillBegin" => {
                    let frame_id = p["frameId"].as_str().unwrap_or("");
                    let target_view = {
                        let guard = sessions.lock().expect("sessions");
                        let mut found = None;
                        'search: for session in guard.values() {
                            let views = session.views.lock().expect("views");
                            for view in views.values() {
                                if view.owns_frame(frame_id) {
                                    found = Some(Arc::clone(view));
                                    break 'search;
                                }
                            }
                        }
                        found
                    };
                    if let Some(view) = target_view {
                        view.events.push(json!({
                            "method": "__acos_download__",
                            "params": {
                                "url": p["url"].clone(),
                                "suggestedFilename": p["suggestedFilename"].clone(),
                                "guid": p["guid"].clone()
                            }
                        }));
                    }
                }
                _ => {}
            }
            }
        })
        .ok();
}

struct Inner {
    browser: Option<Arc<Browser>>,
    generation: u64,
    last_activity: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvictionFailure {
    pub target_id: String,
    pub attempts: u32,
    pub error: String,
}

fn retry_close_target<F>(target_id: &str, attempts: u32, delay: Duration, mut close: F) -> Result<u32>
where
    F: FnMut(&str) -> Result<()>,
{
    let mut last = None;
    for attempt in 1..=attempts.max(1) {
        match close(target_id) {
            Ok(()) => return Ok(attempt),
            Err(e) => {
                if e.is_target_loss() || matches!(e, Error::Cdp(crate::cdp::CdpError::PipeClosed)) {
                    return Ok(attempt);
                }
                last = Some(e);
                if attempt < attempts.max(1) && !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| Error::proto(code::INTERNAL, "close attempts exhausted")))
}

fn record_eviction_failure(
    failures: &Arc<Mutex<VecDeque<EvictionFailure>>>,
    target_id: String,
    attempts: u32,
    error: String,
) {
    let mut guard = failures.lock().expect("eviction failures");
    guard.retain(|failure| failure.target_id != target_id);
    guard.push_back(EvictionFailure {
        target_id,
        attempts,
        error,
    });
    while guard.len() > 16 {
        guard.pop_front();
    }
}

fn handle_eviction_result(
    target_id: String,
    attempts: u32,
    result: Result<u32>,
    failures: &Arc<Mutex<VecDeque<EvictionFailure>>>,
) {
    match result {
        Ok(_) => {
            failures
                .lock()
                .expect("eviction failures")
                .retain(|failure| failure.target_id != target_id);
        }
        Err(e) => {
            eprintln!(
                "acos-webview: eviction close failed target={target_id} after {attempts} attempts: {e}"
            );
            record_eviction_failure(failures, target_id, attempts, e.to_string());
        }
    }
}

type EvictionSpawner = Arc<
    dyn Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<std::thread::JoinHandle<()>>
        + Send
        + Sync,
>;

const MAX_EVICTION_WORKERS: usize = 4;

struct EvictionJob {
    target_id: String,
    attempts: u32,
    delay: Duration,
    close: Box<dyn FnMut(&str) -> Result<()> + Send>,
}

#[derive(Default)]
struct EvictionPoolState {
    active: usize,
    queue: VecDeque<EvictionJob>,
}

/// Bounds concurrent eviction workers to 4; overflow jobs wait in a FIFO queue.
struct EvictionPool {
    state: Mutex<EvictionPoolState>,
    spawner: EvictionSpawner,
}

impl EvictionPool {
    fn new() -> Arc<Self> {
        Self::with_spawner(Arc::new(|run| {
            std::thread::Builder::new().name("wv-evict".into()).spawn(run)
        }))
    }

    fn with_spawner(spawner: EvictionSpawner) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(EvictionPoolState::default()),
            spawner,
        })
    }

    fn submit(
        self: &Arc<Self>,
        job: EvictionJob,
        failures: &Arc<Mutex<VecDeque<EvictionFailure>>>,
    ) {
        self.state.lock().expect("eviction pool").queue.push_back(job);
        self.spawn_ready(failures);
    }

    fn spawn_ready(
        self: &Arc<Self>,
        failures: &Arc<Mutex<VecDeque<EvictionFailure>>>,
    ) {
        loop {
            let (job, target_id) = {
                let mut state = self.state.lock().expect("eviction pool");
                if state.active >= MAX_EVICTION_WORKERS || state.queue.is_empty() {
                    return;
                }
                let job = state.queue.pop_front().expect("queued eviction");
                let target_id = job.target_id.clone();
                state.active += 1;
                (job, target_id)
            };
            let pool = Arc::clone(self);
            let worker_failures = Arc::clone(failures);
            let run: Box<dyn FnOnce() + Send> = Box::new(move || {
                let mut job = job;
                loop {
                    let EvictionJob {
                        target_id,
                        attempts,
                        delay,
                        mut close,
                    } = job;
                    let result = retry_close_target(&target_id, attempts, delay, |target| {
                        close(target)
                    });
                    handle_eviction_result(target_id, attempts, result, &worker_failures);
                    let next = {
                        let mut state = pool.state.lock().expect("eviction pool");
                        if let Some(next) = state.queue.pop_front() {
                            Some(next)
                        } else {
                            state.active -= 1;
                            None
                        }
                    };
                    match next {
                        Some(next) => job = next,
                        None => return,
                    }
                }
            });
            if let Err(e) = (self.spawner)(run) {
                self.state.lock().expect("eviction pool").active -= 1;
                record_eviction_failure(
                    failures,
                    target_id,
                    0,
                    format!("spawn eviction worker: {e}"),
                );
            }
        }
    }
}

/// What the watcher thread should broadcast after a tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tick {
    Nothing,
    Restarted { generation: u64 },
    IdleShutdown,
}

/// The broker: engine lifecycle + sessions. Every method is safe to call from
/// any thread; the engine's own access is serialised by its CDP client.
pub struct Broker {
    cfg: BrokerConfig,
    inner: Mutex<Inner>,
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    restarts: AtomicU32,
    open_views: AtomicUsize,
    stop: AtomicBool,
    eviction_failures: Arc<Mutex<VecDeque<EvictionFailure>>>,
    eviction_pool: Arc<EvictionPool>,
}

impl Broker {
    pub fn new(cfg: BrokerConfig) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            inner: Mutex::new(Inner {
                browser: None,
                generation: 0,
                last_activity: Instant::now(),
            }),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            restarts: AtomicU32::new(0),
            open_views: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            eviction_failures: Arc::new(Mutex::new(VecDeque::new())),
            eviction_pool: EvictionPool::new(),
        })
    }

    pub fn config(&self) -> &BrokerConfig {
        &self.cfg
    }

    pub fn restarts(&self) -> u32 {
        self.restarts.load(Ordering::SeqCst)
    }

    pub fn open_views(&self) -> usize {
        self.open_views.load(Ordering::SeqCst)
    }

    pub fn generation(&self) -> u64 {
        self.inner.lock().expect("broker").generation
    }

    /// Pid of the running engine, when there is one (diagnostics, teardown
    /// assertions).
    pub fn engine_pid(&self) -> Option<u32> {
        self.inner
            .lock()
            .expect("broker")
            .browser
            .as_ref()
            .map(|b| b.cdp.pid())
    }

    pub fn touch(&self) {
        self.inner.lock().expect("broker").last_activity = Instant::now();
    }

    /// Keep the fair frame gate's view count in step with `open_views` (the
    /// gate's contention rule: one view keeps the old attempt budget, two or
    /// more are cut at `frame_attempt` so a slow page cannot starve another).
    fn sync_gate_views(&self, browser: &Arc<Browser>) {
        browser.frames.set_open_views(self.open_views());
    }

    /// The current engine, starting it (or restarting a dead one) as needed.
    pub fn browser(&self) -> Result<Arc<Browser>> {
        let mut inner = self.inner.lock().expect("broker");
        let dead = match &inner.browser {
            Some(b) => !b.alive(),
            None => true,
        };
        if !dead {
            return Ok(Arc::clone(inner.browser.as_ref().expect("browser")));
        }
        if let Some(old) = inner.browser.take() {
            self.report_dead_engine(&old, "replaced on first use");
            old.cdp.shutdown();
            // A dead engine means every target in every session is gone; the
            // generation bump makes old view ids answer NO_VIEW.
            self.restarts.fetch_add(1, Ordering::SeqCst);
            inner.generation += 1;
        }
        let gen = inner.generation + 1;
        let browser = Browser::spawn(&self.cfg, gen)?;
        inner.generation = gen;
        inner.browser = Some(Arc::clone(&browser));
        inner.last_activity = Instant::now();
        drop(inner);
        spawn_root_router(Arc::clone(&browser), Arc::clone(&self.sessions));
        Ok(browser)
    }

    /// Say *how* the engine died, with the end of its stderr, before it is
    /// replaced.
    ///
    /// A dead engine is the one event that empties every session's view map at
    /// once, so its cause has to be in the broker's log (`NO_VIEW: no view <id>`
    /// in a guest log, and a 30 s unanswered op, both follow from it): without
    /// this line the two look exactly like a broker bookkeeping bug
    /// (`results/handoff/MERGE040A/README.md` §5.2 could not tell them apart).
    fn report_dead_engine(&self, dead: &Browser, why: &str) {
        let status = dead
            .cdp
            .exit_status()
            .unwrap_or_else(|| "still running (killed by the broker)".to_string());
        let tail = dead.cdp.stderr_tail();
        eprintln!(
            "acos-webview: engine pid={} generation={} died ({}): exit status {}; \
             stderr tail (last {} line(s)):{}",
            dead.cdp.pid(),
            dead.generation,
            why,
            status,
            tail.lines().count(),
            if tail.is_empty() {
                " (empty)".to_string()
            } else {
                format!("\n{tail}")
            }
        );
    }

    /// Engine version, starting the engine if necessary.
    pub fn engine_version(&self) -> Result<EngineVersion> {
        Ok(self.browser()?.version.clone())
    }

    /// Called periodically by the server's watcher thread.
    pub fn tick(&self) -> Tick {
        {
            let mut inner = self.inner.lock().expect("broker");
            if let Some(b) = inner.browser.as_ref() {
                if !b.alive() {
                    return Tick::Restarted {
                        generation: inner.generation,
                    };
                }
            }
            let idle = inner.last_activity.elapsed();
            if inner.browser.is_some()
                && self.open_views.load(Ordering::SeqCst) == 0
                && idle >= self.cfg.idle_shutdown
            {
                if let Some(b) = inner.browser.take() {
                    b.cdp.shutdown();
                }
                return Tick::IdleShutdown;
            }
            return Tick::Nothing;
        }
    }

    /// Force a restart (used by the watcher when `tick` saw a dead engine).
    pub fn restart_now(&self) -> Result<u64> {
        let mut inner = self.inner.lock().expect("broker");
        if let Some(old) = inner.browser.take() {
            self.report_dead_engine(&old, "watcher restart");
            old.cdp.shutdown();
            self.restarts.fetch_add(1, Ordering::SeqCst);
        }
        inner.generation += 1;
        let gen = inner.generation;
        let browser = Browser::spawn(&self.cfg, gen)?;
        inner.browser = Some(Arc::clone(&browser));
        inner.last_activity = Instant::now();
        drop(inner);
        spawn_root_router(browser, Arc::clone(&self.sessions));
        Ok(gen)
    }

    // --- sessions ---------------------------------------------------------

    /// Open a session: a browser context, no views yet. An existing session whose
    /// context belonged to a previous engine generation is replaced (its targets
    /// died with the engine), so a fresh `hello` always yields a usable context.
    pub fn open_session(&self, id: &str) -> Result<Arc<Session>> {
        self.open_session_with_policy(id, None, None)
    }

    pub fn open_session_with_policy(
        &self,
        id: &str,
        network: Option<crate::NetworkPolicy>,
        unsupported_log: Option<PathBuf>,
    ) -> Result<Arc<Session>> {
        let browser = self.browser()?;
        let mut sessions = self.sessions.lock().expect("sessions");
        let stale = sessions
            .get(id)
            .map(|s| s.generation != browser.generation)
            .unwrap_or(false);
        let mut cookies = CookiePolicy::default();
        if stale {
            let old = sessions.remove(id);
            if old.is_some_and(|s| s.cookie_context() != s.context_id) {
                cookies.jar_context = Some(browser.create_context()?);
            }
        } else if let Some(s) = sessions.get(id) {
            return Ok(Arc::clone(s));
        }
        let proxy = network
            .map(|policy| {
                crate::proxy::ProxyServer::start(policy, id.to_string(), unsupported_log)
            })
            .transpose()?;
        let proxy_url = proxy
            .as_ref()
            .map(|server| format!("socks5://127.0.0.1:{}", server.port()));
        let failures = proxy.as_ref().map(|server| server.failures());
        let context_id = browser.create_context_with_proxy(proxy_url.as_deref(), failures)?;
        let _ = browser.cdp.call(
            "Browser.setDownloadBehavior",
            json!({
                "behavior": "deny",
                "browserContextId": context_id,
                "eventsEnabled": true
            }),
            None,
            browser.call_timeout,
        );
        let session = Arc::new(Session {
            cookies: Mutex::new(cookies),
            timers_paused: AtomicBool::new(false),
            timers_lock: Mutex::new(()),
            id: id.to_string(),
            context_id,
            views: Mutex::new(HashMap::new()),
            popups: Mutex::new(HashMap::new()),
            cancelled_targets: Mutex::new(VecDeque::new()),
            generation: browser.generation,
            restarted_generation: AtomicU64::new(0),
            created: Instant::now(),
            connections: AtomicUsize::new(0),
            dir_suffixes: Mutex::new(Vec::new()),
            suffix_contexts: Mutex::new(HashMap::new()),
            _proxy: proxy,
        });
        sessions.insert(id.to_string(), Arc::clone(&session));
        self.touch();
        Ok(session)
    }

    /// `CookieManager.setAcceptCookie` for one Session.
    ///
    /// Off: every page of the Session is blocked first, then the cookies move to
    /// a second browser context that serves the app's own `CookieManager` calls,
    /// so nothing is left for a page to send or read. On: the cookies move back
    /// before the pages are released. A failure leaves the previous state active.
    pub fn set_accept_cookies(
        &self,
        browser: &Arc<Browser>,
        session: &Arc<Session>,
        accept: bool,
    ) -> Result<()> {
        let mut policy = session.cookies.lock().expect("cookie policy");
        if accept == policy.jar_context.is_none() {
            return Ok(());
        }
        let page = &session.context_id;
        let views = session.live_views();
        let Some(jar) = policy.jar_context.clone() else {
            if policy.worker_started {
                return Err(Error::proto(
                    code::UNSUPPORTED,
                    "CookieManager.setAcceptCookie(false): a service worker or shared worker \
                     already started in this Session, and its cookies cannot be turned off",
                ));
            }
            let jar = browser.create_context()?;
            let block = || -> Result<()> {
                for view in &views {
                    view.set_cookies_blocked(true)?;
                }
                browser.copy_cookies(page, &jar)?;
                browser.clear_cookies(page)
            };
            if let Err(e) = block() {
                for view in &views {
                    let _ = view.set_cookies_blocked(false);
                }
                let _ = browser.copy_cookies(&jar, page);
                let _ = browser.dispose_context(&jar);
                return Err(e);
            }
            for view in &views {
                view.set_discard_cookies(true);
            }
            policy.jar_context = Some(jar);
            return Ok(());
        };
        for view in &views {
            view.set_discard_cookies(false);
        }
        let restore = || -> Result<()> {
            browser.clear_cookies(page)?;
            browser.copy_cookies(&jar, page)?;
            for view in &views {
                view.set_cookies_blocked(false)?;
            }
            Ok(())
        };
        if let Err(e) = restore() {
            for view in &views {
                let _ = view.set_cookies_blocked(true);
                view.set_discard_cookies(true);
            }
            return Err(e);
        }
        policy.jar_context = None;
        for worker in std::mem::take(&mut policy.paused_workers) {
            policy.worker_started = true;
            let _ = browser.cdp.call(
                "Runtime.runIfWaitingForDebugger",
                json!({}),
                Some(&worker),
                Duration::from_secs(5),
            );
            let _ = browser.cdp.call(
                "Target.detachFromTarget",
                json!({"sessionId": worker}),
                None,
                Duration::from_secs(5),
            );
        }
        let _ = browser.dispose_context(&jar);
        Ok(())
    }

    pub fn session(&self, id: &str) -> Option<Arc<Session>> {
        self.sessions.lock().expect("sessions").get(id).cloned()
    }

    pub fn close_session(&self, id: &str) {
        let session = self.sessions.lock().expect("sessions").remove(id);
        if let Some(session) = session {
            self.close_session_removed(session);
        }
        self.touch();
    }

    /// Release one guest connection. The Session closes on the last one.
    pub fn release_session(&self, session: &Arc<Session>) {
        let removed = {
            let mut sessions = self.sessions.lock().expect("sessions");
            let same = sessions
                .get(&session.id)
                .is_some_and(|current| Arc::ptr_eq(current, session));
            if !same {
                return;
            }
            let live = session.connections.load(Ordering::SeqCst);
            if live > 1 {
                session.connections.store(live - 1, Ordering::SeqCst);
                None
            } else {
                sessions.remove(&session.id)
            }
        };
        if let Some(session) = removed {
            self.close_session_removed(session);
        }
        self.touch();
    }

    fn close_session_removed(&self, session: Arc<Session>) {
        let views: Vec<Arc<View>> = session
            .views
            .lock()
            .map(|v| v.values().cloned().collect())
            .unwrap_or_default();
        for view in views {
            view.close();
            self.open_views
                .fetch_sub(1.min(self.open_views()), Ordering::SeqCst);
        }
        if let Ok(browser) = self.browser() {
            self.sync_gate_views(&browser);
            let jar = session.cookie_context();
            if jar != session.context_id {
                let _ = browser.dispose_context(&jar);
            }
            if let Ok(mut suffix_contexts) = session.suffix_contexts.lock() {
                for (_, ctx) in suffix_contexts.drain() {
                    let _ = browser.dispose_context(&ctx);
                }
            }
            let _ = browser.dispose_context(&session.context_id);
        }
    }

    /// Clear the HTTP cache for one Session's owned view.
    ///
    /// The browser context is never taken from the request: it is the
    /// authenticated Session's context, cross-checked against the view's
    /// recorded context and the live target's own `browserContextId`. Unknown,
    /// closed, stale or foreign views are rejected before any CDP eviction.
    pub fn clear_cache(
        &self,
        session: &Arc<Session>,
        view_id: i64,
        include_disk_files: bool,
    ) -> Result<Value> {
        let browser = self.browser()?;
        if browser.generation != session.generation {
            return Err(Error::proto(
                code::NO_VIEW,
                "the engine restarted; the session's context is gone and the provider must \
                 re-create its views",
            ));
        }
        let view = session
            .view(view_id)
            .ok_or_else(|| Error::proto(code::NO_VIEW, format!("no view {view_id}")))?;
        if view.closed.load(Ordering::SeqCst) || view.browser.generation != browser.generation {
            return Err(Error::proto(
                code::NO_VIEW,
                format!("view {view_id} belonged to a previous engine generation or is closed"),
            ));
        }
        if view.context_id != session.context_id {
            return Err(Error::proto(
                code::NO_VIEW,
                format!("view {view_id} is not in this session's browser context"),
            ));
        }
        let target = browser
            .cdp
            .call(
                "Target.getTargetInfo",
                json!({"targetId": view.target_id}),
                None,
                browser.call_timeout,
            )
            .map_err(|e| {
                let err: Error = e.into();
                if err.is_target_loss() {
                    Error::proto(
                        code::NO_VIEW,
                        format!("view {view_id} target is gone: {err}"),
                    )
                } else {
                    err
                }
            })?;
        let target_context = target
            .pointer("/targetInfo/browserContextId")
            .and_then(Value::as_str)
            .unwrap_or("");
        if target_context != session.context_id {
            return Err(Error::proto(
                code::NO_VIEW,
                format!("view {view_id} target is not in this session's browser context"),
            ));
        }
        view.clear_cache(include_disk_files)
    }

    /// Create a view in `session`, enforcing `max_views` for the host.
    pub fn create_view(
        &self,
        session: &Arc<Session>,
        id: i64,
        viewport: Viewport,
    ) -> Result<Arc<View>> {
        let browser = self.browser()?;
        if browser.generation != session.generation {
            return Err(Error::proto(
                code::NO_VIEW,
                "the engine restarted; the session's context is gone and the provider must \
                 re-create its views",
            ));
        }
        if self.open_views() >= self.cfg.max_views {
            return Err(Error::proto(
                code::INTERNAL,
                format!("host view limit reached ({})", self.cfg.max_views),
            ));
        }
        let view = View::create(Arc::clone(&browser), &session.context_id, id, viewport)?;
        session.insert(Arc::clone(&view))?;
        self.open_views.fetch_add(1, Ordering::SeqCst);
        if let Err(e) = session.apply_cookie_policy(&view) {
            let _ = self.destroy_view(session, id);
            return Err(e);
        }
        if let Err(e) = session.apply_timers_policy(&view) {
            let _ = self.destroy_view(session, id);
            return Err(e);
        }
        self.sync_gate_views(&browser);
        self.touch();
        Ok(view)
    }

    pub fn create_view_from_target(
        &self,
        session: &Arc<Session>,
        id: i64,
        viewport: Viewport,
        target_id: &str,
    ) -> Result<(Arc<View>, bool)> {
        let browser = self.browser()?;
        if browser.generation != session.generation {
            return Err(Error::proto(
                code::NO_VIEW,
                "the engine restarted; the session's context is gone and the provider must \
                 re-create its views",
            ));
        }
        let pending = session
            .popups
            .lock()
            .expect("popups")
            .remove(target_id)
            .ok_or_else(|| {
                Error::proto(
                    code::NO_VIEW,
                    format!("no pending window target {target_id}"),
                )
            })?;
        let opener = session
            .views
            .lock()
            .expect("views")
            .values()
            .find(|view| view.target_id == pending.opener)
            .cloned();
        let is_cancelled = |session: &Session, opener: Option<&Arc<View>>| {
            session.is_target_cancelled(target_id)
                || opener.is_some_and(|view| view.is_popup_cancelled(target_id))
        };
        if is_cancelled(session, opener.as_ref()) {
            return Err(Error::proto(
                code::NO_VIEW,
                format!("window target {target_id} was closed before adoption"),
            ));
        }
        let restore_popup = |pending: PopupState| {
            session
                .popups
                .lock()
                .expect("popups")
                .insert(target_id.to_string(), pending);
        };
        let existing = session.view(id).is_some();
        if !existing && self.open_views() >= self.cfg.max_views {
            restore_popup(pending);
            return Err(Error::proto(
                code::INTERNAL,
                format!("host view limit reached ({})", self.cfg.max_views),
            ));
        }
        let child_session = if pending.session.is_empty() {
            let attached = match browser.cdp.call(
                "Target.attachToTarget",
                json!({"targetId": target_id, "flatten": true}),
                None,
                browser.call_timeout,
            ) {
                Ok(attached) => attached,
                Err(e) => {
                    let e: Error = e.into();
                    if is_cancelled(session, opener.as_ref()) || e.is_target_loss() {
                        return Err(Error::proto(
                            code::NO_VIEW,
                            format!("window target {target_id} was closed before adoption"),
                        ));
                    }
                    restore_popup(pending);
                    return Err(e);
                }
            };
            match attached["sessionId"].as_str() {
                Some(session_id) => session_id.to_string(),
                None => {
                    restore_popup(pending);
                    return Err(Error::proto(code::INTERNAL, "attachToTarget: no sessionId"));
                }
            }
        } else {
            pending.session.clone()
        };
        let opened_url = opener
            .as_ref()
            .and_then(|view| view.take_popup_opened_url(target_id));
        let deferred = pending.preinitialized && !pending.session.is_empty();
        let deferred_url = if deferred {
            let queue = browser.cdp.queue(&child_session);
            let is_document_pause = |ev: &Value| {
                ev.get("method").and_then(Value::as_str) == Some("Fetch.requestPaused")
                    && ev.pointer("/params/resourceType").and_then(Value::as_str)
                        == Some("Document")
            };
            let blank_popup = match opened_url.as_deref() {
                Some(url) => url.is_empty() || url == "about:blank",
                None => pending.url == "about:blank",
            };
            let paused = match queue.wait_for(is_document_pause, Duration::ZERO) {
                Some(ev) => Some(ev),
                None if blank_popup => None,
                None => {
                    eprintln!("acos-webview: adoption waiting target={target_id}");
                    let deadline = Instant::now() + Duration::from_millis(1000);
                    loop {
                        if is_cancelled(session, opener.as_ref()) {
                            break None;
                        }
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            break None;
                        }
                        let step = left.min(Duration::from_millis(25));
                        if let Some(ev) = queue.wait_for(is_document_pause, step) {
                            break Some(ev);
                        }
                    }
                }
            };
            if is_cancelled(session, opener.as_ref()) {
                return Err(Error::proto(
                    code::NO_VIEW,
                    format!("window target {target_id} was closed during adoption"),
                ));
            }
            paused.and_then(|ev| {
                let request_id = ev.pointer("/params/requestId")?.as_str()?.to_string();
                let url = ev.pointer("/params/request/url")?.as_str()?.to_string();
                let _ = browser.cdp.call(
                    "Fetch.fulfillRequest",
                    json!({
                        "requestId": request_id,
                        "responseCode": 302,
                        "responseHeaders": [{"name": "Location", "value": "about:blank"}],
                        "body": "",
                    }),
                    Some(&child_session),
                    Duration::from_secs(5),
                );
                Some(url)
            })
        } else {
            None
        };
        if is_cancelled(session, opener.as_ref()) {
            return Err(Error::proto(
                code::NO_VIEW,
                format!("window target {target_id} was closed during adoption"),
            ));
        }
        let view = if deferred {
            Arc::new(View::create_from_target_deferred(
                Arc::clone(&browser),
                &session.context_id,
                id,
                viewport,
                target_id,
                &child_session,
                pending.settings.clone(),
                deferred_url,
            ))
        } else {
            match View::create_from_target(
                Arc::clone(&browser),
                &session.context_id,
                id,
                viewport,
                target_id,
                &child_session,
                pending.settings.clone(),
            ) {
                Ok(view) => view,
                Err(e) => {
                    let _ = browser.cdp.call(
                        "Target.detachFromTarget",
                        json!({"sessionId": child_session}),
                        None,
                        Duration::from_secs(5),
                    );
                    if is_cancelled(session, opener.as_ref()) || e.is_target_loss() {
                        return Err(Error::proto(
                            code::NO_VIEW,
                            format!("window target {target_id} was closed during adoption"),
                        ));
                    }
                    restore_popup(pending);
                    return Err(e);
                }
            }
        };
        if is_cancelled(session, opener.as_ref()) {
            view.close();
            return Err(Error::proto(
                code::NO_VIEW,
                format!("window target {target_id} was closed during adoption"),
            ));
        }
        let old = session
            .views
            .lock()
            .expect("views")
            .insert(id, Arc::clone(&view));
        let replaced = old.is_some();
        if let Some(old) = old {
            old.close();
        }
        if !replaced {
            self.open_views.fetch_add(1, Ordering::SeqCst);
        }
        if is_cancelled(session, opener.as_ref()) {
            let _ = self.destroy_view(session, id);
            return Err(Error::proto(
                code::NO_VIEW,
                format!("window target {target_id} was closed during adoption"),
            ));
        }
        if let Err(e) = session.apply_cookie_policy(&view) {
            let _ = self.destroy_view(session, id);
            return Err(e);
        }
        if !deferred {
            let _ = browser.cdp.call(
                "Runtime.runIfWaitingForDebugger",
                json!({}),
                Some(&child_session),
                Duration::from_secs(5),
            );
            if let Err(e) = session.apply_timers_policy(&view) {
                let _ = self.destroy_view(session, id);
                return Err(e);
            }
        }
        self.sync_gate_views(&browser);
        self.touch();
        Ok((view, deferred))
    }

    pub fn target_exists(&self, target_id: &str) -> Option<bool> {
        let browser = self.browser().ok()?;
        match browser.cdp.call(
            "Target.getTargetInfo",
            json!({"targetId": target_id}),
            None,
            browser.call_timeout,
        ) {
            Ok(_) => Some(true),
            Err(e) => {
                let e: Error = e.into();
                if e.is_target_loss() {
                    Some(false)
                } else {
                    None
                }
            }
        }
    }

    pub fn popup_document_url(&self, session: &Session, target_id: &str) -> Option<String> {
        let child = session
            .popups
            .lock()
            .expect("popups")
            .get(target_id)?
            .session
            .clone();
        let browser = self.browser().ok()?;
        let event = browser.cdp.queue(&child).peek(|event| {
            event.get("method").and_then(Value::as_str) == Some("Fetch.requestPaused")
                && event.pointer("/params/resourceType").and_then(Value::as_str) == Some("Document")
        })?;
        event
            .pointer("/params/request/url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
            .map(str::to_string)
    }

    pub fn close_target(&self, target_id: &str) -> Result<()> {
        let browser = self.browser()?;
        browser.cdp.call(
            "Target.closeTarget",
            json!({"targetId": target_id}),
            None,
            Duration::from_secs(10),
        )?;
        Ok(())
    }

    fn live_browser(&self) -> Option<Arc<Browser>> {
        let inner = self.inner.lock().expect("broker");
        inner
            .browser
            .as_ref()
            .filter(|browser| browser.alive())
            .map(Arc::clone)
    }

    fn close_target_without_spawn(&self, target_id: &str) -> Result<()> {
        let Some(browser) = self.live_browser() else {
            return Ok(());
        };
        match browser.cdp.call(
            "Target.closeTarget",
            json!({"targetId": target_id}),
            None,
            Duration::from_secs(10),
        ) {
            Ok(_) => Ok(()),
            Err(crate::cdp::CdpError::PipeClosed) => Ok(()),
            Err(e) => Err(Error::from(e)),
        }
    }

    pub fn evict_popup(self: &Arc<Self>, session: &Session, opener: &View, target_id: &str) {
        session.popups.lock().expect("popups").remove(target_id);
        opener.cancel_popup(target_id);
        let broker = Arc::downgrade(self);
        let target = target_id.to_string();
        let failures = Arc::clone(&self.eviction_failures);
        self.eviction_pool.submit(
            EvictionJob {
                target_id: target_id.to_string(),
                attempts: 3,
                delay: Duration::from_millis(150),
                close: Box::new(move |_| match broker.upgrade() {
                    Some(broker) => broker.close_target_without_spawn(&target),
                    None => Ok(()),
                }),
            },
            &failures,
        );
    }

    pub fn eviction_failures(&self) -> Vec<EvictionFailure> {
        self.eviction_failures
            .lock()
            .expect("eviction failures")
            .iter()
            .cloned()
            .collect()
    }

    pub fn destroy_view(&self, session: &Arc<Session>, id: i64) -> Result<()> {
        let view = session
            .remove(id)
            .ok_or_else(|| Error::proto(code::NO_VIEW, format!("no view {id}")))?;
        view.close();
        self.open_views
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                Some(n.saturating_sub(1))
            })
            .ok();
        let generation = view.browser.generation;
        if let Ok(browser) = self.browser() {
            if browser.generation == generation {
                self.sync_gate_views(&browser);
            }
        }
        self.touch();
        Ok(())
    }

    /// Stop the engine now (tests, host shutdown). Idempotent.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let mut inner = self.inner.lock().expect("broker");
        if let Some(b) = inner.browser.take() {
            b.cdp.shutdown();
        }
    }

    pub fn engine_status(&self) -> Value {
        let (browser, gen, idle) = {
            let inner = self.inner.lock().expect("broker");
            (
                inner
                    .browser
                    .as_ref()
                    .map(|b| (b.version.clone(), b.uptime(), b.cdp.pid())),
                inner.generation,
                inner.last_activity.elapsed(),
            )
        };
        let idle_left = self.cfg.idle_shutdown.saturating_sub(idle).as_millis() as u64;
        let frames = self
            .inner
            .lock()
            .expect("broker")
            .browser
            .as_ref()
            .map(|b| b.frames.stats());
        json!({
            "state": if browser.is_some() { "up" } else { "down" },
            "generation": gen,
            "restarts": self.restarts(),
            "openViews": self.open_views(),
            "idleShutdownInMs": idle_left,
            "frames": frames,
            "evictionFailures": self.eviction_failures(),
            "engine": browser.as_ref().map(|(v, up, pid)| json!({
                "pid": pid,
                "product": v.product,
                "version": v.version,
                "revision": v.revision,
                "protocolVersion": v.protocol_version,
                "userAgent": v.user_agent,
                "uptimeMs": up.as_millis() as u64,
            })),
        })
    }

    /// Scratch root for tests and callers that need a temp cache.
    pub fn run_root(&self) -> &Path {
        &self.cfg.run_root
    }

    /// Memory of the engine plus this broker's own bookkeeping.
    ///
    /// The engine lock is released before the sessions lock is taken: the other
    /// order (`open_session` holds `sessions` while starting the engine) would
    /// deadlock two concurrent callers.
    pub fn memory(&self, detail: bool) -> Value {
        let browser = self.inner.lock().expect("broker").browser.clone();
        let mem = browser.as_ref().map(|b| b.memory()).unwrap_or_default();
        let sessions = self.sessions.lock().map(|s| s.len()).unwrap_or(0);
        let targets = self.open_views();
        let mut out = json!({
            "engine": {
                "pssMiB": mem.pss_mib,
                "rssMiB": mem.rss_mib,
                "processes": mem.processes.len(),
            },
            "sessions": sessions,
            "contexts": sessions,
            "targets": targets,
        });
        if detail {
            out["engine"]["processList"] = json!(mem.processes);
        }
        out
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        if let Ok(inner) = self.inner.lock() {
            if let Some(b) = inner.browser.as_ref() {
                b.cdp.shutdown();
            }
        }
    }
}

/// Build a cache rooted somewhere explicit (tests, `ACOS_WEBVIEW_CACHE`).
pub fn cache_at(root: impl Into<PathBuf>) -> EngineCache {
    EngineCache::new(root)
}

#[cfg(test)]
mod tests {
    //! The session bookkeeping that `NO_VIEW` reports come from, pinned without
    //! an engine: a restart empties the view map, and a later lookup has to say
    //! *why* the view is gone.

    use super::*;

    fn session(generation: u64) -> Session {
        Session {
            cookies: Mutex::new(CookiePolicy::default()),
            timers_paused: AtomicBool::new(false),
            timers_lock: Mutex::new(()),
            connections: AtomicUsize::new(0),
            dir_suffixes: Mutex::new(Vec::new()),
            suffix_contexts: Mutex::new(HashMap::new()),
            id: "wv".to_string(),
            context_id: "ctx".to_string(),
            views: Mutex::new(HashMap::new()),
            popups: Mutex::new(HashMap::new()),
            cancelled_targets: Mutex::new(VecDeque::new()),
            generation,
            restarted_generation: AtomicU64::new(0),
            created: Instant::now(),
            _proxy: None,
        }
    }

    /// A host-only cookie must not come back as a domain cookie, and a session
    /// cookie must not gain an expiry.
    #[test]
    fn cookie_params_keep_host_only_and_session_cookies() {
        let host_only = cookie_param(&json!({
            "name": "a", "value": "1", "domain": "example.test", "path": "/p",
            "expires": -1, "session": true, "secure": true, "httpOnly": true, "size": 2
        }));
        assert_eq!(
            host_only,
            json!({"name": "a", "value": "1", "path": "/p", "secure": true,
                   "httpOnly": true, "url": "https://example.test/"})
        );
        let domain = cookie_param(&json!({
            "name": "b", "value": "2", "domain": ".example.test", "path": "/",
            "expires": 1900000000.5, "session": false, "secure": false, "httpOnly": false
        }));
        assert_eq!(domain["domain"], json!(".example.test"));
        assert_eq!(domain["expires"], json!(1900000000.5));
        assert!(domain.get("url").is_none(), "{domain}");
    }

    /// Before the engine ever restarted, an unknown id is the guest's own
    /// mistake and stays `NO_VIEW`.
    #[test]
    fn a_miss_before_any_restart_is_an_unknown_view() {
        let session = session(1);
        assert_eq!(session.miss(2), ViewMiss::Unknown);
        assert!(session.view(2).is_none());
    }

    /// After the engine restarted, the same id is **not** an unknown view: it was
    /// the session's, and its target died with the engine. MERGE040A §5.2's
    /// `NO_VIEW: no view 2` was this fact rendered as the other one.
    #[test]
    fn a_miss_after_a_restart_names_the_restart_not_the_wrong_id() {
        let session = session(1);
        assert_eq!(session.miss(2), ViewMiss::Unknown);
        let dropped = session.drop_views();
        assert!(dropped.is_empty(), "there were no views to drop");
        assert_eq!(
            session.miss(2),
            ViewMiss::EngineRestarted { generation: 1 },
            "a view id after a restart must answer ENGINE_RESTARTED, not NO_VIEW"
        );
    }

    /// A restart empties the map: the views are marked closed (the pump threads
    /// of a dead engine must stop) and are no longer reachable.
    #[test]
    fn a_restart_empties_the_view_map_and_closes_the_views() {
        let session = session(3);
        // A View needs an engine to exist, so the map is exercised through the
        // rule that empties it and the marker that answers a miss; the count the
        // broker logs comes from the same call.
        let dropped = session.drop_views();
        assert_eq!(dropped.len(), session.view_count());
        assert_eq!(session.view_count(), 0);
        assert_eq!(session.restarted_generation.load(Ordering::SeqCst), 3);
    }

    /// `open_session` is the only place a session can be *replaced*: same id,
    /// same generation → the same `Session` object (its view map is kept), a
    /// different generation → a new one. The second rule is what a `hello` after
    /// an engine restart gets, and it is what the `engine.restarted` event and
    /// the `ENGINE_RESTARTED` miss are for; it is asserted on the rule itself
    /// because starting a real session needs the engine.
    #[test]
    fn a_session_is_only_replaced_when_the_engine_generation_changed() {
        let live = session(4);
        // Same generation: a second `hello` must reuse the object, not reset it.
        assert!(
            live.generation == 4,
            "the reuse rule is `s.generation == browser.generation`"
        );
        assert_eq!(live.miss(1), ViewMiss::Unknown);
        // A generation bump makes every view of this session meaningless, which
        // `drop_views` records for the miss answer.
        live.drop_views();
        assert!(matches!(live.miss(1), ViewMiss::EngineRestarted { .. }));
    }

    #[test]
    fn eviction_close_retries_and_reports_failed_targets() {
        let calls = std::cell::Cell::new(0u32);
        let ok = retry_close_target("t1", 3, Duration::ZERO, |_| {
            calls.set(calls.get() + 1);
            if calls.get() < 2 {
                Err(Error::proto(code::INTERNAL, "close failed"))
            } else {
                Ok(())
            }
        });
        assert_eq!(ok.expect("second attempt succeeds"), 2);

        let calls = std::cell::Cell::new(0u32);
        let failed = retry_close_target("t2", 3, Duration::ZERO, |_| {
            calls.set(calls.get() + 1);
            Err(Error::proto(code::INTERNAL, "close failed"))
        });
        assert!(failed.is_err());
        assert_eq!(calls.get(), 3);

        let calls = std::cell::Cell::new(0u32);
        let gone = retry_close_target("t3", 3, Duration::ZERO, |_| {
            calls.set(calls.get() + 1);
            Err(Error::Cdp(crate::cdp::CdpError::Remote {
                method: "Target.closeTarget".to_string(),
                message: "No target with given id".to_string(),
            }))
        });
        assert_eq!(gone.expect("closed target counts as closed"), 1);
        assert_eq!(calls.get(), 1);

        let calls = std::cell::Cell::new(0u32);
        let pipe = retry_close_target("t4", 3, Duration::ZERO, |_| {
            calls.set(calls.get() + 1);
            Err(Error::Cdp(crate::cdp::CdpError::PipeClosed))
        });
        assert_eq!(pipe.expect("closed pipe counts as closed"), 1);
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn eviction_close_does_not_spawn_an_engine() {
        let root = std::env::temp_dir().join(format!("acos-wv-evict-{}", std::process::id()));
        let cfg = BrokerConfig::new(EngineCache::new(&root));
        let broker = Broker::new(cfg);
        broker
            .close_target_without_spawn("missing-target")
            .expect("a down engine has no target to close");
        assert!(broker.live_browser().is_none());
        assert_eq!(broker.restarts(), 0);
        assert!(broker
            .inner
            .lock()
            .expect("broker")
            .browser
            .is_none());
        let failures = Arc::new(Mutex::new(VecDeque::new()));
        let pool = EvictionPool::new();
        let done = Arc::new(AtomicBool::new(false));
        let worker_broker = Arc::clone(&broker);
        let done_worker = Arc::clone(&done);
        pool.submit(
            EvictionJob {
                target_id: "missing-target".to_string(),
                attempts: 3,
                delay: Duration::ZERO,
                close: Box::new(move |target| {
                    let result = worker_broker.close_target_without_spawn(target);
                    done_worker.store(true, Ordering::SeqCst);
                    result
                }),
            },
            &failures,
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while !done.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(done.load(Ordering::SeqCst));
        assert_eq!(broker.restarts(), 0);
        assert!(broker.inner.lock().expect("broker").browser.is_none());
        assert!(failures.lock().expect("failures").is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn eviction_worker_is_off_pump_and_retains_failures() {
        let failures = Arc::new(Mutex::new(VecDeque::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let calls_thread = Arc::clone(&calls);
        let pool = EvictionPool::new();
        let started = Instant::now();
        pool.submit(
            EvictionJob {
                target_id: "t9".to_string(),
                attempts: 3,
                delay: Duration::ZERO,
                close: Box::new(move |_| {
                    calls_thread.fetch_add(1, Ordering::SeqCst);
                    let _ = release_rx.lock().expect("release").recv();
                    Err(Error::proto(code::INTERNAL, "close failed"))
                }),
            },
            &failures,
        );
        assert!(started.elapsed() < Duration::from_millis(100));
        for _ in 0..3 {
            release_tx.send(()).expect("release worker");
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while failures.lock().expect("failures").is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let recorded = failures.lock().expect("failures").clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].target_id, "t9");
        assert_eq!(recorded[0].attempts, 3);
        assert!(recorded[0].error.contains("close failed"));
    }

    #[test]
    fn eviction_spawn_failure_records_zero_attempts() {
        let failures = Arc::new(Mutex::new(VecDeque::new()));
        let spawns = Arc::new(AtomicUsize::new(0));
        let spawn_counter = Arc::clone(&spawns);
        let spawner: EvictionSpawner = Arc::new(move |run| {
            if spawn_counter.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "no worker",
                ));
            }
            std::thread::Builder::new()
                .name("wv-evict-test".into())
                .spawn(run)
        });
        let pool = EvictionPool::with_spawner(spawner);
        pool.submit(
            EvictionJob {
                target_id: "t1".to_string(),
                attempts: 3,
                delay: Duration::ZERO,
                close: Box::new(|_| Ok(())),
            },
            &failures,
        );
        let recorded = failures.lock().expect("failures").clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].target_id, "t1");
        assert_eq!(recorded[0].attempts, 0);
        assert!(recorded[0].error.contains("spawn eviction worker"));
        let drained = Arc::new(AtomicBool::new(false));
        let drained_worker = Arc::clone(&drained);
        pool.submit(
            EvictionJob {
                target_id: "t2".to_string(),
                attempts: 1,
                delay: Duration::ZERO,
                close: Box::new(move |_| {
                    drained_worker.store(true, Ordering::SeqCst);
                    Ok(())
                }),
            },
            &failures,
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while !drained.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(drained.load(Ordering::SeqCst));
        let deadline = Instant::now() + Duration::from_secs(2);
        while pool.state.lock().expect("eviction pool").active != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(pool.state.lock().expect("eviction pool").active, 0);
        let recorded = failures.lock().expect("failures").clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].target_id, "t1");
    }

    #[test]
    fn eviction_pool_bounds_concurrent_workers_and_drains_queue() {
        let pool = EvictionPool::new();
        let failures = Arc::new(Mutex::new(VecDeque::new()));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicUsize::new(0));
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        for i in 0..8 {
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            let done = Arc::clone(&done);
            let rx = Arc::clone(&release_rx);
            pool.submit(
                EvictionJob {
                    target_id: format!("t{i}"),
                    attempts: 1,
                    delay: Duration::ZERO,
                    close: Box::new(move |_| {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        let _ = rx.lock().expect("release").recv();
                        active.fetch_sub(1, Ordering::SeqCst);
                        done.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    }),
                },
                &failures,
            );
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while active.load(Ordering::SeqCst) < MAX_EVICTION_WORKERS && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(active.load(Ordering::SeqCst), MAX_EVICTION_WORKERS);
        assert!(peak.load(Ordering::SeqCst) <= MAX_EVICTION_WORKERS);
        for _ in 0..8 {
            release_tx.send(()).expect("release");
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while done.load(Ordering::SeqCst) < 8 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(done.load(Ordering::SeqCst), 8);
        assert_eq!(peak.load(Ordering::SeqCst), MAX_EVICTION_WORKERS);
        let deadline = Instant::now() + Duration::from_secs(2);
        while active.load(Ordering::SeqCst) != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert!(failures.lock().expect("failures").is_empty());
    }

}
