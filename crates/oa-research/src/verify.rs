//! Citation verification: does a reference the model wrote correspond to a real, registered work?
//!
//! A DOI in the reference is resolved directly; otherwise Crossref's citation matcher proposes
//! candidates. The record is then compared with the reference text on three independent checks
//! (title words present, year, first author), so a real DOI glued onto the wrong title is caught.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use crate::{Research, ResearchError, Work, normalize_doi};

/// Share of the record's title words that must appear in the reference.
const TITLE_OK: f64 = 0.75;
/// Below this no candidate is considered related at all.
const TITLE_RELATED: f64 = 0.5;
/// A reference with fewer words than this (after removing the DOI) is "just a DOI".
const BARE_DOI_WORDS: usize = 3;

#[allow(clippy::expect_used)] // literal patterns, checked by the unit tests
static DOI_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b10\.\d{4,9}/[^\s<>]+").expect("DOI regex"));
#[allow(clippy::expect_used)]
static YEAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^0-9])(1[5-9][0-9]{2}|20[0-9]{2})(?:[^0-9]|$)").expect("year regex"));

/// Outcome of a verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// A registered work matches the reference.
    Verified,
    /// The DOI is real but the reference's title, year or author disagree with it.
    Mismatch,
    /// Something similar exists but the match is too weak to confirm.
    Uncertain,
    /// No registered work matches: the reference may be fabricated.
    NotFound,
}

/// Per-field comparison of the reference with the record. `None` = the reference does not say.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Checks {
    pub title_coverage: f64,
    pub year: Option<bool>,
    pub first_author: Option<bool>,
}

/// Result of `research.verify`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Verification {
    pub verdict: Verdict,
    /// DOI found in the reference text, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doi_in_citation: Option<String>,
    /// The registered record the reference was compared with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record: Option<Work>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<Checks>,
    /// Plain-language explanation (Chinese, shown to the user and the model).
    pub notes: Vec<String>,
}

pub(crate) async fn verify(r: &Research, citation: &str) -> Result<Verification, ResearchError> {
    let citation = citation.trim();
    let doi = extract_doi(citation);
    if let Some(doi) = doi {
        let Some(record) = r.by_doi(&doi).await? else {
            return Ok(Verification {
                verdict: Verdict::NotFound,
                notes: vec![format!(
                    "DOI {doi} 在 Crossref 中不存在，引文可能是编造的或 DOI 写错了。"
                )],
                doi_in_citation: Some(doi),
                record: None,
                checks: None,
            });
        };
        let rest = DOI_RE.replace_all(citation, " ");
        if tokens(&rest).len() < BARE_DOI_WORDS {
            return Ok(Verification {
                verdict: Verdict::Verified,
                notes: vec![format!(
                    "DOI {doi} 已注册，对应《{}》。引文只有 DOI，未比对其他字段。",
                    record.title
                )],
                doi_in_citation: Some(doi),
                record: Some(record),
                checks: None,
            });
        }
        let checks = compare(citation, &record);
        let (verdict, notes) = judge_doi(&checks, &record);
        return Ok(Verification {
            verdict,
            doi_in_citation: Some(doi),
            record: Some(record),
            checks: Some(checks),
            notes,
        });
    }

    let candidates = r.match_citation(citation, 3).await?;
    let best = candidates
        .into_iter()
        .map(|w| (compare(citation, &w), w))
        .max_by(|(a, _), (b, _)| a.title_coverage.total_cmp(&b.title_coverage));
    let Some((checks, record)) = best else {
        return Ok(Verification {
            verdict: Verdict::NotFound,
            notes: vec!["Crossref 没有找到任何候选文献，引文可能是编造的。".into()],
            doi_in_citation: None,
            record: None,
            checks: None,
        });
    };
    let (verdict, notes) = judge_match(&checks, &record);
    let record = (verdict != Verdict::NotFound).then_some(record);
    Ok(Verification {
        verdict,
        doi_in_citation: None,
        record,
        checks: Some(checks),
        notes,
    })
}

fn judge_doi(c: &Checks, record: &Work) -> (Verdict, Vec<String>) {
    let mut bad = Vec::new();
    if c.title_coverage < TITLE_OK {
        bad.push(format!("标题不符（登记的标题是《{}》）", record.title));
    }
    if c.year == Some(false) {
        bad.push(format!(
            "年份不符（登记为 {}）",
            record.year.map_or_else(|| "未知".into(), |y| y.to_string())
        ));
    }
    if c.first_author == Some(false) {
        bad.push(format!(
            "第一作者不符（登记为 {}）",
            record.authors.first().map_or("未知", String::as_str)
        ));
    }
    if bad.is_empty() {
        (
            Verdict::Verified,
            vec![format!(
                "DOI 已注册，标题、年份、作者与《{}》一致。",
                record.title
            )],
        )
    } else {
        (
            Verdict::Mismatch,
            vec![format!("DOI 真实存在，但{}。", bad.join("；"))],
        )
    }
}

fn judge_match(c: &Checks, record: &Work) -> (Verdict, Vec<String>) {
    let doi = record
        .doi
        .as_deref()
        .map_or_else(String::new, |d| format!("（DOI {d}）"));
    let contradicted = c.year == Some(false) || c.first_author == Some(false);
    if c.title_coverage >= TITLE_OK && !contradicted {
        (
            Verdict::Verified,
            vec![format!(
                "找到匹配的登记文献《{}》{doi}，建议在引文中补上 DOI。",
                record.title
            )],
        )
    } else if c.title_coverage >= TITLE_RELATED {
        (
            Verdict::Uncertain,
            vec![format!(
                "最接近的登记文献是《{}》{doi}，但匹配不充分，请人工核对。",
                record.title
            )],
        )
    } else {
        (
            Verdict::NotFound,
            vec!["Crossref 中没有与之相符的文献，引文可能是编造的。".into()],
        )
    }
}

/// First DOI in the text, normalised.
pub(crate) fn extract_doi(text: &str) -> Option<String> {
    DOI_RE.find(text).and_then(|m| normalize_doi(m.as_str()))
}

fn years(text: &str) -> Vec<i32> {
    YEAR_RE
        .captures_iter(text)
        .filter_map(|c| c.get(1)?.as_str().parse().ok())
        .collect()
}

fn compare(citation: &str, record: &Work) -> Checks {
    let cited = tokens(citation);
    let title = tokens(&record.title);
    let title_coverage = if title.is_empty() {
        0.0
    } else {
        #[allow(clippy::cast_precision_loss)] // token counts are tiny
        let share = title.intersection(&cited).count() as f64 / title.len() as f64;
        share
    };
    let cited_years = years(citation);
    // Online-first and print years often differ by one.
    let year = match (record.year, cited_years.is_empty()) {
        (Some(y), false) => Some(cited_years.iter().any(|c| (c - y).abs() <= 1)),
        _ => None,
    };
    let lower = citation.to_lowercase();
    let first_author = record
        .authors
        .first()
        .map(|a| surname(a))
        .filter(|s| !s.is_empty())
        .map(|s| lower.contains(&s));
    Checks {
        title_coverage,
        year,
        first_author,
    }
}

/// Family name used for the author check: the whole name for CJK names, else the last word.
fn surname(name: &str) -> String {
    let name = name.trim().to_lowercase();
    if name.chars().any(is_cjk) {
        return name.chars().filter(|c| !c.is_whitespace()).collect();
    }
    name.split_whitespace()
        .last()
        .unwrap_or("")
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string()
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF)
}

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "of", "and", "in", "on", "for", "to", "with", "by", "from", "at", "as", "is",
];

/// Lower-case word set; each CJK character is its own token so Chinese titles compare too.
fn tokens(text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut HashSet<String>| {
        if word.chars().count() >= 2 && !STOPWORDS.contains(&word.as_str()) {
            out.insert(std::mem::take(word));
        } else {
            word.clear();
        }
    };
    for c in text.chars().flat_map(char::to_lowercase) {
        if is_cjk(c) {
            flush(&mut word, &mut out);
            out.insert(c.to_string());
        } else if c.is_alphanumeric() {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
        }
    }
    flush(&mut word, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkSource;

    fn record() -> Work {
        Work {
            title: "Deep learning".into(),
            authors: vec![
                "Yann LeCun".into(),
                "Yoshua Bengio".into(),
                "Geoffrey Hinton".into(),
            ],
            year: Some(2015),
            venue: Some("Nature".into()),
            doi: Some("10.1038/nature14539".into()),
            url: None,
            oa_url: None,
            cited_by: None,
            abstract_text: None,
            source: WorkSource::Crossref,
        }
    }

    #[test]
    fn the_doi_is_found_inside_a_reference() {
        let c = "LeCun, Y., Bengio, Y. & Hinton, G. Deep learning. Nature 521, 436–444 (2015). https://doi.org/10.1038/nature14539.";
        assert_eq!(extract_doi(c).as_deref(), Some("10.1038/nature14539"));
        assert_eq!(extract_doi("张三. 某研究[J]. 学报, 2020."), None);
    }

    #[test]
    fn a_correct_reference_passes_every_check() {
        let c = compare(
            "LeCun, Y., Bengio, Y. & Hinton, G. Deep learning. Nature 521, 436–444 (2015).",
            &record(),
        );
        assert!(c.title_coverage >= TITLE_OK);
        assert_eq!(c.year, Some(true));
        assert_eq!(c.first_author, Some(true));
        assert_eq!(judge_doi(&c, &record()).0, Verdict::Verified);
    }

    #[test]
    fn a_real_doi_with_a_wrong_title_and_year_is_a_mismatch() {
        let c = compare(
            "Smith, J. Quantum gravity for beginners. Physics Letters (2003). doi:10.1038/nature14539",
            &record(),
        );
        assert!(c.title_coverage < TITLE_OK);
        assert_eq!(c.year, Some(false));
        assert_eq!(c.first_author, Some(false));
        let (verdict, notes) = judge_doi(&c, &record());
        assert_eq!(verdict, Verdict::Mismatch);
        assert!(
            notes[0].contains("标题不符")
                && notes[0].contains("年份不符")
                && notes[0].contains("第一作者不符")
        );
    }

    #[test]
    fn a_year_off_by_one_is_accepted() {
        let c = compare("LeCun Y. Deep learning. Nature, 2016.", &record());
        assert_eq!(c.year, Some(true));
    }

    #[test]
    fn matcher_candidates_are_graded_by_title_overlap() {
        let strong = compare("LeCun Y. Deep learning. Nature 2015", &record());
        assert_eq!(judge_match(&strong, &record()).0, Verdict::Verified);
        let unrelated = compare("Wang L. Rice cultivation in the Yangtze delta. 2015", &record());
        assert_eq!(judge_match(&unrelated, &record()).0, Verdict::NotFound);
    }

    #[test]
    fn chinese_titles_and_authors_compare_by_character() {
        let mut w = record();
        w.title = "龙山文化陶器研究".into();
        w.authors = vec!["张 三".into()];
        w.year = Some(2020);
        let c = compare("张三. 龙山文化陶器研究[J]. 考古学报, 2020(3): 1-20.", &w);
        assert!(c.title_coverage >= TITLE_OK, "{}", c.title_coverage);
        assert_eq!(c.first_author, Some(true));
        assert_eq!(c.year, Some(true));
    }

    #[test]
    fn stopwords_and_single_letters_are_ignored() {
        let t = tokens("The Art of C Programming, and a Test");
        assert!(t.contains("art") && t.contains("programming") && t.contains("test"));
        assert!(!t.contains("the") && !t.contains("c") && !t.contains("a"));
    }
}
