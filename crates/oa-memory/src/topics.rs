//! Topic counting: the subjects a user asks about are resolved against the ones already
//! tracked (cheapest test first), counted, and promoted to an interest once they recur.

use std::fmt::Write as _;

use serde::Deserialize;

use crate::{
    Memory, MemoryError,
    extract::TOPIC_CANDIDATES,
    memory::WriteSource,
    model::{MemoryDraft, MemoryKind, MemoryOrigin, TopicStat},
    prompts, text,
};

/// Bigram overlap alone is enough above this. High on purpose: a wrong merge corrupts the
/// count invisibly, a missed one only delays a promotion.
pub(crate) const FUZZY_THRESHOLD: f64 = 0.80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tier {
    /// The extraction model echoed a tracked label.
    Reused,
    /// Normalised equality or a recorded alias.
    Exact,
    Fuzzy,
    Model,
    New,
}

/// Where one surface label ended up.
#[derive(Debug, Clone)]
pub(crate) struct Resolution {
    pub(crate) canonical: Option<TopicStat>,
    pub(crate) surface: String,
    pub(crate) tier: Tier,
    /// A better name offered by the model that passed the no-generalising guard.
    pub(crate) merged_label: Option<String>,
}

/// Tier 1: the normalised label, or a wording already resolved to this topic.
pub(crate) fn match_exactly<'a>(surface: &str, existing: &'a [TopicStat]) -> Option<&'a TopicStat> {
    let key = text::topic_key(surface);
    if key.is_empty() {
        return None;
    }
    existing
        .iter()
        .find(|s| s.normalized_key == key || s.has_alias(surface))
}

/// Tier 2: high bigram overlap between labels specific enough for it to mean something.
pub(crate) fn match_loosely<'a>(surface: &str, existing: &'a [TopicStat]) -> Option<&'a TopicStat> {
    if !text::topic_specific_enough(surface) {
        return None;
    }
    let (best, score) = existing
        .iter()
        .filter(|s| text::topic_specific_enough(&s.topic))
        .map(|s| (s, text::topic_similarity(surface, &s.topic)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    (score >= FUZZY_THRESHOLD).then_some(best)
}

/// Two new labels of one run that normalise the same become one subject.
fn collapse_new_within_run(resolutions: &mut [Resolution]) {
    for i in 0..resolutions.len() {
        if resolutions[i].canonical.is_some() {
            continue;
        }
        let key = text::topic_key(&resolutions[i].surface);
        if let Some(j) = (0..i)
            .find(|&j| resolutions[j].canonical.is_none() && text::topic_key(&resolutions[j].surface) == key)
        {
            resolutions[i].surface = resolutions[j].surface.clone();
        }
    }
}

#[derive(Deserialize)]
struct Adjudication {
    #[serde(default)]
    resolutions: Vec<Verdict>,
}

#[derive(Deserialize)]
struct Verdict {
    index: usize,
    same_as: Option<usize>,
    #[serde(default)]
    label: Option<String>,
}

impl Memory {
    /// Maps the labels of one run onto tracked subjects: exact, fuzzy, then one model call.
    pub(crate) async fn resolve_topics(&self, surfaces: &[String]) -> Vec<Resolution> {
        let existing = self.db().top_topics(TOPIC_CANDIDATES).unwrap_or_default();
        let mut resolutions: Vec<Resolution> = surfaces
            .iter()
            .map(|surface| {
                let (canonical, tier) = if let Some(m) = match_exactly(surface, &existing) {
                    (
                        Some(m.clone()),
                        if *surface == m.topic {
                            Tier::Reused
                        } else {
                            Tier::Exact
                        },
                    )
                } else if let Some(m) = match_loosely(surface, &existing) {
                    (Some(m.clone()), Tier::Fuzzy)
                } else {
                    (None, Tier::New)
                };
                Resolution {
                    canonical,
                    surface: surface.clone(),
                    tier,
                    merged_label: None,
                }
            })
            .collect();
        let unresolved: Vec<usize> = (0..resolutions.len())
            .filter(|&i| resolutions[i].canonical.is_none())
            .collect();
        if !unresolved.is_empty() && !existing.is_empty() {
            self.adjudicate(&existing, &mut resolutions, &unresolved).await;
        }
        collapse_new_within_run(&mut resolutions);
        resolutions
    }

    /// Tier 3: one batched call over every label nothing cheaper matched. Only those labels
    /// may be reassigned, and ties break apart ("拿不准就判不同").
    async fn adjudicate(&self, existing: &[TopicStat], resolutions: &mut [Resolution], unresolved: &[usize]) {
        let Some(chat) = self.deps.chat.clone() else {
            tracing::warn!(count = unresolved.len(), "memory: no model to resolve new topics");
            return;
        };
        let mut prompt = String::from("已有主题：\n");
        for (i, stat) in existing.iter().enumerate() {
            let _ = writeln!(prompt, "[{i}] {}", stat.topic);
        }
        prompt.push_str("\n新出现的说法：\n");
        for &i in unresolved {
            let _ = writeln!(prompt, "[{i}] {}", resolutions[i].surface);
        }
        let completion = match chat.complete(&oa_core::prompts::text(&prompts::TOPIC_ADJUDICATION), &prompt, 800).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "memory: topic adjudication failed");
                return;
            }
        };
        let text = completion.text.trim();
        let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) else {
            return;
        };
        let Ok(parsed) = serde_json::from_str::<Adjudication>(text.get(start..=end).unwrap_or("")) else {
            tracing::warn!("memory: unparsable topic adjudication");
            return;
        };
        for verdict in parsed.resolutions {
            if !unresolved.contains(&verdict.index) {
                continue;
            }
            let Some(target) = verdict.same_as.and_then(|t| existing.get(t)) else {
                continue;
            };
            let resolution = &mut resolutions[verdict.index];
            tracing::info!(surface = %resolution.surface, into = %target.topic, "memory: model merged topic");
            resolution.canonical = Some(target.clone());
            resolution.tier = Tier::Model;
            let proposed = text::sanitize_topic(verdict.label.as_deref().unwrap_or(""));
            if !proposed.is_empty()
                && text::topic_label_is_improvement(&target.topic, &resolution.surface, &proposed)
            {
                resolution.merged_label = Some(proposed);
            }
        }
    }

    /// Whether `incoming` is filed under the tracked subject `tracked`, through the whole
    /// resolution (exact, fuzzy, then the model). For the live evaluation (`tests/live_eval.rs`)
    /// on a fresh store; not part of the API.
    #[doc(hidden)]
    pub async fn eval_same_subject(&self, tracked: &str, incoming: &str) -> bool {
        self.observe_topics(&[tracked.to_owned()]).await;
        let resolved = self.resolve_topics(&[incoming.to_owned()]).await;
        resolved.first().is_some_and(|r| r.canonical.is_some())
    }

    /// Counts the subjects of one run and promotes those that reached the threshold.
    /// Returns the promoted labels.
    pub(crate) async fn observe_topics(&self, topics: &[String]) -> Vec<String> {
        let config = self.config();
        if topics.is_empty() || !config.auto_extract() {
            return Vec::new();
        }
        let surfaces: Vec<String> = topics
            .iter()
            .map(|t| text::sanitize_topic(t))
            .filter(|t| !t.is_empty())
            .collect();
        if surfaces.is_empty() {
            return Vec::new();
        }
        let mut promoted = Vec::new();
        for resolution in self.resolve_topics(&surfaces).await {
            match self.count_topic(&resolution, config.interest_threshold).await {
                Ok(Some(label)) => promoted.push(label),
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e, "memory: count topic failed"),
            }
        }
        promoted
    }

    /// Bumps one resolved subject; promotes it when it has recurred enough.
    async fn count_topic(
        &self,
        resolution: &Resolution,
        threshold: u32,
    ) -> Result<Option<String>, MemoryError> {
        let now = self.now();
        let mut label = resolution
            .canonical
            .as_ref()
            .map_or_else(|| resolution.surface.clone(), |c| c.topic.clone());
        let mut key = text::topic_key(&label);
        if key.is_empty() || self.topic_forgotten(&[&label, &resolution.surface])? {
            return Ok(None);
        }
        let Some(stat) = ({
            let db = self.db();
            let before = db.topic_by_key(&key)?.map_or(0, |s| s.aliases.len());
            let stat = db.bump_topic(&label, &key, &resolution.surface, now)?;
            if stat.as_ref().is_some_and(|s| s.aliases.len() > before) {
                // A new wording changes what the promoted interest should embed to.
                drop_interest_embedding(&db, &label)?;
            }
            stat
        }) else {
            return Ok(None);
        };
        tracing::info!(surface = %resolution.surface, topic = %label, tier = ?resolution.tier, hits = stat.hits, "memory: topic counted");
        if text::topic_looks_like_one_question(&label) {
            tracing::warn!(topic = %label, "memory: topic names one question, not a subject; it will never recur");
        }
        if let Some(better) = &resolution.merged_label {
            let new_key = text::topic_key(better);
            let db = self.db();
            if db.rename_topic(&key, &new_key, better, now)? {
                rename_interest(&db, &label, better, now)?;
                label.clone_from(better);
                key = new_key;
            }
        }
        if stat.promoted_at.is_some() || stat.hits < threshold {
            return Ok(None);
        }
        let draft = MemoryDraft {
            kind: MemoryKind::Interest,
            content: label.clone(),
            topic: label.clone(),
            importance: 3,
            origin: MemoryOrigin::Extracted,
            inferred: false,
            expires_at: None,
            source_session: String::new(),
            source_message: String::new(),
        };
        match self.write(draft, "", WriteSource::Extraction) {
            Ok(item) => self.store_embedding(&item).await,
            Err(MemoryError::PreviouslyForgotten | MemoryError::Sensitive) => {}
            Err(e) => return Err(e),
        }
        // Marked even when the write was refused: a forgotten topic must not re-propose itself.
        self.db().mark_topic_promoted(&key, now)?;
        Ok(Some(label))
    }

    fn topic_forgotten(&self, labels: &[&str]) -> Result<bool, MemoryError> {
        let db = self.db();
        for label in labels {
            if db.has_tombstone(&text::fingerprint(&text::sanitize_content(label)))? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Drops the vector of the interest promoted from `topic`, so the backfill re-embeds it with
/// its new wordings.
fn drop_interest_embedding(db: &crate::store::Store, topic: &str) -> Result<(), MemoryError> {
    let interests = db.list_active_by_kinds(&[MemoryKind::Interest], 100, i64::MIN)?;
    if let Some(item) = interests.iter().find(|i| i.content == topic) {
        db.delete_embedding(&item.id)?;
    }
    Ok(())
}

/// Keeps a promoted interest in step with its renamed subject — unless the user edited it.
fn rename_interest(db: &crate::store::Store, old: &str, new: &str, now: i64) -> Result<(), MemoryError> {
    let interests = db.list_active_by_kinds(&[MemoryKind::Interest], 100, i64::MIN)?;
    if let Some(item) = interests
        .iter()
        .find(|i| i.content == old && i.origin != MemoryOrigin::Manual)
    {
        db.conn.execute(
            "UPDATE memory_items SET content = ?1, topic = ?1, normalized_key = ?2, updated_at = ?3 WHERE id = ?4",
            rusqlite::params![new, text::memory_key(new, new), now, item.id],
        )?;
        db.delete_embedding(&item.id)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! Offline checks of the topic evaluation set (WeKnora `topic_eval_test.go`).
    use serde::Deserialize;

    use super::*;
    use crate::{extract, model::TopicStat};

    #[derive(Deserialize)]
    struct Case {
        name: String,
        tracked: String,
        incoming: String,
        same: bool,
        why: String,
    }

    #[derive(Deserialize)]
    struct Granularity {
        good: String,
        bad: String,
    }

    #[derive(Deserialize)]
    struct GranularitySet {
        cases: Vec<Granularity>,
    }

    #[derive(Deserialize)]
    struct EvalSet {
        cases: Vec<Case>,
        granularity: GranularitySet,
    }

    fn eval_set() -> EvalSet {
        let set: EvalSet = serde_json::from_str(include_str!("../tests/data/topic_evalset.json")).unwrap();
        assert!(!set.cases.is_empty());
        for c in &set.cases {
            assert!(
                !c.tracked.is_empty() && !c.incoming.is_empty() && !c.why.is_empty(),
                "case {}",
                c.name
            );
        }
        set
    }

    fn tracked(label: &str) -> Vec<TopicStat> {
        vec![TopicStat {
            id: "t".into(),
            normalized_key: text::topic_key(label),
            topic: label.into(),
            aliases: Vec::new(),
            hits: 1,
            last_seen_at: 0,
            promoted_at: None,
        }]
    }

    #[test]
    fn cheap_tiers_never_merge_different_subjects() {
        for c in eval_set().cases.iter().filter(|c| !c.same) {
            let existing = tracked(&c.tracked);
            let merged = match_exactly(&c.incoming, &existing).is_some()
                || match_loosely(&c.incoming, &existing).is_some();
            assert!(
                !merged,
                "case {:?}: {:?} must not fold into {:?} without a model — {}",
                c.name, c.incoming, c.tracked, c.why
            );
        }
    }

    #[test]
    fn some_cases_still_need_the_model() {
        let need_model = eval_set()
            .cases
            .iter()
            .filter(|c| {
                let existing = tracked(&c.tracked);
                match_exactly(&c.incoming, &existing).is_none()
                    && match_loosely(&c.incoming, &existing).is_none()
            })
            .count();
        assert!(
            need_model > 0,
            "the cheap tiers are deciding things they cannot know"
        );
    }

    #[test]
    fn the_fuzzy_threshold_sits_in_a_real_gap() {
        let set = eval_set();
        let highest_different = set
            .cases
            .iter()
            .filter(|c| !c.same)
            .map(|c| text::topic_similarity(&c.tracked, &c.incoming))
            .fold(0.0, f64::max);
        let lowest_fuzzy_merged = set
            .cases
            .iter()
            .filter(|c| c.same)
            .map(|c| text::topic_similarity(&c.tracked, &c.incoming))
            .filter(|s| *s >= FUZZY_THRESHOLD)
            .fold(1.0, f64::min);
        assert!(lowest_fuzzy_merged > highest_different);
        assert!(FUZZY_THRESHOLD > highest_different && FUZZY_THRESHOLD <= lowest_fuzzy_merged);
    }

    #[test]
    fn good_subjects_recur_and_query_shaped_ones_do_not() {
        for c in eval_set().granularity.cases {
            assert!(!text::topic_looks_like_one_question(&c.good), "{}", c.good);
            assert!(
                text::topic_looks_like_one_question(&c.bad) || text::topic_similarity(&c.good, &c.bad) < 1.0,
                "{}",
                c.bad
            );
        }
    }

    #[test]
    fn prompts_carry_the_rules_the_eval_set_depends_on() {
        assert!(prompts::TOPIC_ADJUDICATION.default.contains("具体查询"));
        assert!(prompts::TOPIC_ADJUDICATION.default.contains("拿不准就判不同"));
        assert!(!prompts::TOPIC_ADJUDICATION.default.contains("算同一件事，归到已有主题"));
        assert!(prompts::EXTRACTION_SYSTEM.default.contains("RECURS"));
        assert!(prompts::EXTRACTION_SYSTEM.default.contains("belong to the question, not to the subject name"));
        assert!(prompts::EXTRACTION_SYSTEM.default.contains("are categories, not"));
        let segment = extract::Segment {
            lines: vec![extract::Line {
                session: "s".into(),
                message: "m".into(),
                at: 0,
                content: "问题".into(),
            }],
            ..extract::Segment::default()
        };
        let prompt = extract::build_prompt(&segment, &[], &[], &tracked("门店排班管理"), "");
        assert!(
            prompt.contains("SAME subject")
                && prompt.contains("Do not force a fit")
                && prompt.contains("same level of")
        );
        assert!(!prompt.contains("某选手的参赛项目"));
    }

    #[test]
    fn the_extraction_prompt_does_not_dump_every_tracked_topic() {
        let many: Vec<TopicStat> = (0..extract::SHOWN_TOPICS * 3)
            .map(|i| tracked(&format!("主题{i}")).remove(0))
            .collect();
        let segment = extract::Segment::default();
        let prompt = extract::build_prompt(&segment, &[], &[], &many, "");
        assert!(prompt.contains("主题0\n") && !prompt.contains(&format!("主题{}\n", extract::SHOWN_TOPICS)));
    }

    #[test]
    fn the_extraction_eval_set_is_well_formed() {
        #[derive(Deserialize)]
        struct Note {
            kind: String,
            topic: String,
            content: String,
        }
        #[derive(Deserialize)]
        struct ExtractCase {
            name: String,
            #[serde(default)]
            context: Vec<String>,
            lines: Vec<String>,
            #[serde(default)]
            existing: Vec<Note>,
            #[serde(default)]
            expect_targets: Vec<usize>,
        }
        #[derive(Deserialize)]
        struct ExtractSet {
            cases: Vec<ExtractCase>,
        }
        let set: ExtractSet = serde_json::from_str(include_str!("../tests/data/evalset.json")).unwrap();
        let mut names = std::collections::HashSet::new();
        for c in set.cases {
            assert!(names.insert(c.name.clone()), "duplicate case {}", c.name);
            assert!(!c.lines.is_empty(), "case {} has nothing to extract from", c.name);
            let segment = extract::Segment {
                lines: c
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(i, l)| extract::Line {
                        session: "s".into(),
                        message: format!("m{i}"),
                        at: 0,
                        content: l.clone(),
                    })
                    .collect(),
                context: c.context.clone(),
                ..extract::Segment::default()
            };
            let existing: Vec<crate::MemoryItem> = c
                .existing
                .iter()
                .map(|n| crate::MemoryItem {
                    id: String::new(),
                    kind: crate::MemoryKind::parse(&n.kind),
                    content: n.content.clone(),
                    topic: n.topic.clone(),
                    normalized_key: String::new(),
                    importance: 3,
                    origin: crate::MemoryOrigin::Extracted,
                    status: crate::MemoryStatus::Active,
                    source_session: String::new(),
                    source_message: String::new(),
                    valid_from: 0,
                    invalid_at: None,
                    expires_at: None,
                    replaces_id: String::new(),
                    superseded_by: String::new(),
                    last_used_at: None,
                    use_count: 0,
                    created_at: 0,
                    updated_at: 0,
                })
                .collect();
            let prompt = extract::build_prompt(&segment, &existing, &[], &[], "");
            for text in c
                .lines
                .iter()
                .chain(&c.context)
                .chain(c.existing.iter().map(|n| &n.content))
            {
                assert!(
                    prompt.contains(text.as_str()),
                    "case {}: {text:?} missing from the prompt",
                    c.name
                );
            }
            assert!(
                c.expect_targets.iter().all(|t| *t < c.existing.len()),
                "case {}",
                c.name
            );
        }
        assert!(names.len() >= 5);
    }
}
