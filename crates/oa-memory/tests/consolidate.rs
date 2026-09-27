//! Whole-store review, ported from WeKnora's `consolidate_test.go` (single-process cases).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use oa_memory::{ConsolidationSkip, MemoryConfig, MemoryDraft, MemoryKind, MemoryStatus};

async fn note(h: &Harness, kind: MemoryKind, topic: &str, content: &str) -> String {
    let mut draft = MemoryDraft::explicit(kind, content);
    draft.topic = topic.to_owned();
    h.clock.advance(1000);
    h.memory.remember(draft).await.unwrap().id
}

fn active(h: &Harness) -> Vec<String> {
    h.memory
        .list(Some(MemoryStatus::Active), 100, 0)
        .unwrap()
        .0
        .into_iter()
        .map(|i| i.content)
        .collect()
}

#[tokio::test]
async fn near_duplicates_are_merged_when_the_model_agrees() {
    let h = harness(MemoryConfig::default());
    note(
        &h,
        MemoryKind::Fact,
        "生产库",
        "生产数据库是 PostgreSQL 17 部署在法兰克福",
    )
    .await;
    note(
        &h,
        MemoryKind::Fact,
        "线上库",
        "生产数据库用 PostgreSQL 17，部署在法兰克福",
    )
    .await;
    note(&h, MemoryKind::Preference, "回答风格", "回答直接给结论").await;
    h.chat
        .push(r#"{"statement":"生产数据库是 PostgreSQL 17，部署在法兰克福机房"}"#);
    let result = h.memory.consolidate_now().await;
    assert_eq!((result.merged, result.candidates, result.skipped), (1, 1, None));
    let now = active(&h);
    assert_eq!(now.len(), 2, "{now:?}");
    assert!(now.contains(&"生产数据库是 PostgreSQL 17，部署在法兰克福机房".to_owned()));
    assert_eq!(
        h.memory
            .list(Some(MemoryStatus::Superseded), 10, 0)
            .unwrap()
            .0
            .len(),
        2
    );
    let (_, lines, _) = &h.chat.calls()[0];
    assert!(lines.starts_with("- (2026-03-02) "), "{lines}");
}

#[tokio::test]
async fn the_model_can_decline_and_nothing_changes() {
    let h = harness(MemoryConfig::default());
    note(
        &h,
        MemoryKind::Fact,
        "生产库",
        "生产数据库是 PostgreSQL 17 部署在法兰克福",
    )
    .await;
    note(
        &h,
        MemoryKind::Fact,
        "测试库",
        "测试数据库是 PostgreSQL 17 部署在法兰克福",
    )
    .await;
    h.chat.push(r#"{"statement":""}"#);
    let result = h.memory.consolidate_now().await;
    assert_eq!(result.skipped, Some(ConsolidationSkip::ModelDeclined));
    assert_eq!(active(&h).len(), 2);
}

#[tokio::test]
async fn different_kinds_are_never_merged_and_unrelated_items_are_not_candidates() {
    let h = harness(MemoryConfig::default());
    note(&h, MemoryKind::Fact, "a", "生产数据库是 PostgreSQL 17").await;
    note(&h, MemoryKind::Task, "b", "生产数据库是 PostgreSQL 17 要升级").await;
    note(&h, MemoryKind::Preference, "c", "回答直接给结论").await;
    let result = h.memory.consolidate_now().await;
    assert_eq!(result.skipped, Some(ConsolidationSkip::NoCandidates));
    assert_eq!(h.chat.call_count(), 0);
}

#[tokio::test]
async fn without_a_model_candidates_are_reported_but_kept() {
    let clock = FakeClock::at(T0);
    let deps = oa_memory::MemoryDeps {
        chat: None,
        embedder: None,
        transcript: None,
        clock: clock.clone(),
    };
    let memory = oa_memory::Memory::open_in_memory(MemoryConfig::default(), deps).unwrap();
    for (topic, content) in [
        ("x", "生产数据库是 PostgreSQL 17 部署在法兰克福"),
        ("y", "生产数据库用 PostgreSQL 17，部署在法兰克福"),
    ] {
        let mut d = MemoryDraft::explicit(MemoryKind::Fact, content);
        d.topic = topic.into();
        memory.remember(d).await.unwrap();
    }
    let result = memory.consolidate_now().await;
    assert_eq!(
        (result.candidates, result.skipped),
        (1, Some(ConsolidationSkip::ModelUnavailable))
    );
    assert_eq!(memory.list(Some(MemoryStatus::Active), 10, 0).unwrap().1, 2);
}

#[tokio::test]
async fn a_forced_review_is_rate_limited() {
    let h = harness(MemoryConfig::default());
    note(&h, MemoryKind::Fact, "a", "生产数据库是 PostgreSQL 17").await;
    h.memory.consolidate_now().await;
    assert_eq!(
        h.memory.consolidate_now().await.skipped,
        Some(ConsolidationSkip::TooSoon)
    );
    h.clock.advance(61_000);
    assert_ne!(
        h.memory.consolidate_now().await.skipped,
        Some(ConsolidationSkip::TooSoon)
    );
}

#[tokio::test]
async fn stale_tasks_are_demoted_not_deleted() {
    let h = harness(MemoryConfig::default());
    let task = note(&h, MemoryKind::Task, "重构", "重构支付流程").await;
    let fact = note(&h, MemoryKind::Fact, "生产库", "生产库是 PostgreSQL").await;
    h.clock.advance(46 * DAY);
    let result = h.memory.consolidate_now().await;
    assert_eq!(result.demoted, 1);
    let items = h.memory.list(Some(MemoryStatus::Active), 10, 0).unwrap().0;
    let task = items.iter().find(|i| i.id == task).unwrap();
    assert_eq!(task.importance, 1);
    assert_eq!(
        task.origin,
        oa_memory::MemoryOrigin::Explicit,
        "demotion keeps the origin"
    );
    assert_eq!(items.iter().find(|i| i.id == fact).unwrap().importance, 4);
}

#[tokio::test]
async fn overdue_items_are_archived() {
    let h = harness(MemoryConfig::default());
    let mut draft = MemoryDraft::explicit(MemoryKind::Task, "周五交周报");
    draft.expires_at = Some(T0 + DAY);
    h.memory.remember(draft).await.unwrap();
    h.clock.advance(2 * DAY);
    assert_eq!(h.memory.consolidate_now().await.expired, 1);
    assert!(active(&h).is_empty());
    assert_eq!(h.memory.list(Some(MemoryStatus::Archived), 10, 0).unwrap().1, 1);
}

#[tokio::test]
async fn missing_vectors_are_backfilled() {
    let embedder = FakeEmbedder::new(vec![vec!["数据库"], vec!["回答"]]);
    embedder.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let h = harness_with(MemoryConfig::default(), Some(embedder.clone()));
    note(&h, MemoryKind::Fact, "生产库", "生产数据库是 PostgreSQL").await;
    embedder.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    let before = embedder.calls.load(std::sync::atomic::Ordering::SeqCst);
    h.memory.consolidate_now().await;
    assert!(embedder.calls.load(std::sync::atomic::Ordering::SeqCst) > before);
}

#[tokio::test]
async fn nothing_happens_while_memory_is_off() {
    let h = harness(MemoryConfig::default());
    note(&h, MemoryKind::Task, "重构", "重构支付流程").await;
    h.memory.set_enabled(false).unwrap();
    h.clock.advance(46 * DAY);
    assert_eq!(h.memory.consolidate_now().await, Default::default());
}
