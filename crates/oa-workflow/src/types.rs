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
}

/// How one job ended.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum JobOutcome {
    /// The file exists and passed verification (`verified` says whether the
    /// read-back check ran clean).
    Done { path: String, verified: bool, notes: Vec<String> },
    /// The job did not produce a usable file.
    Failed { error: String },
    /// The user (or the workflow) cancelled before the job finished.
    Cancelled,
}

/// Events the scheduler emits while a workflow runs (§11.2).
#[derive(Clone, Debug)]
pub enum WorkflowEvent {
    Started { workflow: WorkflowId, mode: WorkMode, title: String, jobs: Vec<(JobId, String, OutputKind)> },
    JobStarted { workflow: WorkflowId, job: JobId },
    /// A tool step of the job's sub-agent (from its `ToolStarted` event).
    JobStep { workflow: WorkflowId, job: JobId, title: String },
    /// The sub-agent's event, forwarded verbatim (foreground chat area / task panel).
    Agent { workflow: WorkflowId, job: JobId, event: oa_agent::AgentEvent },
    JobFinished { workflow: WorkflowId, job: JobId, outcome: JobOutcome },
    Finished { workflow: WorkflowId, done: usize, failed: usize, cancelled: usize },
}
