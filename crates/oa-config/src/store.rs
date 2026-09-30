//! Atomic `settings.toml` load / save with corrupt-file quarantine.
//!
//! Loading never fails on bad content: an unreadable or unparsable file is
//! renamed to `settings.corrupt-<unix seconds>.toml` and defaults are handed
//! back together with a warning, so the app always starts (§6.11).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use oa_core::settings::Settings;

use crate::error::ConfigError;

/// Reads and writes one `settings.toml` file.
#[derive(Clone, Debug)]
pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    /// Point a store at `path` (typically `Paths::settings_file()`).
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Load settings.
    ///
    /// - File missing → defaults, no warnings.
    /// - File unparsable / unreadable → rename it to `settings.corrupt-<unix seconds>.toml`
    ///   (falling back to any free suffix on collision), return defaults plus a warning.
    /// - Otherwise → parse, run [`Settings::validate`]; its corrections are returned as warnings.
    pub fn load(&self) -> Result<(Settings, Vec<String>), ConfigError> {
        let raw = match read_with_retries(&self.path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok((Settings::default(), Vec::new()));
            }
            // Not UTF-8: the content itself is damaged, as with a parse error.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                let warning = match self.quarantine() {
                    Some(b) => format!("settings file corrupt ({e}); backed up to {}", b.display()),
                    None => format!("settings file corrupt ({e}); could not back it up"),
                };
                tracing::error!("{warning}");
                return Ok((Settings::default(), vec![warning]));
            }
            Err(e) => {
                // Unreadable is not corrupt: an antivirus scan or another program holding the file
                // passes. The file is left where it is — quarantining it would make the next save
                // replace the user's settings with the defaults for a moment's lock.
                let warning = format!("settings file unreadable ({e}); using defaults for now, the file is kept");
                tracing::error!("{warning}");
                return Ok((Settings::default(), vec![warning]));
            }
        };
        let mut settings: Settings = match toml::from_str(&raw) {
            Ok(s) => s,
            Err(e) => {
                let backup = self.quarantine();
                let warning = match backup {
                    Some(b) => format!("settings file corrupt ({e}); backed up to {}", b.display()),
                    None => format!("settings file corrupt ({e}); could not back it up"),
                };
                tracing::error!("{warning}");
                return Ok((Settings::default(), vec![warning]));
            }
        };
        let warnings = settings.validate();
        for w in &warnings {
            tracing::warn!("settings corrected: {w}");
        }
        Ok((settings, warnings))
    }

    /// Save settings atomically: serialize → write `settings.toml.tmp` → rename over the target.
    pub fn save(&self, s: &Settings) -> Result<(), ConfigError> {
        let text = toml::to_string_pretty(s).map_err(|e| ConfigError::Serialize(e.to_string()))?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| ConfigError::Io {
                path: parent.to_path_buf(),
                source: e,
            })?;
        }
        let tmp = tmp_path(&self.path);
        // Flushed to disk before the rename: otherwise a power cut can leave the renamed file empty.
        let written = std::fs::File::create(&tmp).and_then(|mut f| {
            std::io::Write::write_all(&mut f, text.as_bytes())?;
            f.sync_all()
        });
        written.map_err(|e| ConfigError::Io {
            path: tmp.clone(),
            source: e,
        })?;
        if let Err(e) = std::fs::rename(&tmp, &self.path) {
            // Leave no half-written temp file behind.
            let _ = std::fs::remove_file(&tmp);
            return Err(ConfigError::Io {
                path: self.path.clone(),
                source: e,
            });
        }
        Ok(())
    }

    /// The file this store reads and writes.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Rename the current file to `settings.corrupt-<unix seconds>.toml`,
    /// appending `.N` on collision. Returns the backup path on success.
    fn quarantine(&self) -> Option<PathBuf> {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let file_name = self.path.file_name()?.to_string_lossy().to_string();
        let stem = file_name.strip_suffix(".toml").unwrap_or(&file_name).to_owned();
        for suffix in suffixes(seconds) {
            let candidate = self.path.with_file_name(format!("{stem}.corrupt-{suffix}.toml"));
            if !candidate.exists() {
                match std::fs::rename(&self.path, &candidate) {
                    Ok(()) => return Some(candidate),
                    Err(e) => {
                        tracing::error!(
                            "could not move {} to {}: {}",
                            self.path.display(),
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
}

/// Reads `path`, retrying briefly when another program holds it (sharing violations pass).
fn read_with_retries(path: &Path) -> std::io::Result<String> {
    let mut last = None;
    for attempt in 0..3 {
        match std::fs::read_to_string(path) {
            Ok(text) => return Ok(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.kind() == std::io::ErrorKind::InvalidData => {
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
    fn store_path_is_the_file_given_at_construction() {
        let store = SettingsStore::new(PathBuf::from("/tmp/octo/settings.toml"));
        assert_eq!(store.path(), Path::new("/tmp/octo/settings.toml"));
    }
}
