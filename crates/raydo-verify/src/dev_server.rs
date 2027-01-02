//! METRO3: the host dev server (Metro) a scenario's `dev_server` steps drive.
//!
//! The executor **owns** the server: it copies the project into run scratch,
//! starts Metro there, edits files of the *copy* (never the original tree),
//! asks it what it serves, and stops it — on `dev_server: {op: stop}`, at the end
//! of the scenario, and from `Drop` when the run unwinds, so a failed step
//! cannot leave a Metro behind.
//!
//! Nothing here fakes a result: an edit whose `find` text is absent fails, a
//! bundle that never contains the expected string times out with the last
//! observation, and a reload only reports that Metro accepted the broadcast.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// The bundle URL React Native's debug app asks for (`DevServerHelper`), so the
/// "does Metro serve my edit" probe builds the same bundle the guest fetches.
pub const BUNDLE_PATH: &str =
    "/index.bundle?platform=android&dev=true&minify=false&app=rnhello&modulesOnly=false&runModule=true";

/// What the host provides: `node`, and a `node_modules` holding Metro + React Native.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetroEnvironment {
    /// The `node` binary found on `PATH`.
    pub node: PathBuf,
    /// `node --version` output.
    pub node_version: String,
    /// A directory containing `react-native/cli.js` and `metro/`.
    pub node_modules: PathBuf,
}

/// Directory that holds the React Native `node_modules`, in lookup order:
/// `$RAYDO_METRO_NODE_MODULES`, then the checkout's `.cache/rn-0.81.4/jsproject/node_modules`
/// (working directory, or its ancestors).
pub fn default_node_modules() -> Option<PathBuf> {
    let looks_right = |dir: &Path| {
        dir.join("react-native").join("cli.js").is_file() && dir.join("metro").is_dir()
    };
    if let Some(dir) = std::env::var_os("RAYDO_METRO_NODE_MODULES") {
        let dir = PathBuf::from(dir);
        return looks_right(&dir).then_some(dir);
    }
    let mut here = std::env::current_dir().ok();
    while let Some(dir) = here {
        let candidate = dir
            .join(".cache")
            .join("rn-0.81.4")
            .join("jsproject")
            .join("node_modules");
        if looks_right(&candidate) {
            return Some(candidate);
        }
        here = dir.parent().map(Path::to_path_buf);
    }
    None
}

/// The one rule for "this host can run a `needs_env: [metro]` scenario" (used by
/// `raydo doctor`, which `tools/verify/run-matrix.sh` asks, and by `dev_server start`).
pub fn metro_environment() -> Result<MetroEnvironment, String> {
    let output = Command::new("node")
        .arg("--version")
        .output()
        .map_err(|error| format!("`node` is not runnable ({error}); install Node.js"))?;
    if !output.status.success() {
        return Err("`node --version` failed".to_string());
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let node = which("node").unwrap_or_else(|| PathBuf::from("node"));
    let node_modules = default_node_modules().ok_or_else(|| {
        "no React Native node_modules with Metro (set RAYDO_METRO_NODE_MODULES, or run `tools/build/build-rn-hello.sh fetch` for .cache/rn-0.81.4)".to_string()
    })?;
    Ok(MetroEnvironment {
        node,
        node_version: version,
        node_modules,
    })
}

fn which(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    })
}

/// A step-level failure: a message plus structured detail for the verdict.
#[derive(Debug, Clone)]
pub struct DevServerError {
    /// One-line reason.
    pub message: String,
    /// Evidence (last reply, log tail, ...).
    pub details: Value,
    /// The environment cannot do this at all (a skipped capability, not a failed check).
    pub unsupported: bool,
}

impl DevServerError {
    fn fail(message: impl Into<String>, details: Value) -> Self {
        Self {
            message: message.into(),
            details,
            unsupported: false,
        }
    }
}

type Outcome = Result<Value, DevServerError>;

/// The running dev server, if a `start` step ran.
#[derive(Default)]
pub struct DevServerHost {
    inner: Option<Running>,
    /// Where the Metro log of the last server was saved (for the verdict).
    saved_log: Option<PathBuf>,
    /// Where to keep the Metro log when the server stops.
    log_dir: Option<PathBuf>,
    /// The `replace`/`contents` text of the latest edit (what `fast_refresh` waits for).
    last_edit_needle: Option<String>,
    /// Which bundle is being served: renewed by `start` and by every `edit`.
    /// Kept after `stop`, so errors of the last bundle can still be mapped.
    revision: Option<String>,
}

/// A bundle revision no other server, edit or run has used (a reused artifacts
/// directory may hold maps cached by an earlier run).
fn new_revision() -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{nanos:x}-{}-{count}", std::process::id())
}

struct Running {
    child: Child,
    port: u16,
    root: PathBuf,
    project: PathBuf,
    log: PathBuf,
}

impl DevServerHost {
    /// Keep the Metro log under `dir` when the server stops.
    pub fn set_log_dir(&mut self, dir: PathBuf) {
        self.log_dir = Some(dir);
    }

    /// Whether a server is running.
    pub fn is_running(&self) -> bool {
        self.inner.is_some()
    }

    /// The port of the running server.
    pub fn port(&self) -> Option<u16> {
        self.inner.as_ref().map(|running| running.port)
    }

    /// The project copy Metro serves (source paths in its maps start here).
    pub fn project_root(&self) -> Option<&Path> {
        self.inner.as_ref().map(|running| running.project.as_path())
    }

    /// The revision of the bundle the (last) server serves; `None` before any
    /// `start`.
    pub fn bundle_revision(&self) -> Option<&str> {
        self.revision.as_deref()
    }

    /// Where `stop` saved Metro's log (relative reporting is the caller's job).
    pub fn saved_log(&self) -> Option<&Path> {
        self.saved_log.as_deref()
    }

    /// `start`: copy the project, start Metro, wait for `/status`.
    pub fn start(
        &mut self,
        project: &Path,
        node_modules: Option<&Path>,
        port: u16,
        timeout: Duration,
    ) -> Outcome {
        if self.inner.is_some() {
            return Err(DevServerError::fail(
                "a dev server is already running",
                Value::Null,
            ));
        }
        let env = metro_environment().map_err(|message| DevServerError {
            message,
            details: Value::Null,
            unsupported: true,
        })?;
        let node_modules = node_modules.map(Path::to_path_buf).unwrap_or(env.node_modules);
        if !node_modules.join("react-native").join("cli.js").is_file() {
            return Err(DevServerError::fail(
                format!("{} has no react-native/cli.js", node_modules.display()),
                Value::Null,
            ));
        }
        if !project.is_dir() {
            return Err(DevServerError::fail(
                format!("project directory {} does not exist", project.display()),
                Value::Null,
            ));
        }
        // Never adopt somebody else's Metro: an owned server is the only one whose
        // edits and lifetime this run controls.
        if http_get(port, "/status", Duration::from_secs(2)).is_ok() {
            return Err(DevServerError::fail(
                format!("port {port} already serves /status; refusing to drive a Metro this run does not own"),
                json!({"port": port}),
            ));
        }
        let scratch_base = std::env::var_os("RAYDO_DEV_SERVER_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let root = scratch_base.join(format!("raydo-dev-server-{}-{port}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let copy = root.join("project");
        fs::create_dir_all(&copy).map_err(io_error("create scratch"))?;
        copy_tree(project, &copy, false).map_err(io_error("copy the project"))?;
        // `node_modules` is hard-linked (no 200 MB copy); an edit never goes through it
        // (`edit` refuses node_modules and writes by rename, which breaks links).
        let nm_copy = copy.join("node_modules");
        let _ = fs::remove_dir_all(&nm_copy);
        copy_tree(&node_modules, &nm_copy, true).map_err(io_error("link node_modules"))?;

        let log = root.join("metro.log");
        let log_file = fs::File::create(&log).map_err(io_error("create the Metro log"))?;
        let err_file = log_file.try_clone().map_err(io_error("clone the log"))?;
        let mut command = Command::new("node");
        command
            .arg("node_modules/react-native/cli.js")
            .arg("start")
            .arg("--port")
            .arg(port.to_string())
            .arg("--no-interactive")
            .current_dir(&copy)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(err_file));
        // Its own process group: `stop` signals the whole group (Metro spawns workers).
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let child = command
            .spawn()
            .map_err(io_error("spawn `node ... react-native start`"))?;
        let mut running = Running {
            child,
            port,
            root,
            project: copy,
            log,
        };
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(Some(status)) = running.child.try_wait() {
                let tail = log_tail(&running.log);
                let _ = running.stop(self.log_dir.as_deref());
                return Err(DevServerError::fail(
                    format!("Metro exited during start ({status})"),
                    json!({"log_tail": tail}),
                ));
            }
            if let Ok(body) = http_get(port, "/status", Duration::from_secs(2)) {
                if String::from_utf8_lossy(&body).contains("packager-status:running") {
                    break;
                }
            }
            if Instant::now() >= deadline {
                let tail = log_tail(&running.log);
                let _ = running.stop(self.log_dir.as_deref());
                return Err(DevServerError::fail(
                    format!("Metro did not answer /status within {} ms", timeout.as_millis()),
                    json!({"log_tail": tail}),
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let reply = json!({
            "port": port,
            "pid": running.child.id(),
            "project_copy": running.project.display().to_string(),
            "node": env.node_version,
            "node_modules": node_modules.display().to_string(),
        });
        self.inner = Some(running);
        self.last_edit_needle = None;
        self.revision = Some(new_revision());
        Ok(reply)
    }

    /// `edit`: change a file of the project copy.
    pub fn edit(
        &mut self,
        file: &str,
        find: Option<&str>,
        replace: Option<&str>,
        contents: Option<&str>,
    ) -> Outcome {
        let running = self.running()?;
        let target = running.project.join(file);
        // Defence in depth: validation rejects these, the runtime does not trust it.
        let relative = Path::new(file);
        if relative.is_absolute()
            || relative
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir))
            || relative.components().next().is_some_and(
                |c| matches!(c, std::path::Component::Normal(n) if n == "node_modules"),
            )
        {
            return Err(DevServerError::fail(
                format!("`{file}` is not an editable file of the project copy"),
                Value::Null,
            ));
        }
        let (new_text, replaced) = match (find, replace, contents) {
            (Some(find), Some(replace), None) => {
                let old = fs::read_to_string(&target)
                    .map_err(io_error(&format!("read {}", target.display())))?;
                let count = old.matches(find).count();
                if count == 0 {
                    return Err(DevServerError::fail(
                        format!("`find` text not present in {file}; nothing was edited"),
                        json!({"file": file, "find": find}),
                    ));
                }
                (old.replace(find, replace), count)
            }
            (None, None, Some(contents)) => (contents.to_string(), 1),
            _ => {
                return Err(DevServerError::fail(
                    "edit needs find+replace or contents",
                    Value::Null,
                ))
            }
        };
        // Write beside the target, then rename: a rename never writes through a
        // hard link, so the shared source tree stays untouched.
        let staging = target.with_extension("raydo-edit.tmp");
        fs::write(&staging, &new_text).map_err(io_error("write the edit"))?;
        fs::rename(&staging, &target).map_err(io_error("move the edit into place"))?;
        self.revision = Some(new_revision());
        self.last_edit_needle = replace.or(contents).map(str::to_string);
        Ok(json!({"file": file, "replacements": replaced, "bytes": new_text.len()}))
    }

    /// `wait_serves`: poll the bundle until it contains/omits the given text.
    pub fn wait_serves(
        &mut self,
        contains: Option<&str>,
        absent: Option<&str>,
        timeout: Duration,
    ) -> Outcome {
        let port = self.running()?.port;
        let started = Instant::now();
        let deadline = started + timeout;
        let mut attempts = 0u32;
        let mut last: Value;
        loop {
            attempts += 1;
            let remaining = deadline.saturating_duration_since(Instant::now());
            match http_get(port, BUNDLE_PATH, remaining.max(Duration::from_secs(1))) {
                Ok(body) => {
                    let text = String::from_utf8_lossy(&body);
                    let has = contains.map(|needle| text.contains(needle));
                    let lacks = absent.map(|needle| !text.contains(needle));
                    last = json!({
                        "bytes": body.len(),
                        "contains": has,
                        "absent": lacks,
                    });
                    if has.unwrap_or(true) && lacks.unwrap_or(true) {
                        return Ok(json!({
                            "bundle_bytes": body.len(),
                            "contains": contains,
                            "absent": absent,
                            "attempts": attempts,
                            "waited_ms": started.elapsed().as_millis() as u64,
                        }));
                    }
                }
                Err(error) => last = json!({"error": error}),
            }
            if Instant::now() >= deadline {
                return Err(DevServerError::fail(
                    format!(
                        "the served bundle did not reach the expected content within {} ms",
                        timeout.as_millis()
                    ),
                    json!({"last": last, "contains": contains, "absent": absent, "attempts": attempts}),
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// `fast_refresh`: wait until the latest edit is what Metro serves. The update
    /// reaches the app over `/hot` by itself; no reload is sent.
    pub fn fast_refresh(&mut self, timeout: Duration) -> Outcome {
        let needle = self.last_edit_needle.clone().ok_or_else(|| {
            DevServerError::fail(
                "fast_refresh has nothing to deliver: no `edit` step ran before it",
                Value::Null,
            )
        })?;
        let mut reply = self.wait_serves(Some(&needle), None, timeout)?;
        if let Value::Object(map) = &mut reply {
            map.insert("mode".into(), json!("fast-refresh"));
            map.insert("reload_sent".into(), json!(false));
            map.insert("transport".into(), json!("metro /hot websocket (file watcher)"));
        }
        Ok(reply)
    }

    /// `reload`: `POST /reload`, the broadcast the CLI's `r` key sends.
    pub fn reload(&mut self) -> Outcome {
        let port = self.running()?.port;
        let body = http_request(port, "POST", "/reload", Duration::from_secs(10))
            .map_err(|error| DevServerError::fail(format!("POST /reload failed: {error}"), Value::Null))?;
        Ok(json!({
            "mode": "reload",
            "reload_sent": true,
            "response": String::from_utf8_lossy(&body).trim().to_string(),
        }))
    }

    /// `dev_menu` (METRO5): Metro's `/message` broadcast `devMenu` — the CLI's
    /// `d` key, delivered to every connected app's `DevServerHelper`
    /// (`onPackagerDevMenuCommand` -> `showDevOptionsDialog`). No shake.
    ///
    /// [`message_broadcast`] says how many React Native apps are connected; zero
    /// is a failure (nobody would receive the broadcast), and so is a count it
    /// could not complete: never a silent pass.
    pub fn dev_menu(&mut self) -> Outcome {
        let port = self.running()?.port;
        let outcome = message_broadcast(port, "devMenu", Duration::from_secs(5))
            .map_err(|error| DevServerError::fail(format!("Metro /message devMenu failed: {error}"), Value::Null))?;
        let apps = match outcome {
            RnApps::Counted(0) => {
                return Err(DevServerError::fail(
                    "no React Native app is connected to Metro's /message socket, so the dev menu cannot reach it (is the app a debug build pointed at this server?)",
                    json!({"apps_connected": 0}),
                ));
            }
            RnApps::Counted(apps) => apps,
            RnApps::Unknown(why) => {
                return Err(DevServerError::fail(
                    format!("whether a React Native app received devMenu is unknown: the probe of Metro's /message peers was incomplete ({why})"),
                    json!({"apps_connected": null, "probe_incomplete": why}),
                ));
            }
        };
        Ok(json!({
            "mode": "dev_menu",
            "transport": "metro /message broadcast devMenu",
            "apps_connected": apps,
        }))
    }

    /// `stop`: stop Metro and delete the project copy.
    pub fn stop(&mut self) -> Outcome {
        let mut running = self.inner.take().ok_or_else(|| {
            DevServerError::fail("no dev server is running", Value::Null)
        })?;
        let saved = running.stop(self.log_dir.as_deref());
        self.saved_log = saved.clone();
        Ok(json!({
            "stopped": true,
            "log": saved.map(|path| path.display().to_string()),
        }))
    }

    /// Stop whatever is running; ignores "nothing running". Safe from `Drop`.
    pub fn shutdown(&mut self) {
        if let Some(mut running) = self.inner.take() {
            self.saved_log = running.stop(self.log_dir.as_deref());
        }
    }

    /// A "running" server on `port` for tests: a real child, no Metro.
    #[cfg(test)]
    pub(crate) fn fake_running(&mut self, port: u16, copy: &Path) {
        fs::create_dir_all(copy).expect("scratch");
        self.inner = Some(Running {
            child: Command::new("sleep").arg("30").spawn().expect("sleep"),
            port,
            root: copy.to_path_buf(),
            project: copy.to_path_buf(),
            log: copy.join("metro.log"),
        });
        self.revision = Some(new_revision());
    }

    fn running(&self) -> Result<&Running, DevServerError> {
        self.inner.as_ref().ok_or_else(|| {
            DevServerError::fail("no dev server is running (`dev_server: {op: start}` first)", Value::Null)
        })
    }
}

impl Drop for DevServerHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Running {
    /// SIGTERM the process group, then SIGKILL; save the log; delete the scratch.
    fn stop(&mut self, log_dir: Option<&Path>) -> Option<PathBuf> {
        let group = format!("-{}", self.child.id());
        let signal = |name: &str| {
            let _ = Command::new("kill")
                .args([name, "--", &group])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        };
        signal("-TERM");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        signal("-KILL");
        let _ = self.child.kill();
        let _ = self.child.wait();
        let saved = log_dir.and_then(|dir| {
            fs::create_dir_all(dir).ok()?;
            let target = dir.join("metro.log");
            let bytes = fs::read(&self.log).ok()?;
            // the log is evidence, not an archive: keep the last 256 KiB
            let keep = bytes.len().saturating_sub(256 * 1024);
            fs::write(&target, &bytes[keep..]).ok()?;
            Some(target)
        });
        let _ = fs::remove_dir_all(&self.root);
        saved
    }
}

fn io_error(what: &str) -> impl Fn(std::io::Error) -> DevServerError + '_ {
    move |error| DevServerError::fail(format!("{what}: {error}"), Value::Null)
}

fn log_tail(log: &Path) -> String {
    let bytes = fs::read(log).unwrap_or_default();
    let keep = bytes.len().saturating_sub(4000);
    String::from_utf8_lossy(&bytes[keep..]).to_string()
}

/// Copy a directory tree; with `link`, files are hard-linked (falling back to a
/// copy across filesystems). Symlinks are recreated as symlinks.
fn copy_tree(src: &Path, dst: &Path, link: bool) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&from, &to, link)?;
        } else if kind.is_symlink() {
            let target = fs::read_link(&from)?;
            let _ = fs::remove_file(&to);
            std::os::unix::fs::symlink(target, &to)?;
        } else if link {
            if fs::hard_link(&from, &to).is_err() {
                fs::copy(&from, &to)?;
            }
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn http_get(port: u16, path: &str, timeout: Duration) -> Result<Vec<u8>, String> {
    http_request(port, "GET", path, timeout)
}

/// A tiny HTTP/1.0 client (one request, read to EOF): all the probes need, and no
/// new dependency. Fails on a non-2xx status.
fn http_request(port: u16, method: &str, path: &str, timeout: Duration) -> Result<Vec<u8>, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    stream.set_write_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
    let request = format!(
        "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP reply".to_string())?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| "no HTTP status".to_string())?;
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    Ok(raw[split + 4..].to_vec())
}

/// What [`message_broadcast`] learned about the React Native apps on `/message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RnApps {
    /// This many apps were identified. `Counted(0)` is confirmed absence: every
    /// earlier peer was ruled out.
    Counted(usize),
    /// No app was identified, but not every earlier peer was ruled out (why).
    Unknown(String),
}

/// Open `ws://127.0.0.1:<port>/message`, count the React Native apps connected
/// to it, then broadcast `{version: 2, method}`. Returns what was counted;
/// other `/message` peers (CLIs, tools) are never counted.
///
/// An app is a peer whose `getpeers` metadata names its package (`app`, which
/// `JSPackagerClient` puts in its URL). `@react-native-community/cli-server-api`
/// 20 cannot answer `getpeers` once any other peer exists (it reads
/// `ws.upgradeReq`, which `ws` 6 does not set), so each earlier peer is then
/// asked for a method nobody has: only React Native's client answers it, with
/// `No request handler for method: ...`.
pub fn message_broadcast(port: u16, method: &str, timeout: Duration) -> Result<RnApps, String> {
    // One absolute deadline for connect + handshake + every frame: a stalled
    // or trickling peer cannot stretch the exchange past `timeout`.
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = Instant::now() + timeout;
    let mut stream = crate::deadline_io::DeadlineStream::connect(&addr, deadline)
        .map_err(|e| e.to_string())?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        .to_le_bytes();
    let key = base64(&nonce[..16]);
    let request = format!(
        "GET /message HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).map_err(|e| e.to_string())?;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).map_err(|e| e.to_string())? == 0 {
            return Err("the server closed the websocket handshake".to_string());
        }
        head.push(byte[0]);
        if head.len() > 16 * 1024 {
            return Err("oversized handshake reply".to_string());
        }
    }
    let status = String::from_utf8_lossy(&head);
    if status.split_whitespace().nth(1) != Some("101") {
        return Err(format!(
            "no websocket upgrade: {}",
            status.lines().next().unwrap_or("").trim()
        ));
    }
    ws_send_text(&mut stream, r#"{"version":2,"target":"server","method":"getpeers","id":1}"#)?;
    let peers = ws_reply(&mut stream, &json!(1))?;
    let apps = match peers.get("error") {
        None => RnApps::Counted(
            peers
                .get("result")
                .and_then(Value::as_object)
                .map_or(0, |peers| peers.values().filter(|peer| is_rn_app(peer)).count()),
        ),
        Some(error) => probe_apps(&mut stream, deadline)
            .map_err(|probe| format!("getpeers refused ({error}) and {probe}"))?,
    };
    stream.set_deadline(deadline);
    ws_send_text(&mut stream, &json!({"version": 2, "method": method}).to_string())?;
    // A clean close, so the broadcast is flushed before the socket goes away.
    let _ = ws_send(&mut stream, 0x8, &[]);
    Ok(apps)
}

/// `getpeers` metadata of React Native's `JSPackagerClient`: the URL query it
/// connects with names the app's package.
fn is_rn_app(query: &Value) -> bool {
    query
        .get("app")
        .and_then(Value::as_str)
        .is_some_and(|app| !app.is_empty())
}

/// The next message answering request `id`.
fn ws_reply(stream: &mut impl Read, id: &Value) -> Result<Value, String> {
    loop {
        let text = ws_read_text(stream)?;
        let value: Value = serde_json::from_str(&text).map_err(|e| format!("bad message: {e}"))?;
        if value.get("id") == Some(id) {
            return Ok(value);
        }
    }
}

/// The most earlier `/message` client ids probed (newest first).
const MAX_PROBED_PEERS: u64 = 256;

/// How long the probed peers have to answer (inside the call's deadline).
const PROBE_WINDOW: Duration = Duration::from_secs(1);

/// Count the React Native apps among the peers connected before this client by
/// asking each for a method it cannot have. The server answers for an id that
/// is gone; a peer that is not React Native stays silent or says something else.
/// Only the newest [`MAX_PROBED_PEERS`] ids are asked, so finding no app rules
/// one out only when those were all of them and every one answered.
fn probe_apps(
    stream: &mut crate::deadline_io::DeadlineStream,
    deadline: Instant,
) -> Result<RnApps, String> {
    ws_send_text(stream, r#"{"version":2,"target":"server","method":"getid","id":2}"#)?;
    let own = ws_reply(stream, &json!(2))?;
    let own: u64 = own
        .get("result")
        .and_then(Value::as_str)
        .and_then(|id| id.strip_prefix("client#"))
        .and_then(|number| number.parse().ok())
        .ok_or_else(|| "the server did not name this client (`getid`)".to_string())?;
    let mut waiting = std::collections::BTreeSet::new();
    for peer in (own.saturating_sub(MAX_PROBED_PEERS)..own).rev() {
        let id = format!("probe-{peer}");
        let probe = json!({
            "version": 2, "target": format!("client#{peer}"), "method": PROBE_METHOD, "id": id,
        });
        ws_send_text(stream, &probe.to_string())?;
        waiting.insert(id);
    }
    // Silence ends the count, so the window closes before the call's deadline
    // and the broadcast can still be sent.
    stream.set_deadline(deadline.min(Instant::now() + PROBE_WINDOW));
    let mut apps = 0;
    while !waiting.is_empty() {
        let Ok(text) = ws_read_text(stream) else {
            break;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(id) = value.get("id").and_then(Value::as_str) else {
            continue;
        };
        if waiting.remove(id)
            && value
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|error| error == format!("No request handler for method: {PROBE_METHOD}"))
        {
            apps += 1;
        }
    }
    if apps > 0 {
        return Ok(RnApps::Counted(apps));
    }
    let mut unchecked = Vec::new();
    if own > MAX_PROBED_PEERS {
        unchecked.push(format!(
            "{} older client ids were not probed",
            own - MAX_PROBED_PEERS
        ));
    }
    if !waiting.is_empty() {
        unchecked.push(format!("{} probed peers did not answer", waiting.len()));
    }
    Ok(if unchecked.is_empty() {
        RnApps::Counted(0)
    } else {
        RnApps::Unknown(unchecked.join("; "))
    })
}

/// A method no `/message` client implements.
const PROBE_METHOD: &str = "acosProbePeer";

fn ws_send_text(stream: &mut impl Write, text: &str) -> Result<(), String> {
    ws_send(stream, 0x1, text.as_bytes())
}

/// A client frame (FIN, masked, as RFC 6455 requires of a client).
fn ws_send(stream: &mut impl Write, opcode: u8, payload: &[u8]) -> Result<(), String> {
    let mut frame = vec![0x80 | opcode];
    let len = payload.len();
    if len < 126 {
        frame.push(0x80 | len as u8);
    } else if len <= 0xFFFF {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    let mask = [0x5a, 0x1c, 0xe3, 0x07];
    frame.extend_from_slice(&mask);
    frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    stream.write_all(&frame).map_err(|e| e.to_string())
}

/// Read the next text frame (skips ping/pong; a close is an error).
fn ws_read_text(stream: &mut impl Read) -> Result<String, String> {
    loop {
        let mut head = [0u8; 2];
        stream.read_exact(&mut head).map_err(|e| e.to_string())?;
        let opcode = head[0] & 0x0F;
        let masked = head[1] & 0x80 != 0;
        let mut len = u64::from(head[1] & 0x7F);
        if len == 126 {
            let mut ext = [0u8; 2];
            stream.read_exact(&mut ext).map_err(|e| e.to_string())?;
            len = u64::from(u16::from_be_bytes(ext));
        } else if len == 127 {
            let mut ext = [0u8; 8];
            stream.read_exact(&mut ext).map_err(|e| e.to_string())?;
            len = u64::from_be_bytes(ext);
        }
        if len > 1024 * 1024 {
            return Err("oversized websocket frame".to_string());
        }
        let mut mask = [0u8; 4];
        if masked {
            stream.read_exact(&mut mask).map_err(|e| e.to_string())?;
        }
        let mut payload = vec![0u8; len as usize];
        stream.read_exact(&mut payload).map_err(|e| e.to_string())?;
        if masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        match opcode {
            0x1 => return String::from_utf8(payload).map_err(|e| e.to_string()),
            0x8 => return Err("the server closed the websocket".to_string()),
            _ => continue,
        }
    }
}

fn base64(bytes: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(CHARS[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("raydo-ds-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// An edit goes to the copy, never through a hard link to the source tree.
    #[test]
    fn edit_breaks_hard_links_and_leaves_the_source_untouched() {
        let src = scratch("src");
        fs::write(src.join("App.js"), "Hello Raydo").unwrap();
        let copy = scratch("copy");
        copy_tree(&src, &copy, true).unwrap();
        let mut host = DevServerHost::default();
        host.inner = Some(Running {
            child: Command::new("sleep").arg("30").spawn().unwrap(),
            port: 1,
            root: copy.clone(),
            project: copy.clone(),
            log: copy.join("metro.log"),
        });
        assert_eq!(host.bundle_revision(), None);
        let reply = host
            .edit("App.js", Some("Raydo"), Some("Metro"), None)
            .unwrap();
        // checked before the next edit overwrites the same text
        assert_eq!(reply["replacements"], 1);
        assert_eq!(fs::read_to_string(copy.join("App.js")).unwrap(), "Hello Metro");
        assert_eq!(fs::read_to_string(src.join("App.js")).unwrap(), "Hello Raydo");
        // every edit is a new bundle revision; a refused one is not
        let first = host.bundle_revision().expect("revision").to_string();
        host.edit("App.js", Some("absent"), Some("x"), None).unwrap_err();
        assert_eq!(host.bundle_revision(), Some(first.as_str()));
        host.edit("App.js", None, None, Some("Hello Metro")).unwrap();
        assert_ne!(host.bundle_revision(), Some(first.as_str()));
        host.shutdown();
        assert!(host.bundle_revision().is_some(), "kept for errors of the stopped server");
        assert!(!copy.exists(), "stop deletes the project copy");
        let _ = fs::remove_dir_all(&src);
    }

    #[test]
    fn edit_refuses_a_missing_find_text_and_escaping_paths() {
        let copy = scratch("refuse");
        fs::write(copy.join("App.js"), "one").unwrap();
        let mut host = DevServerHost::default();
        host.inner = Some(Running {
            child: Command::new("sleep").arg("30").spawn().unwrap(),
            port: 1,
            root: copy.clone(),
            project: copy.clone(),
            log: copy.join("metro.log"),
        });
        let missing = host.edit("App.js", Some("zzz"), Some("y"), None).unwrap_err();
        assert!(missing.message.contains("not present"), "{}", missing.message);
        assert_eq!(fs::read_to_string(copy.join("App.js")).unwrap(), "one");
        for bad in ["../x", "/etc/passwd", "node_modules/react/index.js"] {
            assert!(host.edit(bad, None, None, Some("x")).is_err(), "{bad}");
        }
        host.shutdown();
    }

    #[test]
    fn dropping_the_host_stops_the_server_process() {
        let copy = scratch("drop");
        let child = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        {
            let mut host = DevServerHost::default();
            host.inner = Some(Running {
                child,
                port: 1,
                root: copy.clone(),
                project: copy.clone(),
                log: copy.join("metro.log"),
            });
        }
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists()
                || fs::read_to_string(format!("/proc/{pid}/stat"))
                    .map(|s| s.contains(") Z"))
                    .unwrap_or(true),
            "the process outlived its owner"
        );
        assert!(!copy.exists());
    }

    #[test]
    fn wait_serves_times_out_with_evidence_when_the_text_never_appears() {
        // a throw-away HTTP server that always serves "OLD"
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.0 200 OK\r\n\r\nOLD bundle");
            }
        });
        let copy = scratch("wait");
        let mut host = DevServerHost::default();
        host.inner = Some(Running {
            child: Command::new("sleep").arg("30").spawn().unwrap(),
            port,
            root: copy.clone(),
            project: copy.clone(),
            log: copy.join("metro.log"),
        });
        let error = host
            .wait_serves(Some("NEW"), None, Duration::from_millis(900))
            .unwrap_err();
        assert!(error.message.contains("did not reach"), "{}", error.message);
        host.wait_serves(Some("OLD"), Some("NEW"), Duration::from_secs(3))
            .expect("present text and absent text both hold");
        host.shutdown();
    }

    #[test]
    fn process_group_teardown_kills_descendant_workers_on_drop() {
        let copy = scratch("pgroup");
        let worker_pid_file = copy.join("worker.pid");
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(format!(
                "sleep 60 & echo $! > '{}'; wait",
                worker_pid_file.display()
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let child = cmd.spawn().unwrap();
        let leader_pid = child.id();

        let deadline = Instant::now() + Duration::from_secs(5);
        let worker_pid: u32 = loop {
            if let Ok(text) = fs::read_to_string(&worker_pid_file) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    break pid;
                }
            }
            assert!(Instant::now() < deadline, "worker pid was never written");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(Path::new(&format!("/proc/{worker_pid}")).exists());

        {
            let mut host = DevServerHost::default();
            host.inner = Some(Running {
                child,
                port: 1,
                root: copy.clone(),
                project: copy.clone(),
                log: copy.join("metro.log"),
            });
        }

        let gone = |pid: u32| {
            !Path::new(&format!("/proc/{pid}")).exists()
                || fs::read_to_string(format!("/proc/{pid}/stat"))
                    .map(|s| s.contains(") Z"))
                    .unwrap_or(true)
        };
        let wait_deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < wait_deadline && (!gone(leader_pid) || !gone(worker_pid)) {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(gone(leader_pid), "leader pid {leader_pid} survived drop");
        assert!(
            gone(worker_pid),
            "descendant worker pid {worker_pid} survived process-group teardown"
        );
        assert!(!copy.exists(), "scratch dir was not cleaned up");
    }

    /// One peer already on a mock `/message` socket.
    #[derive(Clone, Copy, PartialEq)]
    enum Peer {
        App,
        /// A CLI or tool: no app metadata, never answers a request.
        Tool,
        /// An id whose socket has closed.
        Gone,
    }

    /// A mock Metro `/message` endpoint with `peers` already connected: upgrade,
    /// answer `getpeers` (or fail it as CLI 20 does), route requests, and report
    /// the broadcast.
    fn mock_message_socket(
        peers: &'static [Peer],
        broken_getpeers: bool,
    ) -> (u16, std::sync::mpsc::Receiver<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            let text = String::from_utf8_lossy(&head).to_string();
            assert!(text.starts_with("GET /message HTTP/1.1"), "{text}");
            assert!(text.contains("Upgrade: websocket"));
            stream
                .write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n")
                .unwrap();
            let read_client = |stream: &mut TcpStream| -> Option<(u8, String)> {
                let mut h = [0u8; 2];
                stream.read_exact(&mut h).ok()?;
                assert!(h[1] & 0x80 != 0, "client frames are masked");
                let mut len = usize::from(h[1] & 0x7F);
                if len == 126 {
                    let mut ext = [0u8; 2];
                    stream.read_exact(&mut ext).ok()?;
                    len = usize::from(u16::from_be_bytes(ext));
                }
                let mut mask = [0u8; 4];
                stream.read_exact(&mut mask).ok()?;
                let mut p = vec![0u8; len];
                stream.read_exact(&mut p).ok()?;
                for (i, b) in p.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
                Some((h[0] & 0x0F, String::from_utf8(p).unwrap()))
            };
            while let Some((opcode, text)) = read_client(&mut stream) {
                if opcode != 1 {
                    break;
                }
                let message: Value = serde_json::from_str(&text).unwrap();
                let id = message["id"].clone();
                let reply = match message["target"].as_str() {
                    None => {
                        tx.send(text).unwrap();
                        continue;
                    }
                    Some("server") if message["method"] == "getid" => {
                        json!({"version": 2, "result": format!("client#{}", peers.len()), "id": id})
                    }
                    Some("server") if broken_getpeers && !peers.is_empty() => json!({
                        "version": 2, "id": id,
                        "error": "TypeError: Cannot read properties of undefined (reading 'url')",
                    }),
                    Some("server") => {
                        let result: serde_json::Map<String, Value> = peers
                            .iter()
                            .enumerate()
                            .filter(|(_, peer)| **peer != Peer::Gone)
                            .map(|(i, peer)| {
                                let query = match peer {
                                    Peer::App => json!({"device": "d", "app": "dev.raydo.x", "clientid": "c"}),
                                    _ => json!({}),
                                };
                                (format!("client#{i}"), query)
                            })
                            .collect();
                        json!({"version": 2, "result": result, "id": id})
                    }
                    Some(target) => {
                        let peer = peers[target.strip_prefix("client#").unwrap().parse::<usize>().unwrap()];
                        let method = message["method"].as_str().unwrap();
                        match peer {
                            Peer::App => json!({"version": 2, "id": id, "error": format!("No request handler for method: {method}")}),
                            Peer::Gone => json!({"version": 2, "id": id, "error": format!("Error: could not find id \"{target}\" while forwarding request")}),
                            Peer::Tool => continue,
                        }
                    }
                };
                let reply = reply.to_string();
                let mut frame = vec![0x81];
                if reply.len() < 126 {
                    frame.push(reply.len() as u8);
                } else {
                    frame.push(126);
                    frame.extend_from_slice(&(reply.len() as u16).to_be_bytes());
                }
                frame.extend_from_slice(reply.as_bytes());
                stream.write_all(&frame).unwrap();
            }
        });
        (port, rx)
    }

    fn fake_running(port: u16, name: &str) -> DevServerHost {
        let copy = scratch(name);
        let mut host = DevServerHost::default();
        host.inner = Some(Running {
            child: Command::new("sleep").arg("30").spawn().unwrap(),
            port,
            root: copy.clone(),
            project: copy,
            log: PathBuf::from("/nonexistent/metro.log"),
        });
        host
    }

    #[test]
    fn dev_menu_broadcasts_over_the_message_socket() {
        let (port, rx) = mock_message_socket(&[Peer::App], false);
        let mut host = fake_running(port, "devmenu");
        let reply = host.dev_menu().expect("dev menu delivered");
        assert_eq!(reply["apps_connected"], 1);
        let broadcast: Value = serde_json::from_str(&rx.recv().unwrap()).unwrap();
        assert_eq!(broadcast, json!({"version": 2, "method": "devMenu"}));
        host.shutdown();
    }

    #[test]
    fn dev_menu_with_no_connected_app_fails_honestly() {
        let (port, _rx) = mock_message_socket(&[], false);
        let mut host = fake_running(port, "devmenu-none");
        let error = host.dev_menu().unwrap_err();
        assert!(error.message.contains("no React Native app is connected"), "{}", error.message);
        host.shutdown();
    }

    /// Only React Native apps count, whether `getpeers` works or fails the way
    /// CLI 20 fails it; a tool alone never makes the dev menu "delivered".
    #[test]
    fn only_react_native_peers_count_as_apps() {
        use Peer::{App, Gone, Tool};
        for broken in [false, true] {
            for (peers, apps) in [
                (&[Tool, Tool][..], 0),
                (&[Gone, App, Tool, App][..], 2),
                (&[App][..], 1),
            ] {
                let (port, rx) = mock_message_socket(peers, broken);
                let counted = message_broadcast(port, "devMenu", Duration::from_secs(5));
                match counted {
                    // a silent tool is no app, but nothing proves it
                    Ok(RnApps::Unknown(why)) => {
                        assert!(broken && apps == 0, "{why}");
                        assert!(why.contains("did not answer"), "{why}");
                    }
                    counted => {
                        assert!(!broken || apps > 0);
                        assert_eq!(counted, Ok(RnApps::Counted(apps)), "broken getpeers: {broken}");
                    }
                }
                let sent = rx.recv_timeout(Duration::from_secs(5)).expect("broadcast sent");
                assert!(sent.contains("devMenu"), "{sent}");
            }
        }
        let (port, _rx) = mock_message_socket(&[Tool], true);
        let mut host = fake_running(port, "devmenu-tool");
        let error = host.dev_menu().unwrap_err();
        assert!(error.message.contains("is unknown"), "{}", error.message);
        host.shutdown();
        // every earlier id ruled out: confirmed absence
        let (port, _rx) = mock_message_socket(&[Gone, Gone], true);
        let counted = message_broadcast(port, "devMenu", Duration::from_secs(5));
        assert_eq!(counted, Ok(RnApps::Counted(0)));
    }

    /// An app older than the probed ids is never reported as absent.
    #[test]
    fn an_app_outside_the_probe_window_is_unknown_not_absent() {
        const PEERS: [Peer; MAX_PROBED_PEERS as usize + 1] = {
            let mut peers = [Peer::Gone; MAX_PROBED_PEERS as usize + 1];
            peers[0] = Peer::App;
            peers
        };
        let (port, rx) = mock_message_socket(&PEERS, true);
        let mut host = fake_running(port, "devmenu-window");
        let error = host.dev_menu().unwrap_err();
        assert!(error.message.contains("1 older client ids were not probed"), "{}", error.message);
        assert!(!error.message.contains("no React Native app"), "{}", error.message);
        assert_eq!(error.details["apps_connected"], Value::Null);
        // the broadcast itself was still sent
        let sent = rx.recv_timeout(Duration::from_secs(5)).expect("broadcast sent");
        assert!(sent.contains("devMenu"), "{sent}");
        host.shutdown();
    }

    /// A peer that upgrades and then never answers `getpeers` is cut at the
    /// one deadline, not left to hang a step.
    #[test]
    fn a_stalled_message_socket_is_cut_at_the_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            // the handshake reply, one byte at a time, then silence
            for byte in b"HTTP/1.1 101 Switching Protocols\r\n\r\n" {
                let _ = stream.write_all(&[*byte]);
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_secs(5));
        });
        let started = Instant::now();
        let error = message_broadcast(port, "devMenu", Duration::from_millis(500)).unwrap_err();
        assert!(started.elapsed() < Duration::from_millis(1500), "{:?}", started.elapsed());
        assert!(!error.is_empty());
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }
}
