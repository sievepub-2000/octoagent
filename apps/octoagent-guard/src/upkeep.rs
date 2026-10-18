//! The upkeep the guard does on its own (2026-10-01):
//!
//! * D6 health check and repair: settings, database integrity, disk space, log size, leftover
//!   hidden Office instances, extension manifests, crash records, the model service, backups.
//!   What can be repaired is (logs trimmed, orphaned Office instances ended); the rest is
//!   reported with what to do. Daily, and from the menu; the report goes to `logs\`.
//! * D13 backups: every database (with SQLite's online backup, consistent while OctoAgent runs),
//!   the settings and the knowledge-base files, to `data\backups\<date>\`, keeping
//!   `guard.backup_keep`; restoring the latest one replaces the current data (asked first).
//! * D11 scheduled tasks: `config\schedules.toml`; at their time the instruction is handed to
//!   OctoAgent.
//! * D15 watching `extensions\` and `config\`: OctoAgent reloads what changed on disk.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use oa_config::Paths;
use oa_core::settings::Settings;
use serde::{Deserialize, Serialize};

// ── the guard's own bookkeeping ────────────────────────────────────────────────────────────────

/// `data\guard-state.json`: when the daily jobs last ran, and which scheduled tasks ran when.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GuardState {
    /// Unix seconds.
    pub(crate) last_health: u64,
    pub(crate) last_backup: u64,
    /// Scheduled task name → the local date (`YYYY-MM-DD`) it last ran.
    pub(crate) schedule_runs: BTreeMap<String, String>,
}

impl GuardState {
    fn path(paths: &Paths) -> PathBuf {
        paths.data_dir.join("guard-state.json")
    }

    pub(crate) fn load(paths: &Paths) -> Self {
        std::fs::read_to_string(Self::path(paths))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub(crate) fn save(&self, paths: &Paths) {
        if let Ok(text) = serde_json::to_string_pretty(self)
            && let Err(e) = std::fs::write(Self::path(paths), text)
        {
            tracing::warn!("guard state not saved: {e}");
        }
    }
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Every SQLite database under `dir` (the backups folder excluded), with its path relative to
/// `dir`.
fn databases(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if p.file_name().is_some_and(|n| n == "backups") && d == dir {
                    continue;
                }
                stack.push(p);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("db"))
                && let Ok(rel) = p.strip_prefix(dir)
            {
                out.push((p.clone(), rel.to_path_buf()));
            }
        }
    }
    out.sort();
    out
}

fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            match e.metadata() {
                Ok(m) if m.is_dir() => stack.push(e.path()),
                Ok(m) => total += m.len(),
                Err(_) => {}
            }
        }
    }
    total
}

// ── health check ───────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Ok,
    Repaired,
    Problem,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Finding {
    pub(crate) level: Level,
    pub(crate) text: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Health {
    pub(crate) findings: Vec<Finding>,
    /// Where the report was written.
    pub(crate) report: Option<PathBuf>,
}

impl Health {
    fn push(&mut self, level: Level, text: impl Into<String>) {
        self.findings.push(Finding {
            level,
            text: text.into(),
        });
    }

    pub(crate) fn count(&self, level: Level) -> usize {
        self.findings.iter().filter(|f| f.level == level).count()
    }

    fn text(&self) -> String {
        let mark = |l: Level| match l {
            Level::Ok => "OK      ",
            Level::Repaired => "REPAIRED",
            Level::Problem => "PROBLEM ",
        };
        let mut out = format!(
            "{} {}\n\n",
            oa_i18n::t("OctoAgent health check"),
            time::OffsetDateTime::now_local()
                .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
                .format(&time::macros::format_description!(
                    "[year]-[month]-[day] [hour]:[minute]"
                ))
                .unwrap_or_default()
        );
        for f in &self.findings {
            out.push_str(&format!("{} {}\n", mark(f.level), f.text));
        }
        out
    }
}

/// What the health check needs to know about the main program.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MainState {
    pub(crate) running: bool,
    pub(crate) busy: bool,
}

/// Run every check; repair what can be repaired; write the report.
pub(crate) fn health_check(paths: &Paths, settings: &Settings, main: MainState) -> Health {
    let mut h = Health::default();

    // Settings files.
    match oa_config::SettingsStore::split(&paths.config_dir).load() {
        Ok((_, warnings)) if warnings.is_empty() => h.push(Level::Ok, oa_i18n::t("settings files read")),
        Ok((_, warnings)) => {
            for w in warnings {
                h.push(Level::Repaired, oa_i18n::tf("settings: {}", &[&w]));
            }
        }
        Err(e) => h.push(
            Level::Problem,
            oa_i18n::tf("settings could not be read: {}", &[&e.to_string()]),
        ),
    }

    // Databases.
    for (db, rel) in databases(&paths.data_dir) {
        let verdict = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|c| {
                c.busy_timeout(Duration::from_secs(5))?;
                c.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))
            });
        match verdict {
            Ok(v) if v == "ok" => h.push(
                Level::Ok,
                oa_i18n::tf("database {} is intact", &[&rel.display().to_string()]),
            ),
            Ok(v) => h.push(
                Level::Problem,
                oa_i18n::tf(
                    "database {} is damaged ({}); restore the latest backup from the guard's menu",
                    &[&rel.display().to_string(), &v],
                ),
            ),
            Err(e) => h.push(
                Level::Problem,
                oa_i18n::tf(
                    "database {} could not be checked: {}",
                    &[&rel.display().to_string(), &e.to_string()],
                ),
            ),
        }
    }

    // Disk space.
    match crate::win::free_disk_mb(&paths.data_dir) {
        Some(mb) if mb < 1024 => h.push(
            Level::Problem,
            oa_i18n::tf(
                "only {} MB free on the data drive; free space or OctoAgent may fail to save",
                &[&mb.to_string()],
            ),
        ),
        Some(mb) => h.push(
            Level::Ok,
            oa_i18n::tf("{} MB free on the data drive", &[&mb.to_string()]),
        ),
        None => {}
    }

    // Logs.
    let before = dir_size(&paths.logs_dir);
    if before > 500 * 1024 * 1024 {
        trim_logs(&paths.logs_dir);
        let after = dir_size(&paths.logs_dir);
        h.push(
            Level::Repaired,
            oa_i18n::tf(
                "logs trimmed from {} MB to {} MB",
                &[
                    &(before / 1_048_576).to_string(),
                    &(after / 1_048_576).to_string(),
                ],
            ),
        );
    } else {
        h.push(
            Level::Ok,
            oa_i18n::tf("logs use {} MB", &[&(before / 1_048_576).to_string()]),
        );
    }

    // Office instances OctoAgent started in the background and left behind: only while it is
    // not running at all (even idle, it may keep a hidden instance for its next batch).
    if main.running {
        h.push(
            Level::Ok,
            oa_i18n::t("hidden Office instances not checked while OctoAgent runs"),
        );
    } else {
        let orphans = leftover_office();
        if orphans.is_empty() {
            h.push(Level::Ok, oa_i18n::t("no leftover hidden Office instances"));
        } else {
            for (pid, name) in &orphans {
                if let Some(p) = crate::win::Process::open(*pid) {
                    p.terminate();
                }
                tracing::warn!(pid, name, "leftover hidden Office instance ended");
            }
            h.push(
                Level::Repaired,
                oa_i18n::tf(
                    "{} leftover hidden Office instance(s) ended",
                    &[&orphans.len().to_string()],
                ),
            );
        }
    }

    // Extensions.
    let problems = extension_problems(paths);
    if problems.is_empty() {
        h.push(Level::Ok, oa_i18n::t("extensions readable"));
    }
    for p in problems {
        h.push(Level::Problem, p);
    }

    // Background services (extensions\services).
    let (services, problems) = crate::services::services_in(&paths.extensions_dir.join("services"));
    for p in problems {
        h.push(Level::Problem, oa_i18n::tf("not a usable service: {}", &[&p]));
    }
    for s in &services {
        match (crate::services::healthy(s), &s.health) {
            (Some(true), _) => h.push(
                Level::Ok,
                oa_i18n::tf("background service {} answers", &[&s.name]),
            ),
            (Some(false), Some(url)) => h.push(
                Level::Problem,
                oa_i18n::tf(
                    "background service {} does not answer at {}; see logs\\service-{}.log",
                    &[&s.name, url, &s.name],
                ),
            ),
            _ => {}
        }
    }

    // Crashes in the last week.
    let week_ago = SystemTime::now() - Duration::from_secs(7 * 24 * 3600);
    let crashes = std::fs::read_dir(&paths.crashes_dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    e.metadata()
                        .and_then(|m| m.modified())
                        .is_ok_and(|t| t >= week_ago)
                })
                .count()
        })
        .unwrap_or(0);
    if crashes > 0 {
        h.push(
            Level::Problem,
            oa_i18n::tf(
                "OctoAgent stopped unexpectedly {} time(s) in the last 7 days; records in {}",
                &[&crashes.to_string(), &paths.crashes_dir.display().to_string()],
            ),
        );
    } else {
        h.push(Level::Ok, oa_i18n::t("no crashes in the last 7 days"));
    }

    // The model service.
    if let Some(profile) = settings
        .llm
        .profiles
        .iter()
        .find(|p| p.id == settings.llm.default_profile)
        .or_else(|| settings.llm.profiles.first())
    {
        match reachable(&profile.base_url) {
            Some(true) => h.push(
                Level::Ok,
                oa_i18n::tf("model service {} reachable", &[&profile.base_url]),
            ),
            Some(false) => h.push(
                Level::Problem,
                oa_i18n::tf(
                    "model service {} is not reachable; check the network or Settings → Models",
                    &[&profile.base_url],
                ),
            ),
            None => {}
        }
    }

    // Backups.
    if settings.guard.backup_keep > 0 {
        match latest_backup(paths) {
            Some(dir) => h.push(
                Level::Ok,
                oa_i18n::tf("latest backup: {}", &[&dir.display().to_string()]),
            ),
            None => h.push(Level::Problem, oa_i18n::t("no backup yet; one is made today")),
        }
    }

    // Report (the newest ten are kept).
    let stamp = time::OffsetDateTime::now_local()
        .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
        .format(&time::macros::format_description!(
            "[year][month][day]-[hour][minute][second]"
        ))
        .unwrap_or_default();
    let report = paths.logs_dir.join(format!("health-{stamp}.txt"));
    if std::fs::write(&report, h.text()).is_ok() {
        h.report = Some(report);
    }
    keep_newest(&paths.logs_dir, "health-", ".txt", 10);
    h
}

/// Delete the oldest files `prefix*suffix` in `dir` beyond `keep`.
fn keep_newest(dir: &Path, prefix: &str, suffix: &str, keep: usize) {
    let mut files: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flat_map(|rd| rd.flatten())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(prefix) && n.ends_with(suffix)
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort();
    let excess = files.len().saturating_sub(keep);
    for (_, p) in files.into_iter().take(excess) {
        let _ = std::fs::remove_file(p);
    }
}

/// Logs over budget: program logs older than 3 days and operation logs older than 14 go.
fn trim_logs(dir: &Path) {
    let now = SystemTime::now();
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let age = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .unwrap_or_default();
        let limit = if name.starts_with("operations.") {
            Duration::from_secs(14 * 86_400)
        } else if name.starts_with("octoagent") {
            Duration::from_secs(3 * 86_400)
        } else {
            continue;
        };
        if age > limit {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Word / Excel / PowerPoint started for automation (`/automation`, `-Embedding`) that show no
/// window: left behind by a background task.
fn leftover_office() -> Vec<(u32, String)> {
    use std::os::windows::process::CommandExt;
    let script = "Get-CimInstance Win32_Process -Filter \"Name='WINWORD.EXE' OR Name='EXCEL.EXE' OR Name='POWERPNT.EXE'\" | Select-Object ProcessId,Name,CommandLine | ConvertTo-Json -Compress";
    let Ok(out) = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let value: serde_json::Value = serde_json::from_str(text.trim()).unwrap_or(serde_json::Value::Null);
    let rows = match value {
        serde_json::Value::Array(rows) => rows,
        serde_json::Value::Object(_) => vec![value],
        _ => Vec::new(),
    };
    rows.iter()
        .filter_map(|r| {
            let pid = u32::try_from(r.get("ProcessId")?.as_u64()?).ok()?;
            let name = r.get("Name")?.as_str()?.to_owned();
            let cmd = r
                .get("CommandLine")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_lowercase();
            let automation = cmd.contains("/automation") || cmd.contains("-embedding");
            (automation && !crate::win::has_visible_window(pid)).then_some((pid, name))
        })
        .collect()
}

/// Manifests under `extensions\` that cannot be read.
fn extension_problems(paths: &Paths) -> Vec<String> {
    let mut out = Vec::new();
    let mut check_json = |file: PathBuf| {
        if let Ok(text) = std::fs::read_to_string(&file)
            && let Err(e) = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}'))
        {
            out.push(oa_i18n::tf(
                "{} is not valid JSON: {}",
                &[&file.display().to_string(), &e.to_string()],
            ));
        }
    };
    for (root, names) in [
        (&paths.tools_dir, &["tool.json"][..]),
        (&paths.mcp_dir, &["server.json", ".mcp.json", "mcp.json"][..]),
        (&paths.plugins_dir, &["plugin.json"][..]),
    ] {
        let Ok(rd) = std::fs::read_dir(root) else { continue };
        for e in rd.flatten().filter(|e| e.path().is_dir()) {
            for n in names {
                check_json(e.path().join(n));
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(&paths.hooks_dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("toml"))
                && let Ok(text) = std::fs::read_to_string(&p)
                && let Err(e) = toml::from_str::<toml::Value>(text.trim_start_matches('\u{feff}'))
            {
                out.push(oa_i18n::tf(
                    "{} is not valid TOML: {}",
                    &[&p.display().to_string(), &e.to_string()],
                ));
            }
        }
    }
    out
}

/// Whether the model service of `url` answers (None when the address cannot be read).
fn reachable(url: &str) -> Option<bool> {
    oa_core::probe::reachable(url, Duration::from_secs(3))
}

// ── backups ────────────────────────────────────────────────────────────────────────────────────

fn backups_dir(paths: &Paths) -> PathBuf {
    paths.data_dir.join("backups")
}

/// The newest backup folder.
pub(crate) fn latest_backup(paths: &Paths) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(backups_dir(paths))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join("BACKUP-COMPLETE").is_file())
        .collect();
    dirs.sort();
    dirs.pop()
}

/// Copy every file of `from` to `to` (same relative paths), except `skip`ped ones.
fn copy_tree(from: &Path, to: &Path, skip: &dyn Fn(&Path) -> bool) -> std::io::Result<u64> {
    let mut copied = 0;
    let mut stack = vec![from.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if skip(&p) {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(rel) = p.strip_prefix(from) {
                let dest = to.join(rel);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                copied += std::fs::copy(&p, &dest)?;
            }
        }
    }
    Ok(copied)
}

fn is_db_file(p: &Path) -> bool {
    let n = p
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    n.ends_with(".db") || n.ends_with(".db-wal") || n.ends_with(".db-shm") || n.ends_with(".db-journal")
}

/// Back up the databases (online, consistent), the settings and the knowledge-base files into
/// `data\backups\<today>`; keep the newest `keep`. Returns the folder.
pub(crate) fn backup(paths: &Paths, keep: u32) -> Result<PathBuf, String> {
    let today = time::OffsetDateTime::now_local()
        .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
        .format(&time::macros::format_description!("[year]-[month]-[day]"))
        .map_err(|e| e.to_string())?;
    let dest = backups_dir(paths).join(&today);
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    }
    let data_dest = dest.join("data");
    for (db, rel) in databases(&paths.data_dir) {
        let target = data_dest.join(&rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let src = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("{}: {e}", rel.display()))?;
        src.busy_timeout(Duration::from_secs(10))
            .map_err(|e| e.to_string())?;
        src.backup(rusqlite::MAIN_DB, &target, None)
            .map_err(|e| format!("{}: {e}", rel.display()))?;
    }
    copy_tree(&paths.config_dir, &dest.join("config"), &|_| false).map_err(|e| format!("settings: {e}"))?;
    // Knowledge-base files (their index database is backed up above). A very large library is
    // left to the user's own backup.
    let kb_size = dir_size(&paths.kb_dir);
    if kb_size <= 1024 * 1024 * 1024 {
        copy_tree(
            &paths.kb_dir,
            &data_dest.join(
                paths
                    .kb_dir
                    .strip_prefix(&paths.data_dir)
                    .unwrap_or(Path::new("kb")),
            ),
            &is_db_file,
        )
        .map_err(|e| format!("knowledge base: {e}"))?;
    } else {
        tracing::warn!(
            mb = kb_size / 1_048_576,
            "knowledge-base files too large for the daily backup; databases only"
        );
    }
    std::fs::write(dest.join("BACKUP-COMPLETE"), &today).map_err(|e| e.to_string())?;
    // The oldest go.
    let mut all: Vec<PathBuf> = std::fs::read_dir(backups_dir(paths))
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    all.sort();
    let excess = all.len().saturating_sub(keep.max(1) as usize);
    for old in all.into_iter().take(excess) {
        let _ = std::fs::remove_dir_all(old);
    }
    Ok(dest)
}

/// Whether another process has `path` open (it exists and cannot be opened without sharing).
fn in_use(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    path.is_file()
        && std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(path)
            .is_err()
}

/// Put the backup in `from` back in place. OctoAgent must not be running.
pub(crate) fn restore(paths: &Paths, from: &Path) -> Result<(), String> {
    if !from.join("BACKUP-COMPLETE").is_file() {
        return Err(format!("{} is not a complete backup", from.display()));
    }
    let restored = databases(&from.join("data"));
    // A database still open somewhere (OctoAgent not gone yet, a tool) would be replaced only
    // half: nothing is touched unless every one can be had alone.
    if let Some(rel) = restored
        .iter()
        .map(|(_, rel)| rel)
        .find(|rel| in_use(&paths.data_dir.join(rel)))
    {
        return Err(format!(
            "{} is in use; close OctoAgent and try again",
            rel.display()
        ));
    }
    // Leftover journal files of the replaced databases would be replayed into the restored
    // ones. (Databases the backup does not have keep theirs: those are not replaced.)
    for (_, rel) in &restored {
        let db = paths.data_dir.join(rel);
        for ext in ["db-wal", "db-shm", "db-journal"] {
            let _ = std::fs::remove_file(db.with_extension(ext));
        }
    }
    copy_tree(&from.join("data"), &paths.data_dir, &|_| false).map_err(|e| format!("data: {e}"))?;
    copy_tree(&from.join("config"), &paths.config_dir, &|_| false).map_err(|e| format!("settings: {e}"))?;
    Ok(())
}

// ── scheduled tasks ────────────────────────────────────────────────────────────────────────────

/// One entry of `config\schedules.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scheduled {
    pub(crate) name: String,
    /// `HH:MM`, local time.
    pub(crate) time: String,
    /// `mon` … `sun`; empty is every day.
    #[serde(default)]
    pub(crate) days: Vec<String>,
    pub(crate) instruction: String,
    #[serde(default = "yes")]
    pub(crate) enabled: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleFile {
    #[serde(default, rename = "task")]
    tasks: Vec<Scheduled>,
}

pub(crate) const SCHEDULES_FILE: &str = "schedules.toml";

const SCHEDULES_TEMPLATE: &str = "\
# Scheduled tasks: at the given time the resident guard hands the instruction to OctoAgent
# (starting it in the background when it is not running), as if you had typed it.
# Edit this file with any text editor; changes are picked up within a minute.
#
# [[task]]
# name = \"weekly report\"         # unique name
# time = \"17:30\"                 # HH:MM, local time
# days = [\"fri\"]                 # mon tue wed thu fri sat sun; leave out for every day
# instruction = \"Write this week's report from the files in Desktop\\\\reports into a new Word document\"
# enabled = true
";

/// Write the commented template when the file does not exist.
pub(crate) fn ensure_schedules_file(config_dir: &Path) -> PathBuf {
    let path = config_dir.join(SCHEDULES_FILE);
    if !path.exists() {
        let _ = std::fs::write(&path, SCHEDULES_TEMPLATE);
    }
    path
}

/// The tasks of `config\schedules.toml`, or why the file cannot be used.
pub(crate) fn load_schedules(config_dir: &Path) -> Result<Vec<Scheduled>, String> {
    let Ok(text) = std::fs::read_to_string(config_dir.join(SCHEDULES_FILE)) else {
        return Ok(Vec::new());
    };
    let file: ScheduleFile =
        toml::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{SCHEDULES_FILE}: {e}"))?;
    for t in &file.tasks {
        parse_time(&t.time).ok_or_else(|| {
            oa_i18n::tf(
                "{}: task \"{}\": the time must be HH:MM",
                &[SCHEDULES_FILE, &t.name],
            )
        })?;
        if let Some(d) = t.days.iter().find(|d| weekday(d).is_none()) {
            return Err(oa_i18n::tf(
                "{}: task \"{}\": unknown day \"{}\"",
                &[SCHEDULES_FILE, &t.name, d],
            ));
        }
    }
    Ok(file.tasks)
}

fn parse_time(s: &str) -> Option<(u8, u8)> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m) = (h.parse::<u8>().ok()?, m.parse::<u8>().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}

fn weekday(s: &str) -> Option<time::Weekday> {
    use time::Weekday as W;
    Some(match s.trim().to_lowercase().get(..3)? {
        "mon" => W::Monday,
        "tue" => W::Tuesday,
        "wed" => W::Wednesday,
        "thu" => W::Thursday,
        "fri" => W::Friday,
        "sat" => W::Saturday,
        "sun" => W::Sunday,
        _ => return None,
    })
}

/// The tasks due at `now`: enabled, today is one of their days, their time has come within the
/// last 30 minutes (the computer may have been asleep), and they have not run today.
pub(crate) fn due<'a>(
    tasks: &'a [Scheduled],
    now: time::OffsetDateTime,
    runs: &BTreeMap<String, String>,
) -> Vec<&'a Scheduled> {
    let today = format!("{:04}-{:02}-{:02}", now.year(), u8::from(now.month()), now.day());
    let minute_now = i32::from(now.hour()) * 60 + i32::from(now.minute());
    tasks
        .iter()
        .filter(|t| t.enabled)
        .filter(|t| t.days.is_empty() || t.days.iter().any(|d| weekday(d) == Some(now.weekday())))
        .filter(|t| {
            parse_time(&t.time).is_some_and(|(h, m)| {
                let at = i32::from(h) * 60 + i32::from(m);
                (0..30).contains(&(minute_now - at))
            })
        })
        .filter(|t| runs.get(&t.name) != Some(&today))
        .collect()
}

// ── watching the editable folders ──────────────────────────────────────────────────────────────

/// Files whose content decides what an extension is (as in OctoAgent's trust check), and hook
/// rules files.
const MANIFESTS: &[&str] = &[
    "SKILL.md",
    "plugin.json",
    ".mcp.json",
    "mcp.json",
    "server.json",
    "tool.json",
    "prime-agent.toml",
];

fn is_manifest(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    MANIFESTS.iter().any(|m| name.eq_ignore_ascii_case(m))
        || std::path::Path::new(&*name)
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("toml"))
}

/// Newest modification time under `dir` (three levels deep), leaving out the top-level folders
/// named in `skip`. With `manifests_only`, below the top level only manifests count: an MCP
/// server or tool writing its own data in its folder made OctoAgent restart its agent (2026-10-17).
/// The top-level folders' own times still show an extension added or removed.
fn newest(dir: &Path, skip: &[&str], manifests_only: bool) -> Option<SystemTime> {
    let mut best: Option<SystemTime> = None;
    let mut stack = vec![(dir.to_path_buf(), 0)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            if depth == 0 && skip.iter().any(|s| e.file_name().eq_ignore_ascii_case(s)) {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            let counts = !manifests_only || depth == 0 || (!m.is_dir() && is_manifest(&e.file_name()));
            if counts && let Ok(t) = m.modified() {
                best = Some(best.map_or(t, |b| b.max(t)));
            }
            if m.is_dir() && depth < 3 {
                stack.push((e.path(), depth + 1));
            }
        }
    }
    best
}

/// Whether a change at `rel` (relative to the watched folder `what`) is one OctoAgent reloads
/// for: anything in `config\`; under `extensions\` a top-level entry or a manifest up to three
/// levels down, never the guard's own `services\` (the same rule as [`newest`]).
pub(crate) fn change_counts(what: &str, rel: &Path) -> bool {
    if what != "extensions" {
        return true;
    }
    let parts: Vec<_> = rel.components().collect();
    let Some(first) = parts.first() else { return true };
    if first.as_os_str().eq_ignore_ascii_case("services") {
        return false;
    }
    parts.len() == 1 || (parts.len() <= 4 && rel.file_name().is_some_and(is_manifest))
}

/// Changes under `extensions\` and in `config\` (D15), reported once they settled.
#[derive(Default)]
pub(crate) struct Watch {
    seen: BTreeMap<&'static str, Option<SystemTime>>,
    pending: BTreeMap<&'static str, Option<SystemTime>>,
}

impl Watch {
    /// What changed since the last call and has been still since (call every few seconds).
    pub(crate) fn changed(&mut self, paths: &Paths) -> Vec<&'static str> {
        let mut out = Vec::new();
        // Background services (`extensions\services`) are the guard's own and write their data
        // there all the time; OctoAgent has nothing to reload for them.
        for (what, dir, skip, manifests_only) in [
            ("extensions", &paths.extensions_dir, &["services"][..], true),
            ("config", &paths.config_dir, &[][..], false),
        ] {
            let stamp = newest(dir, skip, manifests_only);
            match self.seen.get(what) {
                None => {
                    self.seen.insert(what, stamp);
                }
                Some(seen) if *seen == stamp => {
                    self.pending.remove(what);
                }
                Some(_) => {
                    // Report when two polls agree (a copy in progress keeps changing).
                    if self.pending.get(what) == Some(&stamp) {
                        self.pending.remove(what);
                        self.seen.insert(what, stamp);
                        out.push(what);
                    } else {
                        self.pending.insert(what, stamp);
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> Paths {
        let dir = std::env::temp_dir().join(format!("oa-upkeep-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = Paths::under(&dir);
        p.ensure().expect("dirs");
        p
    }

    #[test]
    fn scheduled_tasks_run_once_on_their_days_within_half_an_hour() {
        let tasks = vec![
            Scheduled {
                name: "weekly".into(),
                time: "17:30".into(),
                days: vec!["fri".into()],
                instruction: "write the report".into(),
                enabled: true,
            },
            Scheduled {
                name: "daily".into(),
                time: "09:00".into(),
                days: vec![],
                instruction: "tidy".into(),
                enabled: true,
            },
            Scheduled {
                name: "off".into(),
                time: "17:30".into(),
                days: vec![],
                instruction: "x".into(),
                enabled: false,
            },
        ];
        // 2026-10-02 is a Friday.
        let at = |h, m| {
            time::macros::datetime!(2026-10-02 00:00 UTC)
                .replace_time(time::Time::from_hms(h, m, 0).expect("time"))
        };
        let mut runs = BTreeMap::new();
        let names = |v: Vec<&Scheduled>| v.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
        assert!(due(&tasks, at(17, 29), &runs).is_empty());
        assert_eq!(names(due(&tasks, at(17, 30), &runs)), ["weekly"]);
        assert_eq!(
            names(due(&tasks, at(17, 59), &runs)),
            ["weekly"],
            "the computer may have slept"
        );
        assert!(due(&tasks, at(18, 0), &runs).is_empty());
        runs.insert("weekly".to_owned(), "2026-10-02".to_owned());
        assert!(due(&tasks, at(17, 31), &runs).is_empty(), "once a day");
        assert_eq!(names(due(&tasks, at(9, 5), &runs)), ["daily"]);
        // Thursday: not the weekly one.
        let thursday = time::macros::datetime!(2026-10-01 17:30 UTC);
        assert!(due(&tasks, thursday, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn the_schedules_file_is_checked() {
        let p = tmp("sched");
        assert_eq!(load_schedules(&p.config_dir), Ok(Vec::new()), "no file, no tasks");
        ensure_schedules_file(&p.config_dir);
        assert_eq!(
            load_schedules(&p.config_dir),
            Ok(Vec::new()),
            "the template has only comments"
        );
        std::fs::write(
            p.config_dir.join(SCHEDULES_FILE),
            "[[task]]\nname = \"a\"\ntime = \"7:05\"\ninstruction = \"go\"\n",
        )
        .expect("write");
        let tasks = load_schedules(&p.config_dir).expect("valid");
        assert!(tasks[0].enabled && tasks[0].days.is_empty());
        std::fs::write(
            p.config_dir.join(SCHEDULES_FILE),
            "[[task]]\nname = \"a\"\ntime = \"25:00\"\ninstruction = \"go\"\n",
        )
        .expect("write");
        assert!(load_schedules(&p.config_dir).is_err());
        std::fs::write(
            p.config_dir.join(SCHEDULES_FILE),
            "[[task]]\nname = \"a\"\ntime = \"07:00\"\ndays = [\"someday\"]\ninstruction = \"go\"\n",
        )
        .expect("write");
        assert!(load_schedules(&p.config_dir).is_err());
        let _ = std::fs::remove_dir_all(p.data_dir.parent().unwrap_or(&p.data_dir));
    }

    #[test]
    fn a_backup_restores_databases_settings_and_knowledge_files() {
        let p = tmp("backup");
        let db = p.data_dir.join("memory.db");
        {
            let c = rusqlite::Connection::open(&db).expect("db");
            c.execute_batch(
                "PRAGMA journal_mode=WAL; CREATE TABLE t(v TEXT); INSERT INTO t VALUES ('kept');",
            )
            .expect("sql");
            // Left open, in WAL mode, as OctoAgent keeps it while running.
            std::fs::write(p.config_dir.join("settings.toml"), "schema_version = 1\n").expect("settings");
            std::fs::create_dir_all(&p.kb_dir).expect("kb");
            std::fs::write(p.kb_dir.join("notes.md"), "# notes").expect("kb file");
            let dest = backup(&p, 7).expect("backup");
            assert!(dest.join("BACKUP-COMPLETE").is_file());
            assert_eq!(latest_backup(&p), Some(dest.clone()));
            c.execute("UPDATE t SET v = 'changed'", []).expect("sql");
        }
        std::fs::write(p.config_dir.join("settings.toml"), "broken").expect("settings");
        std::fs::remove_file(p.kb_dir.join("notes.md")).expect("rm");
        let from = latest_backup(&p).expect("backup");
        restore(&p, &from).expect("restore");
        let c = rusqlite::Connection::open(&db).expect("db");
        let v: String = c.query_row("SELECT v FROM t", [], |r| r.get(0)).expect("row");
        assert_eq!(v, "kept");
        assert_eq!(
            std::fs::read_to_string(p.config_dir.join("settings.toml")).expect("s"),
            "schema_version = 1\n"
        );
        assert!(p.kb_dir.join("notes.md").is_file());
        drop(c);
        let _ = std::fs::remove_dir_all(p.data_dir.parent().unwrap_or(&p.data_dir));
    }

    #[test]
    fn a_restore_changes_nothing_while_a_database_is_open() {
        let p = tmp("restore-busy");
        let db = p.data_dir.join("octoagent.db");
        let c = rusqlite::Connection::open(&db).expect("db");
        c.execute_batch("CREATE TABLE t(v TEXT); INSERT INTO t VALUES ('backed up');")
            .expect("sql");
        let from = backup(&p, 7).expect("backup");
        c.execute("UPDATE t SET v = 'newer'", []).expect("sql");
        // Still open (OctoAgent did not quit): refused, and the newer data is untouched.
        let err = restore(&p, &from).expect_err("in use");
        assert!(err.contains("octoagent.db"), "{err}");
        let v: String = c.query_row("SELECT v FROM t", [], |r| r.get(0)).expect("row");
        assert_eq!(v, "newer");
        drop(c);
        restore(&p, &from).expect("closed now");
        let c = rusqlite::Connection::open(&db).expect("db");
        let v: String = c.query_row("SELECT v FROM t", [], |r| r.get(0)).expect("row");
        assert_eq!(v, "backed up");
        drop(c);
        let _ = std::fs::remove_dir_all(p.data_dir.parent().unwrap_or(&p.data_dir));
    }

    #[test]
    fn watched_folders_report_a_change_once_it_settled() {
        let p = tmp("watch");
        let mut w = Watch::default();
        assert!(w.changed(&p).is_empty(), "the first look only remembers");
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(p.tools_dir.join("tool.json"), "{}").expect("write");
        assert!(w.changed(&p).is_empty(), "not yet settled");
        assert_eq!(w.changed(&p), ["extensions"]);
        assert!(w.changed(&p).is_empty());
        // A background service writing its data is not a change to reload.
        let data = p.extensions_dir.join("services").join("kb").join("data");
        std::fs::create_dir_all(&data).expect("mkdir");
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(data.join("db"), "x").expect("write");
        assert!(w.changed(&p).is_empty());
        assert!(w.changed(&p).is_empty());
        // Nor is an MCP server writing its data in its own folder, once it is installed.
        let server = p.extensions_dir.join("mcp").join("notes");
        std::fs::create_dir_all(server.join("cache")).expect("mkdir");
        std::fs::write(server.join("server.json"), "{}").expect("write");
        let _ = w.changed(&p);
        let _ = w.changed(&p);
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(server.join("cache").join("state.db"), "x").expect("write");
        std::fs::write(server.join("log.txt"), "x").expect("write");
        assert!(w.changed(&p).is_empty());
        assert!(w.changed(&p).is_empty());
        // Its manifest changing is.
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(server.join("server.json"), "{\"command\":\"x\"}").expect("write");
        let _ = w.changed(&p);
        assert_eq!(w.changed(&p), ["extensions"]);
        let _ = std::fs::remove_dir_all(p.data_dir.parent().unwrap_or(&p.data_dir));
    }

    #[test]
    fn model_addresses_are_read() {
        assert_eq!(reachable("not a url"), None);
        // Nothing listens on port 1 of this computer.
        assert_eq!(reachable("http://127.0.0.1:1/v1"), Some(false));
    }
}
