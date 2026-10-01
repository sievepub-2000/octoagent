//! Workflow vocabulary (design §11): ids, output kinds, jobs and the event stream.
//!
//! A Workflow is one batch — a mode, a title and a list of Jobs; a Job is one output file,
//! produced by one sub-agent. The scheduler in [`crate::scheduler`] turns a Workflow into
//! [`WorkflowEvent`]s that the UI and the main agent consume.

use oa_core::DocKind;
use serde::{Deserialize, Serialize};

/// The agent's working mode; re-exported so callers need only `oa_workflow::WorkMode`.
pub use oa_agent::WorkMode;

macro_rules! uuid_id {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub uuid::Uuid);

        impl $name {
            /// New time-ordered id (UUID v7), so ids sort by creation time.
            pub fn new() -> Self {
                Self(uuid::Uuid::now_v7())
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }

        impl std::str::FromStr for $name {
            type Err = uuid::Error;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                uuid::Uuid::parse_str(s).map(Self)
            }
        }
    };
}

uuid_id!(
    /// One submitted batch of jobs.
    WorkflowId
);

uuid_id!(
    /// One output file inside a workflow.
    JobId
);

/// What kind of file a job produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    Docx,
    Xlsx,
    Pptx,
    Markdown,
    Text,
    Csv,
    Html,
    Json,
}

impl OutputKind {
    /// File extension (no dot) for this kind.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Docx => "docx",
            Self::Xlsx => "xlsx",
            Self::Pptx => "pptx",
            Self::Markdown => "md",
            Self::Text => "txt",
            Self::Csv => "csv",
            Self::Html => "html",
            Self::Json => "json",
        }
    }

    /// The Office document family, when this kind is an Office format.
    pub fn doc_kind(self) -> Option<DocKind> {
        match self {
            Self::Docx => Some(DocKind::Word),
            Self::Xlsx => Some(DocKind::Excel),
            Self::Pptx => Some(DocKind::PowerPoint),
            Self::Markdown | Self::Text | Self::Csv | Self::Html | Self::Json => None,
        }
    }

    /// True when the job goes through the Office driver rather than `file.write`.
    pub fn is_office(self) -> bool {
        self.doc_kind().is_some()
    }
}

/// One file to produce: what it is, its format and everything it must contain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct JobSpec {
    /// What this file is, e.g. "客户A报价单". Also the file name (without extension).
    pub title: String,
    pub kind: OutputKind,
    /// Everything the file must contain, specific to this one file.
    pub instruction: String,
}

/// A scheduled job: a [`JobSpec`] with an identity.
#[derive(Clone, Debug)]
pub struct Job {
    pub id: JobId,
    pub spec: JobSpec,
}

/// One batch: a mode, a title and the jobs to run.
#[derive(Clone, Debug)]
pub struct Workflow {
    pub id: WorkflowId,
    pub mode: WorkMode,
    pub title: String,
    pub jobs: Vec<Job>,
    pub concurrency: usize,
    pub output_dir: Option<std::path::PathBuf>,
    /// Limits of the batch as a whole.
    pub budget: Budget,
}

/// Limits of one batch as a whole (engine decision 2026-10-01, P3; after prime-agent's budgets
/// for autonomous runs): its run time, the tool steps of all its jobs together and the model
/// tokens they use. `None` is no limit. When one is used up, the jobs still running stop, the
/// ones not started never start, and each reports which limit it hit — an unattended batch
/// cannot run on without end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Budget {
    pub max_time: Option<std::time::Duration>,
    pub max_steps: Option<u64>,
    pub max_tokens: Option<u64>,
}

impl Budget {
    /// From the settings `agent.batch_max_minutes`, `agent.batch_max_steps` and
    /// `agent.batch_max_tokens_k` (thousands); 0 is no limit.
    #[must_use]
    pub fn from_settings(minutes: u32, steps: u32, tokens_k: u32) -> Self {
        let some = |v: u64| (v > 0).then_some(v);
        Self {
            max_time: some(u64::from(minutes)).map(|m| std::time::Duration::from_secs(m * 60)),
            max_steps: some(u64::from(steps)),
            max_tokens: some(u64::from(tokens_k) * 1000),
        }
    }
}

/// Which limit of a [`Budget`] was used up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetKind {
    Time,
    Steps,
    Tokens,
}

impl BudgetKind {
    /// What a job stopped by this limit reports (`limit` in seconds, steps or tokens).
    #[must_use]
    pub fn describe(self, limit: u64) -> String {
        match self {
            BudgetKind::Time => format!(
                "stopped: the batch reached its time limit ({} min, agent.batch_max_minutes)",
                limit.div_ceil(60)
            ),
            BudgetKind::Steps => {
                format!("stopped: the batch reached its step limit ({limit} tool steps, agent.batch_max_steps)")
            }
            BudgetKind::Tokens => format!(
                "stopped: the batch reached its token limit ({} thousand tokens, agent.batch_max_tokens_k)",
                limit / 1000
            ),
        }
    }
}

/// How one job ended.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum JobOutcome {
    /// The file exists and passed verification (`verified` says whether the
    /// read-back check ran clean).
    Done {
        path: String,
        verified: bool,
        notes: Vec<String>,
    },
    /// The job did not produce a usable file.
    Failed { error: String },
    /// The user (or the workflow) cancelled before the job finished.
    Cancelled,
}

/// Events the scheduler emits while a workflow runs (§11.2).
#[derive(Clone, Debug)]
pub enum WorkflowEvent {
    Started {
        workflow: WorkflowId,
        mode: WorkMode,
        title: String,
        jobs: Vec<(JobId, String, OutputKind)>,
    },
    JobStarted {
        workflow: WorkflowId,
        job: JobId,
    },
    /// A tool step of the job's sub-agent (from its `ToolStarted` event).
    JobStep {
        workflow: WorkflowId,
        job: JobId,
        title: String,
    },
    /// The sub-agent's event, forwarded verbatim (foreground chat area / task panel).
    Agent {
        workflow: WorkflowId,
        job: JobId,
        event: oa_agent::AgentEvent,
    },
    JobFinished {
        workflow: WorkflowId,
        job: JobId,
        outcome: JobOutcome,
    },
    /// A limit of the batch's [`Budget`] was used up: the remaining jobs stop.
    BudgetExceeded {
        workflow: WorkflowId,
        kind: BudgetKind,
        /// The limit (seconds, steps or tokens).
        limit: u64,
    },
    Finished {
        workflow: WorkflowId,
        done: usize,
        failed: usize,
        cancelled: usize,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_KINDS: [OutputKind; 8] = [
        OutputKind::Docx,
        OutputKind::Xlsx,
        OutputKind::Pptx,
        OutputKind::Markdown,
        OutputKind::Text,
        OutputKind::Csv,
        OutputKind::Html,
        OutputKind::Json,
    ];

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
        assert_eq!(want.len(), ALL_KINDS.len());
        for (kind, ext) in want {
            assert_eq!(kind.extension(), ext);
        }
    }

    #[test]
    fn doc_kind_maps_only_office_formats() {
        assert_eq!(OutputKind::Docx.doc_kind(), Some(DocKind::Word));
        assert_eq!(OutputKind::Xlsx.doc_kind(), Some(DocKind::Excel));
        assert_eq!(OutputKind::Pptx.doc_kind(), Some(DocKind::PowerPoint));
        for kind in ALL_KINDS {
            if kind.is_office() {
                assert!(kind.doc_kind().is_some(), "{kind:?}");
            } else {
                assert_eq!(kind.doc_kind(), None, "{kind:?}");
            }
        }
    }

    #[test]
    fn is_office_agrees_with_doc_kind() {
        for kind in ALL_KINDS {
            assert_eq!(kind.is_office(), kind.doc_kind().is_some(), "{kind:?}");
        }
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
        let v: serde_json::Value = serde_json::to_value(JobOutcome::Failed { error: "boom".into() }).unwrap();
        assert_eq!(v["status"], serde_json::json!("failed"));
        let v: serde_json::Value = serde_json::to_value(JobOutcome::Cancelled).unwrap();
        assert_eq!(v["status"], serde_json::json!("cancelled"));
    }

    #[test]
    fn ids_are_unique_and_round_trip_through_text() {
        let a = WorkflowId::new();
        let b = WorkflowId::new();
        assert_ne!(a, b);
        // Text round trip through the Display output, parsed back into a raw uuid.
        let parsed = uuid::Uuid::parse_str(&a.to_string()).unwrap();
        assert_eq!(WorkflowId(parsed), a);
        let j1 = JobId::new();
        let j2 = JobId::new();
        assert_ne!(j1, j2);
        let parsed = uuid::Uuid::parse_str(&j1.to_string()).unwrap();
        assert_eq!(JobId(parsed), j1);
        // Default is a fresh id, not a fixed one.
        assert_ne!(JobId::default(), JobId::default());
        // Transparent serde: the id serializes as the bare uuid string.
        let raw = uuid::Uuid::now_v7();
        assert_eq!(serde_json::to_string(&JobId(raw)).unwrap(), format!("\"{raw}\""));
    }

    #[test]
    fn a_job_and_workflow_clone_by_value() {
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
            budget: Budget::default(),
        };
        let wf2 = wf.clone();
        assert_eq!(wf2.id, wf.id);
        assert_eq!(wf2.jobs[0].id, job.id);
        assert_eq!(wf2.jobs[0].spec, spec);
        assert_eq!(wf2.concurrency, 2);
    }
}
