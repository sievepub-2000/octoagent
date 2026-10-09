//! The local knowledge base (Knowledge base page + agent tools; 2026-09-26).
//!
//! One default vault under `data\kb\` (Markdown pages + a trigram full-text index, `oa-kb`). The
//! user adds files, links or the open document on the Knowledge base page; the agent looks things
//! up with `kb.search` and reads a page with `kb.read`. This is the local half of the approved
//! WeKnora plan (docs/调研-ECC-Cordis-WeKnora整合-2026-09-26.md): it works with no sidecar at all.

use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use oa_kb::{Embedder, HybridConfig, HybridSearch, KbProfile, KnowledgeBase};
use serde::Deserialize;

/// Characters of a page returned by `kb.read`.
const MAX_PAGE: usize = 20_000;

/// Open the default knowledge base, creating it the first time.
pub fn open_default(root: &Path) -> Option<Arc<KnowledgeBase>> {
    let opened =
        if root.join(".octoagent").exists() || root.join("wiki").exists() || root.join("raw").exists() {
            KnowledgeBase::open(root)
        } else {
            let _ = std::fs::create_dir_all(root);
            KnowledgeBase::create(root, KbProfile::default_for("OctoAgent"))
        };
    match opened {
        Ok(kb) => Some(Arc::new(kb)),
        Err(e) => {
            tracing::warn!(error = %e, root = %root.display(), "knowledge base unavailable");
            None
        }
    }
}

/// The knowledge base's embedding model (`kb.embedding_profile`) for its vector search.
pub struct KbEmbedder(pub oa_llm::ModelConfig);

impl Embedder for KbEmbedder {
    fn model_id(&self) -> &str {
        &self.0.model
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> oa_kb::vectors::BoxFuture<'a, Result<Vec<Vec<f32>>, String>> {
        Box::pin(async move {
            oa_llm::embeddings::embed(&self.0, texts)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

/// Converters for imports: the built-in ones, and on Windows OCR for scanned PDF pages (E2).
pub fn converters() -> oa_kb::Converters {
    let converters = oa_kb::Converters::builtin();
    #[cfg(windows)]
    let converters = converters.with_pdf_ocr(Arc::new(|pdf: &[u8], pages: &[usize]| {
        oa_platform_windows::ocr::ocr_pdf_pages(pdf, pages)
    }));
    converters
}

/// Search over `kb`: full text, plus vectors when an embedding model is chosen (W2).
pub fn hybrid(kb: &KnowledgeBase, embedding: Option<oa_llm::ModelConfig>) -> Option<Arc<HybridSearch>> {
    let embedder = embedding.map(|c| Arc::new(KbEmbedder(c)) as Arc<dyn Embedder>);
    HybridSearch::for_vault(kb.vault(), embedder, HybridConfig::default())
        .map(Arc::new)
        .map_err(|e| tracing::warn!(error = %e, "knowledge base vector search unavailable"))
        .ok()
}

/// Embed new and changed pages in the background; one run at a time, a later request waits
/// for the running one and then finds little left to do.
pub fn sync_in_background(kb: Arc<KnowledgeBase>, search: Arc<HybridSearch>) {
    static RUNNING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if !search.semantic() {
        return;
    }
    std::thread::spawn(move || {
        let _one = RUNNING.lock();
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())
            .and_then(|rt| {
                rt.block_on(search.sync(kb.vault(), kb.chunk_chars()))
                    .map_err(|e| e.to_string())
            });
        match result {
            Ok(stats) => tracing::info!(?stats, "knowledge base vectors up to date"),
            Err(e) => tracing::warn!(error = %e, "embedding the knowledge base failed"),
        }
    });
}

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchArgs {
    /// Words to look for (any language).
    pub query: String,
    /// How many results, 1-20 (default 8).
    #[serde(default)]
    #[schemars(range(min = 1, max = 20))]
    pub top_k: Option<usize>,
}

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub struct ReadArgs {
    /// Page path from a kb.search result.
    pub path: String,
}

fn schema<T: schemars::JsonSchema>() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or_default()
}

fn parse<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> Result<T, ToolError> {
    serde_json::from_value(v).map_err(|e| ToolError::InvalidArgs(e.to_string()))
}

/// `kb.search`'s `top_k`: refused outside 1-20, never clamped into it.
fn top_k_of(top_k: Option<usize>) -> Result<usize, ToolError> {
    match top_k.unwrap_or(8) {
        n @ 1..=20 => Ok(n),
        n => Err(ToolError::InvalidArgs(format!("top_k {n} is out of range: 1-20"))),
    }
}

/// `kb.search`: hybrid when `hybrid` is set, else full text.
pub struct KbSearch {
    pub kb: Arc<KnowledgeBase>,
    pub hybrid: Option<Arc<HybridSearch>>,
}
/// `kb.read`
pub struct KbRead(pub Arc<KnowledgeBase>);
/// `kb.lint`: the wiki health report (W3).
pub struct KbLint(pub Arc<KnowledgeBase>);

/// Findings listed by `kb.lint`; the rest are counted.
const MAX_FINDINGS: usize = 60;

impl Tool for KbSearch {
    fn name(&self) -> &'static str {
        "kb.search"
    }
    fn description(&self) -> &'static str {
        "Search the user's knowledge base (their own documents, notes and saved web pages) and get \
         the best matching passages with page paths. Use it when the user's materials may answer \
         the question or should inform what you write. Example: {\"query\":\"年度预算 审批流程\"}"
    }
    fn schema(&self) -> serde_json::Value {
        schema::<SearchArgs>()
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf(
            "Searching the knowledge base: {}",
            &[args.get("query").and_then(|q| q.as_str()).unwrap_or("")],
        )
    }
    fn untrusted(&self) -> bool {
        // Imported files may come from anywhere.
        true
    }
    fn run<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse::<SearchArgs>(args)?;
            let top_k = top_k_of(args.top_k)?;
            let hits = match &self.hybrid {
                Some(hybrid) => hybrid.search(&args.query, top_k, None).await,
                None => self.kb.search(&args.query, top_k),
            }
            .map_err(|e| ToolError::Retryable(e.to_string()))?;
            let list: Vec<serde_json::Value> = hits
                .iter()
                .map(|h| serde_json::json!({ "path": h.path, "title": h.title, "section": h.heading_path, "snippet": h.snippet }))
                .collect();
            let n = list.len();
            Ok(ToolOutput {
                content: serde_json::json!({ "hits": list }).to_string(),
                summary: oa_i18n::tf("Found {}", &[&n.to_string()]),
                undo: None,
                snapshot: None,
            })
        })
    }
}

impl Tool for KbLint {
    fn name(&self) -> &'static str {
        "kb.lint"
    }
    fn description(&self) -> &'static str {
        "Check the health of the knowledge base wiki: links to missing pages, pages nothing links \
         to, pages without sources, mentions of another page without a link, near-empty pages and \
         pages that may cover the same subject. Returns a 0-100 score and the findings. Example: {}"
    }
    fn schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, _args: &serde_json::Value) -> String {
        oa_i18n::t("Checking the knowledge base")
    }
    fn untrusted(&self) -> bool {
        true
    }
    fn run<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        _args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let kb = Arc::clone(&self.0);
            let report = tokio::task::spawn_blocking(move || oa_kb::health(kb.vault()))
                .await
                .map_err(|e| ToolError::Retryable(e.to_string()))?
                .map_err(|e| ToolError::Retryable(e.to_string()))?;
            let shown: Vec<&oa_kb::HealthIssue> = report.issues.iter().take(MAX_FINDINGS).collect();
            Ok(ToolOutput {
                content: serde_json::json!({
                    "score": report.score,
                    "pages": report.pages,
                    "links": report.links,
                    "summary": report.summary,
                    "findings": shown,
                    "not_listed": report.issues.len().saturating_sub(MAX_FINDINGS),
                })
                .to_string(),
                summary: oa_i18n::tf(
                    "Score {}, {} issues",
                    &[&report.score.to_string(), &report.issues.len().to_string()],
                ),
                undo: None,
                snapshot: None,
            })
        })
    }
}

impl Tool for KbRead {
    fn name(&self) -> &'static str {
        "kb.read"
    }
    fn description(&self) -> &'static str {
        "Read one page of the knowledge base (path from kb.search). Example: {\"path\":\"raw/2026/budget.md\"}"
    }
    fn schema(&self) -> serde_json::Value {
        schema::<ReadArgs>()
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf(
            "Reading the knowledge base page {}",
            &[args.get("path").and_then(|q| q.as_str()).unwrap_or("")],
        )
    }
    fn untrusted(&self) -> bool {
        true
    }
    fn run<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse::<ReadArgs>(args)?;
            if args.path.contains("..") {
                return Err(ToolError::InvalidArgs("`..` is not allowed".into()));
            }
            let text = self
                .0
                .read_page(&args.path, MAX_PAGE)
                .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
            Ok(ToolOutput {
                content: text,
                summary: oa_i18n::t("Read"),
                undo: None,
                snapshot: None,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_top_k_outside_its_range_is_refused() {
        assert_eq!(top_k_of(None).ok(), Some(8));
        assert_eq!(top_k_of(Some(20)).ok(), Some(20));
        assert!(top_k_of(Some(100)).is_err_and(|e| e.to_string().contains("1-20")));
        assert!(top_k_of(Some(0)).is_err());
    }

    #[test]
    fn the_default_vault_is_created_searched_and_read() {
        let root = std::env::temp_dir().join(format!("oa-kb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let kb = open_default(&root).expect("kb");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let status = rt
            .block_on(kb.ingest_simple(oa_kb::Source::Text {
                title: "预算制度".into(),
                markdown: "# 预算制度\n\n年度预算由财务部汇总，总经理审批。".into(),
                origin: "test".into(),
            }))
            .expect("ingest");
        assert!(matches!(status, oa_kb::IngestStatus::Stored { .. }), "{status:?}");
        let hits = kb.search("总经理审批", 5).expect("search");
        assert!(!hits.is_empty(), "the Chinese phrase is found");
        let page = kb.read_page(&hits[0].path, 1000).expect("read");
        assert!(page.contains("年度预算"));
        // Reopening finds the same vault.
        drop(kb);
        assert!(open_default(&root).is_some());
        let _ = std::fs::remove_dir_all(&root);
    }
}
