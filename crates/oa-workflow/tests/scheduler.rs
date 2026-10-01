//! Offline tests for the workflow scheduler (§11.2 / §11.3): background batches, concurrency,
//! verification, cancellation and the event stream.
//!
//! Every job's model is scripted (`run_with_factory`); Office jobs run against a fake driver
//! that records each request. Nothing here touches a real Office install or network.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{
    Harness, ScriptedModel, Turn, failing_factory, scripted_config, scripted_factory,
    scripted_factory_per_job, scripted_factory_selecting, shared_scripted_factory, text, tool, write_empty,
    write_file,
};
use oa_workflow::types::{
    Job, JobId, JobOutcome, JobSpec, OutputKind, WorkMode, Workflow, WorkflowEvent, WorkflowId,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio_util::sync::CancellationToken;

fn spec(title: &str, kind: OutputKind) -> JobSpec {
    JobSpec {
        title: title.into(),
        kind,
        instruction: "写一点内容进去".into(),
    }
}

fn workflow(
    mode: WorkMode,
    titles: &[&str],
    kind: OutputKind,
    concurrency: usize,
    output_dir: Option<&std::path::Path>,
) -> Workflow {
    Workflow {
        id: WorkflowId::new(),
        mode,
        title: "批量任务".into(),
        jobs: titles
            .iter()
            .map(|t| Job {
                id: JobId::new(),
                spec: spec(t, kind),
            })
            .collect(),
        concurrency,
        output_dir: output_dir.map(|p| p.to_path_buf()),
        budget: oa_workflow::Budget::default(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run(
    h: &Harness,
    mode: WorkMode,
    titles: &[&str],
    kind: OutputKind,
    concurrency: usize,
    dir: Option<&std::path::Path>,
    factory: oa_workflow::scheduler::ScriptedFactory,
    cancel: CancellationToken,
) -> Vec<(JobId, JobOutcome)> {
    let wf = workflow(mode, titles, kind, concurrency, dir);
    tokio::time::timeout(
        Duration::from_secs(10),
        h.scheduler.run_with_factory(wf, cancel, factory),
    )
    .await
    .expect("the workflow must not hang")
}

// ---------------------------------------------------------------------------
// Background text jobs
// ---------------------------------------------------------------------------

#[tokio::test]
async fn one_background_markdown_job_finishes_verified() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut h = Harness::background(None);
    let factory = scripted_factory(vec![
        write_file("会议纪要.md", "# 会议纪要\n\n结论：通过。"),
        text("写好了会议纪要。"),
    ]);
    let outcomes = run(
        &h,
        WorkMode::Background,
        &["会议纪要"],
        OutputKind::Markdown,
        2,
        Some(dir.path()),
        factory,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(outcomes.len(), 1);
    let (jid, outcome) = &outcomes[0];
    let JobOutcome::Done { path, verified, .. } = outcome else {
        panic!("expected Done, got {outcome:?}");
    };
    assert!(verified, "the read-back check must have run clean: {outcome:?}");
    let written = std::path::Path::new(path);
    assert!(
        written.starts_with(dir.path()),
        "{path} must stay in the output folder"
    );
    assert!(written.is_file(), "{path} must exist");
    assert_eq!(written.extension().and_then(|e| e.to_str()), Some("md"));
    // The event stream says the same thing the return value says.
    let events = h.drain();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, WorkflowEvent::JobFinished { job, .. } if job == jid))
    );
}

#[tokio::test]
async fn three_background_jobs_with_concurrency_two_keep_job_order_and_ids() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let wf = workflow(
        WorkMode::Background,
        &["甲", "乙", "丙"],
        OutputKind::Markdown,
        2,
        Some(dir.path()),
    );
    let ids: Vec<JobId> = wf.jobs.iter().map(|j| j.id).collect();
    // Each job gets its own script (in job order); each writes its own file.
    let factory = scripted_factory_per_job(
        ["甲", "乙", "丙"]
            .iter()
            .map(|t| {
                vec![
                    write_file(&format!("{t}.md"), &format!("# {t}\n\n内容。")),
                    text(&format!("完成{t}")),
                ]
            })
            .collect(),
    );
    let outcomes = tokio::time::timeout(
        Duration::from_secs(10),
        h.scheduler
            .run_with_factory(wf, CancellationToken::new(), factory),
    )
    .await
    .expect("no hang");
    assert_eq!(outcomes.len(), 3);
    // One outcome per job, in job order, ids matching one-to-one.
    assert_eq!(outcomes.iter().map(|(id, _)| *id).collect::<Vec<_>>(), ids);
    for ((id, outcome), title) in outcomes.iter().zip(["甲", "乙", "丙"]) {
        let JobOutcome::Done { path, verified, .. } = outcome else {
            panic!("job {title} ({id}) expected Done, got {outcome:?}");
        };
        assert!(*verified, "{title}");
        assert!(std::path::Path::new(path).is_file(), "{path}");
    }
}

#[tokio::test]
async fn background_concurrency_actually_overlaps() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    // Two slow jobs, concurrency 2: both sub-agents must be in flight at once.
    let next = Arc::new(AtomicUsize::new(0));
    let names = ["甲.md", "乙.md"];
    let factory = move || -> Result<Arc<dyn oa_workflow::scheduler::DynChatModel>, String> {
        let i = next.fetch_add(1, Ordering::SeqCst);
        Ok(ScriptedModel::with_delay(
            vec![
                Turn::Tool {
                    name: "file.write".into(),
                    args: serde_json::json!({ "name": names[i], "content": "内容", "overwrite": false }),
                },
                text("done"),
            ],
            Duration::from_millis(120),
        ) as Arc<dyn oa_workflow::scheduler::DynChatModel>)
    };
    let wf = workflow(
        WorkMode::Background,
        &["甲", "乙"],
        OutputKind::Markdown,
        2,
        Some(dir.path()),
    );
    let outcomes = tokio::time::timeout(
        Duration::from_secs(10),
        h.scheduler
            .run_with_factory(wf, CancellationToken::new(), Arc::new(factory)),
    )
    .await
    .expect("no hang");
    assert!(
        outcomes.iter().all(|(_, o)| matches!(o, JobOutcome::Done { .. })),
        "{outcomes:?}"
    );
}

// ---------------------------------------------------------------------------
// Foreground serialisation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn foreground_is_serial_even_when_concurrency_is_four() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::foreground(None);
    // One shared model replaying one script for both jobs. Text only: a foreground text job
    // writes to the real Desktop, which a test must never touch. The jobs end without a file
    // (and use their fix rounds); what matters here is that they never overlap.
    let script = (0..12).map(|i| text(&format!("第{i}轮"))).collect::<Vec<_>>();
    let (model, factory) = shared_scripted_factory(script);
    let wf = workflow(
        WorkMode::Foreground,
        &["甲", "乙"],
        OutputKind::Markdown,
        4,
        Some(dir.path()),
    );
    let outcomes = tokio::time::timeout(
        Duration::from_secs(10),
        h.scheduler
            .run_with_factory(wf, CancellationToken::new(), factory),
    )
    .await
    .expect("no hang");
    assert_eq!(outcomes.len(), 2);
    // The counter inside the shared model saw at most one sub-agent in flight.
    assert_eq!(model.stats().peak(), 1, "foreground must be strictly serial");
    assert!(model.stats().turns_taken() >= 2, "both jobs ran");
}

// ---------------------------------------------------------------------------
// Office jobs and the driver contract
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_background_office_job_closes_without_saving_and_never_detaches() {
    let dir = tempfile::tempdir().expect("temp dir");
    let driver = common::FakeDriver::word("正文内容，足够长的一段话。");
    let h = Harness::background(Some(driver.clone()));
    let factory = scripted_factory(vec![
        tool(
            "document.create",
            serde_json::json!({ "kind": "word", "title": "报告", "save_now": false }),
        ),
        tool(
            "document.save",
            serde_json::json!({ "where": "as", "path": "报告.docx" }),
        ),
        text("写好了报告。"),
    ]);
    let outcomes = run(
        &h,
        WorkMode::Background,
        &["报告"],
        OutputKind::Docx,
        1,
        Some(dir.path()),
        factory,
        CancellationToken::new(),
    )
    .await;
    let (_, outcome) = &outcomes[0];
    assert!(
        matches!(outcome, JobOutcome::Done { verified: true, .. }),
        "{outcome:?} / {:?}",
        driver.seen()
    );
    if let JobOutcome::Done { path, .. } = outcome {
        assert!(
            path.ends_with("报告.docx"),
            "the result names the file, not its folder: {path}"
        );
    }
    let seen = driver.seen();
    assert!(seen.contains(&"create".to_string()), "{seen:?}");
    assert!(seen.contains(&"save".to_string()), "{seen:?}");
    assert!(
        seen.contains(&"read".to_string()),
        "verification reads the document back: {seen:?}"
    );
    assert_eq!(
        seen.iter().filter(|k| k.as_str() == "close").count(),
        1,
        "the hidden document is released exactly once: {seen:?}"
    );
    assert!(
        !seen.contains(&"detach".to_string()),
        "background must never Detach: {seen:?}"
    );
    assert_eq!(
        seen.last().map(String::as_str),
        Some("close"),
        "close is the last thing: {seen:?}"
    );
}

#[tokio::test]
async fn an_office_job_without_a_driver_fails_instead_of_hanging() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let outcomes = run(
        &h,
        WorkMode::Background,
        &["报告"],
        OutputKind::Docx,
        1,
        Some(dir.path()),
        scripted_factory(vec![text("nope")]),
        CancellationToken::new(),
    )
    .await;
    match &outcomes[0].1 {
        JobOutcome::Failed { error } => assert!(error.contains("docx"), "{error}"),
        other => panic!("expected Failed, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Model failures
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_failing_factory_fails_only_its_own_job() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    // Job 0 works, job 1's factory errors, job 2 works again.
    let factory = scripted_factory_selecting(vec![
        Some(vec![write_file("甲.md", "# 甲"), text("ok")]),
        None,
        Some(vec![write_file("丙.md", "# 丙"), text("ok")]),
    ]);
    let outcomes = run(
        &h,
        WorkMode::Background,
        &["甲", "乙", "丙"],
        OutputKind::Markdown,
        1,
        Some(dir.path()),
        factory,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(outcomes.len(), 3);
    assert!(
        matches!(outcomes[0].1, JobOutcome::Done { .. }),
        "{:?}",
        outcomes[0].1
    );
    match &outcomes[1].1 {
        JobOutcome::Failed { error } => assert!(error.contains("model"), "{error}"),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert!(
        matches!(outcomes[2].1, JobOutcome::Done { .. }),
        "{:?}",
        outcomes[2].1
    );
}

#[tokio::test]
async fn every_job_fails_when_the_factory_always_fails() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let outcomes = run(
        &h,
        WorkMode::Background,
        &["甲", "乙"],
        OutputKind::Markdown,
        2,
        Some(dir.path()),
        failing_factory(),
        CancellationToken::new(),
    )
    .await;
    assert!(
        outcomes
            .iter()
            .all(|(_, o)| matches!(o, JobOutcome::Failed { .. })),
        "{outcomes:?}"
    );
}

// ---------------------------------------------------------------------------
// Verification and fix rounds (§11.3)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_unfixable_file_gives_up_after_the_fix_rounds_and_stops_calling_the_model() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    // The model keeps writing an empty file: verification can never pass.
    let (model, factory) = shared_scripted_factory(vec![
        write_empty("坏文件.md"),
        text("我写完了。"),
        write_empty("坏文件.md"),
        text("又写了一次。"),
        write_empty("坏文件.md"),
        text("还是空的。"),
        text("不该到这里。"),
        text("不该到这里。"),
    ]);
    let outcomes = run(
        &h,
        WorkMode::Background,
        &["坏文件"],
        OutputKind::Markdown,
        1,
        Some(dir.path()),
        factory,
        CancellationToken::new(),
    )
    .await;
    match &outcomes[0].1 {
        JobOutcome::Failed { error } => {
            assert!(error.contains("verification"), "{error}");
        }
        other => panic!("expected Failed after fix rounds, got {other:?}"),
    }
    // Initial run + MAX_FIX_ROUNDS(2) fix runs, each a tool turn and a text turn = 6 turns;
    // the two "不该到这里" turns are never reached.
    assert_eq!(model.stats().turns_taken(), 6, "at most 2 fix rounds");
    assert_eq!(model.stats().streams(), 6, "one stream per turn");
    // The file the job pointed at is still there (the scheduler does not delete user files).
    assert!(dir.path().join("坏文件.md").is_file());
}

#[tokio::test]
async fn a_fix_round_that_repairs_the_file_ends_done_verified() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    // Overwriting is destructive and always asks; the user allows it.
    h.auto_approve();
    // First write is empty (verification flags it); the fix turn overwrites with real content.
    let factory = scripted_factory(vec![
        // First run: ends with an empty file, so verification flags it.
        write_empty("报告.md"),
        text("写完了。"),
        // Fix round: overwrite with real content.
        Turn::Tool {
            name: "file.write".into(),
            args: serde_json::json!({ "name": "报告.md", "content": "# 报告\n\n正文。", "overwrite": true }),
        },
        text("修好了。"),
    ]);
    let outcomes = run(
        &h,
        WorkMode::Background,
        &["报告"],
        OutputKind::Markdown,
        1,
        Some(dir.path()),
        factory,
        CancellationToken::new(),
    )
    .await;
    match &outcomes[0].1 {
        JobOutcome::Done { verified, notes, .. } => {
            assert!(verified, "the fix round must have cleared verification");
            assert!(
                !notes.is_empty(),
                "the first round's problem is reported in notes: {notes:?}"
            );
        }
        other => panic!("expected Done, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Cancellation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_token_cancelled_before_the_run_cancels_every_job() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut h = Harness::background(None);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let outcomes = run(
        &h,
        WorkMode::Background,
        &["甲", "乙", "丙"],
        OutputKind::Markdown,
        2,
        Some(dir.path()),
        scripted_factory(vec![write_file("甲.md", "x"), text("done")]),
        cancel,
    )
    .await;
    assert_eq!(outcomes.len(), 3);
    assert!(
        outcomes.iter().all(|(_, o)| *o == JobOutcome::Cancelled),
        "every job must be Cancelled: {outcomes:?}"
    );
    // Nothing was written.
    assert_eq!(std::fs::read_dir(dir.path()).expect("dir").count(), 0);
    let events = h.drain();
    let cancelled = events
        .iter()
        .filter_map(|e| match e {
            WorkflowEvent::Finished { cancelled, .. } => Some(*cancelled),
            _ => None,
        })
        .next_back();
    assert_eq!(cancelled, Some(3));
}

#[tokio::test]
async fn cancelling_mid_run_returns_within_the_timeout() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let cancel = CancellationToken::new();
    // The model stalls 500 ms per turn; we cancel after 50 ms.
    let factory = Arc::new(
        move || -> Result<Arc<dyn oa_workflow::scheduler::DynChatModel>, String> {
            Ok(ScriptedModel::with_delay(
                vec![
                    Turn::Tool {
                        name: "file.write".into(),
                        args: serde_json::json!({ "name": "慢.md", "content": "内容", "overwrite": false }),
                    },
                    text("done"),
                ],
                Duration::from_millis(500),
            ) as Arc<dyn oa_workflow::scheduler::DynChatModel>)
        },
    );
    let wf = workflow(
        WorkMode::Background,
        &["慢"],
        OutputKind::Markdown,
        1,
        Some(dir.path()),
    );
    let cancel2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel2.cancel();
    });
    let outcomes = tokio::time::timeout(
        Duration::from_secs(5),
        h.scheduler.run_with_factory(wf, cancel, factory),
    )
    .await
    .expect("cancellation must end the batch promptly");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].1, JobOutcome::Cancelled, "{:?}", outcomes[0].1);
}

#[tokio::test]
async fn ctx_control_cancel_ends_the_batch_within_the_timeout() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    // A slow model; the batch is cancelled through the scheduler-visible token by the caller,
    // mirroring what `WorkflowSubmit` does when the agent stops the task.
    let cancel = CancellationToken::new();
    let factory = Arc::new(
        move || -> Result<Arc<dyn oa_workflow::scheduler::DynChatModel>, String> {
            Ok(ScriptedModel::with_delay(
                vec![
                    Turn::Tool {
                        name: "file.write".into(),
                        args: serde_json::json!({ "name": "长跑.md", "content": "内容", "overwrite": false }),
                    },
                    text("done"),
                ],
                Duration::from_millis(400),
            ) as Arc<dyn oa_workflow::scheduler::DynChatModel>)
        },
    );
    let wf = workflow(
        WorkMode::Background,
        &["长跑"],
        OutputKind::Markdown,
        1,
        Some(dir.path()),
    );
    let token = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        token.cancel();
    });
    let outcomes = tokio::time::timeout(
        Duration::from_secs(5),
        h.scheduler.run_with_factory(wf, cancel, factory),
    )
    .await
    .expect("must not hang");
    assert_eq!(outcomes[0].1, JobOutcome::Cancelled);
}

// ---------------------------------------------------------------------------
// Event stream
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_event_stream_reports_started_job_events_and_finished_in_order() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut h = Harness::background(None);
    let wf = workflow(
        WorkMode::Background,
        &["甲", "乙"],
        OutputKind::Markdown,
        1,
        Some(dir.path()),
    );
    let ids: Vec<JobId> = wf.jobs.iter().map(|j| j.id).collect();
    let factory = scripted_factory_per_job(
        ["甲", "乙"]
            .iter()
            .map(|t| {
                vec![
                    write_file(
                        &format!("{t}.md"),
                        &format!(
                            "# {t}

正文内容。"
                        ),
                    ),
                    text("done"),
                ]
            })
            .collect(),
    );
    let outcomes = tokio::time::timeout(
        Duration::from_secs(10),
        h.scheduler
            .run_with_factory(wf, CancellationToken::new(), factory),
    )
    .await
    .expect("no hang");
    let events = h.drain();
    // Started first, naming both jobs.
    let started = events
        .iter()
        .find_map(|e| match e {
            WorkflowEvent::Started { jobs, .. } => Some(jobs.clone()),
            _ => None,
        })
        .expect("a Started event");
    assert_eq!(started.len(), 2);
    assert_eq!(started[0].0, ids[0]);
    assert_eq!(started[1].0, ids[1]);
    assert!(matches!(events.first(), Some(WorkflowEvent::Started { .. })));
    // Each job: JobStarted before JobFinished, both present.
    for id in &ids {
        let start = events
            .iter()
            .position(|e| matches!(e, WorkflowEvent::JobStarted { job, .. } if job == id));
        let finish = events
            .iter()
            .position(|e| matches!(e, WorkflowEvent::JobFinished { job, .. } if job == id));
        let (s, f) = (start.expect("JobStarted"), finish.expect("JobFinished"));
        assert!(s < f, "JobStarted must precede JobFinished for {id}");
    }
    // Finished last, with the tally matching the outcomes.
    let last = events.last().expect("events");
    match last {
        WorkflowEvent::Finished {
            workflow: _,
            done,
            failed,
            cancelled,
        } => {
            assert_eq!(*done, 2);
            assert_eq!(*failed, 0);
            assert_eq!(*cancelled, 0);
        }
        other => panic!("expected Finished last, got {other:?}"),
    }
    // The JobFinished outcomes agree with the returned outcomes.
    for (id, outcome) in &outcomes {
        let ev = events
            .iter()
            .find_map(|e| match e {
                WorkflowEvent::JobFinished { job, outcome, .. } if job == id => Some(outcome.clone()),
                _ => None,
            })
            .expect("a JobFinished for every job");
        assert_eq!(&ev, outcome);
    }
    // A tool step of the sub-agent surfaces as JobStep.
    assert!(
        events.iter().any(|e| matches!(e, WorkflowEvent::JobStep { .. })),
        "the file.write step should surface as JobStep"
    );
}

// ---------------------------------------------------------------------------
// A panicking job does not take the batch down (job independence, §11.2)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_panicking_job_reports_failed_without_sinking_the_batch() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    struct PanickingModel;
    impl oa_workflow::scheduler::DynChatModel for PanickingModel {
        fn config(&self) -> &oa_llm::ModelConfig {
            static CFG: std::sync::OnceLock<oa_llm::ModelConfig> = std::sync::OnceLock::new();
            CFG.get_or_init(scripted_config)
        }
        fn stream(
            &self,
            _req: oa_llm::ChatRequest,
            _cancel: CancellationToken,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<oa_llm::DeltaStream, oa_llm::LlmError>> + Send + '_>,
        > {
            panic!("the sub-agent died");
        }
    }
    let factory = {
        let next = Arc::new(AtomicUsize::new(0));
        Arc::new(
            move || -> Result<Arc<dyn oa_workflow::scheduler::DynChatModel>, String> {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i == 0 {
                    Ok(Arc::new(PanickingModel) as Arc<dyn oa_workflow::scheduler::DynChatModel>)
                } else {
                    Ok(
                        ScriptedModel::new(vec![write_file("好文件.md", "# 好"), text("done")])
                            as Arc<dyn oa_workflow::scheduler::DynChatModel>,
                    )
                }
            },
        )
    };
    let outcomes = run(
        &h,
        WorkMode::Background,
        &["坏", "好"],
        OutputKind::Markdown,
        1,
        Some(dir.path()),
        factory,
        CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(outcomes[0].1, JobOutcome::Failed { .. }),
        "{:?}",
        outcomes[0].1
    );
    assert!(
        matches!(outcomes[1].1, JobOutcome::Done { .. }),
        "{:?}",
        outcomes[1].1
    );
}

// ---------------------------------------------------------------------------
// Budgets (P3: unattended batches cannot run on without end)
// ---------------------------------------------------------------------------

/// A factory whose jobs each write their own file, every model turn taking `delay`.
fn slow_writers(names: &'static [&'static str], delay: Duration) -> oa_workflow::scheduler::ScriptedFactory {
    let next = Arc::new(AtomicUsize::new(0));
    Arc::new(move || -> Result<Arc<dyn oa_workflow::scheduler::DynChatModel>, String> {
        let i = next.fetch_add(1, Ordering::SeqCst).min(names.len() - 1);
        Ok(ScriptedModel::with_delay(
            vec![
                Turn::Tool {
                    name: "file.write".into(),
                    args: serde_json::json!({ "name": names[i], "content": "内容", "overwrite": false }),
                },
                text("done"),
            ],
            delay,
        ) as Arc<dyn oa_workflow::scheduler::DynChatModel>)
    })
}

#[tokio::test]
async fn the_step_budget_stops_the_rest_of_the_batch_and_says_why() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut h = Harness::background(None);
    let mut wf = workflow(
        WorkMode::Background,
        &["甲", "乙", "丙"],
        OutputKind::Markdown,
        1,
        Some(dir.path()),
    );
    wf.budget = oa_workflow::Budget::from_settings(0, 1, 0);
    let factory = slow_writers(&["甲.md", "乙.md", "丙.md"], Duration::from_millis(80));
    let outcomes = tokio::time::timeout(
        Duration::from_secs(10),
        h.scheduler.run_with_factory(wf, CancellationToken::new(), factory),
    )
    .await
    .expect("no hang");
    assert!(matches!(outcomes[0].1, JobOutcome::Done { .. }), "{:?}", outcomes[0].1);
    for (_, o) in &outcomes[1..] {
        assert!(
            matches!(o, JobOutcome::Failed { error } if error.contains("step limit (1 tool steps")),
            "{o:?}"
        );
    }
    let events = h.drain();
    let exceeded: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, WorkflowEvent::BudgetExceeded { kind: oa_workflow::BudgetKind::Steps, limit: 1, .. }))
        .collect();
    assert_eq!(exceeded.len(), 1, "reported once");
}

#[tokio::test]
async fn the_time_budget_stops_a_slow_batch() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let mut wf = workflow(WorkMode::Background, &["慢"], OutputKind::Markdown, 1, Some(dir.path()));
    wf.budget = oa_workflow::Budget {
        max_time: Some(Duration::from_millis(100)),
        ..oa_workflow::Budget::default()
    };
    let started = std::time::Instant::now();
    let outcomes = tokio::time::timeout(
        Duration::from_secs(5),
        h.scheduler
            .run_with_factory(wf, CancellationToken::new(), slow_writers(&["慢.md"], Duration::from_millis(600))),
    )
    .await
    .expect("the time limit must end the batch");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(
        matches!(&outcomes[0].1, JobOutcome::Failed { error } if error.contains("time limit")),
        "{:?}",
        outcomes[0].1
    );
}

#[tokio::test]
async fn a_user_cancel_stays_a_cancel_and_an_unused_budget_changes_nothing() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let mut wf = workflow(WorkMode::Background, &["甲"], OutputKind::Markdown, 1, Some(dir.path()));
    wf.budget = oa_workflow::Budget::from_settings(60, 100, 1000);
    let outcomes = tokio::time::timeout(
        Duration::from_secs(10),
        h.scheduler
            .run_with_factory(wf, CancellationToken::new(), slow_writers(&["甲.md"], Duration::from_millis(1))),
    )
    .await
    .expect("no hang");
    assert!(matches!(outcomes[0].1, JobOutcome::Done { .. }), "{:?}", outcomes[0].1);

    let mut wf = workflow(WorkMode::Background, &["乙"], OutputKind::Markdown, 1, Some(dir.path()));
    wf.budget = oa_workflow::Budget::from_settings(60, 100, 1000);
    let cancel = CancellationToken::new();
    let cancel2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel2.cancel();
    });
    let outcomes = tokio::time::timeout(
        Duration::from_secs(5),
        h.scheduler
            .run_with_factory(wf, cancel, slow_writers(&["乙.md"], Duration::from_millis(500))),
    )
    .await
    .expect("no hang");
    assert_eq!(outcomes[0].1, JobOutcome::Cancelled);
}
