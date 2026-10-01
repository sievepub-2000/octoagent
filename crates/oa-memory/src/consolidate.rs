//! Whole-store review: archive expired items, demote stale tasks, merge near-duplicates the
//! model agrees are one statement, and backfill missing vectors. Never on the request path.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;

use crate::{
    Memory,
    memory::{WriteSource, embeddable_text},
    model::{
        ConsolidationResult, ConsolidationSkip, MemoryDraft, MemoryItem, MemoryKind, MemoryStatus, Millis,
    },
    prompts,
    recall::cosine,
    store_aux::meta,
    text,
};

const DAY: Millis = 24 * 60 * 60 * 1000;
/// The unattended pass runs at most daily; a review someone asked for, at most every minute.
const INTERVAL: Millis = DAY;
const FORCED_INTERVAL: Millis = 60 * 1000;
/// Below this a handful of memories cannot have drifted into contradiction.
const MIN_ITEMS: usize = 6;
const MAX_CLUSTERS: usize = 3;
const FORCED_MAX_CLUSTERS: usize = 8;
/// Candidate bars: selection is recall, the model decides.
const MIN_OVERLAP: f64 = 0.55;
const FORCED_MIN_OVERLAP: f64 = 0.3;
const MIN_COSINE: f64 = 0.86;
const FORCED_MIN_COSINE: f64 = 0.75;
/// A task unmentioned this long stops competing for space.
const STALE_TASK_AGE: Millis = 45 * DAY;
const BACKFILL_PER_RUN: usize = 200;

pub(crate) fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.intersection(b).count();
    let union = a.len() + b.len() - shared;
    if union == 0 {
        0.0
    } else {
        shared as f64 / union as f64
    }
}

/// Greedy groups of same-kind items that `same` reports as one thing; singletons dropped.
pub(crate) fn cluster_by(
    items: &[MemoryItem],
    same: impl Fn(&MemoryItem, &MemoryItem) -> bool,
) -> Vec<Vec<MemoryItem>> {
    let mut taken: HashSet<&str> = HashSet::new();
    let mut clusters = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if taken.contains(item.id.as_str()) {
            continue;
        }
        let mut group = vec![item.clone()];
        for other in &items[i + 1..] {
            if other.kind != item.kind || taken.contains(other.id.as_str()) || !same(item, other) {
                continue;
            }
            taken.insert(&other.id);
            group.push(other.clone());
        }
        if group.len() >= 2 {
            taken.insert(&item.id);
            clusters.push(group);
        }
    }
    clusters
}

#[derive(Deserialize)]
struct Merged {
    #[serde(default)]
    statement: String,
}

fn date(at: Millis) -> String {
    let format = time::macros::format_description!("[year]-[month]-[day]");
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(at) * 1_000_000)
        .ok()
        .and_then(|t| t.format(&format).ok())
        .unwrap_or_default()
}

impl Memory {
    /// The daily pass, run after distillation.
    pub(crate) async fn consolidate_if_due(&self) {
        self.review(false).await;
    }

    /// Reviews the whole store now (the memory manager's "tidy up" button).
    pub async fn consolidate_now(&self) -> ConsolidationResult {
        self.review(true).await
    }

    async fn review(&self, force: bool) -> ConsolidationResult {
        let mut result = ConsolidationResult::default();
        if !self.enabled() {
            return result;
        }
        let now = self.now();
        let (key, interval) = if force {
            (meta::FORCED_CONSOLIDATED_AT, FORCED_INTERVAL)
        } else {
            (meta::CONSOLIDATED_AT, INTERVAL)
        };
        let last = self.db().meta(key).ok().flatten();
        if last.is_some_and(|l| now - l < interval) {
            if force {
                result.skipped = Some(ConsolidationSkip::TooSoon);
            }
            return result;
        }
        if force {
            let _ = self.db().set_meta(key, now);
        }
        match self.db().expire_overdue(now) {
            Ok(n) => result.expired = n as usize,
            Err(e) => tracing::warn!(error = %e, "memory: expire overdue failed"),
        }
        let items = match self
            .db()
            .list_items(Some(MemoryStatus::Active), self.config().max_items, 0)
        {
            Ok((items, _)) => items,
            Err(e) => {
                tracing::warn!(error = %e, "memory: consolidation list failed");
                return result;
            }
        };
        result.reviewed = items.len();
        result.demoted = self.demote_stale_tasks(&items, now);
        if force || items.len() >= MIN_ITEMS {
            let (merged, candidates, skipped) = self.merge_redundant(&items, force).await;
            result.merged = merged;
            result.candidates = candidates;
            result.skipped = skipped;
        } else {
            result.skipped = Some(ConsolidationSkip::TooFewItems);
        }
        self.backfill_embeddings().await;
        let _ = self.db().set_meta(meta::CONSOLIDATED_AT, now);
        if force || result.merged + result.demoted + result.expired > 0 {
            tracing::info!(?result, "memory: consolidation");
        }
        result
    }

    /// Lowers the importance of tasks nobody mentioned in weeks; they are not deleted.
    fn demote_stale_tasks(&self, items: &[MemoryItem], now: Millis) -> usize {
        let cutoff = now - STALE_TASK_AGE;
        let db = self.db();
        items
            .iter()
            .filter(|i| i.kind == MemoryKind::Task && i.importance > 1)
            .filter(|i| i.last_used_at.unwrap_or(i.valid_from).max(i.valid_from) <= cutoff)
            .filter(|i| db.set_importance(&i.id, 1, now).is_ok())
            .count()
    }

    /// Folds groups of near-duplicates into one statement each; returns (merged, candidates, skip).
    async fn merge_redundant(
        &self,
        items: &[MemoryItem],
        force: bool,
    ) -> (usize, usize, Option<ConsolidationSkip>) {
        let (min_overlap, min_cosine, max_clusters) = if force {
            (FORCED_MIN_OVERLAP, FORCED_MIN_COSINE, FORCED_MAX_CLUSTERS)
        } else {
            (MIN_OVERLAP, MIN_COSINE, MAX_CLUSTERS)
        };
        let tokens: HashMap<&str, HashSet<String>> = items
            .iter()
            .map(|i| {
                (
                    i.id.as_str(),
                    text::tokenize(&format!("{} {}", i.topic, i.content))
                        .into_iter()
                        .collect(),
                )
            })
            .collect();
        let vectors = match &self.deps.embedder {
            Some(e) if self.config().vector_recall => {
                let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
                self.db().embeddings_for(&ids, e.model_id()).unwrap_or_default()
            }
            _ => HashMap::new(),
        };
        let clusters = cluster_by(items, |a, b| {
            jaccard(&tokens[a.id.as_str()], &tokens[b.id.as_str()]) >= min_overlap
                || matches!((vectors.get(&a.id), vectors.get(&b.id)), (Some(x), Some(y)) if cosine(x, y) >= min_cosine)
        });
        let candidates = clusters.len();
        if candidates == 0 {
            return (0, 0, Some(ConsolidationSkip::NoCandidates));
        }
        let Some(chat) = self.deps.chat.clone() else {
            return (0, candidates, Some(ConsolidationSkip::ModelUnavailable));
        };
        let (mut merged, mut declined) = (0, 0);
        for cluster in clusters.into_iter().take(max_clusters) {
            let lines: String = cluster
                .iter()
                .map(|i| {
                    format!(
                        "- ({}) {}\n",
                        date(i.valid_from),
                        text::sanitize_content(&i.content)
                    )
                })
                .collect();
            let Ok(completion) = chat.complete(&oa_core::prompts::text(&prompts::CONSOLIDATION), &lines, 600).await else {
                // Only the model may decide two memories say the same thing.
                return (merged, candidates, Some(ConsolidationSkip::ModelUnavailable));
            };
            let reply = completion.text.trim();
            let statement = match (reply.find('{'), reply.rfind('}')) {
                (Some(s), Some(e)) if e > s => serde_json::from_str::<Merged>(&reply[s..=e])
                    .map(|m| m.statement)
                    .unwrap_or_default(),
                _ => String::new(),
            };
            let statement = text::sanitize_content(&statement);
            if statement.is_empty() {
                declined += 1;
                continue;
            }
            let primary = &cluster[0];
            let draft = MemoryDraft {
                kind: primary.kind,
                content: statement,
                topic: primary.topic.clone(),
                importance: primary.importance,
                origin: primary.origin,
                inferred: false,
                expires_at: None,
                source_session: primary.source_session.clone(),
                source_message: primary.source_message.clone(),
            };
            let replacement = match self.write(draft, "", WriteSource::Consolidation) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(error = %e, "memory: consolidation write failed");
                    continue;
                }
            };
            let now = self.now();
            for item in cluster.iter().filter(|i| i.id != replacement.id) {
                if let Err(e) = self.db().supersede(&item.id, &replacement.id, now) {
                    tracing::warn!(error = %e, "memory: supersede during consolidation failed");
                }
            }
            self.store_embedding(&replacement).await;
            merged += 1;
        }
        if merged == 0 && declined > 0 {
            return (0, candidates, Some(ConsolidationSkip::ModelDeclined));
        }
        (merged, candidates, None)
    }

    /// Vectors for items written before an embedder existed or while it was unreachable.
    pub(crate) async fn backfill_embeddings(&self) -> usize {
        if !self.config().vector_recall {
            return 0;
        }
        let Some(embedder) = self.deps.embedder.clone() else {
            return 0;
        };
        let missing = self
            .db()
            .missing_embeddings(embedder.model_id(), BACKFILL_PER_RUN, self.now())
            .unwrap_or_default();
        let mut filled = 0;
        for item in missing {
            let aliases = if item.kind == MemoryKind::Interest {
                self.db()
                    .topic_by_key(&text::topic_key(&item.topic))
                    .ok()
                    .flatten()
                    .map(|t| t.aliases)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let Ok(Ok(vector)) = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                embedder.embed(&embeddable_text(&item, &aliases)),
            )
            .await
            else {
                break;
            };
            if vector.is_empty() {
                break;
            }
            if self
                .db()
                .upsert_embedding(&item.id, &item.content, embedder.model_id(), &vector, self.now())
                .is_ok()
            {
                filled += 1;
            }
        }
        filled
    }
}
