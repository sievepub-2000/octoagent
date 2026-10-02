//! Where OctoAgent keeps its files (§6.11, layout decision 2026-10-01).
//!
//! **Install layout** (the default once installed): everything lives in sub-folders of the
//! install folder, next to `octoagent.exe`, so the user can see and edit it there:
//!
//! ```text
//! <install>\config\      settings.toml, providers.toml, plugins.toml
//! <install>\prompts\     system prompt and the other prompts (files win over the built-in copy)
//! <install>\data\        octoagent.db, memory.db, kb\, templates\, snapshots\
//! <install>\extensions\  plugins\  mcp\  skills\  hooks\  tools\
//! <install>\themes\  languages\  logs\  crashes\  cache\
//! ```
//!
//! It is chosen when `config\` exists next to the program (the installer creates it) or a file
//! `octoagent.portable` does (a copy on a USB stick). `OA_DATA_DIR` / `--data-dir` give the same
//! layout under another root. A program run from a build folder without either keeps the
//! per-user folders (`%APPDATA%` / `%LOCALAPPDATA%`), which is also where versions before 0.1.8
//! kept everything: [`Paths::migrate_from`] copies that data into the install layout once.

use std::path::{Path, PathBuf};

use directories::BaseDirs;

use crate::error::ConfigError;

const APP_NAME: &str = "OctoAgent";

/// Environment variable that relocates the whole layout (portable mode / tests).
pub const DATA_DIR_ENV: &str = "OA_DATA_DIR";

/// A file next to the program that asks for the install layout even without `config\`.
pub const PORTABLE_MARKER: &str = "octoagent.portable";

/// Written into `config\` once the data of an older version was copied in.
const MIGRATED_MARKER: &str = "migrated-from.txt";

/// Resolved directory layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    /// The folder everything below lives in (install / portable layout); `None` for the
    /// per-user folders.
    pub root: Option<PathBuf>,
    /// `settings.toml`, `providers.toml`, `plugins.toml`.
    pub config_dir: PathBuf,
    /// Prompts the user may edit (`system.md`, …).
    pub prompts_dir: PathBuf,
    /// Databases and stored material.
    pub data_dir: PathBuf,
    /// The knowledge base (an Obsidian vault).
    pub kb_dir: PathBuf,
    /// The template library.
    pub templates_dir: PathBuf,
    /// Excel undo snapshots.
    pub snapshots_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub crashes_dir: PathBuf,
    pub themes_dir: PathBuf,
    pub languages_dir: PathBuf,
    /// Everything third-party: the five folders below.
    pub extensions_dir: PathBuf,
    /// Plugins (`plugin.json` + skills / commands / hooks / `.mcp.json`).
    pub plugins_dir: PathBuf,
    /// MCP servers, one folder each with a `server.json`.
    pub mcp_dir: PathBuf,
    /// Skills, one folder each with a `SKILL.md`.
    pub skills_dir: PathBuf,
    /// Hook rules (`*.toml`).
    pub hooks_dir: PathBuf,
    /// External command-line tools, one folder each with a `tool.json`.
    pub tools_dir: PathBuf,
}

impl Paths {
    /// The layout for this run: `OA_DATA_DIR`, else the install layout when the program's folder
    /// has one, else the per-user folders.
    pub fn resolve() -> Result<Paths, ConfigError> {
        if let Some(root) = std::env::var_os(DATA_DIR_ENV)
            && !root.is_empty()
        {
            return Ok(Paths::under(Path::new(&root)));
        }
        if let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf))
            && Paths::is_install_root(&dir)
        {
            return Ok(Paths::under(&dir));
        }
        Paths::per_user()
    }

    /// Whether `dir` (the program's folder) carries the install layout.
    pub fn is_install_root(dir: &Path) -> bool {
        dir.join("config").is_dir() || dir.join(PORTABLE_MARKER).is_file()
    }

    /// The per-user folders (`%APPDATA%\OctoAgent`, `%LOCALAPPDATA%\OctoAgent`), as versions
    /// before 0.1.8 used them.
    pub fn per_user() -> Result<Paths, ConfigError> {
        let base = BaseDirs::new().ok_or(ConfigError::NoHome)?;
        let config_root = base.config_dir().join(APP_NAME);
        let local_root = base.data_local_dir().join(APP_NAME);
        let data = local_root.join("data");
        let extensions = local_root.join("extensions");
        Ok(Paths {
            root: None,
            prompts_dir: config_root.join("prompts"),
            config_dir: config_root,
            kb_dir: data.join("kb"),
            templates_dir: data.join("templates"),
            plugins_dir: data.join("plugins"),
            data_dir: data,
            snapshots_dir: local_root.join("snapshots"),
            cache_dir: base.cache_dir().join(APP_NAME),
            logs_dir: local_root.join("logs"),
            crashes_dir: local_root.join("crashes"),
            themes_dir: local_root.join("themes"),
            languages_dir: local_root.join("languages"),
            skills_dir: local_root.join("skills"),
            mcp_dir: extensions.join("mcp"),
            hooks_dir: extensions.join("hooks"),
            tools_dir: extensions.join("tools"),
            extensions_dir: extensions,
        })
    }

    /// The install / portable layout below `root`.
    pub fn under(root: &Path) -> Paths {
        let data = root.join("data");
        let extensions = root.join("extensions");
        Paths {
            root: Some(root.to_path_buf()),
            config_dir: root.join("config"),
            prompts_dir: root.join("prompts"),
            kb_dir: data.join("kb"),
            templates_dir: data.join("templates"),
            snapshots_dir: data.join("snapshots"),
            data_dir: data,
            cache_dir: root.join("cache"),
            logs_dir: root.join("logs"),
            crashes_dir: root.join("crashes"),
            themes_dir: root.join("themes"),
            languages_dir: root.join("languages"),
            plugins_dir: extensions.join("plugins"),
            mcp_dir: extensions.join("mcp"),
            skills_dir: extensions.join("skills"),
            hooks_dir: extensions.join("hooks"),
            tools_dir: extensions.join("tools"),
            extensions_dir: extensions,
        }
    }

    /// Create every directory of the layout.
    pub fn ensure(&self) -> Result<(), ConfigError> {
        for dir in self.all() {
            std::fs::create_dir_all(dir).map_err(|e| ConfigError::Io {
                path: dir.clone(),
                source: e,
            })?;
        }
        Ok(())
    }

    /// `settings.toml` (the companions `providers.toml` / `plugins.toml` sit next to it).
    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.toml")
    }

    /// The conversations database.
    pub fn database_file(&self) -> PathBuf {
        self.data_dir.join("octoagent.db")
    }

    /// Copy what an older version kept in `old` (the per-user folders) into this layout, once.
    ///
    /// Nothing is overwritten and nothing is deleted: a file already here wins, and the old
    /// folders stay as they were (the user may delete them). Runs only for an install /
    /// portable layout whose `config\` has no settings yet. Returns what was copied, for the log.
    pub fn migrate_from(&self, old: &Paths) -> Vec<String> {
        let mut notes = Vec::new();
        if self.root.is_none()
            || self.settings_file().exists()
            || self.config_dir.join(MIGRATED_MARKER).exists()
            || old.config_dir == self.config_dir
        {
            return notes;
        }
        let pairs: [(&Path, &Path); 9] = [
            (&old.config_dir, &self.config_dir),
            (&old.data_dir, &self.data_dir),
            (&old.snapshots_dir, &self.snapshots_dir),
            (&old.themes_dir, &self.themes_dir),
            (&old.languages_dir, &self.languages_dir),
            (&old.skills_dir, &self.skills_dir),
            (&old.plugins_dir, &self.plugins_dir),
            (&old.mcp_dir, &self.mcp_dir),
            (&old.hooks_dir, &self.hooks_dir),
        ];
        for (from, to) in pairs {
            // Plugins lived inside the old data folder: they move to extensions\plugins, not to
            // data\plugins.
            let skip = (from == old.data_dir.as_path()).then(|| old.plugins_dir.clone());
            match copy_missing(from, to, skip.as_deref()) {
                Ok(0) => {}
                Ok(n) => notes.push(format!("{n} file(s) from {} → {}", from.display(), to.display())),
                Err(e) => notes.push(format!("{} → {}: {e}", from.display(), to.display())),
            }
        }
        // The old hooks file sat in the data folder; rules now live in extensions\hooks.
        let old_hooks = old.data_dir.join("hooks.toml");
        let new_hooks = self.hooks_dir.join("user.toml");
        if old_hooks.is_file() && !new_hooks.exists() {
            let _ = std::fs::create_dir_all(&self.hooks_dir);
            match std::fs::copy(&old_hooks, &new_hooks) {
                Ok(_) => notes.push(format!("{} → {}", old_hooks.display(), new_hooks.display())),
                Err(e) => notes.push(format!("{}: {e}", old_hooks.display())),
            }
        }
        // Settings of old versions were one file in the config folder itself.
        let old_settings = old.config_dir.join("settings.toml");
        if old_settings.is_file() && !self.settings_file().exists() {
            let _ = std::fs::copy(&old_settings, self.settings_file());
        }
        let _ = std::fs::write(
            self.config_dir.join(MIGRATED_MARKER),
            format!(
                "Copied from {} and {} (the originals were left in place).\n{}\n",
                old.config_dir.display(),
                old.data_dir.parent().unwrap_or(&old.data_dir).display(),
                notes.join("\n")
            ),
        );
        notes
    }

    fn all(&self) -> [&PathBuf; 17] {
        [
            &self.config_dir,
            &self.prompts_dir,
            &self.data_dir,
            &self.kb_dir,
            &self.templates_dir,
            &self.snapshots_dir,
            &self.cache_dir,
            &self.logs_dir,
            &self.crashes_dir,
            &self.themes_dir,
            &self.languages_dir,
            &self.extensions_dir,
            &self.plugins_dir,
            &self.mcp_dir,
            &self.skills_dir,
            &self.hooks_dir,
            &self.tools_dir,
        ]
    }
}

/// Copy every file below `from` into `to` that is not there yet (sub-folders included, `skip`
/// and its contents left out). Returns how many files were copied.
fn copy_missing(from: &Path, to: &Path, skip: Option<&Path>) -> std::io::Result<usize> {
    if !from.is_dir() {
        return Ok(0);
    }
    let mut copied = 0;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        if skip.is_some_and(|s| s == path) {
            continue;
        }
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copied += copy_missing(&path, &target, skip)?;
        } else if kind.is_file() && !target.exists() {
            std::fs::create_dir_all(to)?;
            std::fs::copy(&path, &target)?;
            copied += 1;
        }
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn under_places_every_dir_below_root() {
        let root = Path::new("/tmp/octo-root");
        let p = Paths::under(root);
        assert_eq!(p.root.as_deref(), Some(root));
        assert_eq!(p.config_dir, root.join("config"));
        assert_eq!(p.prompts_dir, root.join("prompts"));
        assert_eq!(p.data_dir, root.join("data"));
        assert_eq!(p.kb_dir, root.join("data").join("kb"));
        assert_eq!(p.snapshots_dir, root.join("data").join("snapshots"));
        assert_eq!(p.plugins_dir, root.join("extensions").join("plugins"));
        assert_eq!(p.mcp_dir, root.join("extensions").join("mcp"));
        assert_eq!(p.skills_dir, root.join("extensions").join("skills"));
        assert_eq!(p.hooks_dir, root.join("extensions").join("hooks"));
        assert_eq!(p.tools_dir, root.join("extensions").join("tools"));
        for dir in p.all() {
            assert!(dir.starts_with(root), "{} is outside the root", dir.display());
        }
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
    fn an_install_root_is_recognised_by_its_config_folder_or_the_portable_marker() {
        let tmp = tempfile::tempdir().expect("temp dir");
        assert!(!Paths::is_install_root(tmp.path()), "a build folder");
        std::fs::write(tmp.path().join(PORTABLE_MARKER), "").expect("marker");
        assert!(Paths::is_install_root(tmp.path()));
        std::fs::remove_file(tmp.path().join(PORTABLE_MARKER)).expect("rm");
        std::fs::create_dir(tmp.path().join("config")).expect("config");
        assert!(Paths::is_install_root(tmp.path()));
    }

    #[test]
    fn old_per_user_data_is_copied_once_without_overwriting_anything() {
        let tmp = tempfile::tempdir().expect("temp dir");
        // An old per-user layout, as versions before 0.1.8 left it.
        let old_root = tmp.path().join("old");
        let mut old = Paths::under(&old_root);
        old.root = None;
        old.config_dir = old_root.join("roaming");
        old.plugins_dir = old.data_dir.join("plugins");
        old.skills_dir = old_root.join("skills");
        std::fs::create_dir_all(old.data_dir.join("kb").join("wiki")).expect("dirs");
        std::fs::create_dir_all(old.plugins_dir.join("p1")).expect("plugin");
        std::fs::create_dir_all(old.skills_dir.join("s1")).expect("skill");
        std::fs::create_dir_all(&old.config_dir).expect("config");
        std::fs::write(old.config_dir.join("settings.toml"), "[agent]\nmax_steps = 9\n").expect("settings");
        std::fs::write(old.data_dir.join("octoagent.db"), "old db").expect("db");
        std::fs::write(old.data_dir.join("kb").join("wiki").join("a.md"), "page").expect("page");
        std::fs::write(old.data_dir.join("hooks.toml"), "rules").expect("hooks");
        std::fs::write(old.plugins_dir.join("p1").join("plugin.json"), "{}").expect("plugin");
        std::fs::write(old.skills_dir.join("s1").join("SKILL.md"), "skill").expect("skill");

        let new = Paths::under(&tmp.path().join("install"));
        new.ensure().expect("ensure");
        // Something already in the new place is never replaced.
        std::fs::write(new.data_dir.join("octoagent.db"), "new db").expect("db");
        let notes = new.migrate_from(&old);
        assert!(!notes.is_empty());
        assert_eq!(
            std::fs::read_to_string(new.data_dir.join("octoagent.db")).expect("db"),
            "new db"
        );
        assert!(new.settings_file().is_file());
        assert!(new.kb_dir.join("wiki").join("a.md").is_file());
        assert!(new.plugins_dir.join("p1").join("plugin.json").is_file());
        assert!(
            !new.data_dir.join("plugins").exists(),
            "plugins go to extensions, not data"
        );
        assert!(new.skills_dir.join("s1").join("SKILL.md").is_file());
        assert!(new.hooks_dir.join("user.toml").is_file());
        assert!(old.data_dir.join("octoagent.db").is_file(), "the originals stay");
        // Once only.
        assert!(new.migrate_from(&old).is_empty());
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
