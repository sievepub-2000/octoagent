//! `research.search` and `research.verify` as agent tools.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use serde::Deserialize;

use crate::{Catalogue, Research, ResearchError, Verdict};

/// Abstract characters returned per work (the model rarely needs more to judge relevance).
const MAX_ABSTRACT: usize = 600;

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct SearchArgs {
    /// Topic, title words or author names (any language; English finds more).
    pub(crate) query: String,
    /// How many works, 1-25 (default 8).
    #[serde(default)]
    #[schemars(range(min = 1, max = 25))]
    pub(crate) limit: Option<usize>,
    /// Which catalogue to use (default: all).
    #[serde(default)]
    pub(crate) catalogue: Option<Catalogue>,
}

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct VerifyArgs {
    /// One reference exactly as written in the document (with its DOI if it has one).
    pub(crate) citation: String,
}

fn schema<T: schemars::JsonSchema>() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or_default()
}

fn parse<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> Result<T, ToolError> {
    serde_json::from_value(v).map_err(|e| ToolError::InvalidArgs(e.to_string()))
}

fn tool_error(e: ResearchError) -> ToolError {
    ToolError::Retryable(format!(
        "the scholarly catalogues are not available right now: {e}"
    ))
}

fn arg<'a>(args: &'a serde_json::Value, key: &str) -> &'a str {
    args.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

/// The number of works asked for: refused outside 1-25, never clamped into it.
fn search_limit(limit: Option<usize>) -> Result<usize, ToolError> {
    match limit.unwrap_or(8) {
        n @ 1..=crate::MAX_RESULTS => Ok(n),
        n => Err(ToolError::InvalidArgs(format!(
            "limit {n} is out of range: 1-{}",
            crate::MAX_RESULTS
        ))),
    }
}

fn clip(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// `research.search`
pub struct ResearchSearch(pub Arc<Research>);
/// `research.verify`
pub struct ResearchVerify(pub Arc<Research>);

impl Tool for ResearchSearch {
    fn name(&self) -> &'static str {
        "research.search"
    }
    fn description(&self) -> &'static str {
        "Search scholarly literature (OpenAlex and Crossref: journal articles, conference papers, \
         books) and get titles, authors, year, venue, DOI, citation count, abstract and a free \
         full-text link when one exists. Use it to find real sources before citing anything; never \
         invent references. Example: {\"query\":\"Longshan culture pottery\",\"limit\":5}"
    }
    fn schema(&self) -> serde_json::Value {
        schema::<SearchArgs>()
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Network
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf("Searching the literature: {}", &[&clip(arg(args, "query"), 40)])
    }
    fn untrusted(&self) -> bool {
        true
    }
    fn run<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse::<SearchArgs>(args)?;
            let query = args.query.trim();
            if query.is_empty() {
                return Err(ToolError::InvalidArgs("`query` is empty".into()));
            }
            let limit = search_limit(args.limit)?;
            let mut works = self
                .0
                .search(query, limit, args.catalogue.unwrap_or_default())
                .await
                .map_err(tool_error)?;
            for w in &mut works {
                w.abstract_text = w.abstract_text.as_deref().map(|a| clip(a, MAX_ABSTRACT));
            }
            let n = works.len();
            let open = works.iter().filter(|w| w.oa_url.is_some()).count();
            Ok(ToolOutput {
                content: serde_json::json!({ "works": works }).to_string(),
                summary: oa_i18n::tf(
                    "Found {} works, {} with free full text",
                    &[&n.to_string(), &open.to_string()],
                ),
                undo: None,
                snapshot: None,
            })
        })
    }
}

impl Tool for ResearchVerify {
    fn name(&self) -> &'static str {
        "research.verify"
    }
    fn description(&self) -> &'static str {
        "Check one reference against the Crossref DOI registry: whether the work exists and whether \
         its title, year and first author match. Verdicts: verified, mismatch (real DOI, wrong \
         details), uncertain, not_found (probably fabricated). Run it on every reference before it \
         goes into a document, and fix or drop anything that is not verified. Example: \
         {\"citation\":\"LeCun Y, Bengio Y, Hinton G. Deep learning. Nature, 2015. doi:10.1038/nature14539\"}"
    }
    fn schema(&self) -> serde_json::Value {
        schema::<VerifyArgs>()
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Network
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf("Checking a citation: {}", &[&clip(arg(args, "citation"), 40)])
    }
    fn untrusted(&self) -> bool {
        true
    }
    fn run<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse::<VerifyArgs>(args)?;
            if args.citation.trim().is_empty() {
                return Err(ToolError::InvalidArgs("`citation` is empty".into()));
            }
            let v = self.0.verify(&args.citation).await.map_err(tool_error)?;
            let summary = match v.verdict {
                Verdict::Verified => "The citation checks out",
                Verdict::Mismatch => "The citation does not match the registered record",
                Verdict::Uncertain => "Not certain; check it by hand",
                Verdict::NotFound => "Not found; it may be made up",
            };
            let content = serde_json::to_string(&v).map_err(|e| ToolError::Fatal(e.to_string()))?;
            Ok(ToolOutput {
                content,
                summary: oa_i18n::t(summary),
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
    fn a_search_limit_outside_its_range_is_refused() {
        assert_eq!(search_limit(None).ok(), Some(8));
        assert_eq!(search_limit(Some(25)).ok(), Some(25));
        let e = search_limit(Some(100)).unwrap_err().to_string();
        assert!(e.contains("limit 100 is out of range: 1-25"), "{e}");
        assert!(search_limit(Some(0)).is_err());
    }
}
