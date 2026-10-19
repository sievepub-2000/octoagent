//! The read path: per-turn recall and on-demand search. No chat-model call, never an error —
//! memory is an enhancement, so any failure degrades to an ordinary answer.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use serde::Serialize;

use crate::{
    Memory,
    model::{MemoryItem, MemoryKind, limits},
    text,
};

/// Relevance floor: a stale note that merely shares a word with the question does harm.
const MIN_LEXICAL_SCORE: f64 = 0.15;
/// Cosine floor for semantic matches.
const MIN_COSINE: f64 = 0.5;
/// Reciprocal-rank-fusion constant.
const RRF_K: f64 = 60.0;
/// Recall waits this long for the query vector, then falls back to lexical.
const EMBED_TIMEOUT: Duration = Duration::from_secs(2);

/// What one turn injects, and which memories that was (for the "used memories" list).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Recall {
    /// `<user_memory>` envelope to append to the system prompt; empty when nothing applies.
    pub prompt: String,
    pub used: Vec<MemoryItem>,
}

/// Lexical score of each item against `query`: shared tokens, CJK bigram hits counted twice,
/// normalised by query size, importance only as a tie-breaker.
pub(crate) fn lexical_ranking(query: &str, items: &[MemoryItem]) -> Vec<usize> {
    let tokens = text::tokenize(query);
    let unigrams: HashSet<&String> = tokens
        .iter()
        .filter(|t| t.chars().count() >= 2 || text::is_single_han(t))
        .collect();
    let bigrams: HashSet<String> = text::bigrams(&tokens).into_iter().collect();
    if unigrams.is_empty() && bigrams.is_empty() {
        return Vec::new();
    }
    let denominator = (unigrams.len() + 2 * bigrams.len()) as f64;
    let mut scored: Vec<(usize, f64)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let mut item_unigrams: HashSet<String> = HashSet::new();
        let mut item_bigrams: HashSet<String> = HashSet::new();
        for part in [&item.content, &item.topic] {
            let part_tokens = text::tokenize(part);
            item_bigrams.extend(text::bigrams(&part_tokens));
            item_unigrams.extend(part_tokens);
        }
        if item_unigrams.is_empty() {
            continue;
        }
        let hits = unigrams
            .iter()
            .filter(|t| item_unigrams.contains(t.as_str()))
            .count() as f64
            + 2.0 * bigrams.iter().filter(|b| item_bigrams.contains(*b)).count() as f64;
        if hits == 0.0 {
            continue;
        }
        scored.push((index, hits / denominator + 0.01 * f64::from(item.importance)));
    }
    scored.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then(items[b.0].valid_from.cmp(&items[a.0].valid_from))
    });
    scored
        .into_iter()
        .take_while(|(_, s)| *s >= MIN_LEXICAL_SCORE)
        .map(|(i, _)| i)
        .collect()
}

/// Reciprocal rank fusion of two rankings over the same candidate list.
pub(crate) fn fuse(lexical: &[usize], vector: &[usize]) -> Vec<usize> {
    let mut scores: HashMap<usize, f64> = HashMap::new();
    let mut order: Vec<usize> = Vec::new();
    for list in [lexical, vector] {
        for (rank, &index) in list.iter().enumerate() {
            if !scores.contains_key(&index) {
                order.push(index);
            }
            *scores.entry(index).or_default() += 1.0 / (RRF_K + rank as f64);
        }
    }
    order.sort_by(|a, b| scores[b].total_cmp(&scores[a]));
    order
}

/// Items in ranking order up to `max_items`, skipping (not stopping at) any that no longer fit
/// the character budget, so one long memory cannot shut out several short ones.
fn take_within_budget(
    ranking: &[usize],
    items: &[MemoryItem],
    max_items: usize,
    budget: usize,
) -> Vec<MemoryItem> {
    let mut selected = Vec::new();
    let mut used = 0;
    for &index in ranking {
        if selected.len() >= max_items {
            break;
        }
        let Some(item) = items.get(index) else { continue };
        let cost = item.content.chars().count() + 3;
        if used + cost > budget {
            continue;
        }
        used += cost;
        selected.push(item.clone());
    }
    selected
}

/// Interests for the resident block: the relevant ones first, then others to fill the cap.
/// Returns (injected, relevant).
fn select_interests(query: &str, interests: &[MemoryItem], max: usize) -> (Vec<MemoryItem>, Vec<MemoryItem>) {
    let mut selected = Vec::new();
    let mut relevant = Vec::new();
    let mut taken = HashSet::new();
    for index in lexical_ranking(query, interests) {
        if selected.len() >= max {
            break;
        }
        taken.insert(index);
        selected.push(interests[index].clone());
        relevant.push(interests[index].clone());
    }
    for (index, item) in interests.iter().enumerate() {
        if selected.len() >= max {
            break;
        }
        if taken.insert(index) {
            selected.push(item.clone());
        }
    }
    (selected, relevant)
}

struct Selection<'a> {
    query: &'a str,
    candidates: Vec<MemoryItem>,
    kinds: &'a [MemoryKind],
    exclude: &'a HashSet<String>,
    max_items: usize,
    budget: usize,
}

impl Memory {
    /// Memory for one turn: the resident block plus situational items matching `query`.
    pub async fn recall(&self, query: &str) -> Recall {
        if !self.enabled() {
            return Recall::default();
        }
        let now = self.now();
        let loaded = {
            let db = self.db();
            db.list_active_resident(60, now).and_then(|resident| {
                db.list_active_by_kinds(
                    &[MemoryKind::Fact, MemoryKind::Task],
                    self.config().max_items,
                    now,
                )
                .map(|situational| (resident, situational))
            })
        };
        let (mut resident, mut situational) = match loaded {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "memory: recall load failed");
                return Recall::default();
            }
        };
        // A memory about a file that is gone would send the task to it.
        resident.retain(|i| !text::names_deleted_file(&i.content));
        situational.retain(|i| !text::names_deleted_file(&i.content));
        let (interests, standing): (Vec<MemoryItem>, Vec<MemoryItem>) = resident
            .iter()
            .cloned()
            .partition(|i| i.kind == MemoryKind::Interest);
        let (injected_interests, relevant_interests) =
            select_interests(query, &interests, limits::RESIDENT_INTEREST_MAX_ITEMS);
        let block_items: Vec<&MemoryItem> = standing.iter().chain(&injected_interests).collect();
        let block = text::render_block(&block_items);

        let resident_ids: HashSet<String> = resident.iter().map(|i| i.id.clone()).collect();
        let candidates: Vec<MemoryItem> = situational
            .into_iter()
            .filter(|i| !resident_ids.contains(&i.id))
            .collect();
        let matched = self
            .select(Selection {
                query,
                candidates,
                kinds: &[MemoryKind::Fact, MemoryKind::Task],
                exclude: &resident_ids,
                max_items: limits::RECALL_MAX_ITEMS,
                budget: limits::RECALL_CHARS,
            })
            .await;
        let matched_refs: Vec<&MemoryItem> = matched.iter().collect();
        // What was learned from earlier tasks goes with what was remembered about the user.
        let prompt = format!(
            "{}{}",
            text::wrap_for_prompt(&block, &text::render_recall(&matched_refs)),
            self.learned_block()
        );
        if prompt.is_empty() {
            return Recall::default();
        }
        // Report what the question actually pulled in: standing items that fit the block and
        // relevant interests — not an interest that only rode along to fill the cap.
        let fits = |i: &&MemoryItem| block.contains(&text::sanitize_content(&i.content));
        let mut used: Vec<MemoryItem> = standing.iter().filter(fits).cloned().collect();
        used.extend(relevant_interests.iter().filter(fits).cloned());
        used.extend(matched);
        self.touch(&used);
        Recall { prompt, used }
    }

    /// On-demand lookup across every kind (`memory.search`): wider budget than per-turn recall,
    /// active items only — a superseded statement must not come back through a side door.
    pub async fn search(&self, query: &str, limit: usize) -> Vec<MemoryItem> {
        let query = query.trim();
        if !self.enabled() || query.is_empty() {
            return Vec::new();
        }
        let limit = if limit == 0 {
            limits::SEARCH_DEFAULT_ITEMS
        } else {
            limit.min(limits::SEARCH_MAX_ITEMS)
        };
        let candidates =
            match self
                .db()
                .list_active_by_kinds(&MemoryKind::ALL, self.config().max_items, self.now())
            {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(error = %e, "memory: search load failed");
                    return Vec::new();
                }
            };
        let matched = self
            .select(Selection {
                query,
                candidates,
                kinds: &MemoryKind::ALL,
                exclude: &HashSet::new(),
                max_items: limit,
                budget: limits::SEARCH_CHARS,
            })
            .await;
        self.touch(&matched);
        matched
    }

    fn touch(&self, items: &[MemoryItem]) {
        let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
        if let Err(e) = self.db().touch_used(&ids, self.now()) {
            tracing::warn!(error = %e, "memory: touch used failed");
        }
    }

    /// Lexical ranking fused with semantic hits (which may reach items outside the pool).
    async fn select(&self, sel: Selection<'_>) -> Vec<MemoryItem> {
        let lexical = lexical_ranking(sel.query, &sel.candidates);
        let hits = self
            .vector_search(sel.query, sel.kinds, (sel.max_items * 4).max(20))
            .await;
        let mut pool = sel.candidates;
        let mut index_by_id: HashMap<String, usize> = pool
            .iter()
            .enumerate()
            .map(|(i, it)| (it.id.clone(), i))
            .collect();
        let mut vector = Vec::new();
        for (item, _) in hits {
            if sel.exclude.contains(&item.id) || text::names_deleted_file(&item.content) {
                continue;
            }
            let index = match index_by_id.get(&item.id) {
                Some(&i) => i,
                None => {
                    pool.push(item.clone());
                    index_by_id.insert(item.id.clone(), pool.len() - 1);
                    pool.len() - 1
                }
            };
            vector.push(index);
        }
        let ranking = if vector.is_empty() {
            lexical
        } else {
            fuse(&lexical, &vector)
        };
        take_within_budget(&ranking, &pool, sel.max_items, sel.budget)
    }

    /// Items most similar to `query`, best first; empty when vector recall is off, no embedder
    /// is configured, or embedding fails or times out.
    pub(crate) async fn vector_search(
        &self,
        query: &str,
        kinds: &[MemoryKind],
        limit: usize,
    ) -> Vec<(MemoryItem, f64)> {
        if !self.config().vector_recall {
            return Vec::new();
        }
        let Some(embedder) = self.deps.embedder.clone() else {
            return Vec::new();
        };
        let vector = match tokio::time::timeout(EMBED_TIMEOUT, embedder.embed(query)).await {
            Ok(Ok(v)) if !v.is_empty() => v,
            Ok(Ok(_)) => return Vec::new(),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "memory: query embed failed; recall is lexical");
                return Vec::new();
            }
            Err(_) => {
                tracing::warn!("memory: query embed timed out; recall is lexical");
                return Vec::new();
            }
        };
        let stored = match self.db().embedded_items(kinds, embedder.model_id(), self.now()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "memory: load embeddings failed");
                return Vec::new();
            }
        };
        let mut scored: Vec<(MemoryItem, f64)> = stored
            .into_iter()
            .map(|(item, v)| {
                let score = cosine(&vector, &v);
                (item, score)
            })
            .filter(|(_, s)| *s >= MIN_COSINE)
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored.truncate(limit);
        scored
    }
}

/// Cosine similarity; vectors of different lengths (different models) score 0.
pub(crate) fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fusion_keeps_what_each_signal_is_good_at() {
        let fused = fuse(&[0, 1], &[2, 0]);
        assert_eq!(fused[0], 0, "ranked by both");
        assert!(fused.contains(&1) && fused.contains(&2));
        assert_eq!(fuse(&[3, 1], &[]), vec![3, 1]);
    }

    #[test]
    fn cosine_scores_itself_one_and_mismatches_zero() {
        assert!((cosine(&[1.0, 2.0], &[1.0, 2.0]) - 1.0).abs() < 1e-9);
        assert!(cosine(&[1.0, 2.0], &[1.0, 2.0, 3.0]).abs() < f64::EPSILON);
    }
}
