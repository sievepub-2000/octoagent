//! Atomic settings load / save with corrupt-file quarantine.
//!
//! The settings live in up to three hand-editable files of the config folder: `providers.toml`
//! (the `llm` group: model providers and profiles — never API keys, which stay in the Windows
//! credential store), `plugins.toml` (the groups of the modules that can be switched on and off)
//! and `settings.toml` (everything else). A group found in its own file wins over a copy left in
//! `settings.toml` by an older version; the next save moves it.
//!
//! Loading never fails on bad content: an unreadable or unparsable file is renamed to
//! `<name>.corrupt-<unix seconds>.toml` and its groups fall back to the defaults, with a
//! warning, so the app always starts (§6.11). One damaged file never costs the others.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use oa_core::settings::Settings;
use serde::Deserialize as _;

use crate::error::ConfigError;

/// Groups kept in `providers.toml`.
pub const PROVIDER_GROUPS: &[&str] = &["llm"];
/// Groups kept in `plugins.toml`: the modules that are plugged in and out.
pub const PLUGIN_GROUPS: &[&str] = &[
    "memory",
    "kb",
    "browser",
    "desktop",
    "m365",
    "image",
    "diagram",
    "research",
    "hooks",
    "mcp",
    "extensions",
];

/// A companion file and the top-level groups it owns.
#[derive(Clone, Debug)]
struct Part {
    path: PathBuf,
    groups: &'static [&'static str],
}

/// Reads and writes the settings files.
#[derive(Clone, Debug)]
pub struct SettingsStore {
    path: PathBuf,
    parts: Vec<Part>,
}

impl SettingsStore {
    /// One file holding every group (tests, tools that read a single file).
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            parts: Vec::new(),
        }
    }

    /// `settings.toml`, `providers.toml` and `plugins.toml` in `config_dir`.
    pub fn split(config_dir: &Path) -> Self {
        Self {
            path: config_dir.join("settings.toml"),
            parts: vec![
                Part {
                    path: config_dir.join("providers.toml"),
                    groups: PROVIDER_GROUPS,
                },
                Part {
                    path: config_dir.join("plugins.toml"),
                    groups: PLUGIN_GROUPS,
                },
            ],
        }
    }

    /// Every file this store reads and writes (the main one first).
    pub fn files(&self) -> Vec<&Path> {
        std::iter::once(self.path.as_path())
            .chain(self.parts.iter().map(|p| p.path.as_path()))
            .collect()
    }

    /// Load settings.
    ///
    /// - Files missing → defaults, no warnings.
    /// - A file unparsable → quarantined, its groups take the defaults, plus a warning; a file
    ///   that is only locked (antivirus) is left where it is.
    /// - A value of the wrong type → the file holding it is quarantined the same way.
    /// - Otherwise → parse, run [`Settings::validate`]; its corrections are returned as warnings.
    pub fn load(&self) -> Result<(Settings, Vec<String>), ConfigError> {
        let mut warnings = Vec::new();
        let merged = self.merged(&mut warnings);
        let mut settings = match Settings::deserialize(toml::Value::Table(merged)) {
            Ok(s) => s,
            Err(e) => {
                // Find the file the bad value came from and set that one aside, keeping what the
                // others say.
                for path in self.files() {
                    let table = read_table(path, &mut Vec::new());
                    if Settings::deserialize(toml::Value::Table(table)).is_err() {
                        warnings.push(match quarantine(path) {
                            Some(b) => format!(
                                "{} has invalid values ({e}); backed up to {}",
                                path.display(),
                                b.display()
                            ),
                            None => format!(
                                "{} has invalid values ({e}); could not back it up",
                                path.display()
                            ),
                        });
                    }
                }
                let rest = self.merged(&mut Vec::new());
                Settings::deserialize(toml::Value::Table(rest)).unwrap_or_default()
            }
        };
        for w in &warnings {
            tracing::error!("{w}");
        }
        let corrected = settings.validate();
        for w in &corrected {
            tracing::warn!("settings corrected: {w}");
        }
        warnings.extend(corrected);
        Ok((settings, warnings))
    }

    /// Every file read into one table; a group in its own file wins over a copy an older version
    /// left in `settings.toml`.
    fn merged(&self, warnings: &mut Vec<String>) -> toml::Table {
        let mut merged = read_table(&self.path, warnings);
        for part in &self.parts {
            for (key, value) in read_table(&part.path, warnings) {
                if part.groups.contains(&key.as_str()) {
                    merged.insert(key, value);
                } else {
                    warnings.push(format!(
                        "{}: [{key}] does not belong in this file and was ignored",
                        part.path.display()
                    ));
                }
            }
        }
        merged
    }

    /// Save settings atomically: each file is written to `<name>.tmp`, flushed, then renamed
    /// over the target.
    pub fn save(&self, s: &Settings) -> Result<(), ConfigError> {
        let mut main = toml::Table::try_from(s).map_err(|e| ConfigError::Serialize(e.to_string()))?;
        for (_, value) in main.iter_mut() {
            tidy_floats(value);
        }
        for part in &self.parts {
            let mut own = toml::Table::new();
            for group in part.groups {
                if let Some(value) = main.remove(*group) {
                    own.insert((*group).to_owned(), value);
                }
            }
            write_atomic(&part.path, &own)?;
        }
        write_atomic(&self.path, &main)
    }

    /// The main file (`settings.toml`).
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Settings hold `f32` values; written as TOML (`f64`) they would read `0.30000001192092896` in a
/// file meant for people. Six significant digits are more than any setting needs.
fn tidy_floats(value: &mut toml::Value) {
    match value {
        toml::Value::Float(f) if f.is_finite() && *f != 0.0 => {
            let digits = 6 - (f.abs().log10().floor() as i32) - 1;
            let scale = 10f64.powi(digits.clamp(-300, 300));
            *f = (*f * scale).round() / scale;
        }
        toml::Value::Array(items) => items.iter_mut().for_each(tidy_floats),
        toml::Value::Table(table) => table.iter_mut().for_each(|(_, v)| tidy_floats(v)),
        _ => {}
    }
}

/// The top-level table of `path`; empty when it is missing, unreadable or damaged (a damaged file
/// is quarantined, and every case but "missing" leaves a warning).
fn read_table(path: &Path, warnings: &mut Vec<String>) -> toml::Table {
    let raw = match read_with_retries(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return toml::Table::new(),
        // Not UTF-8: the content itself is damaged, as with a parse error.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            warnings.push(match quarantine(path) {
                Some(b) => format!("{} corrupt ({e}); backed up to {}", path.display(), b.display()),
                None => format!("{} corrupt ({e}); could not back it up", path.display()),
            });
            return toml::Table::new();
        }
        Err(e) => {
            // Unreadable is not corrupt: an antivirus scan or another program holding the file
            // passes. The file is left where it is — quarantining it would make the next save
            // replace the user's settings with the defaults for a moment's lock.
            warnings.push(format!(
                "{} unreadable ({e}); using defaults for now, the file is kept",
                path.display()
            ));
            return toml::Table::new();
        }
    };
    // Notepad saves UTF-8 with a byte-order mark.
    match raw.trim_start_matches('\u{feff}').parse::<toml::Table>() {
        Ok(t) => t,
        Err(e) => {
            warnings.push(match quarantine(path) {
                Some(b) => format!("{} corrupt ({e}); backed up to {}", path.display(), b.display()),
                None => format!("{} corrupt ({e}); could not back it up", path.display()),
            });
            toml::Table::new()
        }
    }
}

/// Serialize `table` → write `<name>.tmp` → flush → rename over `path`.
fn write_atomic(path: &Path, table: &toml::Table) -> Result<(), ConfigError> {
    let text = toml::to_string_pretty(table).map_err(|e| ConfigError::Serialize(e.to_string()))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| ConfigError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    let tmp = tmp_path(path);
    // Flushed to disk before the rename: otherwise a power cut can leave the renamed file empty.
    let written = std::fs::File::create(&tmp).and_then(|mut f| {
        std::io::Write::write_all(&mut f, text.as_bytes())?;
        f.sync_all()
    });
    written.map_err(|e| ConfigError::Io {
        path: tmp.clone(),
        source: e,
    })?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        // Leave no half-written temp file behind.
        let _ = std::fs::remove_file(&tmp);
        return Err(ConfigError::Io {
            path: path.to_path_buf(),
            source: e,
        });
    }
    Ok(())
}

/// Rename `path` to `<stem>.corrupt-<unix seconds>.toml`, appending `.N` on collision. Returns
/// the backup path on success.
fn quarantine(path: &Path) -> Option<PathBuf> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let file_name = path.file_name()?.to_string_lossy().to_string();
    let stem = file_name.strip_suffix(".toml").unwrap_or(&file_name).to_owned();
    for suffix in suffixes(seconds) {
        let candidate = path.with_file_name(format!("{stem}.corrupt-{suffix}.toml"));
        if !candidate.exists() {
            match std::fs::rename(path, &candidate) {
                Ok(()) => return Some(candidate),
                Err(e) => {
                    tracing::error!(
                        "could not move {} to {}: {}",
                        path.display(),
                        candidate.display(),
                        e
                    );
                    return None;
                }
            }
        }
    }
    None
}

/// Reads `path`, retrying briefly when another program holds it (sharing violations pass).
fn read_with_retries(path: &Path) -> std::io::Result<String> {
    let mut last = None;
    for attempt in 0..3 {
        match std::fs::read_to_string(path) {
            Ok(text) => return Ok(text),
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    || e.kind() == std::io::ErrorKind::InvalidData =>
            {
                return Err(e);
            }
            Err(e) => {
                last = Some(e);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("unreadable")))
}

/// Temp file used for the atomic write: `<name>.tmp` next to the target.
fn tmp_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    target.with_file_name(format!("{name}.tmp"))
}

/// Candidate backup suffixes: the unix timestamp, then `.1`, `.2`, ... on collision.
fn suffixes(seconds: u64) -> impl Iterator<Item = String> {
    std::iter::once(seconds.to_string()).chain((1u64..).map(move |i| format!("{seconds}.{i}")))
}

/// JSON Schema of the settings model, for the settings page and external tooling.
pub fn settings_json_schema() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(Settings))
        .unwrap_or_else(|e| serde_json::Value::String(format!("<schema serialization failed: {e}>")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_in(dir: &Path) -> SettingsStore {
        SettingsStore::new(dir.join("settings.toml"))
    }

    #[test]
    fn load_missing_file_returns_defaults_without_warnings() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let store = store_in(tmp.path());
        let (settings, warnings) = store.load().expect("load should succeed");
        assert_eq!(settings, Settings::default());
        assert!(warnings.is_empty());
    }

    #[test]
    fn save_then_load_round_trips() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let store = store_in(tmp.path());
        let mut settings = Settings::default();
        settings.general.autostart = false;
        settings.agent.max_steps = 42;
        store.save(&settings).expect("save should succeed");
        let (loaded, warnings) = store.load().expect("load should succeed");
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(loaded, settings);
    }

    #[test]
    fn corrupt_file_is_backed_up_and_defaults_returned() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let store = store_in(tmp.path());
        std::fs::write(store.path(), "this is = not valid toml [[[").expect("write junk");
        let (settings, warnings) = store.load().expect("load must not fail on corrupt input");
        assert_eq!(settings, Settings::default());
        assert_eq!(warnings.len(), 1, "expected one warning, got {warnings:?}");
        // Original file is gone; exactly one corrupt-* backup exists.
        assert!(!store.path().exists());
        let backups: Vec<_> = std::fs::read_dir(tmp.path())
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1, "expected exactly one backup");
    }

    #[test]
    fn save_leaves_no_tmp_file() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let store = store_in(tmp.path());
        store.save(&Settings::default()).expect("save should succeed");
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "tmp files left behind: {leftovers:?}");
    }

    #[test]
    fn out_of_range_values_are_clamped_with_warnings() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let store = store_in(tmp.path());
        std::fs::write(store.path(), "[ui]\nmax_panels = 99\n").expect("write");
        let (settings, warnings) = store.load().expect("load should succeed");
        assert_eq!(settings.ui.max_panels, 5);
        assert_eq!(warnings.len(), 1, "expected one clamp warning, got {warnings:?}");
    }

    #[test]
    fn schema_contains_properties() {
        let schema = settings_json_schema();
        assert!(
            schema.get("properties").is_some_and(serde_json::Value::is_object),
            "schema lacks properties: {schema}"
        );
        assert!(schema["properties"].get("general").is_some());
    }

    #[test]
    fn floats_are_written_as_people_would_write_them() {
        let mut v: toml::Value = toml::Value::Float(f64::from(0.3f32));
        tidy_floats(&mut v);
        assert_eq!(v.to_string(), "0.3");
        let mut v = toml::Value::Float(f64::from(1234.5f32));
        tidy_floats(&mut v);
        assert_eq!(v.to_string(), "1234.5");
        let mut v = toml::Value::Float(f64::from(0.85f32));
        tidy_floats(&mut v);
        assert_eq!(v.to_string(), "0.85");
    }

    #[test]
    fn split_files_round_trip_and_own_their_groups() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let store = SettingsStore::split(tmp.path());
        let mut settings = Settings::default();
        settings.agent.max_steps = 33;
        settings.llm.default_profile = "mine".into();
        settings.browser.enabled = true;
        store.save(&settings).expect("save");
        let read = |name: &str| std::fs::read_to_string(tmp.path().join(name)).expect(name);
        let (main, providers, plugins) = (
            read("settings.toml"),
            read("providers.toml"),
            read("plugins.toml"),
        );
        assert!(
            !main.contains("[llm") && providers.contains("[llm"),
            "llm lives in providers.toml"
        );
        assert!(
            !main.contains("[browser") && plugins.contains("[browser"),
            "browser lives in plugins.toml"
        );
        let (loaded, warnings) = store.load().expect("load");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(loaded, settings);
    }

    #[test]
    fn an_old_single_file_is_read_and_its_groups_move_on_the_next_save() {
        let tmp = tempfile::tempdir().expect("temp dir");
        std::fs::write(
            tmp.path().join("settings.toml"),
            "[agent]\nmax_steps = 21\n[llm]\ndefault_profile = \"old\"\n",
        )
        .expect("write");
        let store = SettingsStore::split(tmp.path());
        let (loaded, _) = store.load().expect("load");
        assert_eq!(
            (loaded.agent.max_steps, loaded.llm.default_profile.as_str()),
            (21, "old")
        );
        store.save(&loaded).expect("save");
        let main = std::fs::read_to_string(tmp.path().join("settings.toml")).expect("main");
        assert!(!main.contains("[llm"), "moved to providers.toml: {main}");
    }

    #[test]
    fn a_damaged_companion_costs_only_its_own_groups() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let store = SettingsStore::split(tmp.path());
        let mut settings = Settings::default();
        settings.agent.max_steps = 44;
        store.save(&settings).expect("save");
        std::fs::write(tmp.path().join("providers.toml"), "[[[ not toml").expect("junk");
        let (loaded, warnings) = store.load().expect("load");
        assert_eq!(loaded.agent.max_steps, 44, "settings.toml still counts");
        assert_eq!(loaded.llm, Settings::default().llm);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        // A value of the wrong type is set aside the same way.
        std::fs::write(tmp.path().join("plugins.toml"), "[browser]\nenabled = \"yes\"\n").expect("bad type");
        let (loaded, warnings) = store.load().expect("load");
        assert_eq!(loaded.agent.max_steps, 44);
        assert!(
            warnings.iter().any(|w| w.contains("plugins.toml")),
            "{warnings:?}"
        );
    }

    #[test]
    fn a_file_saved_by_notepad_with_a_byte_order_mark_is_read() {
        let tmp = tempfile::tempdir().expect("temp dir");
        std::fs::write(
            tmp.path().join("settings.toml"),
            "\u{feff}[agent]\nmax_steps = 12\n",
        )
        .expect("write");
        let (loaded, warnings) = SettingsStore::split(tmp.path()).load().expect("load");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(loaded.agent.max_steps, 12);
    }

    #[test]
    fn store_path_is_the_file_given_at_construction() {
        let store = SettingsStore::new(PathBuf::from("/tmp/octo/settings.toml"));
        assert_eq!(store.path(), Path::new("/tmp/octo/settings.toml"));
    }
}
