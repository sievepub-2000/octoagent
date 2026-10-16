//! `task.set_goal` and `task.update_goal` (S6): the model keeps the conversation goal and the
//! list of abandoned approaches ([`crate::pinned`]) up to date. Like `script.run` they are not
//! registry tools: they change this conversation's state, not a document, so they take no step
//! card and no step of the limit, and scripts cannot reach them.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use pa_agent::abort::AbortSignal;
use pa_agent::types::{AgentTool, AgentToolResult, AgentToolUpdateCallback, ToolExecutionMode};
use serde_json::json;

use crate::pinned::{GoalStatus, Pinned};
use crate::{AgentEvent, Risk};

pub const SET_GOAL_TOOL: &str = "task.set_goal";
pub const UPDATE_GOAL_TOOL: &str = "task.update_goal";
/// Goal-tool calls one task may make.
const MAX_CALLS: u32 = 20;

const SET_DESCRIPTION: &str = "Set the conversation goal: the user's overall objective that stays in view for every later request, even after older messages are summarized away (shown above the chat). Call it when the user states a multi-part objective (a whole book or novel, a report with charts, a deck, a poster series) or changes one; not for a one-off small request. A goal the user set cannot be replaced: propose the change in your answer. Example: {\"objective\":\"写一部12章的科幻小说，含封面、目录和封底\",\"done_when\":[\"12 章，每章 ≥ 3000 字\",\"目录可更新\",\"封面与封底各一页\"]}";

const UPDATE_DESCRIPTION: &str = "Report progress on the conversation goal, mark it achieved (only after reading the document and checking every done_when item) or blocked (say in note what you need), and record approaches you gave up and why, so they are not tried again after the context is summarized. Example: {\"status\":\"working\",\"note\":\"第1-4章完成，正在写第5章\",\"abandoned\":[{\"approach\":\"document.edit 一次写入整章 8000 字\",\"reason\":\"超时；改为每节一次\"}]}";

/// What both goal tools share during one task.
pub(crate) struct GoalCtx {
    pub(crate) pinned: Pinned,
    pub(crate) generation: u64,
    pub(crate) task: u32,
    pub(crate) events: tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    pub(crate) broker: Arc<crate::policy::ApprovalBroker>,
    /// An untrusted tool ran in this task: a goal the model sets now may come from that text.
    pub(crate) tainted: Arc<AtomicBool>,
    pub(crate) calls: AtomicU32,
}

impl GoalCtx {
    fn count(&self) -> Result<(), String> {
        if self.calls.fetch_add(1, Ordering::SeqCst) >= MAX_CALLS {
            return Err("ERROR: the goal was updated too often in this task; continue the work".into());
        }
        Ok(())
    }

    fn changed(&self, state: crate::pinned::PinnedState) {
        let _ = self.events.send(AgentEvent::PinnedChanged(state));
    }
}

/// `task.set_goal`.
pub(crate) struct SetGoalTool {
    ctx: Arc<GoalCtx>,
    schema: serde_json::Value,
}

/// `task.update_goal`.
pub(crate) struct UpdateGoalTool {
    ctx: Arc<GoalCtx>,
    schema: serde_json::Value,
}

/// Both tools over one shared context.
pub(crate) fn tools(ctx: &Arc<GoalCtx>) -> Vec<Arc<dyn AgentTool>> {
    vec![
        Arc::new(SetGoalTool {
            ctx: Arc::clone(ctx),
            schema: json!({
                "type": "object",
                "properties": {
                    "objective": {"type": "string", "description": "the user's overall objective, in their words where possible (at most 1000 characters)"},
                    "done_when": {"type": "array", "items": {"type": "string"}, "maxItems": 8, "description": "checkable criteria"}
                },
                "required": ["objective"]
            }),
        }),
        Arc::new(UpdateGoalTool {
            ctx: Arc::clone(ctx),
            schema: json!({
                "type": "object",
                "properties": {
                    "status": {"type": "string", "enum": ["working", "achieved", "blocked"], "description": "where the goal stands"},
                    "note": {"type": "string", "description": "one line of progress, or what you need from the user (at most 300 characters)"},
                    "abandoned": {
                        "type": "array", "maxItems": 5, "description": "approaches given up in this step",
                        "items": {
                            "type": "object",
                            "properties": {
                                "approach": {"type": "string", "description": "what was tried"},
                                "reason": {"type": "string", "description": "why it was given up"}
                            },
                            "required": ["approach", "reason"]
                        }
                    }
                },
                "required": ["status", "note"]
            }),
        }),
    ]
}

fn text_list(v: Option<&serde_json::Value>) -> Vec<String> {
    v.and_then(serde_json::Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

impl AgentTool for SetGoalTool {
    fn name(&self) -> &str {
        SET_GOAL_TOOL
    }

    fn description(&self) -> &str {
        SET_DESCRIPTION
    }

    fn parameters(&self) -> &serde_json::Value {
        &self.schema
    }

    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(ToolExecutionMode::Sequential)
    }

    fn execute(
        self: Arc<Self>,
        _tool_call_id: String,
        params: serde_json::Value,
        _signal: AbortSignal,
        _on_update: AgentToolUpdateCallback,
    ) -> pa_agent::BoxFut<'static, anyhow::Result<AgentToolResult>> {
        Box::pin(async move {
            let ctx = &self.ctx;
            ctx.count().map_err(anyhow::Error::msg)?;
            let Some(objective) = params
                .get("objective")
                .and_then(|o| o.as_str())
                .map(str::to_owned)
            else {
                return Err(anyhow::Error::msg("ERROR: `objective` is missing"));
            };
            let done_when = text_list(params.get("done_when"));
            if ctx.tainted.load(Ordering::SeqCst) {
                // Text read from outside may have suggested this goal: the user confirms it.
                let (request_id, rx) = ctx.broker.request();
                let detail: String = objective.chars().take(400).collect();
                let _ = ctx.events.send(AgentEvent::ApprovalNeeded {
                    request_id,
                    step: oa_core::StepId::new(),
                    title: oa_i18n::t("Set the conversation goal"),
                    detail,
                    risk: Risk::External,
                });
                match rx.await {
                    Ok(
                        oa_core::bus::ApprovalDecision::AllowOnce
                        | oa_core::bus::ApprovalDecision::AllowForSession,
                    ) => {}
                    _ => {
                        return Err(anyhow::Error::msg(
                            "ERROR: the user did not accept this goal. Do not set it again; continue with the current request.",
                        ));
                    }
                }
            }
            let state = ctx
                .pinned
                .agent_set_goal(ctx.generation, &objective, done_when)
                .map_err(anyhow::Error::msg)?;
            ctx.changed(state);
            Ok(AgentToolResult::text(
                "Goal set. It is shown above the chat and stays in view for the rest of this conversation.",
            ))
        })
    }
}

impl AgentTool for UpdateGoalTool {
    fn name(&self) -> &str {
        UPDATE_GOAL_TOOL
    }

    fn description(&self) -> &str {
        UPDATE_DESCRIPTION
    }

    fn parameters(&self) -> &serde_json::Value {
        &self.schema
    }

    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(ToolExecutionMode::Sequential)
    }

    fn execute(
        self: Arc<Self>,
        _tool_call_id: String,
        params: serde_json::Value,
        _signal: AbortSignal,
        _on_update: AgentToolUpdateCallback,
    ) -> pa_agent::BoxFut<'static, anyhow::Result<AgentToolResult>> {
        Box::pin(async move {
            let ctx = &self.ctx;
            ctx.count().map_err(anyhow::Error::msg)?;
            let status = params
                .get("status")
                .and_then(|s| s.as_str())
                .and_then(GoalStatus::parse)
                .ok_or_else(|| anyhow::Error::msg("ERROR: `status` must be working, achieved or blocked"))?;
            let note = params.get("note").and_then(|n| n.as_str()).unwrap_or_default();
            let abandoned: Vec<(String, String)> = params
                .get("abandoned")
                .and_then(|a| a.as_array())
                .map(|a| {
                    a.iter()
                        .take(5)
                        .filter_map(|x| {
                            Some((
                                x.get("approach")?.as_str()?.to_owned(),
                                x.get("reason")?.as_str()?.to_owned(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let state = ctx
                .pinned
                .update_goal(ctx.generation, status, note, &abandoned, ctx.task)
                .map_err(anyhow::Error::msg)?;
            ctx.changed(state);
            Ok(AgentToolResult::text("Noted."))
        })
    }
}
