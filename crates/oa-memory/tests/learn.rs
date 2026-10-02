//! Self-learning memory (after Hindsight): experiences → reflection → observations → standing notes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::harness;
use oa_memory::{ExperienceDraft, MemoryConfig, ObservationStatus, Outcome, Scope};

fn task(session: &str, request: &str, outcome: Outcome, tools: &[(&str, bool)]) -> ExperienceDraft {
    ExperienceDraft {
        session_id: session.into(),
        request: request.into(),
        outcome: Some(outcome),
        steps: u32::try_from(tools.len()).unwrap(),
        tools: tools.iter().map(|(t, ok)| ((*t).to_owned(), *ok)).collect(),
        app: "Word".into(),
        duration_ms: 1000,
    }
}

#[tokio::test]
async fn habits_are_learned_from_repeated_evidence_and_read_before_tasks() {
    let h = harness(MemoryConfig::default());
    let m = &h.memory;
    m.record_experience(task("s", "写一份周报", Outcome::Done, &[("document.edit", true)]))
        .unwrap();
    assert_eq!(
        m.reflect_if_due().await,
        None,
        "fewer than three experiences: no reflection yet"
    );
    m.record_experience(task("s", "写季度总结", Outcome::Done, &[("document.edit", true)]))
        .unwrap();
    m.record_experience(task(
        "s",
        "插入目录",
        Outcome::Failed,
        &[("document.edit", false)],
    ))
    .unwrap();
    h.chat.push(
        r#"{"observations":[
            {"scope":"habit","statement":"写报告时标题用黑体、正文用宋体小四","supports":["e1","e2"]},
            {"scope":"lesson","statement":"插入目录前要先给标题套用标题样式","supports":["e3"]},
            {"scope":"habit","statement":"没有依据的结论","supports":[]},
            {"scope":"nonsense","statement":"未知范围","supports":["e1"]}
        ]}"#,
    );
    let report = m.reflect_if_due().await.expect("three experiences reflect");
    assert_eq!((report.experiences, report.created, report.activated), (3, 2, 1));
    let all = m.observations(None).unwrap();
    assert_eq!(
        all.len(),
        2,
        "unsupported or unscoped proposals are dropped: {all:#?}"
    );
    let habit = all.iter().find(|o| o.scope == Scope::Habit).unwrap();
    assert_eq!((habit.status, habit.proof), (ObservationStatus::Active, 2));
    let lesson = all.iter().find(|o| o.scope == Scope::Lesson).unwrap();
    assert_eq!(
        lesson.status,
        ObservationStatus::Candidate,
        "one experience is not enough yet"
    );

    // Only active observations reach the prompt, labelled as background data.
    let block = m.learned_block();
    assert!(block.contains("<learned>") && block.contains("黑体"), "{block}");
    assert!(!block.contains("目录"), "a candidate is not used: {block}");
    let recall = m.recall("帮我写一份报告").await;
    assert!(
        recall.prompt.contains("黑体"),
        "recall carries what was learned: {}",
        recall.prompt
    );

    // A second failure of the same kind confirms the lesson.
    for r in ["再插入一次目录", "更新目录", "目录页码"] {
        m.record_experience(task("s", r, Outcome::Failed, &[("document.edit", false)]))
            .unwrap();
    }
    h.chat.push(r#"{"observations":[{"id":"o2","scope":"lesson","statement":"插入目录前先套用标题样式","supports":["e1","e2"]}]}"#);
    let report = m.reflect_if_due().await.unwrap();
    assert_eq!((report.updated, report.activated), (1, 1));
    assert!(m.learned_block().contains("目录"));
}

#[tokio::test]
async fn contradicted_habits_retire_and_corrections_count_as_evidence() {
    let h = harness(MemoryConfig {
        reflect_after: 1,
        ..MemoryConfig::default()
    });
    let m = &h.memory;
    m.record_experience(task("s", "写周报", Outcome::Done, &[]))
        .unwrap();
    h.chat
        .push(r#"{"observations":[{"scope":"habit","statement":"周报写得很详细","supports":["e1"]}]}"#);
    m.reflect_if_due().await.unwrap();
    m.record_experience(task("s", "再写一份周报", Outcome::Done, &[]))
        .unwrap();
    h.chat.push(r#"{"observations":[{"id":"o1","supports":["e1"]}]}"#);
    m.reflect_if_due().await.unwrap();
    assert_eq!(m.observations(Some(ObservationStatus::Active)).unwrap().len(), 1);

    // The user corrects the next result; the correction is attached to that experience.
    m.record_experience(task("s", "写本周周报", Outcome::Done, &[]))
        .unwrap();
    assert!(m.note_feedback("s", "太长了，周报控制在三行以内").unwrap());
    assert!(
        !m.note_feedback("other", "太长了").unwrap(),
        "no experience in that conversation"
    );
    assert!(
        !m.note_feedback("s", "帮我再写一份销售报告，附上图表").unwrap(),
        "a new request is not a correction"
    );
    let latest = &m.experiences(1).unwrap()[0];
    assert!(latest.feedback.contains("三行"), "{latest:?}");
    h.chat.push(r#"{"observations":[{"id":"o1","contradicts":["e1"]},{"scope":"habit","statement":"周报控制在三行以内","supports":["e1"]}]}"#);
    m.reflect_if_due().await.unwrap();
    let asked = h.chat.calls().last().cloned().unwrap();
    assert!(
        asked.1.contains("feedback from the user afterwards: 太长了"),
        "the correction is shown: {}",
        asked.1
    );
    m.record_experience(task("s", "周报", Outcome::Done, &[]))
        .unwrap();
    h.chat
        .push(r#"{"observations":[{"id":"o1","contradicts":["e1"]}]}"#);
    let report = m.reflect_if_due().await.unwrap();
    assert_eq!(
        report.retired, 1,
        "confirmed twice, contradicted twice more: retired"
    );
    assert!(!m.learned_block().contains("详细"));
}

#[tokio::test]
async fn the_user_can_see_and_delete_what_was_learned() {
    let h = harness(MemoryConfig {
        reflect_after: 1,
        ..MemoryConfig::default()
    });
    let m = &h.memory;
    m.record_experience(task("s", "做 PPT", Outcome::Done, &[]))
        .unwrap();
    m.record_experience(task("s", "再做一份 PPT", Outcome::Done, &[]))
        .unwrap();
    h.chat.push(
        r#"{"observations":[{"scope":"habit","statement":"PPT 用深蓝色主题","supports":["e1","e2"]}]}"#,
    );
    m.reflect_now().await.unwrap();
    let id = m.observations(None).unwrap()[0].id.clone();
    assert!(m.learned_block().contains("深蓝"));
    m.forget_observation(&id).unwrap();
    assert!(m.observations(None).unwrap().is_empty());
    assert!(
        m.learned_block().is_empty(),
        "the standing note goes with its only observation"
    );

    // "Forget everything" includes what was learned.
    m.record_experience(task("s", "做表格", Outcome::Done, &[]))
        .unwrap();
    m.clear().unwrap();
    assert!(m.experiences(10).unwrap().is_empty());
}

#[tokio::test]
async fn nothing_is_learned_when_learning_or_memory_is_off() {
    let h = harness(MemoryConfig {
        learning: false,
        ..MemoryConfig::default()
    });
    assert_eq!(
        h.memory
            .record_experience(task("s", "写周报", Outcome::Done, &[]))
            .unwrap(),
        None
    );
    let h = harness(MemoryConfig {
        enabled: false,
        ..MemoryConfig::default()
    });
    assert_eq!(
        h.memory
            .record_experience(task("s", "写周报", Outcome::Done, &[]))
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn secrets_in_a_request_are_not_kept() {
    let h = harness(MemoryConfig::default());
    h.memory
        .record_experience(task(
            "s",
            "用这个密钥 sk-abcdefghijklmnopqrstuvwxyz0123456789 调接口",
            Outcome::Done,
            &[],
        ))
        .unwrap();
    let e = &h.memory.experiences(1).unwrap()[0];
    assert!(
        !e.request.contains("sk-abcdefghijklmnopqrstuvwxyz"),
        "{}",
        e.request
    );
}

#[tokio::test]
async fn well_supported_lessons_become_skill_drafts_the_user_decides_on() {
    let h = harness(MemoryConfig {
        reflect_after: 1,
        ..MemoryConfig::default()
    });
    let m = &h.memory;
    for r in ["写周报", "再写一份周报"] {
        m.record_experience(task("s", r, Outcome::Done, &[("document.edit", true)]))
            .unwrap();
    }
    h.chat.push(
        r#"{"observations":[
            {"scope":"habit","statement":"周报分本周完成、下周计划、风险三节","supports":["e1","e2"]},
            {"scope":"lesson","statement":"周报表格先套用表格样式再填数据","supports":["e1","e2"]}
        ]}"#,
    );
    m.reflect_now().await.unwrap();
    assert_eq!(m.observations(Some(ObservationStatus::Active)).unwrap().len(), 2);

    // A draft resting on two observations is kept; one resting on one, one that repeats an
    // installed skill and a nameless one are not.
    h.chat.push(
        r#"Sure. ```json
        {"skills":[
            {"name":"Weekly Report","description":"写周报时使用","body":"1. 三节结构\n2. 表格先套样式 sk-abcdefghijklmnopqrstuvwxyz0123456789","rationale":"两条经验都关于周报","sources":["o1","o2","o9"]},
            {"name":"tables","description":"表格","body":"1. 样式","sources":["o2"]},
            {"name":"Meeting Minutes","description":"会议纪要","body":"1. x","sources":["o1","o2"]},
            {"name":"","description":"无名","body":"1. y","sources":["o1","o2"]}
        ]}```"#,
    );
    let added = m.refine_now(&["meeting-minutes".to_owned()]).await.unwrap();
    assert_eq!(added, 1);
    let asked = h.chat.calls().last().cloned().unwrap();
    assert!(
        asked.1.contains("Installed skills: meeting-minutes") && asked.1.contains("[o1] (habit"),
        "{}",
        asked.1
    );
    let pending = m
        .skill_proposals(Some(oa_memory::ProposalStatus::Pending))
        .unwrap();
    assert_eq!(pending.len(), 1);
    let p = &pending[0];
    assert_eq!(p.name, "weekly-report");
    assert_eq!(p.sources.len(), 2, "unknown aliases are dropped");
    assert!(
        !p.body.contains("sk-abcdefghijklmnopqrstuvwxyz"),
        "secrets are masked: {}",
        p.body
    );
    assert!(p.skill_md(&p.body).starts_with("---\nname: weekly-report\n"));

    // Not again within a day, and never the same skill again once dismissed.
    assert_eq!(m.refine_if_due(&[]).await, None, "a pass ran just now");
    m.settle_skill_proposal(&p.id, oa_memory::ProposalStatus::Dismissed)
        .unwrap();
    h.clock.advance(common::DAY + 1);
    h.chat.push(
        r#"{"skills":[{"name":"weekly-report","description":"d","body":"1. b","sources":["o1","o2"]}]}"#,
    );
    assert_eq!(m.refine_if_due(&[]).await, Some(0));
    assert!(
        h.chat
            .calls()
            .last()
            .unwrap()
            .1
            .contains("weekly-report (dismissed)")
    );

    // "Forget everything" includes the drafts.
    m.clear().unwrap();
    assert!(m.skill_proposals(None).unwrap().is_empty());
}

#[tokio::test]
async fn no_skills_are_drafted_from_too_little() {
    let h = harness(MemoryConfig::default());
    assert_eq!(h.memory.refine_now(&[]).await.unwrap(), 0);
    assert_eq!(
        h.chat.call_count(),
        0,
        "the model is not asked without active observations"
    );
}
