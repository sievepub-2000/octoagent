//! Registry of knowledge bases: a TOML file plus lazily opened handles.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::KbError;
use crate::kb::KnowledgeBase;
use crate::profile::KbProfile;

/// One registered knowledge base.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KbEntry {
    /// Stable id: first 12 hex chars of sha256 of the canonical path.
    pub id: String,
    /// Absolute directory of the vault.
    pub path: PathBuf,
    /// Display name.
    pub name: String,
}

fn canonical(dir: &Path) -> Result<PathBuf, KbError> {
    std::fs::canonicalize(dir).map_err(|e| {
        KbError::Invalid(format!("cannot resolve {}: {e}", dir.display()))
    })
}

fn id_for(path: &Path) -> String {
    let mut h = Sha256::new();
    h.update(path.to_string_lossy().as_bytes());
    let digest = hex::encode(h.finalize());
    digest[..12].to_string()
}

fn read_name(dir: &Path) -> Option<String> {
    let profile = dir.join(".octoagent").join("kb.toml");
    let text = std::fs::read_to_string(profile).ok()?;
    #[derive(Deserialize)]
    struct NameOnly {
        name: String,
    }
    toml::from_str::<NameOnly>(&text)
        .ok()
        .map(|n| n.name)
        .filter(|s| !s.is_empty())
}

/// Registry stored in a TOML file (the app passes
/// `%APPDATA%\OctoAgent\kb-registry.toml`).
pub struct KbRegistry {
    file: PathBuf,
    entries: Vec<KbEntry>,
    opened: HashMap<String, Arc<KnowledgeBase>>,
}

#[derive(Serialize, Deserialize)]
struct RegistryFile {
    kbs: Vec<KbEntry>,
}

impl KbRegistry {
    /// Load the registry; a missing file means an empty registry.
    pub fn load(file: &Path) -> Result<KbRegistry, KbError> {
        let entries = match std::fs::read_to_string(file) {
            Ok(text) => {
                let parsed: RegistryFile = toml::from_str(&text).map_err(|e| {
                    KbError::Invalid(format!("bad registry file {}: {e}", file.display()))
                })?;
                parsed.kbs
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(KbRegistry {
            file: file.to_path_buf(),
            entries,
            opened: HashMap::new(),
        })
    }

    /// Registered entries, in registration order.
    pub fn entries(&self) -> &[KbEntry] {
        &self.entries
    }

    fn find(&self, id: &str) -> Option<&KbEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Create a new knowledge base and register it.
    pub fn create(&mut self, dir: &Path, profile: KbProfile) -> Result<KbEntry, KbError> {
        let kb = KnowledgeBase::create(dir, profile.clone())?;
        let path = canonical(dir)?;
        let entry = KbEntry {
            id: id_for(&path),
            path,
            name: profile.name,
        };
        self.opened.insert(entry.id.clone(), Arc::new(kb));
        self.entries.retain(|e| e.id != entry.id);
        self.entries.push(entry.clone());
        self.save()?;
        Ok(entry)
    }

    /// Register an existing vault; if already registered return the entry.
    pub fn register_existing(&mut self, dir: &Path) -> Result<KbEntry, KbError> {
        let path = canonical(dir)?;
        let id = id_for(&path);
        if let Some(e) = self.find(&id) {
            return Ok(e.clone());
        }
        // Validate that it can be opened before registering.
        KnowledgeBase::open(dir)?;
        let name = read_name(dir).unwrap_or_else(|| {
            path.file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "知识库".to_string())
        });
        let entry = KbEntry { id, path, name };
        self.entries.push(entry.clone());
        self.save()?;
        Ok(entry)
    }

    /// Un-register (the files stay on disk).
    pub fn remove(&mut self, id: &str) -> Result<(), KbError> {
        if !self.entries.iter().any(|e| e.id == id) {
            return Err(KbError::Invalid(format!("unknown kb id {id:?}")));
        }
        self.entries.retain(|e| e.id != id);
        self.opened.remove(id);
        self.save()
    }

    /// Open (lazily, then cached) a registered knowledge base.
    pub fn get(&mut self, id: &str) -> Result<Arc<KnowledgeBase>, KbError> {
        if let Some(kb) = self.opened.get(id) {
            return Ok(Arc::clone(kb));
        }
        let entry = self
            .find(id)
            .cloned()
            .ok_or_else(|| KbError::Invalid(format!("unknown kb id {id:?}")))?;
        let kb = Arc::new(KnowledgeBase::open(&entry.path)?);
        self.opened.insert(id.to_string(), Arc::clone(&kb));
        Ok(kb)
    }

    /// Case-insensitive lookup by display name.
    pub fn find_by_name(&self, name: &str) -> Option<&KbEntry> {
        let want = name.to_lowercase();
        self.entries.iter().find(|e| e.name.to_lowercase() == want)
    }

    /// Persist atomically: write a `.tmp` file next to the registry, then
    /// rename over it.
    pub fn save(&self) -> Result<(), KbError> {
        let text = toml::to_string_pretty(&RegistryFile {
            kbs: self.entries.clone(),
        })
        .map_err(|e| KbError::Invalid(format!("cannot serialize registry: {e}")))?;
        if let Some(parent) = self.file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.file.with_extension("toml.tmp");
        std::fs::write(&tmp, &text)?;
        match std::fs::rename(&tmp, &self.file) {
            Ok(()) => Ok(()),
            Err(_) => {
                // Windows: rename over an existing file can fail; drop the
                // old file once and retry.
                let _ = std::fs::remove_file(&self.file);
                std::fs::rename(&tmp, &self.file).map_err(|e| {
                    KbError::Invalid(format!(
                        "cannot write registry {}: {e}",
                        self.file.display()
                    ))
                })?;
                Ok(())
            }
        }
    }
}
