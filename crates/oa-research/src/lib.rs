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
    /// OpenAlex and Crossref together, ranked by relevance (see `rank`).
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
        // Catalogue relevance alone ranks recent works that borrow a famous title, or unrelated
        // papers, first (local's live test, 2026-09-27): take more candidates and rank them here.
        let fetch = (limit * 3).clamp(10, 25);
        let mut works: Vec<Work> = Vec::new();
        let mut first_error = None;
        if matches!(catalogue, Catalogue::All | Catalogue::OpenAlex) {
            match openalex::search(self, query, fetch).await {
                Ok(found) => works.extend(found),
                Err(e) if catalogue == Catalogue::All => {
                    tracing::warn!(error = %e, "OpenAlex search failed; falling back to Crossref");
                    first_error = Some(e);
                }
                Err(e) => return Err(e),
            }
        }
        if matches!(catalogue, Catalogue::All | Catalogue::Crossref) {
            match crossref::search(self, query, fetch).await {
                Ok(found) => {
                    for w in found {
                        let dup = w.doi.is_some() && works.iter().any(|seen| seen.doi == w.doi);
                        if !dup {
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
        let mut works = rank(query, works);
        works.truncate(limit);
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

/// Words that say nothing about a paper's subject.
const STOPWORDS: &[&str] = &[
    "a", "an", "the", "of", "in", "on", "for", "and", "or", "to", "with", "by", "from", "at", "as", "is",
    "are", "be", "via", "using", "based", "towards", "toward", "into", "its", "their", "this", "that",
    "paper", "study",
];

/// DOI prefixes of services that register copies of papers published elsewhere; the publisher's
/// record is preferred over them.
const REREGISTRATION_PREFIXES: &[&str] = &["10.65215/"];

fn content_words(s: &str) -> std::collections::HashSet<String> {
    words(s)
        .into_iter()
        .filter(|w| !STOPWORDS.contains(&w.as_str()))
        .collect()
}

fn normalized_title(t: &str) -> String {
    t.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Which of two records of the same paper to keep: not a re-registration, then the earliest,
/// then the most cited.
fn better_record(a: &Work, b: &Work) -> bool {
    let rereg = |w: &Work| {
        w.doi
            .as_deref()
            .is_some_and(|d| REREGISTRATION_PREFIXES.iter().any(|p| d.starts_with(p)))
    };
    let key = |w: &Work| {
        (
            rereg(w),
            w.year.unwrap_or(i32::MAX),
            std::cmp::Reverse(w.cited_by.unwrap_or(0)),
        )
    };
    key(a) < key(b)
}

/// Relevance ranking of the merged candidates.
///
/// * A work sharing no content word with the query (title, authors, venue or year; Chinese as
///   character pairs) is dropped: better fewer results than unrelated ones.
/// * Records of the same title collapse into the best one ([`better_record`]); missing links are
///   taken from the others.
/// * Score: 0.5 × share of the query's words the work matches anywhere (so "deep learning nature
///   lecun" finds LeCun's Nature paper) + 0.3 × title similarity (so a title search finds the
///   paper, not a longer title that contains it) + 0.2 × log-scaled citations. Ties keep the
///   catalogue order.
fn rank(query: &str, works: Vec<Work>) -> Vec<Work> {
    let q = content_words(query);
    if q.is_empty() {
        return works;
    }
    // Collapse duplicates first, keeping the first position of each title.
    let mut merged: Vec<Work> = Vec::new();
    for w in works {
        let key = normalized_title(&w.title);
        match merged
            .iter_mut()
            .find(|m| !key.is_empty() && normalized_title(&m.title) == key)
        {
            Some(m) => {
                let (mut keep, other) = if better_record(&w, m) {
                    (w, m.clone())
                } else {
                    (m.clone(), w)
                };
                keep.oa_url = keep.oa_url.or(other.oa_url);
                keep.abstract_text = keep.abstract_text.or(other.abstract_text);
                keep.cited_by = keep.cited_by.max(other.cited_by);
                *m = keep;
            }
            None => merged.push(w),
        }
    }
    let max_cited = merged.iter().filter_map(|w| w.cited_by).max().unwrap_or(0);
    let mut scored: Vec<(f64, Work)> = merged
        .into_iter()
        .filter_map(|w| {
            let title = content_words(&w.title);
            let mut fields = title.clone();
            for a in &w.authors {
                fields.extend(words(a));
            }
            if let Some(v) = &w.venue {
                fields.extend(words(v));
            }
            if let Some(y) = w.year {
                fields.insert(y.to_string());
            }
            let covered = q.iter().filter(|t| fields.contains(*t)).count();
            if covered == 0 {
                return None;
            }
            let coverage = covered as f64 / q.len() as f64;
            let shared = q.intersection(&title).count();
            let union = q.len() + title.len() - shared;
            let similarity = if union == 0 {
                0.0
            } else {
                shared as f64 / union as f64
            };
            let cited = match (w.cited_by, max_cited) {
                (Some(c), m) if m > 0 => ((1 + c) as f64).ln() / ((1 + m) as f64).ln(),
                _ => 0.0,
            };
            Some((0.5 * coverage + 0.3 * similarity + 0.2 * cited, w))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.into_iter().map(|(_, w)| w).collect()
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
        let works = vec![
            work("Attention is all you need for Chinese word segmentation", Some(3)),
            work("Is attention all you need? A transformer study", Some(0)),
            work("Attention Is All You Need", Some(120_000)),
        ];
        let works = rank("attention is all you need transformer", works);
        assert_eq!(works[0].title, "Attention Is All You Need");
        let cn = rank(
            "深度学习",
            vec![
                work("深度学习在医学影像中的应用综述", Some(5)),
                work("深度学习", Some(5)),
            ],
        );
        assert_eq!(cn[0].title, "深度学习");
    }

    #[test]
    fn authors_venue_and_year_count_and_unrelated_works_are_dropped() {
        // Local's live test: "deep learning nature lecun" ranked general reviews above the paper.
        let mut lecun = work("Deep learning", Some(70_000));
        lecun.authors = vec!["Yann LeCun".into(), "Yoshua Bengio".into()];
        lecun.venue = Some("Nature".into());
        lecun.year = Some(2015);
        let works = vec![
            work(
                "Deep learning: a comprehensive review of recent methods",
                Some(90_000),
            ),
            work("Deep learning for everyone", Some(500)),
            lecun,
            work("Cloud security threats", Some(10)),
        ];
        let ranked = rank("deep learning nature lecun", works);
        assert_eq!(ranked[0].venue.as_deref(), Some("Nature"));
        assert!(
            ranked.iter().all(|w| w.title != "Cloud security threats"),
            "no shared word: dropped"
        );
        // "大语言模型 综述": papers about clustering share nothing and go.
        let cn = rank(
            "大语言模型 综述",
            vec![
                work("A clustering algorithm", Some(900)),
                work("大语言模型综述", Some(3)),
            ],
        );
        assert_eq!(
            cn.iter().map(|w| w.title.as_str()).collect::<Vec<_>>(),
            ["大语言模型综述"]
        );
    }

    #[test]
    fn duplicate_records_collapse_into_the_original() {
        let mut copy = work("Attention Is All You Need", Some(12));
        copy.year = Some(2025);
        copy.doi = Some("10.65215/2q58a426".into());
        copy.oa_url = Some("https://example.org/copy.pdf".into());
        let mut original = work("Attention is all you need", Some(120_000));
        original.year = Some(2017);
        original.doi = Some("10.48550/arxiv.1706.03762".into());
        let ranked = rank("attention is all you need", vec![copy, original]);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].year, Some(2017));
        assert_eq!(
            ranked[0].oa_url.as_deref(),
            Some("https://example.org/copy.pdf"),
            "links are kept"
        );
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
