//! [`KnowledgeBase`]: vault + FTS index facade used by the app layer.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::convert::Converters;
use crate::error::KbError;
use crate::index::{Hit, Index, IndexStats};
use crate::ingest::{FetchPolicy, IngestStatus, Source, ingest};
use crate::lint::{self, LintIssue};
use crate::profile::KbProfile;
use crate::vault::Vault;

/// Default chunk size in characters.
const DEFAULT_CHUNK_CHARS: usize = 800;
/// Smallest allowed chunk size.
const MIN_CHUNK_CHARS: usize = 200;
/// Largest allowed chunk size.
const MAX_CHUNK_CHARS: usize = 4000;

/// A knowledge base: an Obsidian-compatible vault plus its search index.
pub struct KnowledgeBase {
    vault: Vault,
    index: Arc<Index>,
    chunk_chars: usize,
}

fn index_path_for(vault: &Vault) -> PathBuf {
    vault.managed_dir().join(".octoagent").join("index.db")
}

impl KnowledgeBase {
    /// Create a new knowledge base in `dir`.
    pub fn create(dir: &Path, profile: KbProfile) -> Result<KnowledgeBase, KbError> {
        let vault = Vault::create(dir, profile)?;
        let index = Index::open(&index_path_for(&vault))?;
        Ok(KnowledgeBase {
            vault,
            index: Arc::new(index),
            chunk_chars: DEFAULT_CHUNK_CHARS,
        })
    }

    /// Open an existing knowledge base (also works for a foreign Obsidian
    /// vault; the OctoAgent layout is created under `OctoAgent/`).
    pub fn open(dir: &Path) -> Result<KnowledgeBase, KbError> {
        let vault = Vault::open(dir)?;
        let index = Index::open(&index_path_for(&vault))?;
        Ok(KnowledgeBase {
            vault,
            index: Arc::new(index),
            chunk_chars: DEFAULT_CHUNK_CHARS,
        })
    }

    /// The underlying vault.
    pub fn vault(&self) -> &Vault {
        &self.vault
    }

    /// Characters per chunk when pages are split (full-text index and vectors alike).
    pub fn chunk_chars(&self) -> usize {
        self.chunk_chars
    }

    /// Set the chunk size, clamped to `200..=4000` characters.
    pub fn set_chunk_chars(&mut self, n: usize) {
        self.chunk_chars = n.clamp(MIN_CHUNK_CHARS, MAX_CHUNK_CHARS);
    }

    /// Ingest a source (fetch → convert → write raw) and index the result.
    pub async fn ingest(
        &self,
        conv: &Converters,
        src: Source,
        policy: &FetchPolicy,
        http: &reqwest::Client,
        progress: &(dyn Fn(IngestStatus) + Send + Sync),
    ) -> Result<IngestStatus, KbError> {
        let status = ingest(&self.vault, conv, src, policy, http, progress).await?;
        let rel = match &status {
            IngestStatus::Stored { rel_path } | IngestStatus::Duplicate { rel_path } => {
                Some(rel_path.clone())
            }
            _ => None,
        };
        if let Some(rel) = rel {
            if let Ok(text) = self.vault.read_page(&rel, usize::MAX / 2) {
                if let Err(e) = self.index.upsert_page(&rel, &text, self.chunk_chars) {
                    tracing::warn!("indexing {rel} failed: {e}");
                }
            }
        }
        Ok(status)
    }

    /// [`KnowledgeBase::ingest`] with the default fetch policy and a fresh HTTP client — for
    /// callers that add one file, link or text now and then (the Knowledge base page, the agent).
    pub async fn ingest_simple(&self, src: Source) -> Result<IngestStatus, KbError> {
        self.ingest_with(&Converters::builtin(), src).await
    }

    /// [`KnowledgeBase::ingest_simple`] with the caller's converters (e.g. with PDF OCR).
    pub async fn ingest_with(&self, conv: &Converters, src: Source) -> Result<IngestStatus, KbError> {
        let http = reqwest::Client::builder()
            // Redirects are followed by the fetcher, which checks every hop against the SSRF guard.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(30))
            .user_agent(concat!("OctoAgent/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| KbError::Http(e.to_string()))?;
        self.ingest(conv, src, &FetchPolicy::default(), &http, &|_| {})
            .await
    }

    /// Full-text search over all indexed pages.
    pub fn search(&self, q: &str, top_k: usize) -> Result<Vec<Hit>, KbError> {
        self.index.search(q, top_k, None)
    }

    /// Read a page, truncated to `max_chars`.
    pub fn read_page(&self, rel: &str, max_chars: usize) -> Result<String, KbError> {
        self.vault.read_page(rel, max_chars)
    }

    /// Write a wiki page (or index.md) and refresh its index entry.
    pub fn write_wiki_page(&self, rel: &str, content: &str) -> Result<(), KbError> {
        self.vault.write_wiki_page(rel, content)?;
        let unified = rel.replace('\\', "/");
        if let Err(e) = self.index.upsert_page(&unified, content, self.chunk_chars) {
            tracing::warn!("indexing {unified} failed: {e}");
        }
        Ok(())
    }

    /// Append one line to log.md.
    pub fn append_log(&self, entry: &str) -> Result<(), KbError> {
        self.vault.append_log(entry)
    }

    /// List `.md` pages relative to the vault root.
    pub fn list_pages(&self, folder: Option<&str>) -> Result<Vec<String>, KbError> {
        self.vault.list_pages(folder)
    }

    /// Run the vault health checks.
    pub fn lint(&self) -> Result<Vec<LintIssue>, KbError> {
        lint::lint(&self.vault)
    }

    /// Incrementally reindex: pages whose sha256 is unchanged are skipped,
    /// deleted files are removed from the index.
    pub fn reindex(&self) -> Result<IndexStats, KbError> {
        let started = std::time::Instant::now();
        let mut stats = IndexStats::default();
        let files = self.vault.list_pages(None)?;
        stats.pages = files.len() as u32;
        let mut present: Vec<String> = Vec::new();
        for rel in files {
            let full = self.vault.root().join(&rel);
            let text = match std::fs::read_to_string(&full) {
                Ok(t) => t,
                Err(e) => {
                    tracing::debug!("reindex: cannot read {rel}: {e}");
                    continue;
                }
            };
            let stored = self.index.page_hash(&rel)?;
            let sha = crate::vault::sha256_hex(text.as_bytes());
            if stored.as_deref() == Some(sha.as_str()) {
                stats.skipped += 1;
                present.push(rel.replace('\\', "/"));
                continue;
            }
            let mtime = std::fs::metadata(&full)
                .ok()
                .and_then(|m| {
                    m.modified().ok().map(|t| {
                        t.duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_millis() as i64)
                    })
                })
                .unwrap_or(0);
            match self
                .index
                .upsert_page_at(&rel, &text, Some(mtime), self.chunk_chars)
            {
                Ok(n) => stats.chunks += n,
                Err(e) => tracing::warn!("reindex {rel} failed: {e}"),
            }
            present.push(rel.replace('\\', "/"));
        }
        present.sort();
        for old in self.index.all_paths()? {
            if !present.binary_search(&old).is_ok() {
                self.index.remove_page(&old)?;
            }
        }
        stats.millis = started.elapsed().as_millis() as u64;
        Ok(stats)
    }

    /// (wiki page count, raw material count).
    pub fn stats(&self) -> Result<(u32, u32), KbError> {
        let pages = self.vault.list_pages(None)?;
        let wiki = pages
            .iter()
            .filter(|p| {
                let u = p.replace('\\', "/");
                u.starts_with("wiki/") || u.contains("/wiki/")
            })
            .count();
        let raw = pages
            .iter()
            .filter(|p| {
                let u = p.replace('\\', "/");
                u.starts_with("raw/") || u.contains("/raw/")
            })
            .count();
        Ok((wiki as u32, raw as u32))
    }
}
