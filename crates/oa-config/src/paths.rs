//! Canonical on-disk layout for every OctoAgent directory.
//!
//! The layout is derived once per process from the OS well-known folders
//! (via `directories::BaseDirs`) or from an explicit root (`OA_DATA_DIR`,
//! portable mode, tests). No directory is created by `resolve`/`under`;
//! call [`Paths::ensure`] for that.

use std::path::{Path, PathBuf};

use directories::BaseDirs;

use crate::error::ConfigError;

/// App folder name appended to each OS well-known directory.
const APP_NAME: &str = "OctoAgent";

/// Env var that overrides the whole root: every directory then lives under it.
pub const DATA_DIR_ENV: &str = "OA_DATA_DIR";

/// All OctoAgent directories. Env `OA_DATA_DIR` overrides the root (tests, portable mode).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    /// `settings.toml` and other configuration files.
    pub config_dir: PathBuf,
    /// Database, snapshots and other durable user data.
    pub data_dir: PathBuf,
    /// Disposable caches (safe to delete).
    pub cache_dir: PathBuf,
    /// Log files.
    pub logs_dir: PathBuf,
    /// Crash reports / minidumps.
    pub crashes_dir: PathBuf,
    /// User-provided themes.
    pub themes_dir: PathBuf,
    /// User-provided language packs.
    pub languages_dir: PathBuf,
    /// Document snapshots taken before agent edits.
    pub snapshots_dir: PathBuf,
    /// User-installed skills.
    pub skills_dir: PathBuf,
}

impl Paths {
    /// Resolve the standard layout for the current OS.
    ///
    /// If `OA_DATA_DIR` is set, behaves like [`Paths::under`] with that value.
    /// Otherwise: on Windows `config = %APPDATA%\OctoAgent` and
    /// `data/cache/logs/... = %LOCALAPPDATA%\OctoAgent\{...}`; on macOS
    /// `config = ~/Library/Application Support/OctoAgent` and the rest live
    /// under the local data dir.
    pub fn resolve() -> Result<Paths, ConfigError> {
        if let Some(root) = std::env::var_os(DATA_DIR_ENV) {
            if !root.is_empty() {
                return Ok(Paths::under(Path::new(&root)));
            }
        }
        let base = BaseDirs::new().ok_or(ConfigError::NoHome)?;
        let config_root = base.config_dir().join(APP_NAME);
        // On Windows data_local_dir() == %LOCALAPPDATA%; on macOS it is
        // ~/Library/Application Support (config and data share a root there).
        let local_root = base.data_local_dir().join(APP_NAME);
        let cache_root = base.cache_dir().join(APP_NAME);
        Ok(Paths {
            config_dir: config_root,
            data_dir: local_root.join("data"),
            cache_dir: cache_root,
            logs_dir: local_root.join("logs"),
            crashes_dir: local_root.join("crashes"),
            themes_dir: local_root.join("themes"),
            languages_dir: local_root.join("languages"),
            snapshots_dir: local_root.join("snapshots"),
            skills_dir: local_root.join("skills"),
        })
    }

    /// Put every directory under `root` (used by `OA_DATA_DIR` and tests).
    pub fn under(root: &Path) -> Paths {
        Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
            logs_dir: root.join("logs"),
            crashes_dir: root.join("crashes"),
            themes_dir: root.join("themes"),
            languages_dir: root.join("languages"),
            snapshots_dir: root.join("snapshots"),
            skills_dir: root.join("skills"),
        }
    }

    /// Create every directory (idempotent).
    pub fn ensure(&self) -> Result<(), ConfigError> {
        for dir in self.all() {
            std::fs::create_dir_all(dir).map_err(|e| ConfigError::Io {
                path: dir.clone(),
                source: e,
            })?;
        }
        Ok(())
    }

    /// `config_dir/settings.toml`.
    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.toml")
    }

    /// `data_dir/octoagent.db`.
    pub fn database_file(&self) -> PathBuf {
        self.data_dir.join("octoagent.db")
    }

    /// Every directory in creation order.
    fn all(&self) -> [&PathBuf; 9] {
        [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.logs_dir,
            &self.crashes_dir,
            &self.themes_dir,
            &self.languages_dir,
            &self.snapshots_dir,
            &self.skills_dir,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn under_places_every_dir_below_root() {
        let root = Path::new("/tmp/octo-root");
        let p = Paths::under(root);
        assert_eq!(p.config_dir, root.join("config"));
        assert_eq!(p.data_dir, root.join("data"));
        assert_eq!(p.cache_dir, root.join("cache"));
        assert_eq!(p.logs_dir, root.join("logs"));
        assert_eq!(p.crashes_dir, root.join("crashes"));
        assert_eq!(p.themes_dir, root.join("themes"));
        assert_eq!(p.languages_dir, root.join("languages"));
        assert_eq!(p.snapshots_dir, root.join("snapshots"));
        assert_eq!(p.skills_dir, root.join("skills"));
    }

    #[test]
    fn ensure_creates_all_directories() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let p = Paths::under(&tmp.path().join("root"));
        p.ensure().expect("ensure should succeed");
        for dir in p.all() {
            assert!(dir.is_dir(), "missing {}", dir.display());
        }
        // Idempotent: a second call must not fail.
        p.ensure().expect("ensure should be idempotent");
    }

    #[test]
    fn settings_and_database_files_use_expected_names() {
        let p = Paths::under(Path::new("/tmp/octo-root"));
        assert_eq!(
            p.settings_file(),
            Path::new("/tmp/octo-root/config/settings.toml")
        );
        assert_eq!(p.database_file(), Path::new("/tmp/octo-root/data/octoagent.db"));
    }

    #[test]
    fn resolve_falls_back_to_os_dirs_when_env_unset() {
        // Just check it does not panic and returns a plausible layout; the
        // exact folders depend on the machine running the test.
        if std::env::var_os(DATA_DIR_ENV).is_some() {
            return; // environment not clean for this assertion
        }
        let p = Paths::resolve().expect("resolve should work on dev machines");
        assert!(p.settings_file().ends_with("settings.toml"));
        assert!(p.database_file().ends_with("octoagent.db"));
    }
}
