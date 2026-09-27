//! Topic counting and promotion, ported from WeKnora's `topic_test.go` (offline cases).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::atomic::Ordering;

use common::*;
use oa_memory::{MemoryConfig, MemoryError, MemoryKind, MemoryStatus};

fn config() -> MemoryConfig {
    MemoryConfig {
        confirm_extracted: false,
        ..auto_config()
    }
}

/// One extraction run in which the model reports `topics` and no memories.
async fn ask(h: &Harness, text: &str, topics: &[&str]) {
    h.clock.advance(1000);
    h.transcript.user("s", h.clock.0.load(Ordering::SeqCst), text);
    h.chat.push(&reply("", topics));
    h.memory.schedule_extraction("s");
    h.memory.run_extraction().await.unwrap();
}

fn interests(h: &Harness, status: MemoryStatus) -> Vec<String> {
    h.memory
        .list(Some(status), 100, 0)
        .unwrap()
        .0
        .into_iter()
        .filter(|i| i.kind == MemoryKind::Interest)
        .map(|i| i.content)
        .collect()
}

#[tokio::test]
async fn a_recurring_subject_becomes_an_interest_at_the_threshold() {
    let h = harness(config());
    ask(&h, "排班表怎么排", &["门店排班管理"]).await;
    ask(&h, "早班晚班怎么轮", &["门店排班管理"]).await;
    assert!(interests(&h, MemoryStatus::Active).is_empty());
    let (topics, total, threshold) = h.memory.topics(10, 0).unwrap();
    assert_eq!((total, threshold, topics[0].hits), (1, 3, 2));
    ask(&h, "节假日排班", &["门店排班管理"]).await;
    assert_eq!(
        interests(&h, MemoryStatus::Active),
        vec!["门店排班管理".to_owned()]
    );
    assert_eq!(
        h.memory.topics(10, 0).unwrap().1,
        0,
        "promoted topics leave the counting list"
    );
    ask(&h, "再问一次排班", &["门店排班管理"]).await;
    assert_eq!(interests(&h, MemoryStatus::Active).len(), 1, "promoted only once");
}

#[tokio::test]
async fn a_promotion_waits_for_confirmation_when_asked_to() {
    let h = harness(auto_config());
    for q in ["一", "二", "三"] {
        ask(&h, &format!("排班问题{q}"), &["门店排班管理"]).await;
    }
    assert!(interests(&h, MemoryStatus::Active).is_empty());
    assert_eq!(
        interests(&h, MemoryStatus::Pending),
        vec!["门店排班管理".to_owned()]
    );
}

#[tokio::test]
async fn cosmetic_variants_count_as_one_subject_without_a_model_call() {
    let h = harness(config());
    ask(&h, "问题一", &["门店的排班管理"]).await;
    let calls = h.chat.call_count();
    ask(&h, "问题二", &["门店排班管理"]).await;
    // One call for the extraction itself, none for adjudication.
    assert_eq!(h.chat.call_count(), calls + 1);
    let (topics, total, _) = h.memory.topics(10, 0).unwrap();
    assert_eq!((total, topics[0].hits), (1, 2));
}

#[tokio::test]
async fn the_model_merges_paraphrases_and_may_only_sharpen_the_label() {
    let h = harness(config());
    ask(&h, "问题一", &["CI 流水线"]).await;
    h.clock.advance(1000);
    h.transcript.user("s", h.clock.0.load(Ordering::SeqCst), "问题二");
    h.chat.push(&reply("", &["持续集成流水线"]));
    h.chat
        .push(r#"{"resolutions":[{"index":0,"same_as":0,"label":"持续集成 CI 流水线"}]}"#);
    h.memory.schedule_extraction("s");
    h.memory.run_extraction().await.unwrap();
    let (topics, total, _) = h.memory.topics(10, 0).unwrap();
    assert_eq!(total, 1);
    assert_eq!(topics[0].topic, "持续集成 CI 流水线");
    assert_eq!(topics[0].hits, 2);
    assert!(
        h.chat
            .calls()
            .iter()
            .any(|(_, user, _)| user.contains("[0] CI 流水线"))
    );
}

#[tokio::test]
async fn a_generalising_label_from_the_model_is_refused() {
    let h = harness(config());
    ask(&h, "问题一", &["门店排班管理"]).await;
    h.clock.advance(1000);
    h.transcript.user("s", h.clock.0.load(Ordering::SeqCst), "问题二");
    h.chat.push(&reply("", &["店员班次安排"]));
    h.chat
        .push(r#"{"resolutions":[{"index":0,"same_as":0,"label":"门店"}]}"#);
    h.memory.schedule_extraction("s");
    h.memory.run_extraction().await.unwrap();
    let (topics, _, _) = h.memory.topics(10, 0).unwrap();
    assert_eq!(topics[0].topic, "门店排班管理");
    assert_eq!(topics[0].hits, 2);
}

#[tokio::test]
async fn unclear_verdicts_keep_subjects_apart() {
    let h = harness(config());
    ask(&h, "问题一", &["门店排班管理"]).await;
    h.clock.advance(1000);
    h.transcript.user("s", h.clock.0.load(Ordering::SeqCst), "问题二");
    h.chat.push(&reply("", &["财务报表审计"]));
    h.chat.push(r#"{"resolutions":[{"index":0,"same_as":null}]}"#);
    h.memory.schedule_extraction("s");
    h.memory.run_extraction().await.unwrap();
    assert_eq!(h.memory.topics(10, 0).unwrap().1, 2);
}

#[tokio::test]
async fn a_deleted_topic_is_never_counted_again() {
    let h = harness(config());
    ask(&h, "问题一", &["门店排班管理"]).await;
    let id = h.memory.topics(10, 0).unwrap().0[0].id.clone();
    h.memory.delete_topic(&id).unwrap();
    for q in ["二", "三", "四"] {
        ask(&h, &format!("问题{q}"), &["门店排班管理"]).await;
    }
    assert_eq!(h.memory.topics(10, 0).unwrap().1, 0);
    assert!(interests(&h, MemoryStatus::Active).is_empty());
}

#[tokio::test]
async fn a_forgotten_interest_is_not_promoted_again() {
    let h = harness(config());
    for q in ["一", "二", "三"] {
        ask(&h, &format!("问题{q}"), &["门店排班管理"]).await;
    }
    let item = h
        .memory
        .list(Some(MemoryStatus::Active), 10, 0)
        .unwrap()
        .0
        .remove(0);
    h.memory.forget(&item.id).unwrap();
    for q in ["四", "五", "六", "七"] {
        ask(&h, &format!("问题{q}"), &["门店排班管理"]).await;
    }
    assert!(interests(&h, MemoryStatus::Active).is_empty());
    assert!(interests(&h, MemoryStatus::Pending).is_empty());
}

#[tokio::test]
async fn a_user_can_promote_a_topic_early() {
    let h = harness(config());
    ask(&h, "问题一", &["门店排班管理"]).await;
    let id = h.memory.topics(10, 0).unwrap().0[0].id.clone();
    let item = h.memory.promote_topic(&id).await.unwrap();
    assert_eq!(
        (item.kind, item.status),
        (MemoryKind::Interest, MemoryStatus::Active)
    );
    assert!(matches!(
        h.memory.promote_topic(&id).await,
        Err(MemoryError::NotFound)
    ));
}

#[tokio::test]
async fn topics_are_ignored_in_explicit_only_mode() {
    let h = harness(MemoryConfig::default());
    for q in ["一", "二", "三"] {
        ask(&h, &format!("问题{q}"), &["门店排班管理"]).await;
    }
    assert_eq!(h.memory.topics(10, 0).unwrap().1, 0);
}
