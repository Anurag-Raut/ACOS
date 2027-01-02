//! Shell commands for `UiAutomation.executeShellCommand` and the adb shell.
//!
//! The session controller implements one command set (`raydo-cli/src/adb`) and
//! exposes it to the instrumented process through this interface. The shell
//! runs in the Session's Session Controller, never on the Host.

use std::fmt::Debug;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

/// One live UI tree probe and the frame facts bound to it.
#[derive(Debug, Clone)]
pub struct ShellTree {
    pub package: String,
    pub rotation: u8,
    pub frame_seq: u64,
    pub width: u32,
    pub height: u32,
    pub density: u32,
    pub md5: String,
    pub tree: serde_json::Value,
}

/// The byte streams of one running shell command.
pub trait ShellIo {
    fn stdout(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn stderr(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn read_stdin(&mut self) -> io::Result<Option<Vec<u8>>>;
    fn is_closed(&mut self) -> bool;
    /// Whether `read_stdin` can return without blocking.
    fn stdin_ready(&mut self) -> bool {
        true
    }
}

/// The facts of a live guest that a shell command prints.
#[derive(Debug, Clone)]
pub struct ShellGuest {
    pub package: String,
    pub apks: Vec<PathBuf>,
    pub splits: Vec<PathBuf>,
    pub natural: (u32, u32),
    pub display: (u32, u32),
    pub rotation: u8,
    pub density: u32,
    pub animations: &'static str,
    pub token: String,
}

/// One log entry of a guest.
#[derive(Debug, Clone)]
pub struct ShellLogEntry {
    pub prio: i32,
    pub tag: String,
    pub message: String,
    pub ts_ms: u64,
    pub pid: i32,
}

/// Log entries after a cursor and the guest's total entry count.
#[derive(Debug, Clone)]
pub struct ShellLogBatch {
    pub entries: Vec<ShellLogEntry>,
    pub total: u64,
}

/// What a shell command asks of the live session.
pub trait ShellSession: Send + Sync + Debug {
    fn guest(&self) -> Result<ShellGuest, String>;
    fn app_pid(&self, package: &str) -> Option<u32>;
    fn service_op(&self, request: serde_json::Value) -> Result<serde_json::Value, String>;
    fn ctl(
        &self,
        module: &str,
        op: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, String>;
    fn data_dir(&self) -> Result<PathBuf, String>;
    fn logs(&self, since: u64) -> Result<ShellLogBatch, String>;
    fn panel_touch(
        &self,
        action: i32,
        down_time: i64,
        event_time: i64,
        pointers: &[(i32, f32, f32)],
        target: Option<(f32, f32)>,
        gesture: Option<&str>,
    ) -> Result<(), String>;
    fn panel_key(
        &self,
        code: i32,
        event_type: &str,
        meta_state: i32,
        device_id: i32,
        event_time: Option<i64>,
    ) -> Result<(), String>;
    fn panel_text(&self, text: &str) -> Result<(), String>;
    fn set_density(&self, density_dpi: u32) -> Result<(), String>;
    fn tree(&self, settle: &str, pixels: bool) -> Result<ShellTree, String>;
    fn screenshot_png(&self) -> Result<Vec<u8>, String>;
}

/// Runs one shell command line against the attached session.
pub trait ShellRunner: Send + Sync + Debug {
    /// Attach the session the commands run against.
    fn attach(&self, session: Arc<dyn ShellSession>);
    /// Run `command` and return its exit code. `io` is the command's streams.
    fn run_shell(&self, command: &str, io: &mut dyn ShellIo) -> io::Result<u8>;
}

/// A shared shell runner.
pub type ShellRunnerHandle = Arc<dyn ShellRunner>;

/// `ShellIo` over the pipe descriptors passed by `ParcelFileDescriptor`.
pub struct PfdShellIo {
    stdout: Option<std::fs::File>,
    stdin: Option<std::fs::File>,
    stderr: Option<std::fs::File>,
    closed: bool,
}

impl PfdShellIo {
    #[must_use]
    pub fn new(
        stdout: Option<std::fs::File>,
        stdin: Option<std::fs::File>,
        stderr: Option<std::fs::File>,
    ) -> Self {
        Self {
            stdout,
            stdin,
            stderr,
            closed: false,
        }
    }
}

impl ShellIo for PfdShellIo {
    fn stdout(&mut self, bytes: &[u8]) -> io::Result<()> {
        use io::Write as _;
        if let Some(out) = self.stdout.as_mut() {
            if let Err(error) = out.write_all(bytes).and_then(|()| out.flush()) {
                self.closed = true;
                return Err(error);
            }
        }
        Ok(())
    }

    fn stderr(&mut self, bytes: &[u8]) -> io::Result<()> {
        use io::Write as _;
        if let Some(err) = self.stderr.as_mut() {
            if let Err(error) = err.write_all(bytes).and_then(|()| err.flush()) {
                self.closed = true;
                return Err(error);
            }
        }
        Ok(())
    }

    fn read_stdin(&mut self) -> io::Result<Option<Vec<u8>>> {
        use io::Read as _;
        let Some(input) = self.stdin.as_mut() else {
            return Ok(None);
        };
        let mut buf = vec![0u8; 4096];
        loop {
            match input.read(&mut buf) {
                Ok(0) => return Ok(None),
                Ok(n) => {
                    buf.truncate(n);
                    return Ok(Some(buf));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn is_closed(&mut self) -> bool {
        self.closed
    }

    fn stdin_ready(&mut self) -> bool {
        let Some(input) = self.stdin.as_ref() else {
            return true;
        };
        let mut fds = [rustix::event::PollFd::new(
            input,
            rustix::event::PollFlags::IN,
        )];
        let timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        matches!(
            rustix::event::poll(&mut fds, Some(&timeout)),
            Ok(ready) if ready > 0
        )
    }
}
