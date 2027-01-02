//! `logcat`: the app log of the device's guests.
//!
//! The running guest answers from its own log. The log of an ended guest is kept
//! here, so a crash is still readable after the app starts again.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::time::Duration;

use raydo_art::LogEntry;

use super::shell::{Output, Shell};
use crate::engine::serve::LogBatch;

/// Entries of ended guests kept per device.
const ARCHIVE_CAP: usize = 20_000;
const FOLLOW_POLL: Duration = Duration::from_millis(200);

/// Where a reader stands: the guest it read last and how many entries of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Cursor {
    token: String,
    seen: u64,
}

struct Archived {
    token: String,
    seq: u64,
    entry: LogEntry,
}

/// The log of the guests that ended, and the point `logcat -c` cleared up to.
#[derive(Default)]
pub(super) struct History {
    archived: VecDeque<Archived>,
    cleared: Cursor,
}

impl History {
    /// Keep the whole log of the guest `token`, which ended.
    pub(super) fn archive(&mut self, token: &str, (entries, total): LogBatch) {
        let first = total - entries.len() as u64;
        let cleared = if self.cleared.token == token { self.cleared.seen } else { 0 };
        for (index, entry) in entries.into_iter().enumerate() {
            let seq = first + index as u64 + 1;
            if seq > cleared {
                self.archived.push_back(Archived { token: token.to_string(), seq, entry });
            }
        }
        let excess = self.archived.len().saturating_sub(ARCHIVE_CAP);
        self.archived.drain(..excess);
    }

    /// The archived entries a reader at `cursor` has not seen. A reader at a guest
    /// that is not archived has seen them all; a new reader has seen none.
    fn unseen(&self, cursor: &Cursor) -> Vec<LogEntry> {
        let start = if cursor.token.is_empty() {
            0
        } else {
            match self.archived.iter().rposition(|kept| {
                kept.token == cursor.token && kept.seq <= cursor.seen
            }) {
                Some(last_seen) => last_seen + 1,
                None => self
                    .archived
                    .iter()
                    .position(|kept| kept.token == cursor.token)
                    .unwrap_or(self.archived.len()),
            }
        };
        self.archived.iter().skip(start).map(|kept| kept.entry.clone()).collect()
    }
}

/// The entries after `cursor`, which moves to the end of the log.
fn read(shell: &Shell<'_>, cursor: &mut Cursor) -> Result<Vec<LogEntry>, String> {
    let live = shell.engine.adb_logs(&shell.session_id(), &cursor.token, cursor.seen);
    let (archived, cleared) = {
        let state = shell.device.state();
        (state.log.unseen(cursor), state.log.cleared.clone())
    };
    let mut entries = archived;
    if let Some((token, batch)) = live {
        let (mut fresh, total) = batch?;
        if token == cleared.token {
            let first = total - fresh.len() as u64;
            let skip = cleared.seen.saturating_sub(first).min(fresh.len() as u64);
            fresh.drain(..skip as usize);
        }
        entries.extend(fresh);
        *cursor = Cursor { token, seen: total };
    }
    Ok(entries)
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Brief,
    Tag,
    Process,
    Time,
    ThreadTime,
    Long,
    Raw,
}

#[derive(Debug)]
struct Options {
    dump: bool,
    clear: bool,
    crash_only: bool,
    tail: Option<usize>,
    max: Option<usize>,
    pid: Option<i32>,
    format: Format,
    /// `(tag, lowest priority)`; the last match wins, and `*` sets the default.
    filters: Vec<(String, i32)>,
}

/// `V D I W E F S` as `android_LogPriority`; `S` is above every entry.
fn priority(letter: &str) -> Option<i32> {
    Some(match letter {
        "V" | "v" | "*" => 2,
        "D" | "d" => 3,
        "I" | "i" => 4,
        "W" | "w" => 5,
        "E" | "e" => 6,
        "F" | "f" => 7,
        "S" | "s" => 8,
        _ => return None,
    })
}

fn filter(spec: &str) -> Result<(String, i32), String> {
    let (tag, level) = spec.split_once(':').unwrap_or((spec, "V"));
    priority(level)
        .filter(|_| !tag.is_empty())
        .map(|level| (tag.to_string(), level))
        .ok_or_else(|| format!("logcat: Invalid filter expression '{spec}'"))
}

fn parse_options(args: &[&str], tags: &str) -> Result<Options, String> {
    let mut options = Options {
        dump: false,
        clear: false,
        crash_only: false,
        tail: None,
        max: None,
        pid: None,
        format: Format::ThreadTime,
        filters: Vec::new(),
    };
    let mut args = args.iter().copied();
    let mut silent = false;
    while let Some(arg) = args.next() {
        let (name, mut inline) = match arg.strip_prefix("--") {
            Some(long) => match long.split_once('=') {
                Some((name, value)) => (format!("--{name}"), Some(value)),
                None => (arg.to_string(), None),
            },
            None if arg.starts_with('-') && arg.len() > 2 => {
                (arg[..2].to_string(), Some(&arg[2..]))
            }
            None => (arg.to_string(), None),
        };
        let mut value = || {
            inline
                .take()
                .or_else(|| args.next())
                .ok_or_else(|| format!("logcat: option {name} needs a value"))
        };
        let number = |text: &str| {
            text.parse::<usize>()
                .map_err(|_| format!("logcat: {name} supports only a line count, not `{text}`"))
        };
        match name.as_str() {
            "-d" | "--dump" => options.dump = true,
            "-c" | "--clear" => options.clear = true,
            "-s" => silent = true,
            "-t" => {
                options.dump = true;
                options.tail = Some(number(value()?)?);
            }
            "-T" => options.tail = Some(number(value()?)?),
            "-m" | "--max-count" => options.max = Some(number(value()?)?),
            "--pid" => {
                let text = value()?;
                options.pid = Some(text.parse().map_err(|_| format!("logcat: bad pid {text}"))?);
            }
            "-v" | "--format" => {
                options.format = match value()? {
                    "brief" => Format::Brief,
                    "tag" => Format::Tag,
                    "process" => Format::Process,
                    "time" => Format::Time,
                    "threadtime" => Format::ThreadTime,
                    "long" => Format::Long,
                    "raw" => Format::Raw,
                    other => return Err(format!("logcat: the format `{other}` is not supported")),
                }
            }
            "-b" | "--buffer" => {
                let buffers = value()?;
                options.crash_only = buffers == "crash";
                if let Some(other) = buffers
                    .split(',')
                    .find(|name| !matches!(*name, "main" | "system" | "crash" | "default" | "all"))
                {
                    return Err(format!("logcat: an Raydo session has no `{other}` log buffer"));
                }
            }
            option if option.starts_with('-') => {
                return Err(format!("logcat: the option {option} is not supported"));
            }
            spec => options.filters.push(filter(spec)?),
        }
        if inline.is_some() {
            return Err(format!("logcat: the option {arg} is not supported"));
        }
    }
    if options.filters.is_empty() {
        for spec in tags.split([' ', ',']).filter(|spec| !spec.is_empty()) {
            options.filters.push(filter(spec)?);
        }
    }
    if silent {
        options.filters.insert(0, ("*".into(), 8));
    }
    Ok(options)
}

impl Options {
    fn shows(&self, entry: &LogEntry) -> bool {
        if self.pid.is_some_and(|pid| pid != entry.pid) {
            return false;
        }
        if self.crash_only
            && !(entry.prio >= 6 && matches!(entry.tag.as_str(), "AndroidRuntime" | "libc" | "DEBUG"))
        {
            return false;
        }
        let level = |tag: &str| {
            self.filters.iter().rev().find(|(name, _)| name == tag).map(|(_, level)| *level)
        };
        entry.prio >= level(&entry.tag).or_else(|| level("*")).unwrap_or(2)
    }

    fn print(&self, entry: &LogEntry, out: &mut String) {
        let letter = match entry.prio {
            3 => 'D',
            4 => 'I',
            5 => 'W',
            6 => 'E',
            7 => 'F',
            _ => 'V',
        };
        let (tag, pid) = (&entry.tag, entry.pid);
        let message = entry.message.trim_end_matches('\n');
        let prefix = match self.format {
            Format::Raw => String::new(),
            Format::Brief => format!("{letter}/{tag:<8}({pid:5}): "),
            Format::Tag => format!("{letter}/{tag:<8}: "),
            Format::Process => {
                for line in message.split('\n') {
                    let _ = writeln!(out, "{letter}({pid:5}) {line}  ({tag})");
                }
                return;
            }
            Format::Time => {
                format!("{} {letter}/{tag:<8}({pid:5}): ", local_time(entry.ts_ms))
            }
            Format::ThreadTime => {
                format!("{} {pid:5} {pid:5} {letter} {tag:<8}: ", local_time(entry.ts_ms))
            }
            Format::Long => {
                let _ = writeln!(
                    out,
                    "[ {} {pid:5}:{pid:5} {letter}/{tag:<8} ]\n{message}\n",
                    local_time(entry.ts_ms)
                );
                return;
            }
        };
        for line in message.split('\n') {
            let _ = writeln!(out, "{prefix}{line}");
        }
    }
}

fn local_tm(ms: u64) -> libc::tm {
    let seconds = (ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&seconds, &mut tm) };
    tm
}

/// `MM-DD HH:MM:SS.mmm` in the Host's time zone.
fn local_time(ms: u64) -> String {
    let tm = local_tm(ms);
    format!(
        "{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        ms % 1000
    )
}

/// `YYYY-MM-DD HH:MM` in the Host's time zone, as `ls -l` prints it.
pub(super) fn local_minute(seconds: u64) -> String {
    let tm = local_tm(seconds * 1000);
    format!(
        "{}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

pub(super) fn now_ms() -> u64 {
    crate::live_registry::now_ms()
}


pub(super) fn logcat(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let options = match parse_options(args, &shell.log_tags) {
        Ok(options) => options,
        Err(error) => return Output::fail(error),
    };
    if shell.piped && !options.dump && !options.clear {
        return Output::fail("raydo: logcat in a pipe needs -d");
    }
    let mut cursor = Cursor::default();
    let first = match read(shell, &mut cursor) {
        Ok(entries) => entries,
        Err(error) => return Output::fail(error),
    };
    if options.clear {
        let mut state = shell.device.state();
        state.log.archived.clear();
        state.log.cleared = cursor;
        return Output::default();
    }
    let mut shown: Vec<&LogEntry> = first.iter().filter(|entry| options.shows(entry)).collect();
    if let Some(tail) = options.tail {
        shown.drain(..shown.len().saturating_sub(tail));
    }
    let mut left = options.max.unwrap_or(usize::MAX);
    shown.truncate(left);
    left -= shown.len();
    let mut text = String::from("--------- beginning of main\n");
    for entry in shown {
        options.print(entry, &mut text);
    }
    if options.dump || left == 0 {
        return Output::ok(text);
    }
    while shell.io.stdout(text.as_bytes()).is_ok() && left > 0 && !shell.io.is_closed() {
        std::thread::sleep(FOLLOW_POLL);
        text.clear();
        let entries = match read(shell, &mut cursor) {
            Ok(entries) => entries,
            Err(error) => return Output::fail(error),
        };
        for entry in entries.iter().filter(|entry| options.shows(entry)).take(left) {
            options.print(entry, &mut text);
            left -= 1;
        }
    }
    Output::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(prio: i32, tag: &str, message: &str) -> LogEntry {
        LogEntry { prio, tag: tag.into(), message: message.into(), ts_ms: 1_500, pid: 42 }
    }

    #[test]
    fn filters_formats_and_pids_match_logcat() {
        let options = parse_options(&["-d", "-v", "brief", "-s", "App:I"], "").expect("options");
        assert!(options.shows(&entry(4, "App", "x")));
        assert!(!options.shows(&entry(3, "App", "x")));
        assert!(!options.shows(&entry(7, "Other", "x")));
        let mut out = String::new();
        options.print(&entry(6, "App", "one\ntwo"), &mut out);
        assert_eq!(out, "E/App     (   42): one\nE/App     (   42): two\n");
        let pid = parse_options(&["--pid=7", "-t", "3", "*:E"], "").expect("options");
        assert!(pid.dump && !pid.shows(&entry(7, "App", "x")));
        let tags = parse_options(&[], "App:E *:S").expect("options");
        assert!(tags.shows(&entry(6, "App", "x")) && !tags.shows(&entry(6, "B", "x")));
    }

    #[test]
    fn an_option_logcat_cannot_honour_here_is_an_error() {
        for args in [&["-b", "radio"][..], &["-e", "x"], &["-t", "01-01 00:00"], &["-v", "json"], &["-dx"]]
        {
            assert!(parse_options(args, "").is_err(), "{args:?}");
        }
    }

    #[test]
    fn an_ended_guests_log_is_kept_from_where_a_reader_or_a_clear_left_it() {
        let batch = || (vec![entry(4, "a", "2"), entry(4, "a", "3")], 3);
        let mut history = History::default();
        history.archive("g1", batch());
        assert_eq!(history.unseen(&Cursor::default()).len(), 2);
        assert_eq!(history.unseen(&Cursor { token: "g1".into(), seen: 2 }).len(), 1);
        assert!(history.unseen(&Cursor { token: "g1".into(), seen: 3 }).is_empty());
        assert!(history.unseen(&Cursor { token: "g2".into(), seen: 9 }).is_empty());
        let mut cleared =
            History { cleared: Cursor { token: "g1".into(), seen: 2 }, ..History::default() };
        cleared.archive("g1", batch());
        assert_eq!(cleared.unseen(&Cursor::default()).len(), 1);
    }
}
