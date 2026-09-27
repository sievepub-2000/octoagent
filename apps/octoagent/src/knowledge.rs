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
use oa_kb::{KbProfile, KnowledgeBase};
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

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchArgs {
    /// Words to look for (any language).
    pub query: String,
    /// How many results (default 8).
    #[serde(default)]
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

/// `kb.search`
pub struct KbSearch(pub Arc<KnowledgeBase>);
/// `kb.read`
pub struct KbRead(pub Arc<KnowledgeBase>);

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
        format!(
            "查知识库：{}",
            args.get("query").and_then(|q| q.as_str()).unwrap_or("")
        )
    }
    fn run<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse::<SearchArgs>(args)?;
            let hits = self
                .0
                .search(&args.query, args.top_k.unwrap_or(8).clamp(1, 20))
                .map_err(|e| ToolError::Retryable(e.to_string()))?;
            let list: Vec<serde_json::Value> = hits
                .iter()
                .map(|h| serde_json::json!({ "path": h.path, "title": h.title, "section": h.heading_path, "snippet": h.snippet }))
                .collect();
            let n = list.len();
            Ok(ToolOutput {
                content: serde_json::json!({ "hits": list }).to_string(),
                summary: format!("找到 {n} 条"),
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
        format!(
            "读知识库页面 {}",
            args.get("path").and_then(|q| q.as_str()).unwrap_or("")
        )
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
                summary: "已读取".into(),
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
