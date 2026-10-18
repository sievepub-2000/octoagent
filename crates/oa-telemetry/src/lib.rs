//! OctoAgent logging, redaction and process metrics.
//!
//! Provides:
//! - a global `tracing` subscriber with a daily rolling plain-text log file
//!   (`octoagent.YYYY-MM-DD.log`, UTC timestamps) and an optional stderr layer;
//! - log retention pruning ([`prune_logs`]);
//! - redaction helpers for paths / secrets / document text (§1.5.7);
//! - process memory metrics ([`memory`]) and an append-only JSON-lines
//!   metrics sink ([`MetricsWriter`]) consumed by the diagnostics page.

// SAFETY: `unsafe` is allowed in this crate only for the platform metrics
// shim in `win_memory` (GetProcessMemoryInfo on Windows). The unsafe block is
// confined to that single private function and documented with `// SAFETY:`.
#![allow(unsafe_code)]

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;
use thiserror::Error;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Errors that can happen while initializing telemetry.
///
/// Deliberately does not depend on `anyhow`: this crate is used at the very
/// start of the process and must stay dependency-light.
#[derive(Debug, Error)]
pub enum TelemetryError {
    /// Creating the logs directory or the rolling file appender failed.
    #[error("io error while initializing logging: {0}")]
    Io(#[from] std::io::Error),
    /// Installing the global tracing subscriber failed (e.g. one is already set).
    #[error("failed to install the global tracing subscriber: {0}")]
    Subscriber(String),
}

/// Configuration for [`init`].
#[derive(Clone, Debug)]
pub struct LogConfig {
    /// Directory that receives `octoagent.YYYY-MM-DD.log` files.
    pub logs_dir: PathBuf,
    /// Default max level filter, e.g. `"info"`. Overridden by `RUST_LOG`.
    pub level: String,
    /// Reserved for the diagnostics page: extra diagnostics context (unused by
    /// the subscriber itself; callers may read it back from the config).
    pub diagnostic: bool,
    /// Also mirror all log lines to stderr.
    pub also_stderr: bool,
    /// How many days of log files to keep (see [`prune_logs`]); default 7.
    pub retain_days: usize,
    /// File name prefix: `octoagent` (main program) or `octoagent-guard` (the resident guard), so
    /// two processes never write the same file.
    pub file_prefix: String,
    /// Also write the operation log (`target: "oa_ops"` events) to
    /// `operations.YYYY-MM-DD.jsonl`, one JSON object per line, kept 30 days (main program only).
    pub operations: bool,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            logs_dir: PathBuf::from("logs"),
            level: "info".to_string(),
            diagnostic: false,
            also_stderr: false,
            retain_days: 7,
            file_prefix: "octoagent".to_string(),
            operations: false,
        }
    }
}

/// Guard returned by [`init`]; must be kept alive until the process exits.
///
/// On drop it flushes all buffered log lines written through the
/// non-blocking file appender.
pub struct LogGuard {
    _guard: tracing_appender::non_blocking::WorkerGuard,
    _operations: Option<tracing_appender::non_blocking::WorkerGuard>,
}

/// UTC RFC-3339 style timestamp provider (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
///
/// Implemented by hand because the workspace does not enable the
/// `time`/`chrono` features of `tracing-subscriber`.
#[derive(Debug, Clone, Copy, Default)]
struct UtcRfc3339;

impl UtcRfc3339 {
    /// Proleptic Gregorian civil date from a day count (Hinnant's algorithm).
    fn civil_from_days(z: i64) -> (i64, u32, u32) {
        let z = z + 719_468;
        // An era is 400 years = 146 097 days. The old code divided by 400 (and without parentheses
        // `/ 400` bound to the `else` block only), so 2026 came out as year 740000.
        let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
        let doe = z - era * 146_097; // [0, 146096]
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
        let mp = (5 * doy + 2) / 153; // [0, 11]
        let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
        let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
        (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
    }
}

impl tracing_subscriber::fmt::time::FormatTime for UtcRfc3339 {
    fn format_time(&self, w: &mut tracing_subscriber::fmt::format::Writer<'_>) -> std::fmt::Result {
        let now = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let secs = now.as_secs() as i64;
        let millis = now.subsec_millis();
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        let (y, mo, d) = Self::civil_from_days(days);
        write!(
            w,
            "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
            rem / 3600,
            (rem % 3600) / 60,
            rem % 60,
        )
    }
}

/// Installs the global tracing subscriber: daily rolling file
/// `octoagent.YYYY-MM-DD.log` (plain text, UTC timestamps), optional stderr
/// layer, `RUST_LOG` overrides `level`.
///
/// Returns a guard that must live until exit (flushes on drop).
pub fn init(cfg: &LogConfig) -> Result<LogGuard, TelemetryError> {
    std::fs::create_dir_all(&cfg.logs_dir)?;

    let file_appender = tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix(if cfg.file_prefix.is_empty() {
            "octoagent"
        } else {
            cfg.file_prefix.as_str()
        })
        .filename_suffix("log")
        .build(&cfg.logs_dir)
        .map_err(|e| TelemetryError::Io(std::io::Error::other(e.to_string())))?;
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    // `RUST_LOG` (if set and valid) wins over the configured level; fall back
    // to the configured level, and to `info` if that string is unparseable.
    let filter = match EnvFilter::try_from_env("RUST_LOG") {
        Ok(f) => f,
        Err(_) => EnvFilter::try_new(&cfg.level).unwrap_or_else(|_| EnvFilter::new("info")),
    };

    use tracing_subscriber::Layer as _;
    // The operation log has its own file; the program log does not repeat it.
    let filter = filter.add_directive(
        "oa_ops=off"
            .parse()
            .map_err(|e| TelemetryError::Subscriber(format!("{e}")))?,
    );
    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(non_blocking)
        .with_ansi(false)
        .with_timer(UtcRfc3339)
        .with_filter(filter);

    let (ops_layer, ops_guard) = if cfg.operations {
        let appender = tracing_appender::rolling::RollingFileAppender::builder()
            .rotation(tracing_appender::rolling::Rotation::DAILY)
            .filename_prefix("operations")
            .filename_suffix("jsonl")
            .max_log_files(30)
            .build(&cfg.logs_dir)
            .map_err(|e| TelemetryError::Io(std::io::Error::other(e.to_string())))?;
        let (writer, guard) = tracing_appender::non_blocking(appender);
        let layer = tracing_subscriber::fmt::layer()
            .json()
            .flatten_event(true)
            .with_current_span(false)
            .with_span_list(false)
            .with_target(false)
            .with_writer(writer)
            .with_timer(UtcRfc3339)
            .with_filter(tracing_subscriber::filter::filter_fn(|m| m.target() == "oa_ops"));
        (Some(layer), Some(guard))
    } else {
        (None, None)
    };

    let registry = tracing_subscriber::registry().with(file_layer).with(ops_layer);
    let result = if cfg.also_stderr {
        let stderr_filter = EnvFilter::try_new(&cfg.level).unwrap_or_else(|_| EnvFilter::new("info"));
        let stderr_layer = tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_filter(stderr_filter);
        registry.with(stderr_layer).try_init()
    } else {
        registry.try_init()
    };

    match result {
        Ok(()) => Ok(LogGuard {
            _guard: guard,
            _operations: ops_guard,
        }),
        Err(e) => Err(TelemetryError::Subscriber(e.to_string())),
    }
}

/// Parses `octoagent.YYYY-MM-DD.log` style names (any `octoagent…` prefix, such as the guard's
/// `octoagent-guard.`); returns the embedded date.
fn parse_log_date(name: &str) -> Option<(i32, u32, u32)> {
    let rest = name.strip_suffix(".log")?;
    let (prefix, rest) = rest.rsplit_once('.')?;
    if !prefix.starts_with("octoagent") {
        return None;
    }
    let mut it = rest.split('-');
    let year = it.next()?.parse().ok()?;
    let month = it.next()?.parse().ok()?;
    let day = it.next()?.parse().ok()?;
    if it.next().is_some() {
        return None;
    }
    Some((year, month, day))
}

/// Proleptic Gregorian day count for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    // Parenthesised: without them `/ 400` bound to the `else` block only, so every year after 0
    // was its own "era" and a log from 31 December looked 146 097 days old on 1 January.
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (i64::from(m) + 9) % 12; // [0, 11]
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// Deletes log files whose embedded date is older than `retain_days` days
/// before `today` (by the date in the file name). Returns the deleted count.
///
/// Files that do not match the `octoagent.YYYY-MM-DD.log` pattern are kept.
pub fn prune_logs(logs_dir: &Path, retain_days: usize, today: (i32, u32, u32)) -> std::io::Result<usize> {
    let today_serial = days_from_civil(i64::from(today.0), today.1, today.2);
    let mut deleted = 0usize;
    for entry in std::fs::read_dir(logs_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(date) = parse_log_date(name.to_string_lossy().as_ref()) else {
            continue;
        };
        let serial = days_from_civil(i64::from(date.0), date.1, date.2);
        let age = today_serial - serial; // days; negative = future-dated, keep
        if age > i64::try_from(retain_days).unwrap_or(i64::MAX) {
            match std::fs::remove_file(entry.path()) {
                Ok(()) => deleted += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(deleted)
}

/// The line the main program logs first, with its process id (`pid=N` among its fields).
pub const STARTING: &str = "OctoAgent starting";

/// The last `lines` lines that process `pid` wrote to the `prefix.YYYY-MM-DD.log` files in
/// `logs_dir` (for a crash record): from its [`STARTING`] line on, across the daily files it
/// wrote. `None` when no file has that line (it logged elsewhere, or an older version without
/// the pid): a record then must not quote another process's lines.
pub fn process_log_tail(logs_dir: &Path, prefix: &str, pid: u32, lines: usize) -> Option<String> {
    let mut files: Vec<((i32, u32, u32), PathBuf)> = std::fs::read_dir(logs_dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            // `octoagent.` and not `octoagent-guard.`: the prefix up to the date, exactly.
            let (head, _) = name.strip_suffix(".log")?.rsplit_once('.')?;
            (head == prefix).then(|| parse_log_date(&name).map(|d| (d, e.path())))?
        })
        .collect();
    files.sort();
    // Newest first, a few days back at most (a process rarely runs longer).
    let texts: Vec<String> = files
        .iter()
        .rev()
        .take(7)
        .map(|(_, p)| {
            std::fs::read(p)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        })
        .collect();
    tail_of_process(&texts, pid, lines)
}

/// [`process_log_tail`] over the files' texts, newest first.
fn tail_of_process(newest_first: &[String], pid: u32, lines: usize) -> Option<String> {
    let token = format!("pid={pid}");
    let started = |line: &str| line.contains(STARTING) && line.split_whitespace().any(|w| w == token);
    let mut ours: Vec<&str> = Vec::new();
    for text in newest_first {
        let all: Vec<&str> = text.lines().collect();
        if let Some(at) = all.iter().rposition(|l| started(l)) {
            let mut lines_out: Vec<&str> = all[at..].to_vec();
            lines_out.append(&mut ours);
            let from = lines_out.len().saturating_sub(lines);
            return Some(lines_out[from..].join("\n"));
        }
        // Not started in this file: an older file may hold its start (it ran past midnight).
        let mut newer = std::mem::take(&mut ours);
        ours = all;
        ours.append(&mut newer);
    }
    None
}

/// Home-directory prefix used by [`redact_path`], resolved once.
fn home_prefix() -> Option<&'static str> {
    static HOME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        #[cfg(windows)]
        let home = std::env::var("USERPROFILE").ok().filter(|v| !v.is_empty());
        #[cfg(not(windows))]
        let home = std::env::var("HOME").ok().filter(|v| !v.is_empty());
        home
    })
    .as_deref()
}

/// Replaces the user home directory prefix with `%USERPROFILE%` (Windows) or
/// `~` (other platforms); the match is case-insensitive.
///
/// Example (Windows): `C:\Users\alice\notes.md` → `%USERPROFILE%\notes.md`.
pub fn redact_path(path: &str) -> String {
    let replacement = if cfg!(windows) { "%USERPROFILE%" } else { "~" };
    let Some(home) = home_prefix() else {
        return path.to_string();
    };
    if home.is_empty() || path.len() < home.len() {
        return path.to_string();
    }
    // A sibling folder that merely starts the same (`alice2` next to `alice`) is not the home
    // folder: the prefix must end the path or be followed by a separator.
    let at_boundary = path.len() == home.len() || matches!(path.as_bytes()[home.len()], b'\\' | b'/');
    if at_boundary && eq_ignore_ascii_case_prefix(path, home) {
        let rest = &path[home.len()..];
        let mut out = String::with_capacity(replacement.len() + rest.len());
        out.push_str(replacement);
        out.push_str(rest);
        return out;
    }
    path.to_string()
}

/// Case-insensitive check whether `path` starts with `prefix` (ASCII-only;
/// home directories on supported platforms are ASCII in practice).
fn eq_ignore_ascii_case_prefix(path: &str, prefix: &str) -> bool {
    path.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// Redacts a secret, keeping only the last 4 characters:
/// `sk-abc…wxyz` → `****wxyz`. Inputs of length ≤ 4 return `****`.
pub fn redact_secret(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 4 {
        return "****".to_string();
    }
    let mut out = String::from("****");
    out.extend(&chars[chars.len() - 4..]);
    out
}

/// Redacts document / prompt content: keeps only the length and the first
/// `keep` characters, e.g. `"今天的会议纪要…"(1234 chars)` style output.
pub fn redact_text(s: &str, keep: usize) -> String {
    let count = s.chars().count();
    if count <= keep {
        return format!("\"{s}\"({count} chars)");
    }
    let head: String = s.chars().take(keep).collect();
    format!("\"{head}…\"({count} chars)")
}

/// Process memory information, in megabytes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MemoryInfo {
    /// Current working set size (MB).
    pub working_set_mb: f64,
    /// Private (private-bytes / private-usage) memory (MB).
    pub private_mb: f64,
    /// Peak working set size (MB).
    pub peak_working_set_mb: f64,
}

const BYTES_PER_MB: f64 = 1024.0 * 1024.0;

/// Returns current-process memory info.
///
/// On Windows this uses `GetProcessMemoryInfo` with `PROCESS_MEMORY_COUNTERS_EX`;
/// on other platforms it returns [`MemoryInfo::default()`].
pub fn memory() -> MemoryInfo {
    #[cfg(windows)]
    {
        win_memory()
    }
    #[cfg(not(windows))]
    {
        MemoryInfo::default()
    }
}

/// Windows implementation of [`memory`]; the only place with `unsafe` here.
#[cfg(windows)]
fn win_memory() -> MemoryInfo {
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    // The API takes a PROCESS_MEMORY_COUNTERS pointer; EX is a strict prefix
    // extension of the base struct and we pass the EX size, so the OS fills
    // the extra field as well.
    let base = std::ptr::addr_of_mut!(counters).cast::<PROCESS_MEMORY_COUNTERS>();
    let size = u32::try_from(std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>()).unwrap_or(u32::MAX);
    // SAFETY: `base` points to a fully-initialized PROCESS_MEMORY_COUNTERS_EX
    // that lives for the whole call, and `size` is its exact size in bytes, so
    // the OS writes only within that allocation. `GetCurrentProcess()` returns
    // a process pseudo-handle that is always valid for this process.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), base, size) }.is_ok();
    if !ok {
        return MemoryInfo::default();
    }
    MemoryInfo {
        working_set_mb: counters.WorkingSetSize as f64 / BYTES_PER_MB,
        private_mb: counters.PrivateUsage as f64 / BYTES_PER_MB,
        peak_working_set_mb: counters.PeakWorkingSetSize as f64 / BYTES_PER_MB,
    }
}

/// Append-only JSON-lines metrics file (the diagnostics page reads it).
///
/// Each [`MetricsWriter::write`] call appends one JSON object line and
/// automatically adds a `"ts"` field with the current Unix time in
/// milliseconds.
pub struct MetricsWriter {
    path: PathBuf,
}

impl MetricsWriter {
    /// Creates a writer appending to `path` (created on first write).
    pub fn new(path: std::path::PathBuf) -> MetricsWriter {
        MetricsWriter { path }
    }

    /// Appends one JSON line with the given fields plus `"ts"` (Unix ms).
    pub fn write(&self, fields: &[(&str, Value)]) -> std::io::Result<()> {
        let mut map = serde_json::Map::with_capacity(fields.len() + 1);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        map.insert("ts".to_string(), Value::from(ts as u64));
        for (k, v) in fields {
            map.insert((*k).to_string(), v.clone());
        }
        let line = serde_json::to_string(&Value::Object(map))
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        let mut w = BufWriter::new(file);
        w.write_all(line.as_bytes())?;
        w.write_all(b"\n")?;
        w.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_crash_record_quotes_only_the_crashed_process() {
        let today = [
            "2026-10-18T19:40:00.000Z  INFO octoagent::startup: OctoAgent starting version=0.1.25 pid=10664",
            "2026-10-18T19:41:00.000Z  INFO opening the PDF picker",
            "2026-10-18T19:47:00.000Z  WARN last words",
        ]
        .join("\n");
        let older = [
            "2026-10-18T16:35:00.000Z  INFO octoagent::startup: OctoAgent starting version=0.1.24 pid=9000",
            "2026-10-18T16:41:00.000Z  INFO 处理修改",
        ]
        .join("\n");
        let texts = [today.clone(), older.clone()];
        let tail = tail_of_process(&texts, 10664, 200).expect("found");
        assert!(
            tail.starts_with("2026-10-18T19:40") && tail.ends_with("last words"),
            "{tail}"
        );
        assert!(!tail.contains("16:41"));
        assert_eq!(
            tail_of_process(&texts, 10664, 1).as_deref(),
            Some("2026-10-18T19:47:00.000Z  WARN last words")
        );
        // `pid=1066` is not `pid=10664`.
        assert_eq!(tail_of_process(&texts, 1066, 200), None);
        // Started yesterday, still running today: both files, oldest line first.
        let tail = tail_of_process(&[String::from("today line"), older], 9000, 200).expect("found");
        assert!(
            tail.contains("pid=9000") && tail.ends_with("today line"),
            "{tail}"
        );
        assert_eq!(tail_of_process(&[], 1, 200), None);
    }

    #[test]
    fn the_log_tail_reads_this_prefix_only() {
        let dir = std::env::temp_dir().join(format!("oa-tail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(
            dir.join("octoagent.2026-10-18.log"),
            "x OctoAgent starting pid=7\n中文行\n",
        )
        .expect("w");
        std::fs::write(
            dir.join("octoagent-guard.2026-10-19.log"),
            "OctoAgent starting pid=7\nguard\n",
        )
        .expect("w");
        let tail = process_log_tail(&dir, "octoagent", 7, 200).expect("found");
        assert!(tail.ends_with("中文行"), "{tail}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    #[test]
    fn civil_dates_are_right_on_both_sides_of_the_epoch() {
        assert_eq!(UtcRfc3339::civil_from_days(0), (1970, 1, 1));
        // 2026-09-25 is day 20721 since the epoch (the log that showed "740000-09-05").
        assert_eq!(UtcRfc3339::civil_from_days(20_721), (2026, 9, 25));
        assert_eq!(
            UtcRfc3339::civil_from_days(11_016),
            (2000, 2, 29),
            "leap day of a /400 year"
        );
        assert_eq!(UtcRfc3339::civil_from_days(-1), (1969, 12, 31));
    }
    use serde_json::json;

    // ---- redact_path ----

    #[test]
    fn redact_path_replaces_home_prefix() {
        let Some(home) = home_prefix() else {
            // No home dir in the environment: nothing to replace.
            assert_eq!(redact_path("/some/path"), "/some/path");
            return;
        };
        let path = format!("{home}{}secret.txt", std::path::MAIN_SEPARATOR);
        let redacted = redact_path(&path);
        let expected_prefix = if cfg!(windows) { "%USERPROFILE%" } else { "~" };
        assert!(redacted.starts_with(expected_prefix), "redacted={redacted}");
        assert!(redacted.ends_with("secret.txt"));
        assert!(!redacted.contains(home));
    }

    #[test]
    fn redact_path_is_case_insensitive() {
        let Some(home) = home_prefix() else {
            return;
        };
        let upper = home.to_uppercase();
        if upper == home {
            // Home has no case to flip; nothing to verify.
            return;
        }
        let path = format!("{upper}{}x.txt", std::path::MAIN_SEPARATOR);
        let redacted = redact_path(&path);
        let expected_prefix = if cfg!(windows) { "%USERPROFILE%" } else { "~" };
        assert!(redacted.starts_with(expected_prefix), "redacted={redacted}");
    }

    #[test]
    fn redact_path_keeps_foreign_paths() {
        assert_eq!(redact_path("/etc/hosts"), "/etc/hosts");
        assert_eq!(redact_path("relative/file.txt"), "relative/file.txt");
    }

    // ---- redact_secret ----

    #[test]
    fn redact_secret_keeps_last_four() {
        assert_eq!(redact_secret("sk-abcdefghwxyz"), "****wxyz");
        assert_eq!(redact_secret("12345678"), "****5678");
    }

    #[test]
    fn redact_secret_short_inputs() {
        assert_eq!(redact_secret(""), "****");
        assert_eq!(redact_secret("ab"), "****");
        assert_eq!(redact_secret("abcd"), "****");
    }

    #[test]
    fn redact_secret_five_chars() {
        assert_eq!(redact_secret("abcde"), "****bcde");
    }

    // ---- redact_text ----

    #[test]
    fn redact_text_truncates_with_length() {
        let s = "a".repeat(10);
        assert_eq!(redact_text(&s, 3), "\"aaa…\"(10 chars)");
    }

    #[test]
    fn redact_text_shorter_than_keep_is_untruncated() {
        assert_eq!(redact_text("hi", 8), "\"hi\"(2 chars)");
    }

    #[test]
    fn redact_text_counts_chars_not_bytes() {
        assert_eq!(redact_text("今天的会议纪要", 3), "\"今天的…\"(7 chars)");
    }

    // ---- prune_logs ----

    #[test]
    fn prune_logs_deletes_old_files_by_date() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mk = |name: &str| {
            std::fs::write(dir.path().join(name), b"x").expect("write fixture");
        };
        mk("octoagent.2026-01-01.log"); // 10 days old -> delete
        mk("octoagent.2026-01-04.log"); // 7 days old  -> keep (== retain)
        mk("octoagent.2026-01-10.log"); // yesterday   -> keep
        mk("octoagent.2026-01-11.log"); // today       -> keep
        mk("other.2025-12-01.log"); //   not our pattern -> keep
        mk("octoagent.log"); // no date     -> keep

        let deleted = prune_logs(dir.path(), 7, (2026, 1, 11)).expect("prune");
        assert_eq!(deleted, 1);
        assert!(!dir.path().join("octoagent.2026-01-01.log").exists());
        assert!(dir.path().join("octoagent.2026-01-04.log").exists());
        assert!(dir.path().join("octoagent.2026-01-10.log").exists());
        assert!(dir.path().join("octoagent.2026-01-11.log").exists());
        assert!(dir.path().join("other.2025-12-01.log").exists());
        assert!(dir.path().join("octoagent.log").exists());
    }

    #[test]
    fn the_guard_logs_are_pruned_too_and_other_files_are_kept() {
        assert_eq!(
            parse_log_date("octoagent-guard.2026-01-02.log"),
            Some((2026, 1, 2))
        );
        assert_eq!(parse_log_date("octoagent.2026-01-02.log"), Some((2026, 1, 2)));
        assert_eq!(parse_log_date("other.2026-01-02.log"), None);
        assert_eq!(parse_log_date("octoagent.log"), None);
    }

    #[test]
    fn day_counts_are_right_across_years() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 1, 1) - days_from_civil(2025, 12, 31), 1);
        assert_eq!(
            days_from_civil(2026, 9, 25),
            20_721,
            "agrees with civil_from_days"
        );
    }

    #[test]
    fn a_recent_log_survives_new_year() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("octoagent.2025-12-31.log"), b"x").expect("write");
        let deleted = prune_logs(dir.path(), 7, (2026, 1, 2)).expect("prune");
        assert_eq!(deleted, 0, "two days old");
    }

    #[test]
    fn a_sibling_of_the_home_folder_is_not_redacted() {
        let Some(home) = home_prefix() else { return };
        let sibling = format!("{home}2{}x.txt", std::path::MAIN_SEPARATOR);
        assert_eq!(redact_path(&sibling), sibling);
        assert!(redact_path(home).starts_with(if cfg!(windows) { "%USERPROFILE%" } else { "~" }));
    }

    #[test]
    fn prune_logs_handles_month_boundaries() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("octoagent.2025-12-31.log"), b"x").expect("write");
        let deleted = prune_logs(dir.path(), 7, (2026, 1, 8)).expect("prune");
        assert_eq!(deleted, 1); // 8 days old
    }

    // ---- MetricsWriter ----

    #[test]
    fn metrics_writer_appends_parsable_lines_with_ts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("metrics.jsonl");
        let w = MetricsWriter::new(path.clone());
        w.write(&[("rss_mb", json!(12.5))]).expect("write 1");
        w.write(&[("rss_mb", json!(13.0)), ("tag", json!("tick"))])
            .expect("write 2");

        let content = std::fs::read_to_string(&path).expect("read");
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        let first: Value = serde_json::from_str(lines[0]).expect("parse line 1");
        let second: Value = serde_json::from_str(lines[1]).expect("parse line 2");
        assert!(first.get("ts").and_then(Value::as_u64).unwrap_or(0) > 0);
        assert_eq!(first["rss_mb"], json!(12.5));
        assert_eq!(second["tag"], json!("tick"));
        assert!(second.get("ts").is_some());
    }

    // ---- memory ----

    #[test]
    #[cfg(windows)]
    fn memory_reports_nonzero_working_set_on_windows() {
        let m = memory();
        assert!(m.working_set_mb > 0.0, "memory() = {m:?}");
        assert!(m.peak_working_set_mb >= m.working_set_mb, "memory() = {m:?}");
    }

    #[test]
    #[cfg(not(windows))]
    fn memory_returns_default_on_other_platforms() {
        assert_eq!(memory(), MemoryInfo::default());
    }
}
