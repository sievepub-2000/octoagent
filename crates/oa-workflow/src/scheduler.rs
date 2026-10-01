//! The workflow scheduler (design §11.2): one interface, two modes.
//!
//! [`Scheduler::run`] takes a [`Workflow`] and runs every job to the end, emitting
//! [`WorkflowEvent`]s on a broadcast channel. Foreground runs strictly one job at a time in the
//! visible document; background runs up to eight jobs in parallel in hidden instances. Each job
//! gets its own [`Conversation`] (a sub-agent) with its own [`DocSlot`] and [`RunControl`], so
//! jobs never see each other's document, and a panicking or failing job cannot corrupt the others.
//!
//! After a sub-agent finishes, the scheduler looks for the artefact itself — the Office document
//! in the job's slot, or the expected file in the output folder — verifies it
//! (`oa_tools::verify`), and gives the sub-agent up to [`MAX_FIX_ROUNDS`] more turns to fix
//! what verification flagged before the job is allowed to report success.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use oa_agent::engine::{AgentConfig, Conversation, TaskDeps, TaskInput};
use oa_agent::policy::{ApprovalBroker, ApprovalPolicy, SessionGrants};
use oa_agent::registry::ToolRegistry;
use oa_agent::{AgentEvent, DocSlot, HostServices, ToolContext};
use oa_core::{DocKind, SessionId, TaskId};
use oa_llm::AnyModel;
use oa_office::{DocSession, OfficeDriver, OfficeRequest, OfficeResponse, ReadQuery, RunControl, WriteMode};
use tokio::sync::{Semaphore, broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::types::{BudgetKind, Job, JobId, JobOutcome, OutputKind, WorkMode, Workflow, WorkflowEvent, WorkflowId};

/// Extra turns a sub-agent gets to fix what verification flagged (§11.3: at most 2).
const MAX_FIX_ROUNDS: usize = 2;

/// Background parallelism ceiling (§11.2: the setting is clamped into 1..=8).
const MAX_CONCURRENCY: usize = 8;

/// A chat model the scheduler can run without knowing the concrete client.
///
/// `oa_llm::ChatModel` is not dyn-compatible (its `stream` returns an opaque future), so the
/// offline tests hand their scripted model to [`Scheduler::run_with_factory`] through this trait.
pub trait DynChatModel: Send + Sync {
    /// The config to report to the agent loop.
    fn config(&self) -> &oa_llm::ModelConfig;
    /// Replay one turn of the script as a delta stream (same contract as `ChatModel::stream`).
    fn stream(
        &self,
        req: oa_llm::ChatRequest,
        cancel: CancellationToken,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<oa_llm::DeltaStream, oa_llm::LlmError>> + Send + '_>,
    >;
}

/// A model the scheduler hands to one sub-agent: the app's real client, or a scripted one.
///
/// Owns its client so it can travel into the spawned job task; `ChatModel` is implemented for it,
/// so the sub-agent loop stays monomorphic over it.
pub enum JobModel {
    Real(AnyModel),
    Scripted(Arc<dyn DynChatModel>),
}

impl oa_llm::ChatModel for JobModel {
    fn config(&self) -> &oa_llm::ModelConfig {
        match self {
            Self::Real(m) => m.config(),
            Self::Scripted(s) => s.config(),
        }
    }

    fn stream(
        &self,
        req: oa_llm::ChatRequest,
        cancel: CancellationToken,
    ) -> impl std::future::Future<Output = Result<oa_llm::DeltaStream, oa_llm::LlmError>> + Send {
        // Every arm is boxed to one dyn future so the `match` has a single return type.
        let fut: std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<oa_llm::DeltaStream, oa_llm::LlmError>> + Send>,
        > = match self {
            Self::Real(m) => Box::pin(m.stream(req, cancel)),
            Self::Scripted(s) => s.stream(req, cancel),
        };
        fut
    }
}

/// A shared [`JobModel`], so a job's fix turns reuse the same client. Owned (not borrowed): the
/// agent loop hands its model to tasks that outlive one call.
///
/// (`ChatModel` is a foreign trait, so it can only be implemented for a local type, not for
/// `Arc<JobModel>` itself.)
#[derive(Clone)]
pub struct SharedJobModel(pub Arc<JobModel>);

impl oa_llm::ChatModel for SharedJobModel {
    fn config(&self) -> &oa_llm::ModelConfig {
        self.0.config()
    }

    fn stream(
        &self,
        req: oa_llm::ChatRequest,
        cancel: CancellationToken,
    ) -> impl std::future::Future<Output = Result<oa_llm::DeltaStream, oa_llm::LlmError>> + Send {
        self.0.stream(req, cancel)
    }
}

/// Builds a fresh chat client for each job: the app wraps its settings-built client in
/// [`JobModel::Real`]; offline tests hand out [`JobModel::Scripted`].
pub type ModelFactory = Arc<dyn Fn() -> Result<JobModel, String> + Send + Sync>;

/// A factory of scripted models, used by the offline tests in place of [`ModelFactory`].
pub type ScriptedFactory = Arc<dyn Fn() -> Result<Arc<dyn DynChatModel>, String> + Send + Sync>;

/// Everything the scheduler needs from the app.
pub struct SchedulerDeps {
    /// Fresh model client per job.
    pub model: ModelFactory,
    /// Tools the sub-agents may call (deliberately *without* `workflow.submit`, so a
    /// sub-agent cannot spawn another batch).
    pub registry: Arc<ToolRegistry>,
    /// Visible driver for foreground jobs.
    pub foreground_office: Option<Arc<dyn OfficeDriver>>,
    /// Hidden driver for background jobs.
    pub background_office: Option<Arc<dyn OfficeDriver>>,
    pub services: Arc<dyn HostServices>,
    pub grants: Arc<SessionGrants>,
    pub broker: Arc<ApprovalBroker>,
    pub agent_config: AgentConfig,
    pub session: SessionId,
    pub today: String,
    pub year: i32,
}

/// What a batch has used of its [`crate::types::Budget`]; stops the batch when a limit is reached.
struct Meter {
    budget: crate::types::Budget,
    steps: std::sync::atomic::AtomicU64,
    tokens: std::sync::atomic::AtomicU64,
    /// The first limit reached, with its value.
    hit: std::sync::Mutex<Option<(BudgetKind, u64)>>,
    /// Cancelled when a limit is reached (a child of the batch's own token).
    stop: CancellationToken,
    events: broadcast::Sender<WorkflowEvent>,
    workflow: WorkflowId,
}

impl Meter {
    fn exceed(&self, kind: BudgetKind, limit: u64) {
        {
            let mut hit = self.hit.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if hit.is_none() {
                *hit = Some((kind, limit));
                warn!(workflow = %self.workflow, ?kind, limit, "batch budget used up; stopping its jobs");
                let _ = self.events.send(WorkflowEvent::BudgetExceeded {
                    workflow: self.workflow,
                    kind,
                    limit,
                });
            }
        }
        self.stop.cancel();
    }

    /// Count a sub-agent's event against the budget.
    fn count(&self, event: &AgentEvent) {
        use std::sync::atomic::Ordering;
        match event {
            AgentEvent::ToolStarted { .. } => {
                let used = self.steps.fetch_add(1, Ordering::SeqCst) + 1;
                if let Some(max) = self.budget.max_steps
                    && used > max
                {
                    self.exceed(BudgetKind::Steps, max);
                }
            }
            AgentEvent::Usage {
                prompt_tokens,
                completion_tokens,
                ..
            } => {
                let add = u64::from(*prompt_tokens) + u64::from(*completion_tokens);
                let used = self.tokens.fetch_add(add, Ordering::SeqCst) + add;
                if let Some(max) = self.budget.max_tokens
                    && used > max
                {
                    self.exceed(BudgetKind::Tokens, max);
                }
            }
            _ => {}
        }
    }

    /// The outcome of a job that was stopped: a failure naming the limit when the budget stopped
    /// it, a plain cancel when the user did.
    fn stopped(&self, user: &CancellationToken) -> JobOutcome {
        let hit = *self.hit.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match hit {
            Some((kind, limit)) if !user.is_cancelled() => JobOutcome::Failed {
                error: kind.describe(limit),
            },
            _ => JobOutcome::Cancelled,
        }
    }
}

/// Runs workflows and streams their events. Cheap to share: everything is `Arc`.
pub struct Scheduler {
    deps: SchedulerDeps,
    events: broadcast::Sender<WorkflowEvent>,
}

impl Scheduler {
    /// New scheduler; the event channel holds 1024 events before the oldest are dropped.
    pub fn new(deps: SchedulerDeps) -> Arc<Self> {
        let (events, _) = broadcast::channel(1024);
        Arc::new(Self { deps, events })
    }

    /// Subscribe to the event stream of every workflow this scheduler runs.
    pub fn subscribe(&self) -> broadcast::Receiver<WorkflowEvent> {
        self.events.subscribe()
    }

    fn emit(&self, event: WorkflowEvent) {
        // A send only fails when nobody is listening; the workflow still runs.
        let _ = self.events.send(event);
    }

    /// Run a workflow to the end. Returns one outcome per job, in job order.
    ///
    /// `self` must already be shared behind an `Arc` (which [`Scheduler::new`] guarantees):
    /// each job runs in a spawned task that borrows the scheduler.
    pub async fn run(self: &Arc<Self>, wf: Workflow, cancel: CancellationToken) -> Vec<(JobId, JobOutcome)> {
        self.run_inner(wf, cancel, None).await
    }

    /// Like [`Self::run`], but every job takes its model from `factory` instead of the
    /// configured one.
    ///
    /// Offline tests use this to hand each job its own scripted client; the app never calls it.
    #[doc(hidden)]
    pub async fn run_with_factory(
        self: &Arc<Self>,
        wf: Workflow,
        cancel: CancellationToken,
        factory: ScriptedFactory,
    ) -> Vec<(JobId, JobOutcome)> {
        self.run_inner(wf, cancel, Some(factory)).await
    }

    async fn run_inner(
        self: &Arc<Self>,
        wf: Workflow,
        cancel: CancellationToken,
        factory_override: Option<ScriptedFactory>,
    ) -> Vec<(JobId, JobOutcome)> {
        let concurrency = match wf.mode {
            // Foreground is one visible window: strictly serial (§11.2).
            WorkMode::Foreground => 1,
            WorkMode::Background => wf.concurrency.clamp(1, MAX_CONCURRENCY),
        };
        info!(
            workflow = %wf.id,
            mode = ?wf.mode,
            jobs = wf.jobs.len(),
            concurrency,
            "workflow started"
        );
        self.emit(WorkflowEvent::Started {
            workflow: wf.id,
            mode: wf.mode,
            title: wf.title.clone(),
            jobs: wf
                .jobs
                .iter()
                .map(|j| (j.id, j.spec.title.clone(), j.spec.kind))
                .collect(),
        });

        // The budget: jobs run under `stop`, which a used-up limit (or the batch's own cancel)
        // cancels; the time limit is a timer that ends with the batch.
        let meter = Arc::new(Meter {
            budget: wf.budget,
            steps: std::sync::atomic::AtomicU64::new(0),
            tokens: std::sync::atomic::AtomicU64::new(0),
            hit: std::sync::Mutex::new(None),
            stop: cancel.child_token(),
            events: self.events.clone(),
            workflow: wf.id,
        });
        let batch_over = CancellationToken::new();
        let _batch_over_guard = batch_over.clone().drop_guard();
        if let Some(limit) = wf.budget.max_time {
            let (meter, batch_over) = (Arc::clone(&meter), batch_over.clone());
            tokio::spawn(async move {
                tokio::select! {
                    () = tokio::time::sleep(limit) => meter.exceed(BudgetKind::Time, limit.as_secs()),
                    () = batch_over.cancelled() => {}
                }
            });
        }

        let semaphore = Arc::new(Semaphore::new(concurrency));
        let mut handles = Vec::with_capacity(wf.jobs.len());
        // `self` is borrowed for the whole loop: every task is awaited below before `run`
        // returns, so the borrow always outlives them.
        let job_ids: Vec<JobId> = wf.jobs.iter().map(|j| j.id).collect();
        for job in wf.jobs.clone() {
            let semaphore = Arc::clone(&semaphore);
            let cancel = cancel.clone();
            let meter = Arc::clone(&meter);
            let scheduler = Arc::clone(self);
            let wf = Arc::new(wf.clone());
            let model_override = factory_override.clone();
            handles.push(tokio::spawn(async move {
                // The permit is dropped when the job ends, letting the next one start.
                let _permit: tokio::sync::OwnedSemaphorePermit = match semaphore.acquire_owned().await {
                    Ok(p) => p,
                    // The semaphore only closes if everything else died; treat it as cancelled.
                    Err(_) => return (job.id, JobOutcome::Cancelled),
                };
                if meter.stop.is_cancelled() {
                    // A job that never started must not start at all.
                    return (job.id, meter.stopped(&cancel));
                }
                scheduler
                    .run_job(&wf, &job, &cancel, &meter, model_override.as_ref())
                    .await
            }));
        }

        let mut outcomes: Vec<(JobId, JobOutcome)> = Vec::with_capacity(handles.len());
        for (handle, id) in handles.into_iter().zip(job_ids) {
            let outcome = match handle.await {
                Ok(o) => o,
                Err(join) => {
                    // A panicking job must not take the batch down (§11.2: jobs are independent),
                    // and its outcome still belongs to its own job.
                    warn!(error = %join, "workflow job task failed to join");
                    (
                        id,
                        JobOutcome::Failed {
                            error: "job task panicked".into(),
                        },
                    )
                }
            };
            outcomes.push(outcome);
        }

        let mut done = 0usize;
        let mut failed = 0usize;
        let mut cancelled = 0usize;
        for (_, outcome) in &outcomes {
            match outcome {
                JobOutcome::Done { .. } => done += 1,
                JobOutcome::Failed { .. } => failed += 1,
                JobOutcome::Cancelled => cancelled += 1,
            }
        }
        info!(workflow = %wf.id, done, failed, cancelled, "workflow finished");
        self.emit(WorkflowEvent::Finished {
            workflow: wf.id,
            done,
            failed,
            cancelled,
        });
        outcomes
    }

    /// Run one job end to end: sub-agent turn, artefact lookup, verification, fix rounds.
    async fn run_job(
        &self,
        wf: &Workflow,
        job: &Job,
        cancel: &CancellationToken,
        meter: &Arc<Meter>,
        factory_override: Option<&ScriptedFactory>,
    ) -> (JobId, JobOutcome) {
        self.emit(WorkflowEvent::JobStarted {
            workflow: wf.id,
            job: job.id,
        });
        let outcome = self.produce_artefact(wf, job, &meter.stop, meter, factory_override).await;
        let outcome = match outcome {
            JobOutcome::Cancelled => meter.stopped(cancel),
            other => other,
        };
        info!(
            workflow = %wf.id,
            job = %job.id,
            title = %job.spec.title,
            outcome = ?outcome,
            "job finished"
        );
        self.emit(WorkflowEvent::JobFinished {
            workflow: wf.id,
            job: job.id,
            outcome: outcome.clone(),
        });
        (job.id, outcome)
    }

    /// The sub-agent's turn plus verification; never panics, always yields an outcome.
    async fn produce_artefact(
        &self,
        wf: &Workflow,
        job: &Job,
        cancel: &CancellationToken,
        meter: &Arc<Meter>,
        factory_override: Option<&ScriptedFactory>,
    ) -> JobOutcome {
        if let Err(e) = create_output_dir(wf) {
            return JobOutcome::Failed {
                error: format!("{e:#}"),
            };
        }
        let office = match wf.mode {
            WorkMode::Foreground => self.deps.foreground_office.clone(),
            WorkMode::Background => self.deps.background_office.clone(),
        };
        if job.spec.kind.is_office() && office.is_none() {
            return JobOutcome::Failed {
                error: format!(
                    "no Office driver is available for a {} job",
                    job.spec.kind.extension()
                ),
            };
        }
        let model: JobModel = match factory_override {
            Some(f) => match f() {
                Ok(m) => JobModel::Scripted(m),
                Err(e) => {
                    return JobOutcome::Failed {
                        error: format!("could not create the model: {e}"),
                    };
                }
            },
            None => match (self.deps.model)() {
                Ok(m) => m,
                Err(e) => {
                    return JobOutcome::Failed {
                        error: format!("could not create the model: {e}"),
                    };
                }
            },
        };
        let model = Arc::new(model);

        let mut cfg = self.deps.agent_config.clone();
        if wf.mode == WorkMode::Background && cfg.policy != ApprovalPolicy::FullAccess {
            // Batch generation does not pop an approval per step; `decide` still asks for
            // Destructive, which is exactly the safety line we keep (§10.5) - unless the user
            // chose full access, which a batch keeps.
            cfg.policy = ApprovalPolicy::FullAuto;
        }
        let doc = DocSlot::new(None);
        let control = RunControl::new();
        // Forward a cancel to the driver while the job runs; the forwarder ends with the job
        // (the guard fires on every way out of this function), instead of waiting forever on a
        // batch that finishes without being cancelled.
        let job_over = CancellationToken::new();
        let _job_over_guard = job_over.clone().drop_guard();
        {
            let cancel2 = cancel.clone();
            let control2 = control.clone();
            tokio::spawn(async move {
                tokio::select! {
                    () = cancel2.cancelled() => control2.cancel(),
                    () = job_over.cancelled() => {}
                }
            });
        }
        let tool_ctx = ToolContext {
            mode: wf.mode,
            output_dir: wf.output_dir.clone().map(Arc::new),
            session: self.deps.session,
            task: TaskId::new(),
            step: oa_core::StepId::new(),
            doc: doc.clone(),
            office: office.clone(),
            write_mode: WriteMode::Instant,
            control: control.clone(),
            progress: Arc::new(|_p| {}),
            allowed_dirs: Arc::new(wf.output_dir.iter().cloned().collect::<Vec<_>>()),
            services: Arc::clone(&self.deps.services),
        };
        let registry = Arc::clone(&self.deps.registry);
        let grants = Arc::clone(&self.deps.grants);
        let broker = Arc::clone(&self.deps.broker);

        // Forward the sub-agent's events; the pump keeps the loop's channel open.
        let (tx, mut rx) = mpsc::unbounded_channel::<AgentEvent>();
        let events = self.events.clone();
        let wid = wf.id;
        let jid = job.id;
        let meter = Arc::clone(meter);
        let pump = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                meter.count(&event);
                if let AgentEvent::ToolStarted { title, .. } = &event {
                    let _ = events.send(WorkflowEvent::JobStep {
                        workflow: wid,
                        job: jid,
                        title: title.clone(),
                    });
                }
                let _ = events.send(WorkflowEvent::Agent {
                    workflow: wid,
                    job: jid,
                    event,
                });
            }
        });

        let mut conv = Conversation::new(cfg);
        // One client per job: the factory is called once here, and the same client serves the
        // job's fix turns (the transcript continues, so the model must stay the same too).
        let mut outcome = self
            .drive(
                &mut conv, &model, &registry, &grants, &broker, &tool_ctx, job, wf.mode, cancel, &tx,
            )
            .await;

        // Verification and fix rounds (§11.3): the artefact must survive a read-back before the
        // job may claim success.
        for round in 0..=MAX_FIX_ROUNDS {
            match outcome {
                JobOutcome::Done {
                    ref path,
                    ref mut verified,
                    ref mut notes,
                } => {
                    let problems = self
                        .verify_artefact(job, &doc, path, office.as_ref(), cancel)
                        .await;
                    match problems {
                        Ok(issues) if issues.is_empty() => {
                            *verified = true;
                            break;
                        }
                        Ok(issues) => {
                            notes.extend(issues.clone());
                            if round == MAX_FIX_ROUNDS || cancel.is_cancelled() {
                                outcome = JobOutcome::Failed {
                                    error: format!(
                                        "verification still reports problems: {}",
                                        issues.join("; ")
                                    ),
                                };
                                break;
                            }
                            warn!(job = %job.id, round, problems = issues.len(), "verification failed; asking the sub-agent to fix");
                            let fix = format!(
                                "The saved file has problems: {}; fix them and save again.",
                                issues.join("; ")
                            );
                            // What was found (and then fixed) stays on the record of the final outcome.
                            let earlier = std::mem::take(notes);
                            outcome = self
                                .drive_fix(
                                    &mut conv, &model, &registry, &grants, &broker, &tool_ctx, job, wf.mode,
                                    &fix, cancel, &tx,
                                )
                                .await;
                            if let JobOutcome::Done { ref mut notes, .. } = outcome {
                                let later = std::mem::replace(notes, earlier);
                                notes.extend(later);
                            }
                        }
                        Err(e) => {
                            // The checker itself broke: do not fail the job over it, but say so.
                            warn!(job = %job.id, error = %e, "verification could not run");
                            *verified = false;
                            break;
                        }
                    }
                }
                JobOutcome::Failed { .. } | JobOutcome::Cancelled => break,
            }
        }

        // Background jobs release the hidden document when the job ends; foreground jobs leave it
        // open so the user can look at it (§11.2).
        if wf.mode == WorkMode::Background {
            if let Some(d) = &office {
                if let Some(attached) = doc.get() {
                    close_doc(d, attached.session).await;
                }
            }
        }

        drop(tx);
        let _ = pump.await;
        outcome
    }

    /// One sub-agent run of `text` as input; maps the loop's result onto an outcome.
    #[allow(clippy::too_many_arguments)] // the job's whole environment; bundling would only rename it
    async fn drive(
        &self,
        conv: &mut Conversation,
        model: &Arc<JobModel>,
        registry: &Arc<ToolRegistry>,
        grants: &Arc<SessionGrants>,
        broker: &Arc<ApprovalBroker>,
        tool_ctx: &ToolContext,
        job: &Job,
        mode: WorkMode,
        cancel: &CancellationToken,
        tx: &mpsc::UnboundedSender<AgentEvent>,
    ) -> JobOutcome {
        let text = job_prompt(job, mode);
        self.run_turn(
            conv, model, registry, grants, broker, tool_ctx, &text, job, cancel, tx,
        )
        .await
    }

    /// A fix turn on the same conversation (§11.3).
    #[allow(clippy::too_many_arguments)]
    async fn drive_fix(
        &self,
        conv: &mut Conversation,
        model: &Arc<JobModel>,
        registry: &Arc<ToolRegistry>,
        grants: &Arc<SessionGrants>,
        broker: &Arc<ApprovalBroker>,
        tool_ctx: &ToolContext,
        job: &Job,
        mode: WorkMode,
        text: &str,
        cancel: &CancellationToken,
        tx: &mpsc::UnboundedSender<AgentEvent>,
    ) -> JobOutcome {
        let _ = mode;
        self.run_turn(
            conv, model, registry, grants, broker, tool_ctx, text, job, cancel, tx,
        )
        .await
    }

    /// Runs one sub-agent turn with either the real client (`model`) or the test override.
    #[allow(clippy::too_many_arguments)]
    async fn run_turn(
        &self,
        conv: &mut Conversation,
        model: &Arc<JobModel>,
        registry: &Arc<ToolRegistry>,
        grants: &Arc<SessionGrants>,
        broker: &Arc<ApprovalBroker>,
        tool_ctx: &ToolContext,
        text: &str,
        job: &Job,
        cancel: &CancellationToken,
        tx: &mpsc::UnboundedSender<AgentEvent>,
    ) -> JobOutcome {
        self.run_turn_generic(
            conv, SharedJobModel(Arc::clone(model)), registry, grants, broker, tool_ctx, text, job, cancel, tx,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_turn_generic<M: oa_llm::ChatModel + 'static>(
        &self,
        conv: &mut Conversation,
        model: M,
        registry: &Arc<ToolRegistry>,
        grants: &Arc<SessionGrants>,
        broker: &Arc<ApprovalBroker>,
        tool_ctx: &ToolContext,
        text: &str,
        job: &Job,
        cancel: &CancellationToken,
        tx: &mpsc::UnboundedSender<AgentEvent>,
    ) -> JobOutcome {
        let deps = TaskDeps {
            model: Arc::new(model),
            registry: Arc::clone(registry),
            grants: Arc::clone(grants),
            broker: Arc::clone(broker),
            tool_ctx: tool_ctx.clone(),
        };
        let input = TaskInput {
            text: text.to_string(),
            images_png: Vec::new(),
            app: app_for(job.spec.kind),
            doc_label: Some(format!(
                "{} · {}.{}",
                kind_label(job.spec.kind),
                job.spec.title,
                job.spec.kind.extension()
            )),
            doc_summary: None,
            scope: format!("workflow:{}", job.id),
            today: self.deps.today.clone(),
            year: self.deps.year,
        };
        let result = conv.run_task(input, &deps, cancel.clone(), tx.clone()).await;
        if result.reason == oa_agent::FinishReason::Cancelled || cancel.is_cancelled() {
            return JobOutcome::Cancelled;
        }
        if !result.ok {
            return JobOutcome::Failed {
                error: if result.text.trim().is_empty() {
                    format!("the sub-agent stopped: {:?}", result.reason)
                } else {
                    result.text.clone()
                },
            };
        }
        match locate_artefact(job, tool_ctx, &tool_ctx.doc).await {
            Some(path) => JobOutcome::Done {
                path,
                verified: false,
                notes: Vec::new(),
            },
            None => JobOutcome::Failed {
                error: if job.spec.kind.is_office() {
                    "the document was never saved".into()
                } else {
                    format!(
                        "no {} file named \"{}\" appeared in the output folder",
                        job.spec.kind.extension(),
                        job.spec.title
                    )
                },
            },
        }
    }

    /// Read the artefact back and report what is wrong (empty = clean).
    async fn verify_artefact(
        &self,
        job: &Job,
        doc: &DocSlot,
        path: &str,
        office: Option<&Arc<dyn OfficeDriver>>,
        cancel: &CancellationToken,
    ) -> std::result::Result<Vec<String>, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let problems = match job.spec.kind.doc_kind() {
            Some(kind) => {
                let session = doc
                    .get()
                    .map(|d| d.session)
                    .ok_or_else(|| "the document was never created".to_string())?;
                let driver = office.ok_or_else(|| "no Office driver".to_string())?;
                let reply = driver
                    .submit(OfficeRequest::Read {
                        session,
                        query: ReadQuery::Summary,
                    })
                    .await
                    .map_err(|_| "the Office driver stopped responding".to_string())?
                    .map_err(|e| format!("read failed: {e}"))?;
                match reply {
                    OfficeResponse::Read(r) => oa_tools::verify::verify_summary(kind, &r.data).problems,
                    _ => return Err("unexpected driver reply".into()),
                }
            }
            None => oa_tools::verify::verify_text_file(Path::new(path)).problems,
        };
        Ok(problems)
    }
}

/// Close the hidden document at the end of a background job. The sub-agent already saved it, so
/// nothing is saved here: a job that never saved must not trigger a save of an unnamed document.
async fn close_doc(driver: &Arc<dyn OfficeDriver>, session: DocSession) {
    match driver.submit(OfficeRequest::Close { session, save: false }).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => warn!(error = %e, "could not close the background document"),
        Err(_) => warn!("the Office driver stopped responding while closing"),
    }
}

/// Make sure the output folder exists (background jobs write into it).
fn create_output_dir(wf: &Workflow) -> std::result::Result<(), String> {
    if let Some(dir) = &wf.output_dir {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not create the output folder {}: {e}", dir.display()))?;
    }
    Ok(())
}

/// The attached-app hint for a job's kind (drives tool filtering in the sub-agent).
fn app_for(kind: OutputKind) -> Option<oa_core::AppKind> {
    match kind.doc_kind() {
        Some(DocKind::Word) => Some(oa_core::AppKind::Word),
        Some(DocKind::Excel) => Some(oa_core::AppKind::Excel),
        Some(DocKind::PowerPoint) => Some(oa_core::AppKind::PowerPoint),
        None => Some(oa_core::AppKind::TextEditor),
    }
}

/// Display name of a kind's family, for the sub-agent's document label.
fn kind_label(kind: OutputKind) -> &'static str {
    match kind {
        OutputKind::Docx => "Word",
        OutputKind::Xlsx => "Excel",
        OutputKind::Pptx => "PowerPoint",
        OutputKind::Markdown => "Markdown",
        OutputKind::Text => "文本",
        OutputKind::Csv => "CSV",
        OutputKind::Html => "HTML",
        OutputKind::Json => "JSON",
    }
}

/// Where the job's file ended up, or `None` when it is not there.
///
/// Office: the saved path reported by the driver (`Info`), which only exists once the
/// sub-agent saved. Text: the expected `output_dir/{title}.{ext}`, falling back to any file in
/// the folder that starts with the stem, has the right extension and was modified after the job
/// began (the writer de-duplicates names, so `报价单 (2).md` counts).
async fn locate_artefact(job: &Job, ctx: &ToolContext, doc: &DocSlot) -> Option<String> {
    match job.spec.kind.doc_kind() {
        Some(_kind) => {
            let attached = doc.get()?;
            let driver = ctx.office.as_ref()?;
            let reply = driver
                .submit(OfficeRequest::Info {
                    session: attached.session,
                })
                .await
                .ok()?;
            match reply.ok()? {
                // `DocInfo.path` is Office's `Path`: the folder only. The file is folder + name.
                OfficeResponse::Info(info) => info
                    .path
                    .filter(|p| !p.trim().is_empty())
                    .map(|dir| PathBuf::from(dir).join(&info.name).display().to_string()),
                _ => None,
            }
        }
        None => {
            let dir = text_output_dir(ctx);
            let stem = safe_stem(&job.spec.title);
            let ext = job.spec.kind.extension();
            let expected = dir.join(format!("{stem}.{ext}"));
            if expected.is_file() {
                return Some(expected.display().to_string());
            }
            newest_match(&dir, &stem, ext)
        }
    }
}

/// The folder a text job's file should be in: the run's output folder, the Desktop in the
/// foreground (the same rule `file.write` follows).
fn text_output_dir(ctx: &ToolContext) -> PathBuf {
    match ctx.mode {
        WorkMode::Background => ctx
            .output_dir
            .as_ref()
            .map(|d| d.as_path().to_path_buf())
            .unwrap_or_else(desktop_dir),
        WorkMode::Foreground => desktop_dir(),
    }
}

/// The user's Desktop.
fn desktop_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(d) = std::env::var("USERPROFILE") {
            return PathBuf::from(d).join("Desktop");
        }
    }
    std::env::temp_dir()
}

/// A file name stem with the characters Windows forbids replaced by spaces.
fn safe_stem(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_end_matches(['.', ' ']).to_owned();
    if trimmed.is_empty() {
        "未命名".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

/// Newest file in `dir` whose name starts with `stem` and ends with `.{ext}`.
fn newest_match(dir: &Path, stem: &str, ext: &str) -> Option<String> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !path.is_file() || !name.starts_with(stem) {
            continue;
        }
        if path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case(ext))
            != Some(true)
        {
            continue;
        }
        let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
            best = Some((mtime, path));
        }
    }
    best.map(|(_, p)| p.display().to_string())
}

/// The prompt every sub-agent gets: one file, one job, nothing else (§11.2).
pub fn job_prompt(job: &Job, mode: WorkMode) -> String {
    let file = format!("{}.{}", safe_stem(&job.spec.title), job.spec.kind.extension());
    let mut p = String::new();
    p.push_str(
        "You are producing exactly ONE file for a batch job. Do not produce, edit or \
mention any other file, and do not ask questions: everything you need is below.\n",
    );
    p.push_str(&format!(
        "File: {file} (format: {}, mode: {})\n",
        kind_label(job.spec.kind),
        if mode == WorkMode::Background {
            "background"
        } else {
            "foreground"
        }
    ));
    p.push_str("Requirements for this file:\n");
    p.push_str(&job.spec.instruction);
    p.push('\n');
    if job.spec.kind.is_office() {
        let kind = serde_json::to_string(&job.spec.kind.doc_kind().unwrap_or(DocKind::Word))
            .unwrap_or_else(|_| "\"word\"".to_string())
            .trim_matches('"')
            .to_string();
        p.push_str(&format!(
            "How to work: first call document.create with kind \"{kind}\" and title \
\"{title}\" so the document is named exactly like the file; then fill it with document.edit; \
then call document.save so the file is written to disk.\n",
            kind = kind,
            title = safe_stem(&job.spec.title)
        ));
    } else {
        p.push_str(&format!(
            "How to work: call file.write once with name \"{file}\" and the complete content.\n"
        ));
    }
    p.push_str("Finish with one short sentence saying what you wrote.");
    p
}
