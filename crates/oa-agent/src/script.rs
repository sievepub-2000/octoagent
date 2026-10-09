//! `script.run`: code as action, without Python (engine decision 2026-10-01, P2).
//!
//! The model writes a short JavaScript program that calls OctoAgent's own tools through
//! `oa.call(name, args)`. Intermediate results (a whole chapter, a table of 500 rows) stay in
//! script variables; only what the script prints goes back to the model, which keeps long tasks in
//! a small context — the idea of prime-agent's recursive language model, without letting a model
//! run arbitrary code on an office computer.
//!
//! * The interpreter is QuickJS (`rquickjs`) with no standard library: no files, no network, no
//!   processes. A script can only compute and call tools.
//! * Every `oa.call` passes the same [`Gate`] as a call the model makes itself: guards, the step
//!   limit, argument checks and the approval card; it gets its own step card and undo entry.
//! * Variables persist across `script.run` calls of one task (one interpreter per task, on its own
//!   thread, gone when the task ends). Memory is capped and a script that computes for too long
//!   is interrupted; time spent inside tool calls does not count.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use pa_agent::abort::AbortSignal;
use pa_agent::types::{AgentTool, AgentToolResult, AgentToolUpdateCallback, ToolExecutionMode};

use crate::context::{UNTRUSTED_HEADROOM, clamp_output, wrap_untrusted};
use crate::engine::Gate;
use crate::pa_bridge::{Delivery, Failure, ToolRun, run_planned};

/// The tool's name.
pub const SCRIPT_TOOL: &str = "script.run";

/// JavaScript computing time allowed per `script.run` (tool calls excluded).
const COMPUTE_LIMIT: Duration = Duration::from_secs(30);
/// Interpreter memory.
const MEMORY_LIMIT: usize = 128 * 1024 * 1024;
/// Printed output kept for the model.
const OUTPUT_LIMIT: usize = 24 * 1024;

const DESCRIPTION: &str = "Run a short JavaScript program (QuickJS: computation only, no files, network or \
processes) that calls the other tools with oa.call(name, args) - for multi-step work where the intermediate \
data is large: read a document, loop over its paragraphs or rows, call document.edit for each match. \
oa.call returns the tool's result (parsed JSON when it is JSON) and throws on an error; oa.tools() lists the \
tool names. Every call is approved and recorded like a direct one. Variables persist across script.run \
calls in this task. Only what you print(...) (or the value of the last expression) comes back, so print a \
short summary, not the data. Example: {\"code\":\"const r = oa.call('document.read', {query: {query: \
'paragraphs', from: 1, to: 300, max_chars: 30000}}); let n = 0; for (const p of r.data.paragraphs) if \
(p.text.includes('今年')) n++; print(n);\"}";

/// Clock that counts only the script's own computing time.
#[derive(Default)]
struct Clock {
    started: Option<Instant>,
    /// Time spent in tool calls (excluded).
    paused: Duration,
    pause_since: Option<Instant>,
    /// The task's stop button.
    control: Option<oa_office::RunControl>,
}

impl Clock {
    /// The stop button was pressed while the script runs.
    fn stopped(&self) -> bool {
        self.started.is_some()
            && self
                .control
                .as_ref()
                .is_some_and(oa_office::RunControl::is_cancelled)
    }

    fn over(&self) -> bool {
        let Some(started) = self.started else { return false };
        if self.pause_since.is_some() {
            return false;
        }
        started.elapsed().saturating_sub(self.paused) > COMPUTE_LIMIT
    }
}

/// A tool call a script makes, handed from the interpreter thread to the task.
struct NestedCall {
    name: String,
    args: serde_json::Value,
    reply: mpsc::Sender<Result<String, String>>,
}

/// One script to run.
struct Job {
    code: String,
    calls: tokio::sync::mpsc::UnboundedSender<NestedCall>,
    tools: Vec<String>,
    control: oa_office::RunControl,
    done: tokio::sync::oneshot::Sender<Result<String, String>>,
}

const PRELUDE: &str = r#"
globalThis.oa = {
  call(name, args) {
    const r = JSON.parse(__oa_call(String(name), JSON.stringify(args === undefined ? {} : args)));
    if (!r.ok) throw new Error(r.error);
    return r.value;
  },
  tools() { return JSON.parse(__oa_tools()); },
};
globalThis.print = (...a) => __oa_print(a.map(x => typeof x === 'string' ? x : JSON.stringify(x)).join(' '));
globalThis.console = { log: print, info: print, warn: print, error: print };
"#;

/// The interpreter of one task, on its own thread.
struct Session {
    jobs: mpsc::Sender<Job>,
}

impl Session {
    fn start() -> Option<Session> {
        let (jobs, rx) = mpsc::channel::<Job>();
        let spawned = std::thread::Builder::new()
            .name("oa-script".into())
            .spawn(move || interpreter(&rx));
        match spawned {
            Ok(_) => Some(Session { jobs }),
            Err(e) => {
                tracing::warn!(error = %e, "the script interpreter could not start");
                None
            }
        }
    }
}

/// Text of a JS value for the model.
fn shown<'js>(v: &rquickjs::Value<'js>, ctx: &rquickjs::Ctx<'js>) -> Option<String> {
    if v.is_undefined() || v.is_null() {
        return None;
    }
    if let Some(s) = v.as_string() {
        return s.to_string().ok();
    }
    ctx.json_stringify(v.clone())
        .ok()
        .flatten()
        .and_then(|s| s.to_string().ok())
}

/// The interpreter thread: one runtime and one context for the whole task, so variables persist.
#[allow(clippy::needless_pass_by_value)] // the receiver lives as long as the thread
fn interpreter(jobs: &mpsc::Receiver<Job>) {
    let Ok(rt) = rquickjs::Runtime::new() else {
        tracing::warn!("QuickJS runtime could not be created");
        return;
    };
    rt.set_memory_limit(MEMORY_LIMIT);
    rt.set_max_stack_size(1024 * 1024);
    let clock = Arc::new(Mutex::new(Clock::default()));
    {
        let clock = Arc::clone(&clock);
        rt.set_interrupt_handler(Some(Box::new(move || {
            let c = clock.lock().unwrap_or_else(PoisonError::into_inner);
            c.stopped() || c.over()
        })));
    }
    let Ok(context) = rquickjs::Context::full(&rt) else {
        tracing::warn!("QuickJS context could not be created");
        return;
    };
    if context.with(|ctx| ctx.eval::<(), _>(PRELUDE)).is_err() {
        tracing::warn!("QuickJS prelude failed");
        return;
    }
    while let Ok(job) = jobs.recv() {
        let output = Arc::new(Mutex::new(String::new()));
        {
            let mut c = clock.lock().unwrap_or_else(PoisonError::into_inner);
            *c = Clock {
                started: Some(Instant::now()),
                control: Some(job.control.clone()),
                ..Clock::default()
            };
        }
        let result = context.with(|ctx| -> Result<String, String> {
            let globals = ctx.globals();
            let (calls, clock_for_calls) = (job.calls.clone(), Arc::clone(&clock));
            let call = rquickjs::Function::new(ctx.clone(), move |name: String, args: String| -> String {
                let args = serde_json::from_str(&args).unwrap_or(serde_json::Value::Null);
                let (reply, answer) = mpsc::channel();
                clock_for_calls
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .pause_since = Some(Instant::now());
                let sent = calls.send(NestedCall { name, args, reply }).is_ok();
                let outcome = if sent {
                    answer.recv().unwrap_or_else(|_| Err("the task stopped".into()))
                } else {
                    Err("the task stopped".into())
                };
                {
                    let mut c = clock_for_calls.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Some(since) = c.pause_since.take() {
                        c.paused += since.elapsed();
                    }
                }
                match outcome {
                    Ok(text) => {
                        let value = serde_json::from_str::<serde_json::Value>(&text)
                            .unwrap_or(serde_json::Value::String(text));
                        serde_json::json!({"ok": true, "value": value}).to_string()
                    }
                    Err(why) => serde_json::json!({"ok": false, "error": why}).to_string(),
                }
            })
            .map_err(|e| e.to_string())?;
            globals.set("__oa_call", call).map_err(|e| e.to_string())?;
            let tools = serde_json::to_string(&job.tools).unwrap_or_else(|_| "[]".into());
            let list = rquickjs::Function::new(ctx.clone(), move || -> String { tools.clone() })
                .map_err(|e| e.to_string())?;
            globals.set("__oa_tools", list).map_err(|e| e.to_string())?;
            let out = Arc::clone(&output);
            let print = rquickjs::Function::new(ctx.clone(), move |line: String| {
                let mut o = out.lock().unwrap_or_else(PoisonError::into_inner);
                if o.len() < OUTPUT_LIMIT {
                    o.push_str(&line);
                    o.push('\n');
                }
            })
            .map_err(|e| e.to_string())?;
            globals.set("__oa_print", print).map_err(|e| e.to_string())?;
            match ctx.eval::<rquickjs::Value<'_>, _>(job.code.as_str()) {
                Ok(v) => Ok(shown(&v, &ctx).unwrap_or_default()),
                Err(rquickjs::Error::Exception) => {
                    let ex = ctx.catch();
                    let msg = ex
                        .as_exception()
                        .map(|e| {
                            let m = e.message().unwrap_or_default();
                            match e.stack() {
                                Some(stack) if !stack.is_empty() => format!("{m}\n{stack}"),
                                _ => m,
                            }
                        })
                        .or_else(|| shown(&ex, &ctx))
                        .unwrap_or_else(|| "exception".into());
                    let c = clock.lock().unwrap_or_else(PoisonError::into_inner);
                    let msg = if c.stopped() {
                        "the user stopped the task".to_owned()
                    } else if c.over() {
                        format!(
                            "the script computed for more than {} s and was stopped",
                            COMPUTE_LIMIT.as_secs()
                        )
                    } else {
                        msg
                    };
                    Err(msg)
                }
                Err(e) => Err(e.to_string()),
            }
        });
        *clock.lock().unwrap_or_else(PoisonError::into_inner) = Clock::default();
        let printed = std::mem::take(&mut *output.lock().unwrap_or_else(PoisonError::into_inner));
        let combined = result.map(|last| match (printed.trim().is_empty(), last.is_empty()) {
            (true, true) => "(the script printed nothing)".to_owned(),
            (true, false) => last,
            (false, true) => printed,
            (false, false) => format!("{printed}→ {last}"),
        });
        let _ = job.done.send(combined);
    }
}

/// `script.run` for one task.
pub(crate) struct ScriptTool {
    gate: Arc<Gate>,
    run: Arc<ToolRun>,
    session: Mutex<Option<Session>>,
    schema: serde_json::Value,
    /// A call of this task's scripts read untrusted content (a document, a web page): it may sit
    /// in a variable and be printed by any later script, so from then on every output of
    /// `script.run` goes to the model inside the untrusted envelope.
    tainted: AtomicBool,
}

impl ScriptTool {
    pub(crate) fn new(gate: Arc<Gate>, run: Arc<ToolRun>) -> Self {
        Self {
            gate,
            run,
            session: Mutex::new(None),
            tainted: AtomicBool::new(false),
            schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "code": {"type": "string", "description": "JavaScript to run; print(...) what the model should see."}
                },
                "required": ["code"]
            }),
        }
    }

    /// What the model gets of a script's output or error: capped, and enveloped once tainted.
    fn deliver(&self, text: &str) -> String {
        if self.tainted.load(Ordering::SeqCst) {
            let room = self.run.output_max.saturating_sub(UNTRUSTED_HEADROOM).max(1024);
            wrap_untrusted(SCRIPT_TOOL, &clamp_output(text, room))
        } else {
            clamp_output(text, self.run.output_max)
        }
    }

    fn submit(&self, job: Job) -> Result<(), String> {
        let mut slot = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            *slot = Session::start();
        }
        let session = slot.as_ref().ok_or("the script interpreter is not available")?;
        if session.jobs.send(job).is_err() {
            *slot = None;
            return Err("the script interpreter stopped; run the script again".into());
        }
        Ok(())
    }
}

impl AgentTool for ScriptTool {
    fn name(&self) -> &str {
        SCRIPT_TOOL
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters(&self) -> &serde_json::Value {
        &self.schema
    }

    // A script may edit documents through its calls: one at a time, like any edit.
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
            let Some(code) = params.get("code").and_then(|c| c.as_str()).map(str::to_owned) else {
                return Err(anyhow::Error::msg("ERROR: `code` is missing"));
            };
            let (calls_tx, mut calls) = tokio::sync::mpsc::unbounded_channel::<NestedCall>();
            let (done_tx, mut done) = tokio::sync::oneshot::channel();
            let tools: Vec<String> = self.gate.tool_names();
            self.submit(Job {
                code,
                calls: calls_tx,
                tools,
                control: self.run.ctx.control.clone(),
                done: done_tx,
            })
            .map_err(|e| anyhow::Error::msg(format!("ERROR: {e}")))?;
            loop {
                tokio::select! {
                    Some(call) = calls.recv() => {
                        let outcome = match self.gate.admit(&call.name, &call.args).await {
                            Ok((tool, plan)) => {
                                // `carries_untrusted`, not `untrusted`: a wrapper that envelopes
                                // the output itself reports itself trusted (TC-12).
                                if tool.carries_untrusted() {
                                    self.tainted.store(true, Ordering::SeqCst);
                                }
                                match run_planned(&self.run, &tool, plan, call.args, Delivery::Script).await {
                                Ok(content) => Ok(content),
                                Err(Failure::Cancelled) => {
                                    let _ = call.reply.send(Err("the user stopped the task".into()));
                                    return Err(pa_agent::abort::aborted_error());
                                }
                                Err(Failure::Failed(content)) => Err(content),
                                }
                            }
                            Err(why) => Err(why),
                        };
                        let _ = call.reply.send(outcome);
                    }
                    result = &mut done => {
                        if self.run.ctx.control.is_cancelled() {
                            return Err(pa_agent::abort::aborted_error());
                        }
                        return match result {
                            Ok(Ok(text)) => Ok(AgentToolResult::text(self.deliver(&text))),
                            // An error message can carry document text too (`throw new Error(p.text)`).
                            Ok(Err(why)) => Err(anyhow::Error::msg(format!("ERROR: the script failed: {}", self.deliver(&why)))),
                            Err(_) => Err(anyhow::Error::msg("ERROR: the script interpreter stopped")),
                        };
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::DESCRIPTION;

    /// A JavaScript object literal of the simple kind the example uses (bare keys, single-quoted
    /// strings) as JSON.
    fn js_object_to_json(js: &str) -> String {
        let mut out = String::new();
        let mut chars = js.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\'' => {
                    out.push('"');
                    for c in chars.by_ref() {
                        if c == '\'' {
                            break;
                        }
                        out.push(c);
                    }
                    out.push('"');
                }
                c if c.is_ascii_alphabetic() || c == '_' => {
                    let mut word = String::from(c);
                    while let Some(n) = chars
                        .peek()
                        .copied()
                        .filter(|n| n.is_ascii_alphanumeric() || *n == '_')
                    {
                        word.push(n);
                        chars.next();
                    }
                    let is_key = chars.clone().find(|n| !n.is_whitespace()) == Some(':');
                    if is_key {
                        out.push_str(&format!("\"{word}\""));
                    } else {
                        out.push_str(&word);
                    }
                }
                other => out.push(other),
            }
        }
        out
    }

    #[test]
    fn the_description_example_calls_document_read_with_valid_arguments() {
        let example = DESCRIPTION.split("Example: ").nth(1).expect("an example");
        let args: serde_json::Value = serde_json::from_str(example).expect("the example is JSON");
        let code = args["code"].as_str().expect("code");
        let start = code
            .find("oa.call('document.read', ")
            .expect("a document.read call")
            + "oa.call('document.read', ".len();
        let end = code[start..].find("});").expect("the call ends") + start + 1;
        let json = js_object_to_json(&code[start..end]);
        let call: serde_json::Value = serde_json::from_str(&json).unwrap_or_else(|e| panic!("{json}: {e}"));
        assert_eq!(call.as_object().map(|o| o.len()), Some(1), "only `query`: {call}");
        let query: oa_office::ReadQuery =
            serde_json::from_value(call["query"].clone()).unwrap_or_else(|e| panic!("{call}: {e}"));
        assert!(
            matches!(query, oa_office::ReadQuery::Paragraphs { .. }),
            "{query:?}"
        );
        assert!(
            code.contains("r.data.paragraphs"),
            "document.read answers {{truncated, data}}: {code}"
        );
    }
}
