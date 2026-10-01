//! Unit tests for the workflow vocabulary (`types.rs`): kinds, ids, specs and outcomes.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use oa_core::DocKind;
use oa_workflow::types::{Job, JobId, JobOutcome, JobSpec, OutputKind, WorkMode, Workflow, WorkflowId};

fn all_kinds() -> Vec<OutputKind> {
    vec![
        OutputKind::Docx,
        OutputKind::Xlsx,
        OutputKind::Pptx,
        OutputKind::Markdown,
        OutputKind::Text,
        OutputKind::Csv,
        OutputKind::Html,
        OutputKind::Json,
    ]
}

#[test]
fn extension_of_every_kind() {
    let want = [
        (OutputKind::Docx, "docx"),
        (OutputKind::Xlsx, "xlsx"),
        (OutputKind::Pptx, "pptx"),
        (OutputKind::Markdown, "md"),
        (OutputKind::Text, "txt"),
        (OutputKind::Csv, "csv"),
        (OutputKind::Html, "html"),
        (OutputKind::Json, "json"),
    ];
    for (kind, ext) in want {
        assert_eq!(kind.extension(), ext);
    }
}

#[test]
fn doc_kind_maps_only_office_formats() {
    assert_eq!(OutputKind::Docx.doc_kind(), Some(DocKind::Word));
    assert_eq!(OutputKind::Xlsx.doc_kind(), Some(DocKind::Excel));
    assert_eq!(OutputKind::Pptx.doc_kind(), Some(DocKind::PowerPoint));
    for kind in [
        OutputKind::Markdown,
        OutputKind::Text,
        OutputKind::Csv,
        OutputKind::Html,
        OutputKind::Json,
    ] {
        assert_eq!(kind.doc_kind(), None, "{kind:?}");
    }
}

#[test]
fn is_office_agrees_with_doc_kind() {
    for kind in all_kinds() {
        assert_eq!(kind.is_office(), kind.doc_kind().is_some(), "{kind:?}");
    }
    assert!(OutputKind::Docx.is_office());
    assert!(!OutputKind::Markdown.is_office());
}

#[test]
fn serde_names_of_kinds_are_snake_case() {
    let want = [
        (OutputKind::Docx, "\"docx\""),
        (OutputKind::Xlsx, "\"xlsx\""),
        (OutputKind::Pptx, "\"pptx\""),
        (OutputKind::Markdown, "\"markdown\""),
        (OutputKind::Text, "\"text\""),
        (OutputKind::Csv, "\"csv\""),
        (OutputKind::Html, "\"html\""),
        (OutputKind::Json, "\"json\""),
    ];
    for (kind, name) in want {
        assert_eq!(serde_json::to_string(&kind).unwrap(), name, "{kind:?}");
        let back: OutputKind = serde_json::from_str(name).unwrap();
        assert_eq!(back, kind);
    }
}

#[test]
fn job_spec_json_round_trip() {
    let spec = JobSpec {
        title: "客户A报价单".into(),
        kind: OutputKind::Xlsx,
        instruction: "产品、单价、数量、合计".into(),
    };
    let json = serde_json::to_string(&spec).unwrap();
    let back: JobSpec = serde_json::from_str(&json).unwrap();
    assert_eq!(back, spec);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["kind"], serde_json::json!("xlsx"));
    assert_eq!(v["title"], serde_json::json!("客户A报价单"));
}

#[test]
fn job_outcome_serializes_with_a_status_tag() {
    let done = JobOutcome::Done {
        path: "C:/tmp/a.md".into(),
        verified: true,
        notes: vec!["note".into()],
    };
    let v: serde_json::Value = serde_json::to_value(&done).unwrap();
    assert_eq!(v["status"], serde_json::json!("done"));
    assert_eq!(v["verified"], serde_json::json!(true));
    let failed = JobOutcome::Failed { error: "boom".into() };
    let v: serde_json::Value = serde_json::to_value(&failed).unwrap();
    assert_eq!(v["status"], serde_json::json!("failed"));
    let v: serde_json::Value = serde_json::to_value(&JobOutcome::Cancelled).unwrap();
    assert_eq!(v["status"], serde_json::json!("cancelled"));
}

#[test]
fn ids_are_unique_and_round_trip_through_text() {
    let a = WorkflowId::new();
    let b = WorkflowId::new();
    assert_ne!(a, b);
    assert_eq!(a, WorkflowId(uuid::Uuid::parse_str(&a.to_string()).unwrap()));
    let j1 = JobId::new();
    let j2 = JobId::new();
    assert_ne!(j1, j2);
    assert_eq!(j1, JobId(uuid::Uuid::parse_str(&j1.to_string()).unwrap()));
    // A JobId and a WorkflowId built from the same uuid serialize identically (transparent).
    let raw = uuid::Uuid::now_v7();
    assert_eq!(
        serde_json::to_string(&JobId(raw)).unwrap(),
        serde_json::to_string(&WorkflowId(raw)).unwrap()
    );
    // Default is a fresh unique id, not a zero id.
    assert_ne!(JobId::default(), JobId::default());
}

#[test]
fn workflow_and_job_construct_and_clone() {
    let spec = JobSpec {
        title: "会议纪要".into(),
        kind: OutputKind::Markdown,
        instruction: "议题与结论".into(),
    };
    let job = Job {
        id: JobId::new(),
        spec: spec.clone(),
    };
    let wf = Workflow {
        id: WorkflowId::new(),
        mode: WorkMode::Background,
        title: "两次会议纪要".into(),
        jobs: vec![job.clone()],
        concurrency: 2,
        output_dir: Some(std::path::PathBuf::from("out")),
        budget: oa_workflow::Budget::default(),
    };
    let wf2 = wf.clone();
    assert_eq!(wf2.id, wf.id);
    assert_eq!(wf2.jobs[0].id, job.id);
    assert_eq!(wf2.jobs[0].spec, spec);
    assert_eq!(wf2.mode, WorkMode::Background);
    assert_eq!(wf2.concurrency, 2);
}

#[test]
fn a_budget_of_zero_is_no_limit() {
    let b = oa_workflow::Budget::from_settings(0, 0, 0);
    assert_eq!(b, oa_workflow::Budget::default());
    let b = oa_workflow::Budget::from_settings(90, 500, 2000);
    assert_eq!(b.max_time, Some(std::time::Duration::from_secs(5400)));
    assert_eq!((b.max_steps, b.max_tokens), (Some(500), Some(2_000_000)));
    assert!(oa_workflow::BudgetKind::Time.describe(5400).contains("90 min"));
}
