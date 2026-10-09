//! prime-agent as an optional sub-agent (engine decision 2026-10-01, P3).
//!
//! [prime-agent](https://github.com/PrimeIntellect-ai/prime-agent) (MIT) works by writing and
//! running code in its own Python runtime, which suits work like "tidy these 100 workbooks".
//! OctoAgent does not ship it: a user who wants it installs prime-agent, signs in or sets up its
//! model with prime-agent itself, and names the program in
//! `extensions\plugins\prime-agent\prime-agent.toml`. Then `prime.delegate` hands it one task
//! (`prime-agent -p <task> --no-session --cwd <folder>`) and returns its final answer.
//!
//! * Off while `command` is empty, and with the plugin switched off in Manage → Plugins.
//! * Every call asks the user ("allow for this conversation" never covers the next one), and the
//!   folder must be one the agent may use. No key or setting of OctoAgent is passed on.
//! * The answer is handed to the model as untrusted data.
//! * The run is stopped (with its child processes) by the stop button and after `timeout_min`.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use serde::Deserialize;

/// The settings file in the plugin folder.
pub const CONFIG_FILE: &str = "prime-agent.toml";
/// The plugin folder's name under `extensions\plugins`.
pub const FOLDER: &str = "prime-agent";
/// Largest answer kept.
const MAX_OUTPUT: usize = 64 * 1024;
const DEFAULT_TIMEOUT_MIN: u64 = 30;
const MAX_TIMEOUT_MIN: u64 = 24 * 60;

/// The files OctoAgent writes into `extensions\plugins` (edited ones are kept; see
/// `oa_core::defaults::sync`).
#[must_use]
pub fn template() -> Vec<(String, String)> {
    vec![
        (
            format!("{FOLDER}/plugin.json"),
            concat!(
                "{\n",
                "  \"name\": \"prime-agent\",\n",
                "  \"description\": \"prime-agent (PrimeIntellect-ai, MIT) as a sub-agent for tasks best done by writing code. Off until `command` is set in prime-agent.toml.\"\n",
                "}\n"
            )
            .to_owned(),
        ),
        (
            format!("{FOLDER}/{CONFIG_FILE}"),
            concat!(
                "# prime-agent as an optional sub-agent of OctoAgent (tool `prime.delegate`).\n",
                "#\n",
                "# prime-agent (https://github.com/PrimeIntellect-ai/prime-agent, MIT) does multi-step work by\n",
                "# writing and running code in its own Python runtime - for example tidying 100 workbooks.\n",
                "# OctoAgent does not ship it. To use it:\n",
                "#   1. install prime-agent and set up its model with prime-agent itself (OctoAgent passes on\n",
                "#      no key and no setting);\n",
                "#   2. set `command` below and restart OctoAgent (or switch the plugin off and on in\n",
                "#      Manage -> Plugins).\n",
                "# Every call asks for your approval, works only in folders the agent may use, and its answer\n",
                "# is treated as data. Switch it off in Manage -> Plugins, or leave `command` empty.\n",
                "\n",
                "# The program: \"prime-agent\" when it is on PATH, or its full path.\n",
                "command = \"\"\n",
                "# Optional --provider / --model for prime-agent (empty: prime-agent's own default).\n",
                "provider = \"\"\n",
                "model = \"\"\n",
                "# Longest run in minutes; the run is stopped after it.\n",
                "timeout_min = 30\n",
                "# More arguments, one per entry, for example [\"--thinking\", \"low\"].\n",
                "extra_args = []\n"
            )
            .to_owned(),
        ),
    ]
}

/// prime-agent as configured.
#[derive(Clone, Debug, PartialEq)]
pub struct PrimeSpec {
    pub program: PathBuf,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub timeout: Duration,
    pub extra_args: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    command: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    timeout_min: Option<u64>,
    #[serde(default)]
    extra_args: Vec<String>,
}

/// Read `dir\prime-agent.toml`. `Ok(None)` when prime-agent is not set up (no file, or `command`
/// empty); `Err` with the reason when the file cannot be used.
pub fn read(dir: &Path) -> Result<Option<PrimeSpec>, String> {
    let Ok(text) = std::fs::read_to_string(dir.join(CONFIG_FILE)) else {
        return Ok(None);
    };
    let c: Config =
        toml::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{CONFIG_FILE}: {e}"))?;
    let command = c.command.trim();
    if command.is_empty() {
        return Ok(None);
    }
    let command = PathBuf::from(command);
    let program = if command.is_relative() && dir.join(&command).is_file() {
        dir.join(&command)
    } else {
        command
    };
    let some = |s: String| Some(s.trim().to_owned()).filter(|s| !s.is_empty());
    Ok(Some(PrimeSpec {
        program,
        provider: some(c.provider),
        model: some(c.model),
        timeout: Duration::from_secs(
            60 * c
                .timeout_min
                .unwrap_or(DEFAULT_TIMEOUT_MIN)
                .clamp(1, MAX_TIMEOUT_MIN),
        ),
        extra_args: c.extra_args,
    }))
}

/// The argv of one run.
#[must_use]
pub fn argv(spec: &PrimeSpec, task: &str, folder: &Path) -> Vec<String> {
    // `-p` takes the next argument as the message unless it looks like an option or a file
    // reference (`@file`): such a task is passed with a plain prefix.
    let task = task.trim();
    let message = if task.starts_with('-') || task.starts_with('@') {
        format!("Task: {task}")
    } else {
        task.to_owned()
    };
    let mut out = vec![
        "-p".to_owned(),
        message,
        "--no-session".to_owned(),
        "--cwd".to_owned(),
        folder.display().to_string(),
    ];
    if let Some(p) = &spec.provider {
        out.extend(["--provider".to_owned(), p.clone()]);
    }
    if let Some(m) = &spec.model {
        out.extend(["--model".to_owned(), m.clone()]);
    }
    out.extend(spec.extra_args.iter().cloned());
    out
}

fn clip(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= MAX_OUTPUT {
        return text.into_owned();
    }
    // The end of the output holds the answer.
    let mut cut = text.len() - MAX_OUTPUT;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    format!("…(cut)\n{}", &text[cut..])
}

/// Stop the run and everything it started (prime-agent runs its Python runtime as a child).
fn kill_tree(pid: Option<u32>) {
    let Some(pid) = pid else { return };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .status();
    }
    #[cfg(not(windows))]
    let _ = pid;
}

/// How a run ended.
#[derive(Debug)]
pub enum Ended {
    Finished {
        code: i32,
        stdout: String,
        stderr: String,
    },
    TimedOut,
    Cancelled,
}

/// Run prime-agent on `task` in `folder`; `cancelled` is polled for the stop button.
pub async fn run(
    spec: &PrimeSpec,
    task: &str,
    folder: &Path,
    cancelled: impl Fn() -> bool,
) -> Result<Ended, String> {
    let mut cmd = tokio::process::Command::new(&spec.program);
    cmd.args(argv(spec, task, folder))
        .current_dir(folder)
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let child = cmd
        .spawn()
        .map_err(|e| format!("cannot start prime-agent ({}): {e}", spec.program.display()))?;
    let pid = child.id();
    let output = child.wait_with_output();
    tokio::pin!(output);
    let deadline = tokio::time::Instant::now() + spec.timeout;
    loop {
        tokio::select! {
            out = &mut output => {
                let out = out.map_err(|e| format!("prime-agent: {e}"))?;
                return Ok(Ended::Finished {
                    code: out.status.code().unwrap_or(-1),
                    stdout: clip(&out.stdout),
                    stderr: clip(&out.stderr),
                });
            }
            () = tokio::time::sleep(Duration::from_millis(250)) => {
                if cancelled() {
                    kill_tree(pid);
                    return Ok(Ended::Cancelled);
                }
                if tokio::time::Instant::now() >= deadline {
                    kill_tree(pid);
                    return Ok(Ended::TimedOut);
                }
            }
        }
    }
}

// ── the tool ───────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub struct DelegateArgs {
    /// The whole task for prime-agent, self-contained: what to do, with which files, and what
    /// result to report back. It does not see this conversation.
    pub task: String,
    /// Folder prime-agent works in (default: the Desktop in the foreground, the output folder in
    /// the background). Must be a folder the agent may use.
    #[serde(default)]
    pub folder: Option<String>,
}

/// `prime.delegate`
pub struct PrimeDelegate(pub PrimeSpec);

/// A scope no other call shares, so "allow for this conversation" never covers the next call.
fn one_call_scope() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("prime-call-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

type ToolFuture<'a> = Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>>;

impl Tool for PrimeDelegate {
    fn name(&self) -> &'static str {
        "prime.delegate"
    }
    fn description(&self) -> &'static str {
        "Hand one self-contained task to prime-agent, a separate coding agent the user installed, for \
         work best done by writing code over many files (batch-convert, clean up or merge many \
         workbooks or documents in a folder). It does not see this conversation or the open \
         document; describe the task, the files and the result you need. Slow (minutes); the user \
         approves each call. Example: {\"task\":\"In this folder, merge the Sheet1 tables of all \
         .xlsx files into merged.xlsx and report the row count\",\"folder\":\"%USERPROFILE%\\\\Desktop\\\\sales\"}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<DelegateArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<DelegateArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::External
    }
    fn title(&self, _args: &serde_json::Value) -> String {
        oa_i18n::t("Handing the task to prime-agent")
    }
    fn untrusted(&self) -> bool {
        true
    }
    fn approval_scope(&self, _args: &serde_json::Value) -> Option<String> {
        Some(one_call_scope())
    }
    fn run<'a>(&'a self, ctx: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = crate::document::parse_args::<DelegateArgs>(args)?;
            if args.task.trim().is_empty() {
                return Err(ToolError::InvalidArgs("`task` is empty".into()));
            }
            let folder = match args.folder.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
                Some(f) => crate::file_ops::resolve(ctx, f)?,
                None => crate::file_ops::default_dir(ctx),
            };
            if !folder.is_dir() {
                return Err(ToolError::InvalidArgs(format!(
                    "“{}” is not a folder",
                    folder.display()
                )));
            }
            let control = ctx.control.clone();
            let ended = run(&self.0, &args.task, &folder, || control.is_cancelled())
                .await
                .map_err(ToolError::Fatal)?;
            match ended {
                Ended::Cancelled => Err(ToolError::Cancelled),
                Ended::TimedOut => Err(ToolError::Fatal(format!(
                    "prime-agent did not finish within {} minutes and was stopped",
                    self.0.timeout.as_secs() / 60
                ))),
                Ended::Finished { code: 0, stdout, .. } => Ok(ToolOutput {
                    content: stdout,
                    summary: oa_i18n::t("prime-agent finished"),
                    undo: None,
                    snapshot: None,
                }),
                Ended::Finished { code, stdout, stderr } => Err(ToolError::Retryable(
                    serde_json::json!({"exit_code": code, "answer": stdout, "stderr": stderr}).to_string(),
                )),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oa-prime-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("dir");
        d
    }

    #[test]
    fn the_template_is_off_until_a_command_is_set() {
        let dir = tmp("template");
        for (rel, text) in template() {
            let p = dir.join(rel.trim_start_matches(&format!("{FOLDER}/")));
            std::fs::write(p, text).expect("write");
        }
        assert_eq!(read(&dir), Ok(None), "the shipped file leaves it off");
        assert!(
            crate::skills::read_plugin(&dir).is_some(),
            "listed in Manage → Plugins"
        );
        std::fs::write(
            dir.join(CONFIG_FILE),
            "command = \"prime-agent\"\nmodel = \"qwen\"\ntimeout_min = 0\nextra_args = [\"--thinking\", \"low\"]\n",
        )
        .expect("edit");
        let spec = read(&dir).expect("valid").expect("set up");
        assert_eq!(spec.program, PathBuf::from("prime-agent"));
        assert_eq!(spec.provider, None);
        assert_eq!(
            spec.timeout,
            Duration::from_secs(60),
            "clamped to at least a minute"
        );
        std::fs::write(dir.join(CONFIG_FILE), "command = \"x\"\nunknown = 1\n").expect("edit");
        assert!(read(&dir).is_err(), "typos are reported, not ignored");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_task_is_one_argument_and_never_an_option() {
        let spec = PrimeSpec {
            program: "prime-agent".into(),
            provider: Some("openai".into()),
            model: None,
            timeout: Duration::from_secs(60),
            extra_args: vec!["--thinking".into(), "low".into()],
        };
        let a = argv(&spec, "merge a.xlsx & del *", Path::new("C:\\work"));
        assert_eq!(
            a,
            [
                "-p",
                "merge a.xlsx & del *",
                "--no-session",
                "--cwd",
                "C:\\work",
                "--provider",
                "openai",
                "--thinking",
                "low"
            ]
        );
        assert_eq!(argv(&spec, "--help", Path::new("C:\\w"))[1], "Task: --help");
        assert_eq!(
            argv(&spec, "@secrets.txt", Path::new("C:\\w"))[1],
            "Task: @secrets.txt"
        );
    }

    #[test]
    fn each_call_needs_its_own_approval() {
        let t = PrimeDelegate(PrimeSpec {
            program: "x".into(),
            provider: None,
            model: None,
            timeout: Duration::from_secs(60),
            extra_args: Vec::new(),
        });
        let args = serde_json::json!({"task": "t"});
        assert_ne!(t.approval_scope(&args), t.approval_scope(&args));
        assert!(t.untrusted());
        assert_eq!(t.risk(&args), Risk::External);
    }

    #[cfg(windows)]
    #[test]
    fn a_run_returns_the_answer_and_the_stop_button_ends_it() {
        let dir = tmp("run");
        // A stand-in for prime-agent: prints its arguments.
        let fake = dir.join("fake-prime.cmd");
        std::fs::write(&fake, "@echo off\r\necho answer for %2\r\n").expect("fake");
        let spec = PrimeSpec {
            program: fake,
            provider: None,
            model: None,
            timeout: Duration::from_secs(30),
            extra_args: Vec::new(),
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        match rt.block_on(run(&spec, "count", &dir, || false)).expect("run") {
            Ended::Finished { code, stdout, .. } => {
                assert_eq!(code, 0);
                assert!(stdout.contains("answer for count"), "{stdout}");
            }
            other => panic!("{other:?}"),
        }
        // A run that would take a minute, stopped at once.
        let slow = dir.join("slow-prime.cmd");
        std::fs::write(&slow, "@echo off\r\nping -n 60 127.0.0.1 >nul\r\n").expect("slow");
        let spec = PrimeSpec {
            program: slow,
            ..spec
        };
        let started = std::time::Instant::now();
        let ended = rt.block_on(run(&spec, "wait", &dir, || true)).expect("run");
        assert!(matches!(ended, Ended::Cancelled), "{ended:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
