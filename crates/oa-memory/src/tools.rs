//! `memory.search`, `memory.remember` and `memory.forget` as agent tools.

use std::{future::Future, pin::Pin, sync::Arc};

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use serde::Deserialize;

use crate::{
    Memory, MemoryError,
    model::{MemoryDraft, MemoryItem, MemoryKind},
};

type ToolFuture<'a> = Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>>;

fn schema<T: schemars::JsonSchema>() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or_default()
}

fn parse<T: serde::de::DeserializeOwned>(args: serde_json::Value) -> Result<T, ToolError> {
    serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs(e.to_string()))
}

fn arg<'a>(args: &'a serde_json::Value, key: &str) -> &'a str {
    args.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

fn clip(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn tool_error(e: MemoryError) -> ToolError {
    match e {
        MemoryError::Disabled => {
            ToolError::Fatal("memory is turned off; tell the user it can be enabled in Settings".into())
        }
        MemoryError::NotFound => {
            ToolError::InvalidArgs("no memory with that id; use memory.search to find it".into())
        }
        MemoryError::Store(e) => ToolError::Retryable(e.to_string()),
        other => ToolError::InvalidArgs(other.to_string()),
    }
}

fn view(item: &MemoryItem) -> serde_json::Value {
    serde_json::json!({ "id": item.id, "kind": item.kind, "topic": item.topic, "content": item.content })
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    /// What to look for; any wording.
    query: String,
    /// How many memories (default 10, at most 20).
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RememberArgs {
    /// One short sentence in the user's language, e.g. "周报每周五下午交".
    content: String,
    /// profile (who they are), preference (how they like things), fact (their projects),
    /// task (what they are doing now). Inferred from the wording when left out.
    #[serde(default)]
    kind: Option<MemoryKind>,
    /// Short subject, e.g. "称呼", "字体", "周报". A later note with the same topic replaces
    /// this one, so use it for things that change (a preference, a deadline), not for a list.
    /// Inferred for a few well-known subjects when left out.
    #[serde(default)]
    topic: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ForgetArgs {
    /// Id from memory.search.
    id: String,
}

/// `memory.search`
pub struct MemorySearch(pub Arc<Memory>);
/// `memory.remember`
pub struct MemoryRemember(pub Arc<Memory>);
/// `memory.forget`
pub struct MemoryForget(pub Arc<Memory>);

impl Tool for MemorySearch {
    fn name(&self) -> &'static str {
        "memory.search"
    }
    fn description(&self) -> &'static str {
        "Search what you remember about the user from earlier conversations (who they are, their \
         preferences, facts about their work, ongoing tasks, long-term interests). The most relevant \
         notes are already in your system prompt; use this when the task needs more. \
         Example: {\"query\":\"周报格式要求\"}"
    }
    fn schema(&self) -> serde_json::Value {
        schema::<SearchArgs>()
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf("Looking up memories: {}", &[&clip(arg(args, "query"), 30)])
    }
    fn run<'a>(&'a self, _: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: SearchArgs = parse(args)?;
            if !self.0.enabled() {
                return Err(tool_error(MemoryError::Disabled));
            }
            let items = self.0.search(&args.query, args.limit.unwrap_or(0)).await;
            Ok(ToolOutput {
                content: serde_json::json!({ "memories": items.iter().map(view).collect::<Vec<_>>() })
                    .to_string(),
                summary: oa_i18n::tf("Found {} memories", &[&items.len().to_string()]),
                undo: None,
                snapshot: None,
            })
        })
    }
}

impl Tool for MemoryRemember {
    fn name(&self) -> &'static str {
        "memory.remember"
    }
    fn description(&self) -> &'static str {
        "Remember something about the user for future conversations. Use ONLY when the user explicitly \
         asks you to remember or note something (\"记住…\", \"以后都…\", \"remember that…\"); never on your \
         own initiative, and never for passwords, keys or ID numbers. \
         Example: {\"content\":\"周报每周五下午交，用公司模板\",\"kind\":\"preference\"}"
    }
    fn schema(&self) -> serde_json::Value {
        schema::<RememberArgs>()
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _: &serde_json::Value) -> Risk {
        Risk::EditDoc
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf("Remembering: {}", &[&clip(arg(args, "content"), 30)])
    }
    fn run<'a>(&'a self, ctx: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: RememberArgs = parse(args)?;
            let kind = args
                .kind
                .unwrap_or_else(|| crate::text::infer_kind(&args.content));
            let topic = args
                .topic
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| crate::text::infer_topic(&args.content));
            let mut draft = MemoryDraft::explicit(kind, args.content);
            draft.topic = topic;
            draft.source_session = ctx.session.to_string();
            // Notes of one task are compared with each other (see `Memory::write`).
            draft.source_message = format!("task:{}", ctx.task);
            let item = self.0.remember(draft).await.map_err(tool_error)?;
            Ok(ToolOutput {
                content: view(&item).to_string(),
                summary: oa_i18n::tf("Remembered: {}", &[&clip(&item.content, 40)]),
                undo: None,
                snapshot: None,
            })
        })
    }
}

impl Tool for MemoryForget {
    fn name(&self) -> &'static str {
        "memory.forget"
    }
    fn description(&self) -> &'static str {
        "Forget one remembered note when the user asks you to (find its id with memory.search first). \
         Example: {\"id\":\"5f0c…\"}"
    }
    fn schema(&self) -> serde_json::Value {
        schema::<ForgetArgs>()
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _: &serde_json::Value) -> Risk {
        // Deleting a memory cannot be undone, and the model should not do it on its own: the
        // user confirms every time (G2b).
        Risk::Destructive
    }
    fn title(&self, _: &serde_json::Value) -> String {
        oa_i18n::t("Forgetting a memory")
    }
    fn run<'a>(&'a self, _: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: ForgetArgs = parse(args)?;
            self.0.forget(&args.id).map_err(tool_error)?;
            Ok(ToolOutput {
                content: "forgotten".into(),
                summary: oa_i18n::t("Forgot a memory"),
                undo: None,
                snapshot: None,
            })
        })
    }
}

/// The three tools over one memory.
#[must_use]
pub fn memory_tools(memory: &Arc<Memory>) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(MemorySearch(memory.clone())),
        Arc::new(MemoryRemember(memory.clone())),
        Arc::new(MemoryForget(memory.clone())),
    ]
}
