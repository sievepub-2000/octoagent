//! Write path, inbox and recall, ported from WeKnora's `service_test.go`, `quality_test.go`,
//! `search_test.go`, `retrieval_test.go` and `vector_test.go` (single-user cases).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use oa_memory::{
    MemoryConfig, MemoryDraft, MemoryError, MemoryItem, MemoryKind, MemoryOrigin, MemoryStatus, limits,
};

fn draft(kind: MemoryKind, topic: &str, content: &str) -> MemoryDraft {
    MemoryDraft {
        topic: topic.into(),
        ..MemoryDraft::explicit(kind, content)
    }
}

fn manual(kind: MemoryKind, topic: &str, content: &str) -> MemoryDraft {
    MemoryDraft {
        origin: MemoryOrigin::Manual,
        importance: 3,
        ..draft(kind, topic, content)
    }
}

fn contents(items: &[MemoryItem]) -> Vec<String> {
    items.iter().map(|i| i.content.clone()).collect()
}

fn listed(h: &Harness, status: MemoryStatus) -> Vec<MemoryItem> {
    h.memory.list(Some(status), 100, 0).unwrap().0
}

/// Runs one extraction over `lines` in a fresh session, the model answering `answer`.
async fn extract(h: &Harness, session: &str, lines: &[&str], answer: &str) {
    for line in lines {
        h.clock.advance(1000);
        h.transcript
            .user(session, h.clock.0.load(std::sync::atomic::Ordering::SeqCst), line);
    }
    h.chat.push(answer);
    h.memory.schedule_extraction(session);
    h.memory.run_extraction().await.unwrap();
}

#[tokio::test]
async fn remember_stores_and_recalls() {
    let h = harness(MemoryConfig::default());
    h.memory
        .remember(draft(
            MemoryKind::Preference,
            "回答风格",
            "回答直接给结论，不要铺垫",
        ))
        .await
        .unwrap();
    let recall = h.memory.recall("今天天气怎么样").await;
    assert!(
        recall.prompt.contains("回答直接给结论"),
        "preferences are resident: {}",
        recall.prompt
    );
    assert_eq!(recall.used.len(), 1);
}

#[tokio::test]
async fn explicit_memory_is_always_available_whatever_its_kind() {
    let h = harness(MemoryConfig::default());
    h.memory
        .remember(draft(MemoryKind::Fact, "", "生产库是 PostgreSQL 17"))
        .await
        .unwrap();
    assert!(
        h.memory
            .recall("周报怎么写")
            .await
            .prompt
            .contains("PostgreSQL 17")
    );
}

#[tokio::test]
async fn a_manual_fact_needs_a_query_match() {
    let h = harness(MemoryConfig::default());
    h.memory
        .remember(manual(MemoryKind::Fact, "在用的数据库", "生产库是 PostgreSQL 17"))
        .await
        .unwrap();
    assert!(h.memory.recall("周报怎么写").await.prompt.is_empty());
    let recall = h.memory.recall("生产库的连接池怎么配").await;
    assert!(recall.prompt.contains("PostgreSQL 17"));
    assert_eq!(recall.prompt.matches("PostgreSQL 17").count(), 1, "listed once");
}

#[tokio::test]
async fn contradiction_supersedes_rather_than_deletes() {
    let h = harness(MemoryConfig::default());
    let old = h
        .memory
        .remember(draft(MemoryKind::Fact, "在用的数据库", "生产库用的是 MySQL"))
        .await
        .unwrap();
    h.clock.advance(1000);
    let new = h
        .memory
        .remember(draft(MemoryKind::Fact, "在用的数据库", "生产库已迁到 PostgreSQL"))
        .await
        .unwrap();
    assert_eq!(
        contents(&listed(&h, MemoryStatus::Active)),
        ["生产库已迁到 PostgreSQL"]
    );
    let superseded = listed(&h, MemoryStatus::Superseded);
    assert_eq!(superseded[0].id, old.id);
    assert_eq!(superseded[0].superseded_by, new.id);
}

#[tokio::test]
async fn repeating_or_restating_does_not_duplicate() {
    let h = harness(MemoryConfig::default());
    let a = h
        .memory
        .remember(draft(MemoryKind::Fact, "", "生产库是 PostgreSQL"))
        .await
        .unwrap();
    let b = h
        .memory
        .remember(draft(MemoryKind::Fact, "", "生产库是 PostgreSQL"))
        .await
        .unwrap();
    assert_eq!(a.id, b.id, "identical statement keeps its row");
    let c = h
        .memory
        .remember(draft(MemoryKind::Fact, "", "我们的生产库是 PostgreSQL"))
        .await
        .unwrap();
    assert_eq!(
        listed(&h, MemoryStatus::Active).len(),
        1,
        "a longer restatement supersedes the shorter"
    );
    assert_eq!(listed(&h, MemoryStatus::Active)[0].id, c.id);
    let d = h
        .memory
        .remember(draft(MemoryKind::Fact, "", "生产库是 PostgreSQL"))
        .await
        .unwrap();
    assert_eq!(d.id, c.id, "a shorter restatement is already covered");
}

#[tokio::test]
async fn different_facts_sharing_words_are_kept() {
    let h = harness(MemoryConfig::default());
    h.memory
        .remember(draft(MemoryKind::Fact, "生产库", "生产库是 PostgreSQL"))
        .await
        .unwrap();
    h.memory
        .remember(draft(MemoryKind::Fact, "测试库", "测试库是 SQLite"))
        .await
        .unwrap();
    assert_eq!(listed(&h, MemoryStatus::Active).len(), 2);
}

#[tokio::test]
async fn switches_turn_reading_and_writing_off() {
    let h = harness(MemoryConfig {
        enabled: false,
        ..MemoryConfig::default()
    });
    let err = h
        .memory
        .remember(draft(MemoryKind::Fact, "", "生产库是 PostgreSQL"))
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::Disabled) && err.code() == "OA-AGENT-0301");
    let h = harness(MemoryConfig::default());
    h.memory
        .remember(draft(MemoryKind::Preference, "", "回答要简短"))
        .await
        .unwrap();
    h.memory.set_enabled(false).unwrap();
    assert!(h.memory.recall("随便问问").await.prompt.is_empty());
    assert!(h.memory.search("回答", 5).await.is_empty());
    assert!(!h.memory.settings().unwrap().enabled);
    h.memory.set_enabled(true).unwrap();
    assert!(!h.memory.recall("随便问问").await.prompt.is_empty());
}

#[tokio::test]
async fn the_capacity_cap_archives_the_lowest_ranked() {
    let h = harness(MemoryConfig {
        max_items: 3,
        ..MemoryConfig::default()
    });
    for (i, importance) in [5u8, 1, 4, 3].into_iter().enumerate() {
        h.clock.advance(1000);
        let d = MemoryDraft {
            importance,
            ..manual(MemoryKind::Fact, &format!("主题{i}"), &format!("第{i}条事实内容"))
        };
        h.memory.remember(d).await.unwrap();
    }
    assert_eq!(listed(&h, MemoryStatus::Active).len(), 3);
    assert_eq!(contents(&listed(&h, MemoryStatus::Archived)), ["第1条事实内容"]);
}

#[tokio::test]
async fn forget_and_clear_leave_tombstones() {
    let h = harness(MemoryConfig::default());
    let item = h
        .memory
        .remember(draft(MemoryKind::Fact, "", "生产库是 PostgreSQL"))
        .await
        .unwrap();
    h.memory.forget(&item.id).unwrap();
    assert!(matches!(h.memory.forget(&item.id), Err(MemoryError::NotFound)));
    let again = h
        .memory
        .remember(draft(MemoryKind::Fact, "", "生产库是 postgresql！"))
        .await;
    assert!(
        matches!(again, Err(MemoryError::PreviouslyForgotten)),
        "same fingerprint"
    );
    h.memory
        .remember(draft(MemoryKind::Preference, "", "回答要简短"))
        .await
        .unwrap();
    assert_eq!(h.memory.clear().unwrap(), 1);
    assert!(h.memory.list(None, 10, 0).unwrap().0.is_empty());
    assert!(matches!(
        h.memory
            .remember(draft(MemoryKind::Preference, "", "回答要简短"))
            .await,
        Err(MemoryError::PreviouslyForgotten)
    ));
}

#[tokio::test]
async fn sensitive_material_is_redacted_or_dropped() {
    let h = harness(MemoryConfig::default());
    let err = h
        .memory
        .remember(draft(MemoryKind::Fact, "", "sk-abcdefghijklmnop0123456789ABCDEF"))
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::Sensitive));
    let kept = h
        .memory
        .remember(draft(
            MemoryKind::Fact,
            "",
            "生产库的密码是 hunter2xyz，库跑在法兰克福",
        ))
        .await
        .unwrap();
    assert!(kept.content.contains(oa_memory::REDACTED) && !kept.content.contains("hunter2"));
}

#[tokio::test]
async fn update_becomes_manual_keeps_its_topic_and_can_still_supersede() {
    let h = harness(MemoryConfig::default());
    let item = h
        .memory
        .remember(draft(MemoryKind::Fact, "在用的数据库", "生产库是 MySQL"))
        .await
        .unwrap();
    let edited = h.memory.update(&item.id, "生产库是 MySQL 8.0", 5).await.unwrap();
    assert_eq!(
        (edited.origin, edited.importance, edited.topic.as_str()),
        (MemoryOrigin::Manual, 5, "在用的数据库")
    );
    h.memory
        .remember(draft(MemoryKind::Fact, "在用的数据库", "生产库迁到了 PostgreSQL"))
        .await
        .unwrap();
    assert_eq!(
        contents(&listed(&h, MemoryStatus::Active)),
        ["生产库迁到了 PostgreSQL"]
    );
}

#[tokio::test]
async fn interests_are_resident_but_only_relevant_ones_are_reported() {
    let h = harness(MemoryConfig::default());
    h.memory
        .remember(manual(MemoryKind::Interest, "医疗影像分割", "医疗影像分割"))
        .await
        .unwrap();
    let recall = h.memory.recall("我在做什么方向").await;
    assert!(
        recall.prompt.contains("医疗影像分割"),
        "present regardless of the question"
    );
    assert!(recall.used.is_empty(), "but not reported as pulled in by it");
    assert_eq!(h.memory.recall("影像分割模型怎么调").await.used.len(), 1);
}

#[tokio::test]
async fn interests_beyond_the_cap_are_chosen_by_relevance() {
    let h = harness(MemoryConfig::default());
    for i in 0..8 {
        h.clock.advance(1000);
        h.memory
            .remember(manual(
                MemoryKind::Interest,
                &format!("话题{i}"),
                &format!("兴趣话题{i}号"),
            ))
            .await
            .unwrap();
    }
    h.memory
        .remember(MemoryDraft {
            importance: 1,
            ..manual(MemoryKind::Interest, "", "报销流程")
        })
        .await
        .unwrap();
    let recall = h.memory.recall("报销流程怎么走").await;
    assert!(
        recall.prompt.contains("报销流程"),
        "the relevant one survives the cap: {}",
        recall.prompt
    );
    let injected = recall.prompt.matches("兴趣话题").count() + 1;
    assert_eq!(injected, limits::RESIDENT_INTEREST_MAX_ITEMS);
}

#[tokio::test]
async fn the_block_stays_within_its_budget() {
    let h = harness(MemoryConfig::default());
    for i in 0..40 {
        h.memory
            .remember(manual(
                MemoryKind::Preference,
                &format!("偏好{i}"),
                &format!("第{i}条偏好：{}", "很长".repeat(20)),
            ))
            .await
            .unwrap();
    }
    let recall = h.memory.recall("随便").await;
    let body = recall.prompt.split("if it contradicts a note.\n").nth(1).unwrap();
    assert!(body.trim_end_matches("\n</user_memory>").chars().count() <= limits::BLOCK_CHARS);
}

#[tokio::test]
async fn pending_items_never_reach_a_prompt_until_confirmed() {
    let h = harness(auto_config());
    let fact = r#"{"action":"add","target":null,"kind":"fact","topic":"在用的数据库","content":"生产库是 PostgreSQL","importance":4,"source":1}"#;
    extract(&h, "s1", &["我们生产库是 PostgreSQL"], &reply(fact, &[])).await;
    let inbox = h.memory.inbox().unwrap();
    assert_eq!(
        contents(&inbox),
        ["生产库是 PostgreSQL"],
        "extracted items wait for confirmation"
    );
    assert!(h.memory.recall("生产库连接池").await.prompt.is_empty());
    assert!(h.memory.search("生产库", 5).await.is_empty());
    h.memory.confirm(&inbox[0].id).unwrap();
    assert!(
        h.memory
            .recall("生产库连接池")
            .await
            .prompt
            .contains("PostgreSQL")
    );
    assert_eq!(h.memory.settings().unwrap().pending_items, 0);
}

#[tokio::test]
async fn a_proposal_does_not_replace_an_active_fact_until_confirmed() {
    let h = harness(auto_config());
    let active = h
        .memory
        .remember(draft(MemoryKind::Fact, "在用的数据库", "生产库是 MySQL"))
        .await
        .unwrap();
    let update = r#"{"action":"update","target":0,"kind":"fact","topic":"在用的数据库","content":"生产库已迁到 PostgreSQL","importance":4,"source":1}"#;
    extract(&h, "s1", &["我们上周迁到 PostgreSQL 了"], &reply(update, &[])).await;
    assert_eq!(contents(&listed(&h, MemoryStatus::Active)), ["生产库是 MySQL"]);
    let proposal = h.memory.inbox().unwrap().remove(0);
    assert_eq!(proposal.replaces_id, active.id);
    h.memory.confirm(&proposal.id).unwrap();
    assert_eq!(
        contents(&listed(&h, MemoryStatus::Active)),
        ["生产库已迁到 PostgreSQL"]
    );
    assert_eq!(listed(&h, MemoryStatus::Superseded)[0].id, active.id);
}

#[tokio::test]
async fn editing_a_fact_invalidates_proposals_based_on_its_old_wording() {
    let h = harness(auto_config());
    let active = h
        .memory
        .remember(draft(MemoryKind::Fact, "在用的数据库", "生产库是 MySQL"))
        .await
        .unwrap();
    let update = r#"{"action":"update","target":0,"kind":"fact","topic":"在用的数据库","content":"生产库已迁到 PostgreSQL","source":1}"#;
    extract(&h, "s1", &["迁到 PostgreSQL 了"], &reply(update, &[])).await;
    let proposal = h.memory.inbox().unwrap().remove(0);
    h.memory.update(&active.id, "生产库是 MySQL 8", 4).await.unwrap();
    assert!(h.memory.inbox().unwrap().is_empty());
    assert!(matches!(
        h.memory.confirm(&proposal.id),
        Err(MemoryError::Conflict)
    ));
}

#[tokio::test]
async fn rejecting_a_guess_stops_it_coming_back() {
    let h = harness(auto_config());
    let guess = r#"{"action":"add","target":null,"kind":"profile","topic":"可能的身份","content":"可能在负责仓库单据管理","importance":2,"source":1,"inferred":true}"#;
    extract(&h, "s1", &["三号仓库的入库单要保留多久？"], &reply(guess, &[])).await;
    let proposal = h.memory.inbox().unwrap().remove(0);
    h.memory.reject(&proposal.id).unwrap();
    extract(&h, "s1", &["四号仓库呢？"], &reply(guess, &[])).await;
    assert!(
        h.memory.inbox().unwrap().is_empty(),
        "the same guess is not proposed again"
    );
}

#[tokio::test]
async fn a_repeated_guess_does_not_stack_up_in_the_inbox() {
    let h = harness(auto_config());
    let guess = r#"{"action":"add","target":null,"kind":"profile","topic":"可能的身份","content":"可能在做仓储管理","source":1,"inferred":true}"#;
    extract(&h, "s1", &["入库单保留多久"], &reply(guess, &[])).await;
    extract(&h, "s2", &["出库单怎么打印"], &reply(guess, &[])).await;
    assert_eq!(h.memory.inbox().unwrap().len(), 1);
}

#[tokio::test]
async fn search_reaches_past_the_turn_budget_and_never_resurrects() {
    let h = harness(MemoryConfig::default());
    for i in 0..12 {
        h.memory
            .remember(manual(
                MemoryKind::Fact,
                &format!("部署{i}"),
                &format!("服务{i}部署在法兰克福机房"),
            ))
            .await
            .unwrap();
    }
    assert_eq!(
        h.memory.recall("法兰克福机房").await.used.len(),
        limits::RECALL_MAX_ITEMS
    );
    assert_eq!(
        h.memory.search("法兰克福机房", 0).await.len(),
        limits::SEARCH_DEFAULT_ITEMS
    );
    assert_eq!(h.memory.search("法兰克福机房", 999).await.len(), 12);
    h.memory
        .remember(manual(MemoryKind::Fact, "部署0", "服务0已迁到新加坡"))
        .await
        .unwrap();
    let found = contents(&h.memory.search("服务0", 20).await);
    assert!(
        found.contains(&"服务0已迁到新加坡".to_owned())
            && !found.contains(&"服务0部署在法兰克福机房".to_owned())
    );
    assert!(h.memory.search("   ", 5).await.is_empty());
}

#[tokio::test]
async fn search_covers_resident_kinds_too() {
    let h = harness(MemoryConfig::default());
    h.memory
        .remember(manual(MemoryKind::Preference, "文档格式", "报告正文用宋体小四"))
        .await
        .unwrap();
    assert_eq!(h.memory.search("报告字体", 5).await.len(), 1);
}

#[tokio::test]
async fn expired_tasks_leave_the_context() {
    let h = harness(MemoryConfig::default());
    let d = MemoryDraft {
        expires_at: Some(T0 + 7 * DAY),
        ..manual(MemoryKind::Task, "支付重构", "本周完成支付流程重构")
    };
    h.memory.remember(d).await.unwrap();
    assert!(
        h.memory
            .recall("支付流程重构进度")
            .await
            .prompt
            .contains("支付流程重构")
    );
    h.clock.advance(8 * DAY);
    assert!(h.memory.recall("支付流程重构进度").await.prompt.is_empty());
}

#[tokio::test]
async fn used_memories_are_counted() {
    let h = harness(MemoryConfig::default());
    let item = h
        .memory
        .remember(draft(MemoryKind::Preference, "", "回答要简短"))
        .await
        .unwrap();
    h.memory.recall("回答问题").await;
    h.memory.search("回答", 5).await;
    let stored = h
        .memory
        .list(Some(MemoryStatus::Active), 5, 0)
        .unwrap()
        .0
        .remove(0);
    assert_eq!((stored.id, stored.use_count), (item.id, 2));
}

fn concepts() -> Vec<Vec<&'static str>> {
    vec![
        vec!["结论", "铺垫", "简短", "直接"],
        vec!["数据库", "postgres", "mysql", "生产库"],
        vec!["周报", "汇报"],
    ]
}

#[tokio::test]
async fn a_reworded_memory_is_still_found_by_meaning() {
    let embedder = FakeEmbedder::new(concepts());
    let h = harness_with(MemoryConfig::default(), Some(embedder));
    h.memory
        .remember(manual(MemoryKind::Fact, "说话习惯", "别铺垫那么多"))
        .await
        .unwrap();
    assert!(
        h.memory.search("回答直接给结论", 5).await.len() == 1,
        "no shared words, same meaning"
    );
    assert!(
        h.memory.search("周报", 5).await.is_empty(),
        "unrelated memories are not pulled in"
    );
}

#[tokio::test]
async fn recall_degrades_to_lexical_when_the_embedder_fails() {
    let embedder = FakeEmbedder::new(concepts());
    let h = harness_with(MemoryConfig::default(), Some(embedder.clone()));
    h.memory
        .remember(manual(MemoryKind::Fact, "数据库", "生产库是 PostgreSQL"))
        .await
        .unwrap();
    embedder.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        h.memory
            .recall("生产库的备份")
            .await
            .prompt
            .contains("PostgreSQL")
    );
    assert!(h.memory.search("结论", 5).await.is_empty());
}

#[tokio::test]
async fn vector_recall_can_be_turned_off() {
    let embedder = FakeEmbedder::new(concepts());
    let h = harness_with(
        MemoryConfig {
            vector_recall: false,
            ..MemoryConfig::default()
        },
        Some(embedder.clone()),
    );
    h.memory
        .remember(manual(MemoryKind::Fact, "说话习惯", "别铺垫那么多"))
        .await
        .unwrap();
    assert_eq!(embedder.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(h.memory.search("回答直接给结论", 5).await.is_empty());
}
