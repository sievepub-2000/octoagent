//! Likely-duplicate wiki pages (W3): cheap surface similarity between page names.
//!
//! Ported from WeKnora v0.8.2 `internal/application/service/wiki_ingest_dedup.go` (MIT,
//! Copyright (C) 2025 Tencent): identity titles ignore case and whitespace only (punctuation
//! stays, so "寓言" and "《寓言》" differ); similarity is the best Jaccard over character bigrams
//! of any title / alias pair, or over the name's word tokens. WeKnora uses the score to pick
//! candidates for a model; here it flags pairs for the user or the agent to look at.

use std::collections::HashSet;

/// Pages at or above this score are reported as possibly the same subject.
pub const LIKELY_DUPLICATE: f64 = 0.5;

/// The names of one page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageNames {
    /// Page id (path without `.md`).
    pub id: String,
    pub title: String,
    pub aliases: Vec<String>,
}

/// Identity key: case folded, whitespace removed, punctuation kept.
#[must_use]
pub fn identity_title(title: &str) -> String {
    title
        .trim()
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Character bigrams of the letters and digits of `s` (one unigram for a single character).
#[must_use]
pub fn surface_grams(s: &str) -> HashSet<String> {
    let chars: Vec<char> = s
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect();
    match chars.len() {
        0 => HashSet::new(),
        1 => std::iter::once(chars[0].to_string()).collect(),
        _ => chars.windows(2).map(|w| w.iter().collect()).collect(),
    }
}

/// Lower-case word tokens of the last path component (`wiki/acme-corp` → {acme, corp}).
#[must_use]
pub fn name_tokens(id: &str) -> HashSet<String> {
    let base = id.rsplit('/').next().unwrap_or(id).to_lowercase();
    base.split(|c: char| c == '-' || c == '_' || c == '.' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.intersection(b).count();
    shared as f64 / (a.len() + b.len() - shared) as f64
}

/// Best similarity between any surface of `a` and any of `b`, or of their id tokens.
#[must_use]
pub fn pair_score(a: &PageNames, b: &PageNames) -> f64 {
    let grams = |p: &PageNames| -> Vec<HashSet<String>> {
        std::iter::once(&p.title)
            .chain(&p.aliases)
            .map(|s| surface_grams(s))
            .filter(|g| !g.is_empty())
            .collect()
    };
    let (ga, gb) = (grams(a), grams(b));
    let mut best = jaccard(&name_tokens(&a.id), &name_tokens(&b.id));
    for x in &ga {
        for y in &gb {
            best = best.max(jaccard(x, y));
        }
    }
    best
}

/// Pairs of pages that may describe the same subject, most similar first: identical identity
/// titles score 1.0.
#[must_use]
pub fn likely_duplicates(pages: &[PageNames]) -> Vec<(String, String, f64)> {
    let mut out = Vec::new();
    for (i, a) in pages.iter().enumerate() {
        for b in &pages[i + 1..] {
            let score = if !a.title.trim().is_empty() && identity_title(&a.title) == identity_title(&b.title)
            {
                1.0
            } else {
                pair_score(a, b)
            };
            if score >= LIKELY_DUPLICATE {
                out.push((a.id.clone(), b.id.clone(), score));
            }
        }
    }
    out.sort_by(|x, y| {
        y.2.total_cmp(&x.2)
            .then_with(|| x.0.cmp(&y.0))
            .then_with(|| x.1.cmp(&y.1))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(id: &str, title: &str, aliases: &[&str]) -> PageNames {
        PageNames {
            id: id.into(),
            title: title.into(),
            aliases: aliases.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn identity_ignores_case_and_spacing_but_not_punctuation() {
        assert_eq!(identity_title(" Acme  Corp "), identity_title("acme corp"));
        assert_ne!(identity_title("寓言"), identity_title("《寓言》"));
    }

    #[test]
    fn scores_follow_weknora_examples() {
        // "城镇登记失业人员" and "中华优秀传统文化" share nothing.
        let a = page("wiki/城镇登记失业人员", "城镇登记失业人员", &[]);
        let b = page("wiki/中华优秀传统文化", "中华优秀传统文化", &[]);
        assert_eq!(pair_score(&a, &b), 0.0);
        // "Acme Corp" and "Acme Corporation" pass clearly (~0.54).
        let c = page("wiki/acme", "Acme Corp", &[]);
        let d = page("wiki/acme-corporation", "Acme Corporation", &[]);
        assert!(pair_score(&c, &d) >= LIKELY_DUPLICATE, "{}", pair_score(&c, &d));
        // An alias match is not diluted by the primary names disagreeing.
        let e = page("wiki/bupt", "北京邮电大学", &["北邮"]);
        let f = page("wiki/beiyou", "北邮", &[]);
        assert_eq!(pair_score(&e, &f), 1.0);
        assert!(surface_grams("风").contains("风"));
    }

    #[test]
    fn only_likely_pairs_are_reported_most_similar_first() {
        let pages = [
            page("wiki/a", "Acme Corp", &[]),
            page("wiki/b", "acme  corp", &[]),
            page("wiki/c", "Acme Corporation", &[]),
            page("wiki/d", "北京大学", &[]),
            page("wiki/e", "北京邮电大学", &[]),
        ];
        let got = likely_duplicates(&pages);
        assert_eq!(
            (got[0].0.as_str(), got[0].1.as_str(), got[0].2),
            ("wiki/a", "wiki/b", 1.0)
        );
        assert!(
            got.iter().all(|(x, y, _)| !(x == "wiki/d" && y == "wiki/e")),
            "{got:?}"
        );
    }
}
