//! `workflow.submit` (§11.2): the main agent's entry to the batch pipeline.
//!
//! The model splits a multi-file request into one [`JobSpec`] per file and submits them; the
//! scheduler runs them in the current mode and a compact JSON summary goes back to the model so
//! it can tell the user "完成 19 个，失败 1 个" without flooding the conversation with details.

use std::pin::Pin;
use std::sync::Arc;

use oa_agent::registry::ToolRegistry;
use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::scheduler::Scheduler;
use crate::types::{Budget, Job, JobId, JobSpec, WorkMode, Workflow, WorkflowId};

/// Most files one batch may ask for. Beyond this the model has almost certainly lost track of
/// what the user asked for, and the task panel becomes unreadable.
const MAX_JOBS: usize = 50;

/// Arguments of `workflow.submit`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SubmitArgs {
    /// A short name for the whole batch, e.g. "五家客户的报价单".
    pub title: String,
    /// One entry per file to produce.
    pub jobs: Vec<JobSpec>,
}

/// `workflow.submit` — hand a batch of files to the scheduler and wait for the summary.
pub struct WorkflowSubmit {
    scheduler: Arc<Scheduler>,
    /// The agent's mode, fixed for its lifetime (§11.0).
    mode: WorkMode,
    /// Background parallelism (`agent.background_concurrency`); foreground is always 1.
    concurrency: usize,
    /// Limits of every batch (from the settings, never from the model).
    budget: Budget,
}

impl WorkflowSubmit {
    /// New submitter bound to `scheduler`, for an agent running in `mode`; no budget.
    pub fn new(scheduler: Arc<Scheduler>, mode: WorkMode, concurrency: usize) -> Self {
        Self {
            scheduler,
            mode,
            concurrency: concurrency.max(1),
            budget: Budget::default(),
        }
    }

    /// The limits every batch of this submitter runs under.
    #[must_use]
    pub fn with_budget(mut self, budget: Budget) -> Self {
        self.budget = budget;
        self
    }
}

/// The JSON the tool hands back to the model.
#[derive(Clone, Debug, Serialize)]
struct SubmitReport {
    done: usize,
    failed: usize,
    files: Vec<ReportFile>,
    failures: Vec<ReportFailure>,
}

#[derive(Clone, Debug, Serialize)]
struct ReportFile {
    title: String,
    path: String,
    verified: bool,
}

#[derive(Clone, Debug, Serialize)]
struct ReportFailure {
    title: String,
    error: String,
}

/// The schema of an arguments type, or a plain object when generation somehow fails.
fn schema_of<T: schemars::JsonSchema>() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or_else(|_| serde_json::json!({ "type": "object" }))
}

impl Tool for WorkflowSubmit {
    fn name(&self) -> &'static str {
        "workflow.submit"
    }

    fn description(&self) -> &'static str {
        "Submit a batch of files to be generated, one job per file. Use it when the user wants \
several files at once, or in background mode whenever you are to produce files. Split the \
request completely: every job's `instruction` must contain ALL requirements that belong to THAT \
file (topic, length, structure, data), because the worker sees nothing else. `title` is what \
the file is and becomes its name. Example: {\"title\":\"五家客户的报价单\",\"jobs\":\
[{\"title\":\"客户A报价单\",\"kind\":\"xlsx\",\"instruction\":\"报价单：产品、单价、数量、\
合计，客户A的数据\"}]}"
    }

    fn schema(&self) -> serde_json::Value {
        schema_of::<SubmitArgs>()
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, _args: &serde_json::Value) -> Risk {
        // Background jobs only ever write new files into the output folder; foreground jobs edit
        // the visible document the user is watching.
        if self.mode == WorkMode::Background {
            Risk::SaveFile
        } else {
            Risk::EditDoc
        }
    }

    fn title(&self, args: &serde_json::Value) -> String {
        let n = args.get("jobs").and_then(|j| j.as_array()).map_or(0, |a| a.len());
        // A batch without a title still gets a name, in the user's language.
        let untitled = oa_i18n::t("Batch job");
        let title = args
            .get("title")
            .and_then(|t| t.as_str())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(untitled.as_str());
        oa_i18n::tf("Producing {} files: {}", &[&n.to_string(), title])
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args: SubmitArgs = serde_json::from_value(args)
                .map_err(|e| ToolError::InvalidArgs(format!("invalid arguments: {e}")))?;
            if args.jobs.is_empty() {
                return Err(ToolError::InvalidArgs(
                    "jobs is empty: submit at least one job, one per file".into(),
                ));
            }
            if args.jobs.len() > MAX_JOBS {
                return Err(ToolError::InvalidArgs(format!(
                    "too many jobs: {} submitted, at most {MAX_JOBS} per batch",
                    args.jobs.len()
                )));
            }
            let specs: Vec<JobSpec> = args.jobs;
            let titles: Vec<String> = specs.iter().map(|s| s.title.clone()).collect();
            let wf = Workflow {
                id: WorkflowId::new(),
                mode: self.mode,
                title: args.title.clone(),
                jobs: specs
                    .into_iter()
                    .map(|spec| Job {
                        id: JobId::new(),
                        spec,
                    })
                    .collect(),
                concurrency: if self.mode == WorkMode::Background {
                    self.concurrency
                } else {
                    1
                },
                output_dir: ctx.output_dir.as_ref().map(|d| d.as_path().to_path_buf()),
                budget: self.budget,
            };
            // The batch lives and dies with the calling task: when the agent stops the task it
            // cancels `ctx.control` and drops this future — either one cancels every job.
            let token = CancellationToken::new();
            let _cancel_on_drop = token.clone().drop_guard();
            let watcher = {
                let token = token.clone();
                let control = ctx.control.clone();
                tokio::spawn(async move {
                    while !token.is_cancelled() {
                        if control.is_cancelled() {
                            token.cancel();
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                })
            };

            let outcomes = self.scheduler.run(wf, token.clone()).await;
            watcher.abort();

            let mut files = Vec::new();
            let mut failures = Vec::new();
            for ((_, outcome), title) in outcomes.iter().zip(titles.iter()) {
                match outcome {
                    crate::types::JobOutcome::Done { path, verified, .. } => {
                        files.push(ReportFile {
                            title: title.clone(),
                            path: path.clone(),
                            verified: *verified,
                        });
                    }
                    crate::types::JobOutcome::Failed { error } => {
                        failures.push(ReportFailure {
                            title: title.clone(),
                            error: error.clone(),
                        });
                    }
                    crate::types::JobOutcome::Cancelled => {
                        failures.push(ReportFailure {
                            title: title.clone(),
                            error: "cancelled".into(),
                        });
                    }
                }
            }
            let report = SubmitReport {
                done: files.len(),
                failed: failures.len(),
                files,
                failures,
            };
            Ok(ToolOutput {
                content: serde_json::to_string(&report).unwrap_or_else(|_| "{}".into()),
                summary: oa_i18n::tf(
                    "{} done, {} failed",
                    &[&report.done.to_string(), &report.failed.to_string()],
                ),
                undo: None,
                snapshot: None,
            })
        })
    }
}

/// Register `workflow.submit` on a registry.
pub fn register(reg: &mut ToolRegistry, scheduler: Arc<Scheduler>, mode: WorkMode, concurrency: usize) {
    reg.register(Arc::new(WorkflowSubmit::new(scheduler, mode, concurrency)));
}
