//! Score normalisation and fusion of keyword and vector results (W2).
//!
//! Ported from WeKnora v0.8.2 (`internal/application/service/retriever/normalizer.go` and
//! `internal/application/service/knowledgebase_search_fusion.go`, MIT, Copyright (C) 2025
//! Tencent). Vector scores are brought to `[0, 1]`; keyword (BM25) scores are unbounded and
//! pass through, because fusion is rank based. With both lists, Reciprocal Rank Fusion; with
//! one, that list deduplicated (keyword scores rescaled to `[0, 1]` by the best one).

use std::collections::HashMap;

/// Which retriever produced a score.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retriever {
    Keyword,
    Vector,
}

/// One scored result; `id` identifies what it points at (here: a page path).
#[derive(Clone, Debug, PartialEq)]
pub struct Scored<T> {
    pub id: String,
    pub score: f64,
    pub item: T,
}

/// RRF parameters (WeKnora `RetrievalConfig`); zero or negative values mean the default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FusionConfig {
    /// Smoothing constant; larger values flatten the bias towards the top result (default 60).
    pub rrf_k: u32,
    /// Weight of the vector list (default 0.7).
    pub vector_weight: f64,
    /// Weight of the keyword list (default 0.3).
    pub keyword_weight: f64,
}

impl Default for FusionConfig {
    fn default() -> Self {
        Self {
            rrf_k: 60,
            vector_weight: 0.7,
            keyword_weight: 0.3,
        }
    }
}

impl FusionConfig {
    fn effective_k(&self) -> f64 {
        if self.rrf_k == 0 {
            60.0
        } else {
            f64::from(self.rrf_k)
        }
    }

    fn effective_weights(&self) -> (f64, f64) {
        if self.vector_weight == 0.0 && self.keyword_weight == 0.0 {
            return (0.7, 0.3);
        }
        let v = if self.vector_weight > 0.0 {
            self.vector_weight
        } else {
            0.7
        };
        let k = if self.keyword_weight > 0.0 {
            self.keyword_weight
        } else {
            0.3
        };
        (v, k)
    }
}

/// Maps any value into `[0, 1]`; NaN becomes 0 so sorting stays a total order.
#[must_use]
pub fn clamp01(s: f64) -> f64 {
    if s.is_nan() || s <= 0.0 {
        0.0
    } else if s >= 1.0 {
        1.0
    } else {
        s
    }
}

/// Brings a raw score onto the common scale. Our vectors are compared by cosine in SQLite
/// (WeKnora's sqlite-vec group): the value is already in `[0, 1]` for IR embeddings and is
/// clamped; keyword scores pass through.
#[must_use]
pub fn normalize(score: f64, retriever: Retriever) -> f64 {
    match retriever {
        Retriever::Keyword => score,
        Retriever::Vector => clamp01(score),
    }
}

fn by_score_desc<T>(a: &Scored<T>, b: &Scored<T>) -> std::cmp::Ordering {
    b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id))
}

/// Keeps the best-scored entry per id, best first.
#[must_use]
pub fn deduplicate<T>(results: Vec<Scored<T>>) -> Vec<Scored<T>> {
    let mut best: HashMap<String, Scored<T>> = HashMap::with_capacity(results.len());
    for r in results {
        match best.get(&r.id) {
            Some(existing) if existing.score >= r.score => {}
            _ => {
                best.insert(r.id.clone(), r);
            }
        }
    }
    let mut out: Vec<Scored<T>> = best.into_values().collect();
    out.sort_by(by_score_desc);
    out
}

/// Divides by the best finite score when it exceeds 1 (BM25), so keyword-only results land in
/// `[0, 1]` without flattening their order. Non-finite and non-positive scores become 0 / 1.
pub fn rescale_unbounded<T>(results: &mut [Scored<T>]) {
    let max = results
        .iter()
        .map(|r| r.score)
        .filter(|s| s.is_finite())
        .fold(0.0, f64::max);
    if max <= 1.0 {
        return;
    }
    for r in results {
        r.score = if r.score.is_nan() || r.score <= 0.0 {
            0.0
        } else if r.score.is_infinite() {
            1.0
        } else {
            r.score / max
        };
    }
}

/// Weighted Reciprocal Rank Fusion. Ranks are 1-based and taken from the first occurrence of
/// each id in its list; the item comes from the vector list when both have it.
#[must_use]
pub fn fuse_rrf<T>(vector: Vec<Scored<T>>, keyword: Vec<Scored<T>>, config: &FusionConfig) -> Vec<Scored<T>> {
    let k = config.effective_k();
    let (wv, wk) = config.effective_weights();
    let ranks = |list: &[Scored<T>]| {
        let mut ranks: HashMap<String, usize> = HashMap::with_capacity(list.len());
        for (i, r) in list.iter().enumerate() {
            ranks.entry(r.id.clone()).or_insert(i + 1);
        }
        ranks
    };
    let (vector_ranks, keyword_ranks) = (ranks(&vector), ranks(&keyword));
    let mut items: HashMap<String, Scored<T>> = HashMap::new();
    for r in vector {
        match items.get(&r.id) {
            Some(existing) if existing.score >= r.score => {}
            _ => {
                items.insert(r.id.clone(), r);
            }
        }
    }
    for r in keyword {
        items.entry(r.id.clone()).or_insert(r);
    }
    let mut out: Vec<Scored<T>> = items
        .into_values()
        .map(|mut r| {
            let mut s = 0.0;
            if let Some(rank) = vector_ranks.get(&r.id) {
                s += wv / (k + *rank as f64);
            }
            if let Some(rank) = keyword_ranks.get(&r.id) {
                s += wk / (k + *rank as f64);
            }
            r.score = s;
            r
        })
        .collect();
    out.sort_by(by_score_desc);
    out
}

/// Fuses when both lists have results, otherwise deduplicates the one that does.
#[must_use]
pub fn fuse_or_deduplicate<T>(
    vector: Vec<Scored<T>>,
    keyword: Vec<Scored<T>>,
    config: &FusionConfig,
) -> Vec<Scored<T>> {
    if keyword.is_empty() {
        return deduplicate(vector);
    }
    if vector.is_empty() {
        let mut out = deduplicate(keyword);
        rescale_unbounded(&mut out);
        return out;
    }
    fuse_rrf(vector, keyword, config)
}

#[cfg(test)]
mod tests {
    //! Ported from WeKnora `knowledgebase_search_fusion_test.go` and `normalizer_test.go`.
    use super::*;

    fn s(id: &str, score: f64) -> Scored<()> {
        Scored {
            id: id.into(),
            score,
            item: (),
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn keyword_only_rescales_unbounded_bm25() {
        let got = fuse_or_deduplicate(
            Vec::new(),
            vec![s("strong", 16.1239), s("mid", 8.06195), s("weak", 4.030975)],
            &FusionConfig::default(),
        );
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].id, "strong");
        assert!(close(got[0].score, 1.0) && close(got[1].score, 0.5) && close(got[2].score, 0.25));
        assert!(0.3 * got[0].score < 1.0 && 0.3 * got[1].score < 0.3 * got[0].score);
    }

    #[test]
    fn keyword_only_leaves_unit_interval_scores() {
        let flat = fuse_or_deduplicate(
            Vec::new(),
            vec![s("a", 1.0), s("b", 1.0)],
            &FusionConfig::default(),
        );
        assert!(flat.iter().all(|r| close(r.score, 1.0)));
        let bounded = fuse_or_deduplicate(
            Vec::new(),
            vec![s("high", 0.8), s("low", 0.4)],
            &FusionConfig::default(),
        );
        assert_eq!(bounded[0].id, "high");
        assert!(close(bounded[0].score, 0.8) && close(bounded[1].score, 0.4));
    }

    #[test]
    fn vector_only_keeps_embedding_scores() {
        let got = fuse_or_deduplicate(
            vec![s("near", 0.91), s("far", 0.22)],
            Vec::new(),
            &FusionConfig::default(),
        );
        assert_eq!(got[0].id, "near");
        assert!(close(got[0].score, 0.91) && close(got[1].score, 0.22));
    }

    #[test]
    fn hybrid_uses_rrf_not_raw_bm25() {
        let got = fuse_or_deduplicate(
            vec![s("vec", 0.9)],
            vec![s("kw", 16.1239)],
            &FusionConfig::default(),
        );
        assert_eq!(got.len(), 2);
        assert!(
            got.iter()
                .all(|h| h.score > 0.0 && h.score < 1.0 && h.score != 16.1239)
        );
        assert_eq!(got[0].id, "vec", "the vector list weighs 0.7 against 0.3");
    }

    #[test]
    fn found_by_both_beats_found_by_one() {
        let got = fuse_rrf(
            vec![s("a", 0.9), s("both", 0.8)],
            vec![s("both", 12.0), s("b", 10.0)],
            &FusionConfig::default(),
        );
        assert_eq!(got[0].id, "both");
        let expected = 0.7 / 62.0 + 0.3 / 61.0;
        assert!(close(got[0].score, expected), "{}", got[0].score);
    }

    #[test]
    fn rescale_ignores_non_finite_when_finding_the_max() {
        let mut hits = vec![
            s("nan", f64::NAN),
            s("top", 10.0),
            s("low", 5.0),
            s("inf", f64::INFINITY),
        ];
        rescale_unbounded(&mut hits);
        assert_eq!(hits[0].score, 0.0);
        assert!(close(hits[1].score, 1.0) && close(hits[2].score, 0.5));
        assert_eq!(hits[3].score, 1.0);
    }

    #[test]
    fn normalisation_clamps_vectors_and_passes_keywords() {
        assert_eq!(normalize(16.0, Retriever::Keyword), 16.0);
        assert_eq!(normalize(-0.2, Retriever::Vector), 0.0);
        assert_eq!(normalize(1.000_000_2, Retriever::Vector), 1.0);
        assert_eq!(normalize(0.42, Retriever::Vector), 0.42);
        for bad in [f64::NAN, f64::NEG_INFINITY] {
            assert_eq!(clamp01(bad), 0.0);
        }
        assert_eq!(clamp01(f64::INFINITY), 1.0);
    }

    #[test]
    fn zero_config_means_defaults() {
        let zero = FusionConfig {
            rrf_k: 0,
            vector_weight: 0.0,
            keyword_weight: 0.0,
        };
        assert_eq!(zero.effective_weights(), (0.7, 0.3));
        assert!(close(zero.effective_k(), 60.0));
        let half = FusionConfig {
            vector_weight: 0.5,
            keyword_weight: 0.0,
            ..zero
        };
        assert_eq!(half.effective_weights(), (0.5, 0.3));
    }
}
