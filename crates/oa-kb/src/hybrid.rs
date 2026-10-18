//! Hybrid search (W2): full-text (FTS5 trigram) and vector results fused by rank.
//!
//! Follows WeKnora v0.8.2's hybrid retrieval (`service/retriever/composite.go`, `normalizer.go`,
//! `keywords_vector_hybrid_indexer.go`, `knowledgebase_search_fusion.go`; MIT, Copyright (C)
//! 2025 Tencent), reduced to one user and one SQLite file per store: both retrievers draw a
//! pool of 50 pages, vector hits below 0.15 similarity are dropped, and the lists are fused
//! with weighted RRF (k = 60, vector 0.7, keyword 0.3). Without an embedding model, or when the
//! query cannot be embedded in time, the search is the full-text search alone.
//!
//! ```no_run
//! # async fn demo(kb: &oa_kb::KnowledgeBase, embedder: std::sync::Arc<dyn oa_kb::Embedder>) -> Result<(), oa_kb::KbError> {
//! let search = oa_kb::HybridSearch::for_vault(kb.vault(), Some(embedder), oa_kb::HybridConfig::default())?;
//! search.sync(kb.vault(), 800).await?; // embed new and changed pages
//! let hits = search.search("怎么报销差旅费", 8, None).await?;
//! # Ok(()) }
//! ```

use std::{collections::HashMap, sync::Arc, time::Duration};

use crate::{
    Hit, Index, KbError, Vault,
    fusion::{FusionConfig, Retriever, Scored, fuse_or_deduplicate, normalize},
    vectors::{Backoff, Embedder, VectorStore, embed_with_backoff},
};

/// Tuning of [`HybridSearch`]; the defaults are WeKnora's.
#[derive(Clone, Copy, Debug)]
pub struct HybridConfig {
    /// Pages each retriever contributes before fusion (at least the requested count).
    pub pool: usize,
    /// Lowest cosine similarity a vector hit may have.
    pub vector_threshold: f64,
    /// How long the query may take to embed before the search goes on without it.
    pub query_timeout: Duration,
    /// The same when the embedding service has not answered for [`COLD_AFTER`]: it starts on
    /// demand, and its first answer takes seconds (2026-10-18: warm 11-82 ms, cold over 2 s).
    pub cold_query_timeout: Duration,
    pub fusion: FusionConfig,
    /// Retries when embedding pages (queries are embedded once, within `query_timeout`).
    pub backoff: Backoff,
}

impl Default for HybridConfig {
    fn default() -> Self {
        Self {
            pool: 50,
            vector_threshold: 0.15,
            query_timeout: Duration::from_secs(2),
            cold_query_timeout: Duration::from_secs(30),
            fusion: FusionConfig::default(),
            backoff: Backoff::default(),
        }
    }
}

/// What a [`HybridSearch::sync`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncStats {
    /// Pages in the vault.
    pub pages: usize,
    /// Pages embedded (new or changed).
    pub embedded: usize,
    /// Chunks written.
    pub chunks: usize,
    /// Pages whose vectors were dropped because the page is gone.
    pub removed: usize,
}

/// Full-text plus (when an embedder is set) vector search over one knowledge base.
pub struct HybridSearch {
    index: Arc<Index>,
    vectors: Arc<VectorStore>,
    embedder: Option<Arc<dyn Embedder>>,
    config: HybridConfig,
    /// When the embedder last answered.
    warm_at: std::sync::Mutex<Option<std::time::Instant>>,
}

/// An embedder silent this long may have been stopped (on-demand services stop when idle).
pub const COLD_AFTER: Duration = Duration::from_secs(5 * 60);

impl HybridSearch {
    /// Searches with the given stores.
    #[must_use]
    pub fn new(
        index: Arc<Index>,
        vectors: Arc<VectorStore>,
        embedder: Option<Arc<dyn Embedder>>,
        config: HybridConfig,
    ) -> Self {
        Self {
            index,
            vectors,
            embedder,
            config,
            warm_at: std::sync::Mutex::new(None),
        }
    }

    fn is_warm(&self) -> bool {
        self.warm_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some_and(|at| at.elapsed() < COLD_AFTER)
    }

    fn mark_warm(&self) {
        *self
            .warm_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::time::Instant::now());
    }

    /// The query timeout for now: the short one while the embedder answers, else the cold one.
    fn query_timeout(&self) -> Duration {
        if self.is_warm() {
            self.config.query_timeout
        } else {
            self.config.cold_query_timeout
        }
    }

    /// Wakes the embedding service (one short embedding) so the next search is not the slow
    /// first one. Call it in the background when a task starts; true when the embedder answered.
    pub async fn warm_up(&self) -> bool {
        let Some(embedder) = &self.embedder else {
            return false;
        };
        if self.is_warm() {
            return true;
        }
        let once = Backoff {
            attempts: 1,
            ..self.config.backoff
        };
        let started = std::time::Instant::now();
        let texts = ["warm-up".to_owned()];
        match tokio::time::timeout(
            self.config.cold_query_timeout,
            embed_with_backoff(embedder.as_ref(), &texts, once),
        )
        .await
        {
            Ok(Ok(_)) => {
                self.mark_warm();
                tracing::info!(ms = started.elapsed().as_millis(), "embedding service ready");
                true
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "warming the embedding service failed");
                false
            }
            Err(_) => {
                tracing::warn!("warming the embedding service timed out");
                false
            }
        }
    }

    /// Opens the full-text index and the vector store of `vault`.
    pub fn for_vault(
        vault: &Vault,
        embedder: Option<Arc<dyn Embedder>>,
        config: HybridConfig,
    ) -> Result<Self, KbError> {
        let index = Index::open(&vault.managed_dir().join(".octoagent").join("index.db"))?;
        let vectors = VectorStore::open(&VectorStore::path_for(vault))?;
        Ok(Self::new(Arc::new(index), Arc::new(vectors), embedder, config))
    }

    /// Whether searches use vectors.
    #[must_use]
    pub fn semantic(&self) -> bool {
        self.embedder.is_some()
    }

    /// Embeds pages that are new or changed (or were embedded by another model) and drops the
    /// vectors of pages that are gone. Without an embedder it does nothing.
    pub async fn sync(&self, vault: &Vault, chunk_chars: usize) -> Result<SyncStats, KbError> {
        let Some(embedder) = &self.embedder else {
            return Ok(SyncStats::default());
        };
        let pages = vault.list_pages(None)?;
        let mut stats = SyncStats {
            pages: pages.len(),
            ..SyncStats::default()
        };
        for rel in &pages {
            let text = vault.read_page(rel, usize::MAX)?;
            if !self.vectors.needs_update(rel, &text, embedder.model_id())? {
                continue;
            }
            stats.chunks += self
                .vectors
                .index_page(rel, &text, chunk_chars, embedder.as_ref(), self.config.backoff)
                .await?;
            stats.embedded += 1;
        }
        let present: std::collections::HashSet<String> = pages.iter().map(|p| p.replace('\\', "/")).collect();
        for stale in self.vectors.paths()?.into_iter().filter(|p| !present.contains(p)) {
            self.vectors.remove_page(&stale)?;
            stats.removed += 1;
        }
        Ok(stats)
    }

    /// Re-embeds one page now (after it was written); a no-op without an embedder.
    pub async fn update_page(&self, rel: &str, markdown: &str, chunk_chars: usize) -> Result<(), KbError> {
        if let Some(embedder) = &self.embedder
            && self.vectors.needs_update(rel, markdown, embedder.model_id())?
        {
            self.vectors
                .index_page(rel, markdown, chunk_chars, embedder.as_ref(), self.config.backoff)
                .await?;
        }
        Ok(())
    }

    /// Drops the vectors of a deleted page.
    pub fn remove_page(&self, rel: &str) -> Result<(), KbError> {
        self.vectors.remove_page(rel)
    }

    /// The `top_k` best pages for `query`. Scores are fused RRF scores when both retrievers
    /// found something, else the one retriever's score scaled to `[0, 1]`.
    pub async fn search(&self, query: &str, top_k: usize, folder: Option<&str>) -> Result<Vec<Hit>, KbError> {
        if query.trim().is_empty() || top_k == 0 {
            return Ok(Vec::new());
        }
        let pool = self.config.pool.max(top_k);
        let keyword_hits = self.index.search(query, pool, folder)?;
        let vector_hits = self.vector_hits(query, pool, folder).await;
        // A page found by both keeps the full-text snippet, which marks the match.
        let snippets: HashMap<&str, &Hit> = keyword_hits.iter().map(|h| (h.path.as_str(), h)).collect();
        let keyword: Vec<Scored<Hit>> = keyword_hits
            .iter()
            .map(|h| Scored {
                id: h.path.clone(),
                score: normalize(f64::from(h.score), Retriever::Keyword),
                item: h.clone(),
            })
            .collect();
        let fused = fuse_or_deduplicate(vector_hits, keyword, &self.config.fusion);
        Ok(fused
            .into_iter()
            .take(top_k)
            .map(|s| {
                let mut hit = snippets.get(s.id.as_str()).map_or(s.item, |k| (*k).clone());
                hit.score = s.score as f32;
                hit
            })
            .collect())
    }

    async fn vector_hits(&self, query: &str, pool: usize, folder: Option<&str>) -> Vec<Scored<Hit>> {
        let Some(embedder) = &self.embedder else {
            return Vec::new();
        };
        let once = Backoff {
            attempts: 1,
            ..self.config.backoff
        };
        let texts = [crate::vectors::sanitize_for_embedding(query)];
        let embedded = tokio::time::timeout(
            self.query_timeout(),
            embed_with_backoff(embedder.as_ref(), &texts, once),
        )
        .await;
        let vector = match embedded {
            Ok(Ok(mut v)) if !v.is_empty() => {
                self.mark_warm();
                v.swap_remove(0)
            }
            Ok(Ok(_)) => return Vec::new(),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "query embedding failed; full-text search only");
                return Vec::new();
            }
            Err(_) => {
                tracing::warn!("query embedding timed out; full-text search only");
                return Vec::new();
            }
        };
        match self.vectors.search(
            &vector,
            embedder.model_id(),
            pool,
            self.config.vector_threshold,
            folder,
        ) {
            Ok(hits) => hits
                .into_iter()
                .map(|h| Scored {
                    id: h.path.clone(),
                    score: h.score,
                    item: Hit {
                        path: h.path,
                        title: h.title,
                        heading_path: h.heading_path,
                        snippet: h.snippet,
                        score: h.score as f32,
                    },
                })
                .collect(),
            Err(e) => {
                tracing::warn!(error = %e, "vector search failed; full-text search only");
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;
    use crate::{KbProfile, KnowledgeBase, vectors::BoxFuture};

    /// Maps text onto concept axes, so paraphrases that share no words still land close.
    struct Concepts {
        model: &'static str,
        axes: Vec<Vec<&'static str>>,
        calls: AtomicUsize,
        down: AtomicBool,
    }

    impl Concepts {
        fn new(axes: Vec<Vec<&'static str>>) -> Arc<Self> {
            Arc::new(Self {
                model: "concepts-1",
                axes,
                calls: AtomicUsize::new(0),
                down: AtomicBool::new(false),
            })
        }
    }

    impl Embedder for Concepts {
        fn model_id(&self) -> &str {
            self.model
        }
        fn embed<'a>(&'a self, texts: &'a [String]) -> BoxFuture<'a, Result<Vec<Vec<f32>>, String>> {
            self.calls.fetch_add(texts.len(), Ordering::SeqCst);
            let down = self.down.load(Ordering::SeqCst);
            let out = texts
                .iter()
                .map(|t| {
                    let mut v: Vec<f32> = self
                        .axes
                        .iter()
                        .map(|words| {
                            if words.iter().any(|w| t.contains(w)) {
                                1.0
                            } else {
                                0.0
                            }
                        })
                        .collect();
                    v.push(0.05);
                    v
                })
                .collect();
            Box::pin(async move { if down { Err("offline".into()) } else { Ok(out) } })
        }
    }

    fn kb_with_pages(dir: &std::path::Path) -> KnowledgeBase {
        let kb = KnowledgeBase::create(dir, KbProfile::default_for("测试")).unwrap();
        for (rel, text) in [
            (
                "wiki/差旅报销.md",
                "# 差旅报销\n\n出差回来五个工作日内提交发票，经部门负责人签字后交财务。",
            ),
            (
                "wiki/数据库.md",
                "# 数据库\n\n生产环境使用 PostgreSQL 17，部署在法兰克福机房。",
            ),
            (
                "wiki/年假.md",
                "# 年假\n\n入职满一年享有五天带薪休假，需提前一周申请。",
            ),
        ] {
            kb.write_wiki_page(rel, text).unwrap();
        }
        kb
    }

    fn axes() -> Vec<Vec<&'static str>> {
        vec![
            vec!["报销", "发票", "差旅", "出差", "费用"],
            vec!["数据库", "PostgreSQL", "MySQL"],
            vec!["年假", "休假", "请假"],
        ]
    }

    /// An embedder that is slow until it has answered once (an on-demand service starting).
    struct SlowStart(Arc<Concepts>, AtomicBool);

    impl Embedder for SlowStart {
        fn model_id(&self) -> &str {
            self.0.model_id()
        }
        fn embed<'a>(&'a self, texts: &'a [String]) -> BoxFuture<'a, Result<Vec<Vec<f32>>, String>> {
            Box::pin(async move {
                if !self.1.swap(true, Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                self.0.embed(texts).await
            })
        }
    }

    #[tokio::test]
    async fn the_first_query_after_idle_waits_for_the_starting_service() {
        let dir = tempfile::tempdir().unwrap();
        let kb = kb_with_pages(dir.path());
        let concepts = Concepts::new(axes());
        let search =
            HybridSearch::for_vault(kb.vault(), Some(concepts.clone()), HybridConfig::default()).unwrap();
        search.sync(kb.vault(), 800).await.unwrap();
        let config = HybridConfig {
            query_timeout: Duration::from_millis(50),
            cold_query_timeout: Duration::from_secs(5),
            ..HybridConfig::default()
        };
        let slow = Arc::new(SlowStart(concepts, AtomicBool::new(false)));
        let search = HybridSearch::for_vault(kb.vault(), Some(slow.clone()), config).unwrap();
        // Cold: the slow first answer is waited for, so the meaning-only match is found.
        let hits = search.search("怎么请假", 5, None).await.unwrap();
        assert_eq!(
            hits.first().map(|h| h.path.as_str()),
            Some("wiki/年假.md"),
            "{hits:?}"
        );
        assert!(search.is_warm());
        // A warm-up on a warm service does not embed again.
        assert!(search.warm_up().await);
    }

    #[tokio::test]
    async fn warming_up_wakes_the_service() {
        let dir = tempfile::tempdir().unwrap();
        let kb = kb_with_pages(dir.path());
        let slow = Arc::new(SlowStart(Concepts::new(axes()), AtomicBool::new(false)));
        let search = HybridSearch::for_vault(kb.vault(), Some(slow), HybridConfig::default()).unwrap();
        assert!(!search.is_warm());
        assert!(search.warm_up().await);
        assert!(search.is_warm());
        let none = HybridSearch::for_vault(kb.vault(), None, HybridConfig::default()).unwrap();
        assert!(!none.warm_up().await);
    }

    #[tokio::test]
    async fn paraphrases_are_found_through_vectors_and_exact_words_still_rank() {
        let dir = tempfile::tempdir().unwrap();
        let kb = kb_with_pages(dir.path());
        let embedder = Concepts::new(axes());
        let search =
            HybridSearch::for_vault(kb.vault(), Some(embedder.clone()), HybridConfig::default()).unwrap();
        let stats = search.sync(kb.vault(), 800).await.unwrap();
        assert!(stats.embedded >= 3 && stats.removed == 0, "{stats:?}");

        // "请假" shares no trigram with the page, only its meaning.
        let lexical = kb.search("怎么请假", 5).unwrap();
        assert!(
            lexical.iter().all(|h| !h.path.ends_with("年假.md")),
            "{lexical:?}"
        );
        let hits = search.search("怎么请假", 5, None).await.unwrap();
        assert_eq!(
            hits.first().map(|h| h.path.as_str()),
            Some("wiki/年假.md"),
            "{hits:?}"
        );

        // Found by both retrievers: first, with the full-text snippet.
        let hits = search.search("PostgreSQL 数据库", 5, None).await.unwrap();
        assert_eq!(hits[0].path, "wiki/数据库.md");
        assert!(hits[0].snippet.contains('«'), "{}", hits[0].snippet);
        assert!(hits[0].score > 0.0 && hits[0].score < 1.0);

        let none = search.search("怎么请假", 5, Some("raw")).await.unwrap();
        assert!(
            none.is_empty(),
            "folder filter applies to both retrievers: {none:?}"
        );
    }

    #[tokio::test]
    async fn sync_skips_unchanged_pages_and_forgets_deleted_ones() {
        let dir = tempfile::tempdir().unwrap();
        let kb = kb_with_pages(dir.path());
        let embedder = Concepts::new(axes());
        let search =
            HybridSearch::for_vault(kb.vault(), Some(embedder.clone()), HybridConfig::default()).unwrap();
        search.sync(kb.vault(), 800).await.unwrap();
        let calls = embedder.calls.load(Ordering::SeqCst);
        let again = search.sync(kb.vault(), 800).await.unwrap();
        assert_eq!((again.embedded, again.chunks), (0, 0));
        assert_eq!(embedder.calls.load(Ordering::SeqCst), calls);

        kb.write_wiki_page("wiki/年假.md", "# 年假\n\n满一年五天，满十年十天。")
            .unwrap();
        std::fs::remove_file(kb.vault().managed_dir().join("wiki/差旅报销.md")).unwrap();
        let changed = search.sync(kb.vault(), 800).await.unwrap();
        assert_eq!((changed.embedded, changed.removed), (1, 1), "{changed:?}");
        assert!(
            !search
                .vectors
                .paths()
                .unwrap()
                .contains(&"wiki/差旅报销.md".to_owned())
        );
    }

    #[tokio::test]
    async fn without_a_model_or_when_it_fails_the_search_is_full_text_only() {
        let dir = tempfile::tempdir().unwrap();
        let kb = kb_with_pages(dir.path());
        let plain = HybridSearch::for_vault(kb.vault(), None, HybridConfig::default()).unwrap();
        assert!(!plain.semantic());
        assert_eq!(plain.sync(kb.vault(), 800).await.unwrap(), SyncStats::default());
        let hits = plain.search("PostgreSQL", 5, None).await.unwrap();
        let fts = kb.search("PostgreSQL", 5).unwrap();
        assert_eq!(
            hits.iter().map(|h| &h.path).collect::<Vec<_>>(),
            fts.iter().map(|h| &h.path).collect::<Vec<_>>()
        );
        assert!(
            hits.iter().all(|h| h.score <= 1.0),
            "keyword-only scores are rescaled"
        );

        let embedder = Concepts::new(axes());
        let search =
            HybridSearch::for_vault(kb.vault(), Some(embedder.clone()), HybridConfig::default()).unwrap();
        search.sync(kb.vault(), 800).await.unwrap();
        embedder.down.store(true, Ordering::SeqCst);
        let hits = search.search("PostgreSQL", 5, None).await.unwrap();
        assert_eq!(hits.first().map(|h| h.path.as_str()), Some("wiki/数据库.md"));
        assert!(search.search("怎么请假", 5, None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_new_model_re_embeds_everything_and_old_vectors_are_not_compared() {
        let dir = tempfile::tempdir().unwrap();
        let kb = kb_with_pages(dir.path());
        let first = Concepts::new(axes());
        let search = HybridSearch::for_vault(kb.vault(), Some(first), HybridConfig::default()).unwrap();
        search.sync(kb.vault(), 800).await.unwrap();
        let second = Arc::new(Concepts {
            model: "concepts-2",
            axes: axes(),
            calls: AtomicUsize::new(0),
            down: AtomicBool::new(false),
        });
        let other =
            HybridSearch::for_vault(kb.vault(), Some(second.clone()), HybridConfig::default()).unwrap();
        assert!(
            other.search("怎么请假", 5, None).await.unwrap().is_empty(),
            "no vectors of this model yet"
        );
        let stats = other.sync(kb.vault(), 800).await.unwrap();
        assert_eq!(stats.embedded, stats.pages);
        assert_eq!(
            other
                .search("怎么请假", 5, None)
                .await
                .unwrap()
                .first()
                .map(|h| h.path.as_str()),
            Some("wiki/年假.md")
        );
    }
}
