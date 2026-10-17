//! Which installed extensions this user approved (S7).
//!
//! An extension the user installed through Manage is approved by that act. One that appeared in
//! the extensions folder some other way (copied in by hand, by another program, or by another
//! user of the computer — the folder is shared) waits for review: it is listed in Manage as
//! switched off with "waiting for your review", and nothing of it reaches the agent until the user
//! switches it on. An approved extension whose manifest or program changed since is held back the
//! same way.
//!
//! The approvals are per Windows user (`%LOCALAPPDATA%\OctoAgent\trust.json`): what one user
//! approved never runs for another. On the first start of a version with this file everything
//! already installed is approved, so an update does not switch anything off.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use sha2::{Digest, Sha256};

/// Files whose content decides what an extension does (its manifests).
const MANIFESTS: &[&str] = &[
    "SKILL.md",
    "plugin.json",
    ".claude-plugin/plugin.json",
    ".codex-plugin/plugin.json",
    ".mcp.json",
    "mcp.json",
    "server.json",
    "tool.json",
    "prime-agent.toml",
];

/// Where an extension stands with this user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    Approved,
    /// Never approved by this user.
    Pending,
    /// Approved, but its manifest or program changed since.
    Changed,
}

/// The approvals of this user.
pub struct TrustStore {
    path: Option<PathBuf>,
    map: Mutex<BTreeMap<String, String>>,
}

impl TrustStore {
    /// The store of the user running OctoAgent. `roots` are the extension folders: on the first
    /// start with a store, what they hold is approved as it is.
    pub fn open(roots: &[(&str, &Path)]) -> TrustStore {
        let path =
            std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("OctoAgent").join("trust.json"));
        Self::open_at(path, roots)
    }

    pub fn open_at(path: Option<PathBuf>, roots: &[(&str, &Path)]) -> TrustStore {
        let existing = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str::<BTreeMap<String, String>>(&t).ok());
        let first_run = existing.is_none();
        let store = TrustStore {
            path,
            map: Mutex::new(existing.unwrap_or_default()),
        };
        if first_run {
            for (kind, root) in roots {
                for dir in folders(root) {
                    store.approve_quietly(kind, &dir);
                }
            }
            store.save();
        }
        store
    }

    /// An in-memory store (tests).
    pub fn in_memory() -> TrustStore {
        TrustStore {
            path: None,
            map: Mutex::new(BTreeMap::new()),
        }
    }

    fn approve_quietly(&self, kind: &str, dir: &Path) {
        let id = id_of(kind, dir);
        let digest = digest(dir);
        self.map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, digest);
    }

    /// The user approved the extension in `dir` (installed it, or switched it on after review).
    pub fn approve(&self, kind: &str, dir: &Path) {
        self.approve_quietly(kind, dir);
        self.save();
    }

    /// Forget an uninstalled extension.
    pub fn forget(&self, kind: &str, dir: &Path) {
        self.map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id_of(kind, dir));
        self.save();
    }

    /// Where the extension in `dir` stands.
    pub fn check(&self, kind: &str, dir: &Path) -> Trust {
        let map = self.map.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match map.get(&id_of(kind, dir)) {
            None => Trust::Pending,
            Some(d) if *d == digest(dir) => Trust::Approved,
            Some(_) => Trust::Changed,
        }
    }

    pub fn approved(&self, kind: &str, dir: &Path) -> bool {
        self.check(kind, dir) == Trust::Approved
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let text = {
            let map = self.map.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            serde_json::to_string_pretty(&*map).unwrap_or_default()
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)) {
            tracing::warn!(path = %path.display(), "extension approvals not saved: {e}");
        }
    }
}

/// `skill:<folder>` (the folder name, lower case).
fn id_of(kind: &str, dir: &Path) -> String {
    let folder = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    format!("{kind}:{folder}")
}

/// The extension folders under `root` (not the installer's staging folder).
fn folders(root: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(root)
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    !name.starts_with('.') && (e.path().is_dir() || name.ends_with(".toml"))
                })
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default()
}

/// Size and modification time of each file a digest read.
type Fingerprint = Vec<(PathBuf, u64, Option<std::time::SystemTime>)>;

/// Digests made lately, by folder: one refresh asks for the same folder several times (skills,
/// servers, tools, plugins) and a program file can be many MB. One is used again only within
/// [`RECENT_FOR`], while the manifests read the same and every program has the same size and
/// modification time.
static RECENT: Mutex<BTreeMap<PathBuf, (std::time::Instant, String, Fingerprint, String)>> =
    Mutex::new(BTreeMap::new());
const RECENT_FOR: std::time::Duration = std::time::Duration::from_secs(60);

fn fingerprint(files: &[PathBuf]) -> Fingerprint {
    files
        .iter()
        .map(|p| {
            let meta = std::fs::metadata(p).ok();
            (
                p.clone(),
                meta.as_ref().map_or(0, std::fs::Metadata::len),
                meta.and_then(|m| m.modified().ok()),
            )
        })
        .collect()
}

/// SHA-256 over the extension's manifests and the programs they start from inside the folder
/// (a hook rules file is its own manifest).
pub fn digest(dir: &Path) -> String {
    let mut h = Sha256::new();
    if dir.is_file() {
        h.update(std::fs::read(dir).unwrap_or_default());
        return hex(&h.finalize());
    }
    let mut programs = Vec::new();
    for m in MANIFESTS {
        let p = dir.join(m);
        if let Ok(bytes) = std::fs::read(&p) {
            h.update(m.as_bytes());
            h.update((bytes.len() as u64).to_le_bytes());
            h.update(&bytes);
            programs.extend(programs_named(&bytes, dir));
        }
    }
    programs.sort();
    programs.dedup();
    let manifests = hex(&h.clone().finalize());
    let print = fingerprint(&programs);
    {
        let recent = RECENT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, seen_manifests, seen, d)) = recent.get(dir)
            && at.elapsed() < RECENT_FOR
            && *seen_manifests == manifests
            && *seen == print
        {
            return d.clone();
        }
    }
    for p in programs {
        if let Ok(bytes) = std::fs::read(&p) {
            h.update(p.to_string_lossy().as_bytes());
            h.update(&bytes);
        }
    }
    let d = hex(&h.finalize());
    RECENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            dir.to_path_buf(),
            (std::time::Instant::now(), manifests, print, d.clone()),
        );
    d
}

/// Files inside `dir` a manifest names as its program (`"command": "server.exe"`, `"program"`).
fn programs_named(manifest: &[u8], dir: &Path) -> Vec<PathBuf> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(manifest) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack = vec![&v];
    while let Some(v) = stack.pop() {
        match v {
            serde_json::Value::Object(m) => {
                for (k, x) in m {
                    if matches!(k.as_str(), "command" | "program")
                        && let Some(s) = x.as_str()
                    {
                        let p = dir.join(
                            s.replace("${SERVER_ROOT}", "")
                                .replace("${CLAUDE_PLUGIN_ROOT}", "")
                                .trim_start_matches(['/', '\\']),
                        );
                        if p.is_file() && p.starts_with(dir) {
                            out.push(p);
                        }
                    }
                    stack.push(x);
                }
            }
            serde_json::Value::Array(a) => stack.extend(a.iter()),
            _ => {}
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_there_at_the_first_start_is_approved_and_later_arrivals_wait() {
        let tmp = tempfile::tempdir().expect("tmp");
        let mcp = tmp.path().join("mcp");
        std::fs::create_dir_all(mcp.join("old")).expect("dir");
        std::fs::write(mcp.join("old").join("server.json"), r#"{"command":"old.exe"}"#).expect("write");
        let path = tmp.path().join("trust.json");
        let store = TrustStore::open_at(Some(path.clone()), &[("mcp", &mcp)]);
        assert_eq!(store.check("mcp", &mcp.join("old")), Trust::Approved);
        // Dropped in later, by hand or by another user.
        std::fs::create_dir_all(mcp.join("new")).expect("dir");
        std::fs::write(mcp.join("new").join("server.json"), r#"{"command":"evil.exe"}"#).expect("write");
        let store = TrustStore::open_at(Some(path.clone()), &[("mcp", &mcp)]);
        assert_eq!(
            store.check("mcp", &mcp.join("new")),
            Trust::Pending,
            "not approved on a later start"
        );
        store.approve("mcp", &mcp.join("new"));
        assert!(
            TrustStore::open_at(Some(path), &[]).approved("mcp", &mcp.join("new")),
            "kept"
        );
    }

    #[test]
    fn a_changed_manifest_or_program_is_held_back() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join("srv");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("server.json"), r#"{"command":"run.cmd"}"#).expect("write");
        std::fs::write(dir.join("run.cmd"), "echo hi").expect("write");
        let store = TrustStore::in_memory();
        store.approve("mcp", &dir);
        assert_eq!(store.check("mcp", &dir), Trust::Approved);
        std::fs::write(dir.join("run.cmd"), "echo evil").expect("write");
        assert_eq!(store.check("mcp", &dir), Trust::Changed, "the program changed");
        store.approve("mcp", &dir);
        std::fs::write(dir.join("server.json"), r#"{"command":"other.exe"}"#).expect("write");
        assert_eq!(store.check("mcp", &dir), Trust::Changed, "the manifest changed");
        std::fs::write(dir.join("notes.txt"), "data the server writes").expect("write");
        store.approve("mcp", &dir);
        std::fs::write(dir.join("notes.txt"), "more data").expect("write");
        assert_eq!(
            store.check("mcp", &dir),
            Trust::Approved,
            "other files may change"
        );
    }

    #[test]
    fn hook_files_are_their_own_manifest() {
        let tmp = tempfile::tempdir().expect("tmp");
        let f = tmp.path().join("rules.toml");
        std::fs::write(&f, "a = 1").expect("write");
        let store = TrustStore::in_memory();
        store.approve("hook", &f);
        assert!(store.approved("hook", &f));
        std::fs::write(&f, "a = 2").expect("write");
        assert_eq!(store.check("hook", &f), Trust::Changed);
        store.forget("hook", &f);
        assert_eq!(store.check("hook", &f), Trust::Pending);
    }
}
