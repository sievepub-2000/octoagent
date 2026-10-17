//! Chunk vectors for the semantic half of hybrid search (W2).
//!
//! Vectors live in their own SQLite file next to the full-text index
//! (`<vault>/.octoagent/vectors.db`) and are compared by brute-force cosine: a personal vault has
//! thousands of chunks, not millions, and no vector extension has to be built or shipped.
//! Pages are split exactly like the full-text index; a page is re-embedded only when its text or
//! the embedding model changes.
//!
//! Embedding input handling follows WeKnora v0.8.2
//! (`internal/application/service/retriever/keywords_vector_hybrid_indexer.go`, MIT, Copyright
//! (C) 2025 Tencent): inline base64 images are replaced by `[image]`, input is capped at 20 000
//! characters, and a failed batch is retried with exponential backoff.

use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::OnceLock,
    time::Duration,
};

use parking_lot::Mutex;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};

use crate::{KbError, index::split_page, vault::sha256_hex};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Longest text sent to the embedding model, in characters.
pub const EMBED_MAX_CHARS: usize = 20_000;
/// Texts per embedding request.
const EMBED_BATCH: usize = 32;
const SCHEMA_VERSION: i64 = 1;
const SNIPPET_CHARS: usize = 300;

/// Turns texts into vectors (the app adapts `oa_llm::embeddings::embed` with
/// `kb.embedding_profile`).
pub trait Embedder: Send + Sync {
    /// Identifies the model; vectors of different models are never compared.
    fn model_id(&self) -> &str;
    /// One vector per text, in order.
    fn embed<'a>(&'a self, texts: &'a [String]) -> BoxFuture<'a, Result<Vec<Vec<f32>>, String>>;
}

/// Retry schedule for embedding requests.
#[derive(Clone, Copy, Debug)]
pub struct Backoff {
    pub attempts: u32,
    pub base: Duration,
}

impl Default for Backoff {
    /// Five attempts, waiting 200 ms and doubling (WeKnora's schedule).
    fn default() -> Self {
        Self {
            attempts: 5,
            base: Duration::from_millis(200),
        }
    }
}

fn image_payloads() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            r#"(?is)<img\b[^>]*\bsrc=["']\s*data:image/[a-z0-9.+-]+;base64,[^"']+["'][^>]*>"#,
            r"(?is)!\[[^\]]*\]\(\s*data:image/[a-z0-9.+-]+;base64,[^)]+\)",
            r"(?i)data:image/[a-z0-9.+-]+;base64,[a-z0-9+/=]{200,}",
            r"(?i)data:[a-z0-9.+/-]+;base64,[a-z0-9+/=]{200,}",
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    })
}

/// Replaces inline base64 payloads with `[image]` and caps the length.
#[must_use]
pub fn sanitize_for_embedding(content: &str) -> String {
    let mut text = content.to_owned();
    if text.contains("base64,") {
        for pattern in image_payloads() {
            text = pattern.replace_all(&text, "[image]").into_owned();
        }
    }
    if text.chars().count() > EMBED_MAX_CHARS {
        text = text.chars().take(EMBED_MAX_CHARS).collect();
    }
    text
}

/// Embeds `texts` in batches, retrying each batch on failure.
pub async fn embed_with_backoff(
    embedder: &dyn Embedder,
    texts: &[String],
    backoff: Backoff,
) -> Result<Vec<Vec<f32>>, String> {
    let mut out = Vec::with_capacity(texts.len());
    for batch in texts.chunks(EMBED_BATCH) {
        let mut delay = backoff.base;
        let mut attempt = 0;
        let vectors = loop {
            attempt += 1;
            match embedder.embed(batch).await {
                Ok(v) if v.len() == batch.len() => break v,
                Ok(v) => {
                    return Err(format!(
                        "the embedding model returned {} vectors for {} texts",
                        v.len(),
                        batch.len()
                    ));
                }
                Err(e) if attempt >= backoff.attempts.max(1) => return Err(e),
                Err(e) => {
                    tracing::warn!(attempt, error = %e, "embedding failed, retrying");
                    tokio::time::sleep(delay).await;
                    delay = delay.saturating_mul(2);
                }
            }
        };
        out.extend(vectors);
    }
    Ok(out)
}

#[must_use]
pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (f64::from(*x), f64::from(*y));
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}

fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// [`cosine`] of `query` (whose norm is `qnorm`) and a vector stored as little-endian `f32`s.
fn cosine_blob(query: &[f32], qnorm: f64, blob: &[u8]) -> f64 {
    if blob.len() != query.len() * 4 || query.is_empty() || qnorm == 0.0 {
        return 0.0;
    }
    let (mut dot, mut nb) = (0.0f64, 0.0f64);
    for (x, c) in query.iter().zip(blob.chunks_exact(4)) {
        let y = f64::from(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        dot += f64::from(*x) * y;
        nb += y * y;
    }
    if nb == 0.0 { 0.0 } else { dot / (qnorm * nb.sqrt()) }
}

#[cfg(test)]
fn from_blob(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn db_err(e: rusqlite::Error) -> KbError {
    KbError::Invalid(format!("vector store: {e}"))
}

/// The best chunk of a page for a query vector.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorHit {
    pub path: String,
    pub title: String,
    pub heading_path: String,
    /// Start of the chunk, at most 300 characters.
    pub snippet: String,
    /// Cosine similarity, clamped to `[0, 1]`.
    pub score: f64,
}

/// Chunk vectors of one knowledge base.
pub struct VectorStore {
    conn: Mutex<Connection>,
}

impl VectorStore {
    /// `vectors.db` beside the full-text index of `vault`.
    #[must_use]
    pub fn path_for(vault: &crate::Vault) -> PathBuf {
        vault.managed_dir().join(".octoagent").join("vectors.db")
    }

    /// Opens (creating if needed) the store.
    pub fn open(path: &Path) -> Result<Self, KbError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Self::init(Connection::open(path).map_err(db_err)?)
    }

    /// A store that lives only as long as the value (tests, previews).
    pub fn open_in_memory() -> Result<Self, KbError> {
        Self::init(Connection::open_in_memory().map_err(db_err)?)
    }

    fn init(conn: Connection) -> Result<Self, KbError> {
        // Other processes (the guard's upkeep worker, its health check) use the same file.
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(db_err)?;
        conn.pragma_update(None, "journal_mode", "WAL").map_err(db_err)?;
        // WAL is safe with fewer syncs, and its file is cut back after checkpoints.
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(db_err)?;
        conn.pragma_update(None, "journal_size_limit", 4_194_304)
            .map_err(db_err)?;
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(db_err)?;
        if version > SCHEMA_VERSION {
            return Err(KbError::Invalid(format!(
                "vector store schema {version} is newer than this build supports"
            )));
        }
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS vector_pages (
                 path TEXT PRIMARY KEY,
                 title TEXT NOT NULL,
                 sha256 TEXT NOT NULL,
                 model TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS vector_chunks (
                 path TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 heading_path TEXT NOT NULL,
                 body TEXT NOT NULL,
                 vec BLOB NOT NULL,
                 PRIMARY KEY (path, seq)
             );
             PRAGMA user_version = 1;",
        )
        .map_err(db_err)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// The page is missing, changed, or embedded with another model.
    pub fn needs_update(&self, rel: &str, markdown: &str, model: &str) -> Result<bool, KbError> {
        let rel = rel.replace('\\', "/");
        let stored: Option<(String, String)> = self
            .conn
            .lock()
            .query_row(
                "SELECT sha256, model FROM vector_pages WHERE path = ?1",
                params![rel],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_err)?;
        Ok(stored.is_none_or(|(sha, m)| sha != sha256_hex(markdown.as_bytes()) || m != model))
    }

    /// Embeds the chunks of one page and replaces its vectors. Returns the number of chunks.
    /// The store is not locked while the model works.
    pub async fn index_page(
        &self,
        rel: &str,
        markdown: &str,
        chunk_chars: usize,
        embedder: &dyn Embedder,
        backoff: Backoff,
    ) -> Result<usize, KbError> {
        let rel = rel.replace('\\', "/");
        let file_name = rel.rsplit('/').next().unwrap_or(rel.as_str()).to_owned();
        let (title, chunks) = split_page(markdown, &file_name, chunk_chars);
        let texts: Vec<String> = chunks
            .iter()
            .map(|c| {
                let head = if c.heading_path.is_empty() {
                    title.clone()
                } else {
                    format!("{title} > {}", c.heading_path)
                };
                sanitize_for_embedding(&format!("{head}\n{}", c.body))
            })
            .collect();
        let vectors = embed_with_backoff(embedder, &texts, backoff)
            .await
            .map_err(|e| KbError::Http(format!("embedding {rel}: {e}")))?;
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(db_err)?;
        tx.execute("DELETE FROM vector_chunks WHERE path = ?1", params![rel])
            .map_err(db_err)?;
        for (seq, (chunk, vector)) in chunks.iter().zip(&vectors).enumerate() {
            tx.execute(
                "INSERT INTO vector_chunks (path, seq, heading_path, body, vec) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![rel, seq as i64, chunk.heading_path, chunk.body, to_blob(vector)],
            )
            .map_err(db_err)?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO vector_pages (path, title, sha256, model) VALUES (?1, ?2, ?3, ?4)",
            params![rel, title, sha256_hex(markdown.as_bytes()), embedder.model_id()],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(chunks.len())
    }

    /// Forgets a page.
    pub fn remove_page(&self, rel: &str) -> Result<(), KbError> {
        let rel = rel.replace('\\', "/");
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(db_err)?;
        tx.execute("DELETE FROM vector_chunks WHERE path = ?1", params![rel])
            .map_err(db_err)?;
        tx.execute("DELETE FROM vector_pages WHERE path = ?1", params![rel])
            .map_err(db_err)?;
        tx.commit().map_err(db_err)
    }

    /// Pages that have vectors.
    pub fn paths(&self) -> Result<Vec<String>, KbError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT path FROM vector_pages").map_err(db_err)?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(db_err)?;
        rows.collect::<Result<_, _>>().map_err(db_err)
    }

    /// Up to `top_k` pages whose best chunk is at least `threshold` similar to `query`, best
    /// first. Only vectors of `model` are compared. `folder` limits the pages as in
    /// [`Index::search`](crate::Index::search).
    pub fn search(
        &self,
        query: &[f32],
        model: &str,
        top_k: usize,
        threshold: f64,
        folder: Option<&str>,
    ) -> Result<Vec<VectorHit>, KbError> {
        if query.is_empty() || top_k == 0 {
            return Ok(Vec::new());
        }
        let folder = folder.map(|f| f.replace('\\', "/").trim_matches('/').to_owned());
        let qnorm = query.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
        let conn = self.conn.lock();
        // Scores straight from the stored bytes; the text is read for the winners only.
        let mut stmt = conn
            .prepare(
                "SELECT c.rowid, c.path, c.vec
                 FROM vector_chunks c JOIN vector_pages p ON p.path = c.path
                 WHERE p.model = ?1",
            )
            .map_err(db_err)?;
        let mut rows = stmt.query(params![model]).map_err(db_err)?;
        let mut best: HashMap<String, (i64, f64)> = HashMap::new();
        while let Some(row) = rows.next().map_err(db_err)? {
            let path: String = row.get(1).map_err(db_err)?;
            if let Some(f) = &folder
                && !(f.is_empty() || path == *f || path.starts_with(&format!("{f}/")))
            {
                continue;
            }
            let blob = row.get_ref(2).map_err(db_err)?.as_blob().unwrap_or_default();
            let score =
                crate::fusion::normalize(cosine_blob(query, qnorm, blob), crate::fusion::Retriever::Vector);
            if score < threshold || best.get(&path).is_some_and(|b| b.1 >= score) {
                continue;
            }
            best.insert(path, (row.get(0).map_err(db_err)?, score));
        }
        drop(rows);
        let mut top: Vec<(String, i64, f64)> = best.into_iter().map(|(p, (id, s))| (p, id, s)).collect();
        top.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        top.truncate(top_k);
        let mut text = conn
            .prepare(
                "SELECT p.title, c.heading_path, c.body
                 FROM vector_chunks c JOIN vector_pages p ON p.path = c.path
                 WHERE c.rowid = ?1",
            )
            .map_err(db_err)?;
        let mut out = Vec::with_capacity(top.len());
        for (path, id, score) in top {
            let (title, heading_path, body): (String, String, String) = text
                .query_row(params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(db_err)?;
            out.push(VectorHit {
                path,
                title,
                heading_path,
                snippet: body.chars().take(SNIPPET_CHARS).collect(),
                score,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Ported from WeKnora `keywords_vector_hybrid_indexer_test.go`.
    #[test]
    fn inline_images_are_removed_and_input_is_capped() {
        let payload = "A".repeat(300);
        for content in [
            format!("before <img src=\"data:image/png;base64,{payload}\"> after"),
            format!("before ![chart](data:image/png;base64,{payload}) after"),
        ] {
            let got = sanitize_for_embedding(&content);
            assert!(!got.contains(&payload) && got.contains("[image]"), "{got}");
            assert!(got.starts_with("before") && got.ends_with("after"));
        }
        let long = sanitize_for_embedding(&"x".repeat(EMBED_MAX_CHARS + 10));
        assert_eq!(long.chars().count(), EMBED_MAX_CHARS);
        assert_eq!(sanitize_for_embedding("普通文字"), "普通文字");
    }

    #[test]
    fn cosine_and_blobs() {
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-9);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-9);
        assert_eq!(
            cosine(&[1.0], &[1.0, 2.0]),
            0.0,
            "different dimensions never match"
        );
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 1.0]), 0.0);
        let v = vec![0.5f32, -1.25, 3.0];
        assert_eq!(from_blob(&to_blob(&v)), v);
        let q = [0.3f32, -2.0, 1.5];
        let qn = q.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
        assert!((cosine_blob(&q, qn, &to_blob(&v)) - cosine(&q, &v)).abs() < 1e-12);
        assert_eq!(cosine_blob(&q, qn, &to_blob(&[1.0])), 0.0, "different dimensions");
    }

    struct Flaky {
        failures: AtomicUsize,
        calls: AtomicUsize,
    }

    impl Embedder for Flaky {
        fn model_id(&self) -> &str {
            "flaky"
        }
        fn embed<'a>(&'a self, texts: &'a [String]) -> BoxFuture<'a, Result<Vec<Vec<f32>>, String>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let fail = self
                .failures
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok();
            let n = texts.len();
            Box::pin(async move {
                if fail {
                    Err("busy".into())
                } else {
                    Ok(vec![vec![1.0]; n])
                }
            })
        }
    }

    #[tokio::test]
    async fn failed_batches_are_retried_until_the_attempts_run_out() {
        let fast = Backoff {
            attempts: 3,
            base: Duration::from_millis(1),
        };
        let texts = vec!["a".to_owned(); EMBED_BATCH + 1];
        let flaky = Flaky {
            failures: AtomicUsize::new(2),
            calls: AtomicUsize::new(0),
        };
        let got = embed_with_backoff(&flaky, &texts, fast).await.unwrap();
        assert_eq!(got.len(), texts.len());
        assert_eq!(
            flaky.calls.load(Ordering::SeqCst),
            4,
            "two retries, then two batches"
        );
        let broken = Flaky {
            failures: AtomicUsize::new(10),
            calls: AtomicUsize::new(0),
        };
        assert!(embed_with_backoff(&broken, &texts, fast).await.is_err());
        assert_eq!(broken.calls.load(Ordering::SeqCst), 3);
    }
}
