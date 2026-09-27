//! Scholarly research for the agent (S3 in `docs/调研-办公能力生态整合-2026-09-26.md`).
//!
//! * `research.search` looks works up in OpenAlex (rich metadata, open-access links) and Crossref
//!   (the DOI registry), and fills in missing open-access links from Unpaywall.
//! * `research.verify` checks a citation the model (or the user) wrote against the DOI registry,
//!   so fabricated or garbled references are caught before they land in a document.
//!
//! Every call goes to a public scholarly API, so the tools are `Risk::Network` and the app only
//! registers them when the user has turned research on in Settings (off by default). No Python or
//! Node runtime is involved: the three HTTP APIs are called directly.

mod crossref;
mod openalex;
mod tools;
mod unpaywall;
mod verify;

use std::time::Duration;

use serde::Serialize;

pub use tools::{ResearchSearch, ResearchVerify};
pub use verify::{Verdict, Verification};

/// Default endpoints; tests point these at a local server.
pub const OPENALEX_BASE: &str = "https://api.openalex.org";
pub const CROSSREF_BASE: &str = "https://api.crossref.org";
pub const UNPAYWALL_BASE: &str = "https://api.unpaywall.org";

/// Where a record came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkSource {
    OpenAlex,
    Crossref,
}

/// One scholarly work, normalised across sources.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Work {
    pub title: String,
    pub authors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    /// Journal, conference or book the work appeared in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub venue: Option<String>,
    /// Bare lower-case DOI (`10.1000/xyz`), never a URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    /// Landing page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Free full text (PDF or HTML), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oa_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cited_by: Option<u64>,
    #[serde(rename = "abstract", skip_serializing_if = "Option::is_none")]
    pub abstract_text: Option<String>,
    pub source: WorkSource,
}

/// Failure talking to a scholarly API.
#[derive(Debug, thiserror::Error)]
pub enum ResearchError {
    #[error("network error: {0}")]
    Network(String),
    #[error("{service} answered HTTP {status}")]
    Status { service: &'static str, status: u16 },
    #[error("unexpected response from {service}: {detail}")]
    Parse { service: &'static str, detail: String },
}

/// Settings for the research client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResearchConfig {
    /// Contact e-mail. OpenAlex and Crossref route requests that carry one to their faster "polite"
    /// pools; Unpaywall requires it, so open-access lookup is skipped without one.
    pub mailto: Option<String>,
    /// Explicit proxy URL; `None` uses the system proxy.
    pub proxy: Option<String>,
    pub timeout: Duration,
    /// OpenAlex API key. Without one OpenAlex allows roughly a hundred searches a day.
    pub openalex_api_key: Option<String>,
    /// Longest wait honoured from a `Retry-After` before the one retry of a rate-limited call.
    pub retry_wait_cap: Duration,
    pub openalex_base: String,
    pub crossref_base: String,
    pub unpaywall_base: String,
}

impl Default for ResearchConfig {
    fn default() -> Self {
        Self {
            mailto: None,
            proxy: None,
            timeout: Duration::from_secs(20),
            openalex_api_key: None,
            retry_wait_cap: Duration::from_secs(10),
            openalex_base: OPENALEX_BASE.into(),
            crossref_base: CROSSREF_BASE.into(),
            unpaywall_base: UNPAYWALL_BASE.into(),
        }
    }
}

/// Which catalogues `search` consults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Catalogue {
    /// OpenAlex, then Crossref for anything OpenAlex did not return; the merged list is ranked by
    /// how closely each title matches the query and how often the work is cited.
    #[default]
    All,
    OpenAlex,
    Crossref,
}

/// Client for the three scholarly APIs.
pub struct Research {
    http: reqwest::Client,
    cfg: ResearchConfig,
}

/// Open-access lookups per search (each is one Unpaywall request).
const MAX_OA_LOOKUPS: usize = 5;

impl Research {
    pub fn new(cfg: ResearchConfig) -> Result<Self, ResearchError> {
        let agent = match &cfg.mailto {
            Some(m) => format!("OctoAgent/{} (mailto:{m})", env!("CARGO_PKG_VERSION")),
            None => format!("OctoAgent/{}", env!("CARGO_PKG_VERSION")),
        };
        let mut builder = reqwest::Client::builder()
            .user_agent(agent)
            .connect_timeout(Duration::from_secs(10))
            .timeout(cfg.timeout);
        if let Some(p) = &cfg.proxy {
            let proxy =
                reqwest::Proxy::all(p).map_err(|e| ResearchError::Network(format!("invalid proxy: {e}")))?;
            builder = builder.proxy(proxy);
        }
        let http = builder
            .build()
            .map_err(|e| ResearchError::Network(format!("http client: {e}")))?;
        Ok(Self { http, cfg })
    }

    pub fn config(&self) -> &ResearchConfig {
        &self.cfg
    }

    /// Searches for works matching `query`; at most `limit` results, OpenAlex hits first.
    pub async fn search(
        &self,
        query: &str,
        limit: usize,
        catalogue: Catalogue,
    ) -> Result<Vec<Work>, ResearchError> {
        let limit = limit.clamp(1, 25);
        let mut works: Vec<Work> = Vec::new();
        let mut first_error = None;
        if matches!(catalogue, Catalogue::All | Catalogue::OpenAlex) {
            match openalex::search(self, query, limit).await {
                Ok(found) => works.extend(found),
                Err(e) if catalogue == Catalogue::All => {
                    tracing::warn!(error = %e, "OpenAlex search failed; falling back to Crossref");
                    first_error = Some(e);
                }
                Err(e) => return Err(e),
            }
        }
        if matches!(catalogue, Catalogue::All | Catalogue::Crossref) && works.len() < limit {
            match crossref::search(self, query, limit).await {
                Ok(found) => {
                    for w in found {
                        let dup = w.doi.is_some() && works.iter().any(|seen| seen.doi == w.doi);
                        if !dup && works.len() < limit {
                            works.push(w);
                        }
                    }
                }
                Err(e) => {
                    if works.is_empty() {
                        return Err(first_error.unwrap_or(e));
                    }
                    tracing::warn!(error = %e, "Crossref search failed; returning OpenAlex results only");
                }
            }
        }
        if catalogue == Catalogue::All {
            rerank(query, &mut works);
        }
        self.fill_open_access(&mut works).await;
        Ok(works)
    }

    /// Looks one DOI up in Crossref. `Ok(None)` when the DOI is not registered.
    pub async fn by_doi(&self, doi: &str) -> Result<Option<Work>, ResearchError> {
        crossref::by_doi(self, doi).await
    }

    /// Crossref's citation matcher: the registry's best candidates for a free-text reference.
    pub async fn match_citation(&self, citation: &str, rows: usize) -> Result<Vec<Work>, ResearchError> {
        crossref::bibliographic(self, citation, rows).await
    }

    /// Checks a free-text citation against the DOI registry.
    pub async fn verify(&self, citation: &str) -> Result<Verification, ResearchError> {
        verify::verify(self, citation).await
    }

    /// Adds Unpaywall links to works that have a DOI but no free full text yet.
    async fn fill_open_access(&self, works: &mut [Work]) {
        let Some(email) = self.cfg.mailto.clone() else {
            return;
        };
        let wanted: Vec<(usize, String)> = works
            .iter()
            .enumerate()
            .filter(|(_, w)| w.oa_url.is_none())
            .filter_map(|(i, w)| w.doi.clone().map(|d| (i, d)))
            .take(MAX_OA_LOOKUPS)
            .collect();
        let lookups = wanted
            .iter()
            .map(|(_, doi)| unpaywall::best_oa_url(self, doi, &email));
        let found = futures_util::future::join_all(lookups).await;
        for ((i, _), url) in wanted.iter().zip(found) {
            match url {
                Ok(Some(u)) => {
                    if let Some(w) = works.get_mut(*i) {
                        w.oa_url = Some(u);
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::debug!(error = %e, "Unpaywall lookup failed"),
            }
        }
    }

    /// GET `url` and parse JSON. `Ok(None)` on 404. A rate-limited call (HTTP 429) is retried
    /// once, after the `Retry-After` wait (at most [`ResearchConfig::retry_wait_cap`]).
    async fn get_json(
        &self,
        service: &'static str,
        url: url::Url,
    ) -> Result<Option<serde_json::Value>, ResearchError> {
        let mut resp = self.send(url.clone()).await?;
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let wait = retry_after(
                resp.headers().get(reqwest::header::RETRY_AFTER),
                self.cfg.retry_wait_cap,
            );
            tracing::info!(service, ?wait, "rate limited; retrying once");
            tokio::time::sleep(wait).await;
            resp = self.send(url).await?;
        }
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(ResearchError::Status {
                service,
                status: status.as_u16(),
            });
        }
        let value = resp
            .json::<serde_json::Value>()
            .await
            .map_err(|e| ResearchError::Parse {
                service,
                detail: e.to_string(),
            })?;
        Ok(Some(value))
    }
}

impl Research {
    async fn send(&self, url: url::Url) -> Result<reqwest::Response, ResearchError> {
        self.http
            .get(url)
            .send()
            .await
            .map_err(|e| ResearchError::Network(e.to_string()))
    }
}

/// The wait a `Retry-After` header asks for: delay-seconds, capped. An HTTP date or a missing
/// header means two seconds (also capped).
fn retry_after(header: Option<&reqwest::header::HeaderValue>, cap: Duration) -> Duration {
    let asked = header
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(Duration::from_secs(2), Duration::from_secs);
    asked.min(cap)
}

/// Lower-case words of `s`; runs of CJK characters become character pairs, so Chinese titles
/// compare too.
fn words(s: &str) -> std::collections::HashSet<String> {
    let is_cjk =
        |c: char| matches!(c as u32, 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF);
    let mut out = std::collections::HashSet::new();
    for run in s.split(|c: char| !c.is_alphanumeric()).filter(|r| !r.is_empty()) {
        let lower = run.to_lowercase();
        let chars: Vec<char> = lower.chars().collect();
        if chars.iter().any(|c| is_cjk(*c)) && chars.len() > 1 {
            out.extend(chars.windows(2).map(|w| w.iter().collect::<String>()));
        } else {
            out.insert(lower);
        }
    }
    out
}

/// Orders works by 0.7 × title similarity (Jaccard of the words) + 0.3 × citations (log-scaled
/// against the most cited), keeping the catalogue order on ties. A search that is a paper's title
/// then puts that paper first, not a recent work that borrows the title.
fn rerank(query: &str, works: &mut Vec<Work>) {
    let q = words(query);
    if q.is_empty() || works.len() < 2 {
        return;
    }
    let max_cited = works.iter().filter_map(|w| w.cited_by).max().unwrap_or(0);
    let score = |w: &Work| {
        let t = words(&w.title);
        let shared = q.intersection(&t).count();
        let union = q.len() + t.len() - shared;
        let similarity = if union == 0 {
            0.0
        } else {
            shared as f64 / union as f64
        };
        let cited = match (w.cited_by, max_cited) {
            (Some(c), m) if m > 0 => ((1 + c) as f64).ln() / ((1 + m) as f64).ln(),
            _ => 0.0,
        };
        0.7 * similarity + 0.3 * cited
    };
    let mut scored: Vec<(f64, Work)> = works.drain(..).map(|w| (score(&w), w)).collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    works.extend(scored.into_iter().map(|(_, w)| w));
}

/// `https://doi.org/10.1/X`, `doi:10.1/X` or `10.1/X` → `10.1/x`.
pub fn normalize_doi(raw: &str) -> Option<String> {
    let s = raw.trim();
    let lower = s.to_ascii_lowercase();
    let start = lower.find("10.")?;
    let doi = lower[start..].trim_end_matches(['.', ',', ';', ')', ']', '}', '>', '"', '\'']);
    if doi.contains('/') && doi.len() > 4 {
        Some(doi.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work(title: &str, cited_by: Option<u64>) -> Work {
        Work {
            title: title.into(),
            authors: Vec::new(),
            year: None,
            venue: None,
            doi: None,
            url: None,
            oa_url: None,
            cited_by,
            abstract_text: None,
            source: WorkSource::Crossref,
        }
    }

    #[test]
    fn title_searches_put_the_cited_original_first() {
        // Crossref's relevance order (2026-09-27): recent works borrowing the title came first.
        let mut works = vec![
            work("Attention is all you need for Chinese word segmentation", Some(3)),
            work("Is attention all you need? A transformer study", Some(0)),
            work("Attention Is All You Need", Some(120_000)),
        ];
        rerank("attention is all you need transformer", &mut works);
        assert_eq!(works[0].title, "Attention Is All You Need");
        let mut cn = vec![
            work("深度学习在医学影像中的应用综述", Some(5)),
            work("深度学习", Some(5)),
        ];
        rerank("深度学习", &mut cn);
        assert_eq!(cn[0].title, "深度学习");
    }

    #[test]
    fn retry_after_is_read_as_seconds_and_capped() {
        let cap = Duration::from_secs(10);
        let h = |s: &'static str| reqwest::header::HeaderValue::from_static(s);
        assert_eq!(retry_after(Some(&h("3")), cap), Duration::from_secs(3));
        assert_eq!(retry_after(Some(&h("600")), cap), cap);
        assert_eq!(
            retry_after(Some(&h("Wed, 21 Oct 2026 07:28:00 GMT")), cap),
            Duration::from_secs(2)
        );
        assert_eq!(
            retry_after(None, Duration::from_millis(5)),
            Duration::from_millis(5)
        );
    }

    #[test]
    fn dois_are_normalised_from_urls_and_prefixes() {
        assert_eq!(
            normalize_doi("https://doi.org/10.1038/NATURE14539").as_deref(),
            Some("10.1038/nature14539")
        );
        assert_eq!(
            normalize_doi("doi:10.1145/3292500.3330701.").as_deref(),
            Some("10.1145/3292500.3330701")
        );
        assert_eq!(normalize_doi("10.5555/abc)").as_deref(), Some("10.5555/abc"));
        assert_eq!(normalize_doi("no doi here"), None);
        assert_eq!(normalize_doi("10.1"), None);
    }
}
