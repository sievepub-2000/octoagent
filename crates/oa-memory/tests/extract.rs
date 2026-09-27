//! Background distillation, ported from WeKnora's `extract_test.go`, `regression_test.go` and
//! `coverage_test.go` (single-process cases; leases and queue migration do not apply).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::{Arc, atomic::Ordering};

use common::*;
use oa_memory::{Memory, MemoryConfig, MemoryDeps, MemoryDraft, MemoryKind, MemoryStatus};

fn active_config() -> MemoryConfig {
    MemoryConfig {
        confirm_extracted: false,
        ..auto_config()
    }
}

fn now(h: &Harness) -> i64 {
    h.clock.0.load(Ordering::SeqCst)
}

fn add(h: &Harness, session: &str, text: &str) -> String {
    h.clock.advance(1000);
    h.transcript.user(session, now(h), text)
}

async fn run(h: &Harness, session: &str) -> oa_memory::ExtractionReport {
    h.memory.schedule_extraction(session);
    h.memory.run_extraction().await.unwrap()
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

const PROFILE: &str = r#"{"action":"add","target":null,"kind":"profile","topic":"职业","content":"在医疗影像公司做后端，主要用 Go","importance":4,"source":1,"expires_at":null}"#;

#[tokio::test]
async fn reads_only_user_messages_and_records_what_they_said() {
    let h = harness(active_config());
    add(&h, "s1", "我在一家做医疗影像的公司写后端，主要用 Go");
    h.transcript
        .assistant("s1", now(&h) + 1, "好的，我记下了 ASSISTANT-ONLY");
    h.chat.push(&reply(PROFILE, &["医疗影像后端开发"]));
    let report = run(&h, "s1").await;
    assert_eq!((report.segments, report.stored), (1, 1));
    let (system, user, budget) = h.chat.calls()[0].clone();
    assert!(system.contains("long-term notes") && budget == 1200);
    assert!(user.contains("医疗影像") && !user.contains("ASSISTANT-ONLY"));
    assert_eq!(active(&h), ["在医疗影像公司做后端，主要用 Go"]);
}

#[tokio::test]
async fn nothing_runs_in_explicit_only_mode_or_when_off() {
    let h = harness(MemoryConfig::default());
    add(&h, "s1", "我写 Go");
    assert_eq!(run(&h, "s1").await, oa_memory::ExtractionReport::default());
    assert_eq!(h.chat.call_count(), 0);
    let h = harness(MemoryConfig {
        enabled: false,
        ..active_config()
    });
    add(&h, "s1", "我写 Go");
    run(&h, "s1").await;
    assert_eq!(h.chat.call_count(), 0);
}

#[tokio::test]
async fn update_and_delete_address_existing_notes_by_index() {
    let h = harness(active_config());
    h.memory
        .remember(MemoryDraft {
            topic: "在用的数据库".into(),
            ..MemoryDraft::explicit(MemoryKind::Fact, "生产库用的是 MySQL")
        })
        .await
        .unwrap();
    h.memory
        .remember(MemoryDraft {
            topic: "在做的重构".into(),
            ..MemoryDraft::explicit(MemoryKind::Task, "重构支付流程")
        })
        .await
        .unwrap();
    add(&h, "s1", "我们上周把生产库迁到 PostgreSQL 了，支付重构也不做了");
    let decisions = r#"{"action":"update","target":1,"kind":"fact","topic":"x","content":"生产库已从 MySQL 迁到 PostgreSQL","source":1},
        {"action":"delete","target":0,"kind":"task","topic":"x","content":"","source":1}"#;
    h.chat.push(&reply(decisions, &[]));
    run(&h, "s1").await;
    let prompt = &h.chat.calls()[0].1;
    assert!(
        prompt.contains("[0] [task] (topic: 在做的重构) 重构支付流程"),
        "{prompt}"
    );
    assert_eq!(active(&h), ["生产库已从 MySQL 迁到 PostgreSQL"]);
    let superseded = h.memory.list(Some(MemoryStatus::Superseded), 10, 0).unwrap().0;
    assert_eq!(superseded.len(), 2);
}

#[tokio::test]
async fn invalid_targets_and_empty_actions_are_ignored_without_dropping_the_rest() {
    let h = harness(active_config());
    add(&h, "s1", "以后回答直接给结论");
    let decisions = r#"{"action":"update","target":7,"kind":"fact","topic":"x","content":"幽灵","source":1},
        {"action":"","kind":"fact","topic":"y","content":"空动作","source":1},
        {"action":"add","target":null,"kind":"preference","topic":"回答风格","content":"回答直接给结论","importance":5,"source":1}"#;
    h.chat.push(&reply(decisions, &[]));
    run(&h, "s1").await;
    assert_eq!(active(&h), ["回答直接给结论"]);
}

#[tokio::test]
async fn duplicate_topics_in_one_response_do_not_churn() {
    let h = harness(active_config());
    add(&h, "s1", "我用 Go，也写点 Rust");
    let decisions = r#"{"action":"add","kind":"profile","topic":"编程语言","content":"主要用 Go","source":1},
        {"action":"add","kind":"profile","topic":"编程语言","content":"主要用 Rust","source":1}"#;
    h.chat.push(&reply(decisions, &[]));
    run(&h, "s1").await;
    assert_eq!(active(&h), ["主要用 Go"]);
    assert!(
        h.memory
            .list(Some(MemoryStatus::Superseded), 10, 0)
            .unwrap()
            .0
            .is_empty()
    );
}

#[tokio::test]
async fn caps_items_per_segment() {
    let h = harness(active_config());
    add(&h, "s1", "很多信息");
    let many: Vec<String> = (0..12)
        .map(|i| format!(r#"{{"action":"add","kind":"fact","topic":"主题{i}","content":"第{i}件事情的内容","source":1}}"#))
        .collect();
    h.chat.push(&reply(&many.join(","), &[]));
    run(&h, "s1").await;
    assert_eq!(active(&h).len(), 8);
}

#[tokio::test]
async fn fenced_json_is_parsed_and_unusable_output_keeps_messages_unread() {
    let h = harness(active_config());
    add(&h, "s1", "我在医疗影像公司写后端");
    h.chat.push("这不是 JSON");
    let first = run(&h, "s1").await;
    assert_eq!(first.stored, 0);
    h.chat
        .push(&format!("好的：\n```json\n{}\n```", reply(PROFILE, &[])));
    run(&h, "s1").await;
    assert_eq!(active(&h).len(), 1, "the retry read the same message");
    let prompts: Vec<String> = h.chat.calls().into_iter().map(|c| c.1).collect();
    assert!(prompts[1].contains("医疗影像"));
}

#[tokio::test]
async fn a_poison_segment_is_skipped_after_bounded_retries() {
    let h = harness(active_config());
    add(&h, "s1", "第一段");
    h.chat.always("garbage");
    for _ in 0..3 {
        run(&h, "s1").await;
    }
    h.chat.always(&reply("", &[]));
    add(&h, "s1", "第二段");
    let calls_before = h.chat.call_count();
    run(&h, "s1").await;
    assert!(h.chat.call_count() > calls_before);
    let last = h.chat.calls().last().unwrap().1.clone();
    let transcript = last.split("<transcript>").nth(1).unwrap();
    assert!(
        transcript.contains("第二段") && !transcript.contains("第一段"),
        "the poison range was skipped: {last}"
    );
}

#[tokio::test]
async fn truncation_is_retried_with_more_room() {
    let h = harness(active_config());
    add(&h, "s1", "我在医疗影像公司写后端");
    h.chat.push_truncated();
    h.chat.push(&reply(PROFILE, &[]));
    run(&h, "s1").await;
    let budgets: Vec<u32> = h.chat.calls().iter().map(|c| c.2).collect();
    assert_eq!(budgets, [1200, 4000]);
    assert_eq!(active(&h).len(), 1);
}

#[tokio::test]
async fn a_truncated_run_does_not_swallow_the_messages() {
    let h = harness(active_config());
    add(&h, "s1", "我在医疗影像公司写后端");
    h.chat.push_truncated();
    h.chat.push_truncated();
    run(&h, "s1").await;
    h.chat.push(&reply(PROFILE, &[]));
    run(&h, "s1").await;
    assert_eq!(active(&h).len(), 1);
}

#[tokio::test]
async fn an_unreachable_or_missing_model_leaves_messages_unread() {
    let h = harness(active_config());
    add(&h, "s1", "我在医疗影像公司写后端");
    h.chat.push_error();
    run(&h, "s1").await;
    h.chat.push(&reply(PROFILE, &[]));
    run(&h, "s1").await;
    assert_eq!(active(&h).len(), 1);

    let transcript = FakeTranscript::new();
    transcript.user("s1", T0, "我写 Go");
    let memory = Memory::open_in_memory(
        active_config(),
        MemoryDeps {
            transcript: Some(transcript),
            clock: FakeClock::at(T0 + 1000),
            ..MemoryDeps::default()
        },
    )
    .unwrap();
    memory.schedule_extraction("s1");
    assert!(memory.run_extraction().await.unwrap().no_model);
}

#[tokio::test]
async fn a_long_silence_starts_a_new_segment_and_sessions_are_separate() {
    let h = harness(active_config());
    add(&h, "s1", "上午的问题");
    h.clock.advance(2 * HOUR);
    add(&h, "s1", "下午的问题");
    add(&h, "s2", "另一个会话");
    h.memory.schedule_extraction("s2");
    let report = run(&h, "s1").await;
    assert_eq!(report.segments, 3);
    let prompts: Vec<String> = h.chat.calls().into_iter().map(|c| c.1).collect();
    assert!(prompts[0].contains("上午") && !prompts[0].contains("下午的问题\n"));
    assert!(
        prompts
            .iter()
            .any(|p| p.contains("另一个会话") && !p.contains("上午"))
    );
}

#[tokio::test]
async fn the_segment_cap_still_covers_everything() {
    let h = harness(active_config());
    for i in 0..5 {
        add(&h, "s1", &format!("第{i}段话"));
        h.clock.advance(2 * HOUR);
    }
    let first = run(&h, "s1").await;
    assert!(first.more && first.segments == 3);
    let second = h.memory.run_extraction().await.unwrap();
    assert!(!second.more && second.segments == 2);
    assert_eq!(h.chat.call_count(), 5);
    assert_eq!(
        h.memory.run_extraction().await.unwrap().segments,
        0,
        "already read messages are not reread"
    );
}

#[tokio::test]
async fn prior_context_is_shown_but_never_extracted_from() {
    let h = harness(active_config());
    add(&h, "s1", "有两个方案：A 用 Redis，B 用本地缓存");
    run(&h, "s1").await;
    add(&h, "s1", "就用前面那个吧");
    run(&h, "s1").await;
    let prompt = h.chat.calls()[1].1.clone();
    assert!(prompt.contains("Earlier in this conversation") && prompt.contains("A 用 Redis"));
    assert!(prompt.contains("[1] (") && prompt.contains("就用前面那个吧"));
}

#[tokio::test]
async fn provenance_points_at_the_right_message_and_falls_back_inside_the_segment() {
    let h = harness(active_config());
    let first = add(&h, "s1", "随便说说");
    let second = add(&h, "s1", "以后回答直接给结论");
    let decisions = r#"{"action":"add","kind":"preference","topic":"回答风格","content":"回答直接给结论","source":2},
        {"action":"add","kind":"fact","topic":"别的","content":"一条没有出处的事实","source":99}"#;
    h.chat.push(&reply(decisions, &[]));
    run(&h, "s1").await;
    let items = h.memory.list(Some(MemoryStatus::Active), 10, 0).unwrap().0;
    let by = |c: &str| {
        items
            .iter()
            .find(|i| i.content == c)
            .unwrap()
            .source_message
            .clone()
    };
    assert_eq!(by("回答直接给结论"), second);
    assert_eq!(by("一条没有出处的事实"), first);
}

#[tokio::test]
async fn a_deleted_topic_is_shown_as_rejected_and_saying_something_new_later_works() {
    let h = harness(active_config());
    add(&h, "s1", "生产库是 X");
    let decision = r#"{"action":"add","kind":"fact","topic":"生产库","content":"生产库是 X","source":1}"#;
    h.chat.push(&reply(decision, &[]));
    run(&h, "s1").await;
    let item = h
        .memory
        .list(Some(MemoryStatus::Active), 10, 0)
        .unwrap()
        .0
        .remove(0);
    h.memory.forget(&item.id).unwrap();
    add(&h, "s1", "生产库换成 Y 了");
    h.chat.push(&reply(
        r#"{"action":"add","kind":"fact","topic":"生产库","content":"生产库已换成 Y","source":1}"#,
        &[],
    ));
    run(&h, "s1").await;
    assert_eq!(active(&h), ["生产库已换成 Y"]);
    let prompt = h.chat.calls().last().unwrap().1.clone();
    assert!(prompt.contains("The user deleted notes about these topics") && prompt.contains("- 生产库"));
}

#[tokio::test]
async fn expiry_is_kept_only_when_it_is_a_future_date() {
    let h = harness(active_config());
    add(&h, "s1", "这周要把支付流程重构完");
    let decisions = r#"{"action":"add","kind":"task","topic":"重构","content":"重构支付流程","source":1,"expires_at":"2026-03-16"},
        {"action":"add","kind":"task","topic":"旧","content":"过去的任务","source":1,"expires_at":"2020-01-01"},
        {"action":"add","kind":"task","topic":"乱","content":"乱写日期的任务","source":1,"expires_at":"next friday"}"#;
    h.chat.push(&reply(decisions, &[]));
    run(&h, "s1").await;
    let items = h.memory.list(Some(MemoryStatus::Active), 10, 0).unwrap().0;
    let expiry = |c: &str| items.iter().find(|i| i.content == c).unwrap().expires_at;
    assert_eq!(expiry("重构支付流程"), Some(1_773_619_200_000));
    assert_eq!((expiry("过去的任务"), expiry("乱写日期的任务")), (None, None));
}

#[tokio::test]
async fn user_instructions_reach_the_prompt() {
    let h = harness(MemoryConfig {
        extract_instructions: "不要记录客户姓名".into(),
        ..active_config()
    });
    add(&h, "s1", "张三是我们的客户");
    run(&h, "s1").await;
    assert!(
        h.chat.calls()[0]
            .1
            .contains("<rules>\n不要记录客户姓名\n</rules>")
    );
}

#[tokio::test]
async fn the_scheduler_debounces_and_respects_the_min_interval() {
    let config = MemoryConfig {
        extract_delay: std::time::Duration::from_secs(5),
        extract_min_interval: std::time::Duration::from_secs(300),
        ..active_config()
    };
    let h = harness(config);
    let cancel = tokio_util::sync::CancellationToken::new();
    let worker = tokio::spawn(Arc::clone(&h.memory).run_scheduler(cancel.clone()));
    add(&h, "s1", "第一句");
    h.memory.schedule_extraction("s1");
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert_eq!(h.chat.call_count(), 0, "debounced");
    h.clock.advance(6_000);
    h.memory.schedule_extraction("s1"); // wakes the worker, which now finds the run due
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(h.chat.call_count(), 1);
    add(&h, "s1", "第二句");
    h.memory.schedule_extraction("s1");
    h.clock.advance(10_000);
    h.memory.schedule_extraction("s1");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        h.chat.call_count(),
        1,
        "deferred by the min interval, not dropped"
    );
    h.clock.advance(300_000);
    h.memory.schedule_extraction("s1");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(h.chat.call_count(), 2);
    cancel.cancel();
    worker.await.unwrap();
}
