//! Workflow scheduler (design §11): one interface for foreground and background work.
//!
//! A [`Workflow`] is a mode plus a list of [`Job`]s; each job is one output file produced by an
//! independent sub-agent ([`oa_agent::engine::Conversation`]). [`scheduler::Scheduler`] runs the
//! batch — serially in the foreground, in parallel in the background — verifies every artefact
//! (§11.3) and streams [`WorkflowEvent`]s to the UI. [`tool::WorkflowSubmit`] is the main
//! agent's `workflow.submit` entry into the same path.

pub mod plugin;
pub mod scheduler;
pub mod tool;
pub mod types;

pub use scheduler::{ModelFactory, Scheduler, SchedulerDeps, job_prompt};
pub use tool::{SubmitArgs, WorkflowSubmit, register};
pub use types::{
    Budget, BudgetKind, Job, JobId, JobOutcome, JobSpec, OutputKind, WorkMode, Workflow, WorkflowEvent, WorkflowId,
};
