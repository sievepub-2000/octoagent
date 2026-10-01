//! Kernel plugin (roadmap K2): the workflow scheduler as an `oa-kernel` service.
//!
//! [`WorkflowPlugin`] requires a [`ModelProfile`] and a [`ToolHub`]. It builds a [`Scheduler`]
//! whose jobs get a fresh client from the profile and a snapshot of the hub's tools (taken before
//! `workflow.submit` is added, so sub-agents cannot start another batch), provides it, and
//! contributes `workflow.submit` to the hub. It reloads when the model changes, and also when
//! other plugins change the tool set, so the sub-agents' snapshot never goes stale.

use std::sync::Arc;

use oa_agent::{Tool, registry::ToolRegistry};
use oa_kernel::{Context, Deps, Plugin, PluginError};
use oa_llm::ModelProfile;
use oa_tools::plugin::{ToolHub, ToolsChanged, contribute};

use crate::{ModelFactory, Scheduler, SchedulerDeps, WorkMode, WorkflowSubmit, scheduler::JobModel};

/// Builds the app-specific part of [`SchedulerDeps`] (Office drivers, approvals, session…) around
/// the model factory and tool snapshot the plugin supplies.
pub type SchedulerDepsFactory = Arc<dyn Fn(ModelFactory, Arc<ToolRegistry>) -> SchedulerDeps + Send + Sync>;

/// Provides a [`Scheduler`] and contributes `workflow.submit`. Switching work mode is disposing
/// this plugin and loading one with the other [`WorkMode`].
pub struct WorkflowPlugin {
    name: String,
    mode: WorkMode,
    concurrency: usize,
    budget: crate::types::Budget,
    deps: SchedulerDepsFactory,
}

impl WorkflowPlugin {
    pub fn new(mode: WorkMode, concurrency: usize, deps: SchedulerDepsFactory) -> Self {
        Self {
            name: format!("workflow:{mode:?}").to_lowercase(),
            mode,
            concurrency,
            budget: crate::types::Budget::default(),
            deps,
        }
    }

    /// The limits every batch runs under (`agent.batch_max_*`).
    #[must_use]
    pub fn with_budget(mut self, budget: crate::types::Budget) -> Self {
        self.budget = budget;
        self
    }
}

impl Plugin for WorkflowPlugin {
    fn name(&self) -> &str {
        &self.name
    }

    fn deps(&self) -> Deps {
        Deps::new().require::<ModelProfile>().require::<ToolHub>()
    }

    fn apply(&self, ctx: &Context) -> Result<(), PluginError> {
        let profile = ctx.require::<ModelProfile>()?;
        let model: ModelFactory =
            Arc::new(move || profile.client().map(JobModel::Real).map_err(|e| e.to_string()));
        let tools = Arc::new(ctx.require::<ToolHub>()?.registry());

        let scheduler = Scheduler::new((self.deps)(model, tools));
        ctx.provide(scheduler.clone())?;
        let submit: Arc<dyn Tool> =
            Arc::new(WorkflowSubmit::new(scheduler, self.mode, self.concurrency).with_budget(self.budget));
        contribute(ctx, [submit])?;

        // Registered last: rolled back first on reload, so our own withdrawal does not re-trigger it.
        let me = ctx.handle();
        ctx.on::<ToolsChanged>(move |_| me.reload())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use oa_agent::{
        HostServices,
        engine::AgentConfig,
        policy::{ApprovalBroker, SessionGrants},
    };
    use oa_core::SessionId;
    use oa_kernel::{FnPlugin, Kernel, PluginState};
    use oa_llm::{LlmPlugin, ModelConfig, Provider};
    use oa_tools::plugin::{DocumentToolsPlugin, ToolHubPlugin};

    use super::*;

    struct NoopHost;

    impl HostServices for NoopHost {
        fn ocr_png(&self, _: &[u8]) -> Result<String, String> {
            Err("no ocr".into())
        }
        fn clipboard_text(&self) -> Option<String> {
            None
        }
        fn ask_user(&self, _: oa_core::TaskId, _: &str, _: &[String]) -> Result<String, String> {
            Err("no ui".into())
        }
        fn dock_to(&self, _: &oa_core::WindowRef) -> Result<(), String> {
            Err("no ui".into())
        }
    }

    fn model(name: &str) -> ModelConfig {
        ModelConfig {
            provider: Provider::OpenAiCompatible,
            base_url: "http://127.0.0.1:8080/v1".into(),
            model: name.into(),
            api_key: None,
            context_tokens: 32_000,
            max_output_tokens: 512,
            temperature: 0.5,
            timeout: std::time::Duration::from_secs(60),
            retries: 1,
            proxy: None,
            compat: oa_llm::Compat::default(),
            thinking: oa_llm::ThinkingLevel::Default,
        }
    }

    /// Records, per scheduler built, the model its factory produces and the tools it was given.
    type Builds = Arc<Mutex<Vec<(String, Vec<&'static str>)>>>;

    fn plugin(builds: &Builds) -> WorkflowPlugin {
        let builds = builds.clone();
        WorkflowPlugin::new(
            WorkMode::Background,
            2,
            Arc::new(move |model, registry| {
                let job_model = model().map(|m| oa_llm::ChatModel::config(&m).model.clone());
                builds
                    .lock()
                    .unwrap()
                    .push((job_model.unwrap(), registry.names(None)));
                SchedulerDeps {
                    model,
                    registry,
                    foreground_office: None,
                    background_office: None,
                    services: Arc::new(NoopHost),
                    grants: Arc::new(SessionGrants::new()),
                    broker: Arc::new(ApprovalBroker::new()),
                    agent_config: AgentConfig::default(),
                    session: SessionId::new(),
                    today: "2026-09-27".into(),
                    year: 2026,
                }
            }),
        )
    }

    fn hub_tools(ctx: &Context) -> Vec<&'static str> {
        ctx.get::<ToolHub>()
            .map(|h| h.registry().names(None))
            .unwrap_or_default()
    }

    #[test]
    fn waits_for_model_and_tools_then_offers_submit() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let builds = Builds::default();
        let workflow = ctx.plugin(plugin(&builds)).unwrap();
        assert_eq!(workflow.name(), "workflow:background");
        ctx.plugin(ToolHubPlugin).unwrap();
        assert_eq!(workflow.state(), PluginState::Pending);
        ctx.plugin(LlmPlugin::new(model("qwen"))).unwrap();
        assert_eq!(workflow.state(), PluginState::Active);
        assert!(ctx.get::<Scheduler>().is_some());
        assert!(hub_tools(&ctx).contains(&"workflow.submit"));
        let (job_model, sub_agent_tools) = builds.lock().unwrap().last().cloned().unwrap();
        assert_eq!(job_model, "qwen");
        assert!(!sub_agent_tools.contains(&"workflow.submit"));
    }

    #[test]
    fn switching_model_rebuilds_the_scheduler() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let builds = Builds::default();
        ctx.plugin(ToolHubPlugin).unwrap();
        let qwen = ctx.plugin(LlmPlugin::new(model("qwen"))).unwrap();
        ctx.plugin(plugin(&builds)).unwrap();
        qwen.dispose();
        ctx.plugin(LlmPlugin::new(model("claude"))).unwrap();
        let models: Vec<String> = builds.lock().unwrap().iter().map(|(m, _)| m.clone()).collect();
        assert_eq!(models, ["qwen", "claude"]);
    }

    #[test]
    fn sub_agents_see_tools_added_later_without_reload_loops() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let builds = Builds::default();
        ctx.plugin(ToolHubPlugin).unwrap();
        ctx.plugin(LlmPlugin::new(model("qwen"))).unwrap();
        ctx.plugin(plugin(&builds)).unwrap();
        let docs = ctx.plugin(DocumentToolsPlugin).unwrap();
        assert!(
            builds
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .1
                .contains(&"document.read")
        );
        docs.dispose();
        assert!(
            !builds
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .1
                .contains(&"document.read")
        );
        assert_eq!(builds.lock().unwrap().len(), 3);
        assert_eq!(hub_tools(&ctx), ["workflow.submit"]);
    }

    #[test]
    fn unloading_withdraws_scheduler_and_submit() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        ctx.plugin(ToolHubPlugin).unwrap();
        ctx.plugin(LlmPlugin::new(model("qwen"))).unwrap();
        let workflow = ctx.plugin(plugin(&Builds::default())).unwrap();
        let unrelated = ctx.plugin(FnPlugin::new("other", |_| Ok(()))).unwrap();
        workflow.dispose();
        assert!(ctx.get::<Scheduler>().is_none());
        assert!(hub_tools(&ctx).is_empty());
        assert_eq!(unrelated.state(), PluginState::Active);
    }
}
