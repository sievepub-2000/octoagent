//! Command-line tools installed by the user (`extensions\tools\<name>\tool.json`, layout decision
//! 2026-10-01): `cli.list` shows them, `cli.run` runs one.
//!
//! ```json
//! {
//!   "name": "pdftotext",
//!   "description": "Extract the text of a PDF into a .txt file",
//!   "command": "bin/pdftotext.exe",
//!   "args": ["-layout", "{input}", "{output}"],
//!   "parameters": {"type": "object",
//!                  "properties": {"input": {"type": "string"}, "output": {"type": "string"}},
//!                  "required": ["input", "output"]},
//!   "timeout_s": 60
//! }
//! ```
//!
//! The program is started directly, never through a shell, and every argument is passed as one
//! argv entry, so a value cannot inject commands. `{key}` in an argument is the value of that
//! parameter; an argument that is exactly `{key}` is left out when the parameter is not given,
//! and becomes one argument per element when the value is a list. A relative `command` is looked
//! up in the tool's folder first. Running a tool is `Risk::External` (the user approves each run,
//! as with MCP servers), and its output is handed to the model as untrusted data.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use serde::Deserialize;

/// Largest output kept from one run (stdout and stderr each).
const MAX_OUTPUT: usize = 64 * 1024;
/// Default and largest run time.
const DEFAULT_TIMEOUT_S: u64 = 60;
const MAX_TIMEOUT_S: u64 = 3600;

/// One installed tool.
#[derive(Clone, Debug, PartialEq)]
pub struct CliSpec {
    pub name: String,
    pub description: String,
    /// The tool's folder.
    pub dir: PathBuf,
    pub program: PathBuf,
    /// Argument templates.
    pub args: Vec<String>,
    /// JSON Schema of the parameters.
    pub parameters: serde_json::Value,
    pub timeout: Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    parameters: Option<serde_json::Value>,
    #[serde(default)]
    timeout_s: Option<u64>,
}

/// Every tool under `root` (one folder each), sorted by name, plus the folders that could not be
/// read and why. `disabled` lists folder names that are switched off.
pub fn tools_in(root: &Path, disabled: &[String]) -> (Vec<CliSpec>, Vec<String>) {
    let mut tools = Vec::new();
    let mut problems = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else {
        return (tools, problems);
    };
    for entry in rd.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let folder = entry.file_name().to_string_lossy().into_owned();
        if disabled.iter().any(|d| d.eq_ignore_ascii_case(&folder)) {
            continue;
        }
        match read_tool(&dir, &folder) {
            Ok(spec) => tools.push(spec),
            Err(e) => problems.push(format!("{}: {e}", dir.display())),
        }
    }
    tools.sort_by_key(|t| t.name.to_lowercase());
    (tools, problems)
}

fn read_tool(dir: &Path, folder: &str) -> Result<CliSpec, String> {
    let text = std::fs::read_to_string(dir.join("tool.json")).map_err(|e| format!("tool.json: {e}"))?;
    let m: Manifest =
        serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("tool.json: {e}"))?;
    if m.command.trim().is_empty() {
        return Err("tool.json: `command` is empty".into());
    }
    let name = m
        .name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| folder.to_owned());
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!(
            "tool.json: name {name:?} may only hold letters, digits, - _ ."
        ));
    }
    let command = PathBuf::from(m.command.trim());
    let program = if command.is_relative() && dir.join(&command).is_file() {
        dir.join(&command)
    } else {
        command
    };
    let parameters = m
        .parameters
        .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}}));
    if !parameters.is_object() {
        return Err("tool.json: `parameters` must be a JSON Schema object".into());
    }
    Ok(CliSpec {
        name,
        description: m.description,
        dir: dir.to_path_buf(),
        program,
        args: m.args,
        parameters,
        timeout: Duration::from_secs(m.timeout_s.unwrap_or(DEFAULT_TIMEOUT_S).clamp(1, MAX_TIMEOUT_S)),
    })
}

/// A parameter value as argument text; lists and objects are refused here (lists are only
/// allowed as a whole argument, see [`expand_args`]).
fn scalar(key: &str, v: &serde_json::Value) -> Result<String, String> {
    match v {
        serde_json::Value::String(s) => Ok(s.clone()),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        serde_json::Value::Bool(b) => Ok(b.to_string()),
        serde_json::Value::Null => Ok(String::new()),
        _ => Err(format!(
            "parameter {key} must be text, a number or true/false here"
        )),
    }
}

/// The argv of one run: the templates with the parameter values filled in.
pub fn expand_args(templates: &[String], values: &serde_json::Value) -> Result<Vec<String>, String> {
    let empty = serde_json::Map::new();
    let values = match values {
        serde_json::Value::Object(map) => map,
        serde_json::Value::Null => &empty,
        _ => return Err("arguments must be an object".into()),
    };
    let mut out = Vec::new();
    for template in templates {
        // `{key}` alone: the whole argument is the value (left out when absent, one argument per
        // element for a list).
        if let Some(key) = template
            .strip_prefix('{')
            .and_then(|t| t.strip_suffix('}'))
            .filter(|k| !k.contains(['{', '}']))
        {
            match values.get(key) {
                None | Some(serde_json::Value::Null) => {}
                Some(serde_json::Value::Array(items)) => {
                    for item in items {
                        out.push(scalar(key, item)?);
                    }
                }
                Some(v) => out.push(scalar(key, v)?),
            }
            continue;
        }
        // `--out={output}`: placeholders inside a longer argument.
        let mut arg = String::new();
        let mut rest = template.as_str();
        while let Some(open) = rest.find('{') {
            let Some(close) = rest[open..].find('}') else {
                break;
            };
            let key = &rest[open + 1..open + close];
            arg.push_str(&rest[..open]);
            match values.get(key) {
                Some(v) => arg.push_str(&scalar(key, v)?),
                None => return Err(format!("parameter {key} is needed for the argument {template:?}")),
            }
            rest = &rest[open + close + 1..];
        }
        arg.push_str(rest);
        out.push(arg);
    }
    Ok(out)
}

fn clip(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= MAX_OUTPUT {
        return text.into_owned();
    }
    let mut cut = MAX_OUTPUT;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n…(truncated)", &text[..cut])
}

/// Run `spec` with `arguments`.
pub async fn run(spec: &CliSpec, arguments: &serde_json::Value) -> Result<(i32, String, String), String> {
    let argv = expand_args(&spec.args, arguments)?;
    let mut cmd = tokio::process::Command::new(&spec.program);
    cmd.args(&argv)
        .current_dir(&spec.dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let child = cmd
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", spec.program.display()))?;
    // Ends with this call, whatever the tool started (a timeout drops it).
    let _tree = child.id().and_then(crate::ProcessTree::of);
    let output = tokio::time::timeout(spec.timeout, child.wait_with_output())
        .await
        .map_err(|_| {
            format!(
                "{} did not finish within {} s and was stopped",
                spec.name,
                spec.timeout.as_secs()
            )
        })?
        .map_err(|e| format!("{}: {e}", spec.name))?;
    Ok((
        output.status.code().unwrap_or(-1),
        clip(&output.stdout),
        clip(&output.stderr),
    ))
}

// ── tools ──────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub struct RunArgs {
    /// Tool name from cli.list.
    pub tool: String,
    /// The tool's parameters, as its schema in cli.list describes.
    #[serde(default)]
    pub arguments: serde_json::Value,
}

/// `cli.list`
pub struct CliList(pub Arc<Vec<CliSpec>>);
/// `cli.run`
pub struct CliRun(pub Arc<Vec<CliSpec>>);

type ToolFuture<'a> = Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>>;

impl Tool for CliList {
    fn name(&self) -> &'static str {
        "cli.list"
    }
    fn description(&self) -> &'static str {
        "List the command-line tools the user installed (name, description, parameter schema). \
         Call it before cli.run. Example: {}"
    }
    fn schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, _args: &serde_json::Value) -> String {
        oa_i18n::t("Listing the command-line tools")
    }
    fn run<'a>(&'a self, _ctx: &'a ToolContext, _args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let list: Vec<serde_json::Value> = self
                .0
                .iter()
                .map(|t| serde_json::json!({"name": t.name, "description": t.description, "parameters": t.parameters}))
                .collect();
            Ok(ToolOutput {
                content: serde_json::json!({ "tools": list }).to_string(),
                summary: oa_i18n::t("Listed"),
                undo: None,
                snapshot: None,
            })
        })
    }
}

impl Tool for CliRun {
    fn name(&self) -> &'static str {
        "cli.run"
    }
    fn description(&self) -> &'static str {
        "Run one installed command-line tool (an external program; the user approves each run). \
         Example: {\"tool\":\"pdftotext\",\"arguments\":{\"input\":\"C:\\\\a.pdf\",\"output\":\"C:\\\\a.txt\"}}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<RunArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<RunArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::External
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf(
            "Running the tool {}",
            &[args.get("tool").and_then(|s| s.as_str()).unwrap_or("")],
        )
    }
    fn untrusted(&self) -> bool {
        // Whatever the program prints.
        true
    }
    fn approval_scope(&self, args: &serde_json::Value) -> Option<String> {
        // "Allow for this conversation" covers one tool, not every installed one.
        args.get("tool").and_then(|s| s.as_str()).map(str::to_owned)
    }
    fn run<'a>(&'a self, ctx: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = crate::document::parse_args::<RunArgs>(args)?;
            let spec = self
                .0
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(args.tool.trim()))
                .ok_or_else(|| {
                    ToolError::InvalidArgs(format!("no tool named {:?}; see cli.list", args.tool))
                })?;
            // The stop button ends the program (the child is killed when its future is dropped).
            let stopped = async {
                while !ctx.control.is_cancelled() {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            };
            let (code, stdout, stderr) = tokio::select! {
                r = run(spec, &args.arguments) => r.map_err(ToolError::Retryable)?,
                () = stopped => return Err(ToolError::Cancelled),
            };
            let content =
                serde_json::json!({"exit_code": code, "stdout": stdout, "stderr": stderr}).to_string();
            let summary = oa_i18n::tf("{} finished (exit code {})", &[&spec.name, &code.to_string()]);
            if code == 0 {
                Ok(ToolOutput {
                    content,
                    summary,
                    undo: None,
                    snapshot: None,
                })
            } else {
                Err(ToolError::Retryable(content))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn arguments_are_filled_in_one_argv_entry_each() {
        let t = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let argv = expand_args(
            &t(&["-layout", "{input}", "--out={output}", "{pages}", "{optional}"]),
            &json!({"input": "C:\\a b.pdf", "output": "x.txt", "pages": [1, 2]}),
        )
        .expect("argv");
        assert_eq!(argv, t(&["-layout", "C:\\a b.pdf", "--out=x.txt", "1", "2"]));
        // A value with shell syntax stays one plain argument.
        let argv = expand_args(&t(&["{input}"]), &json!({"input": "a.pdf & del *"})).expect("argv");
        assert_eq!(argv, t(&["a.pdf & del *"]));
        assert!(
            expand_args(&t(&["--out={output}"]), &json!({})).is_err(),
            "needed inside an argument"
        );
        assert!(
            expand_args(&t(&["{x}"]), &json!({"x": {"a": 1}})).is_err(),
            "objects are refused"
        );
    }

    #[test]
    fn manifests_are_read_from_their_folders() {
        let tmp = std::env::temp_dir().join(format!("oa-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let good = tmp.join("echo");
        std::fs::create_dir_all(&good).expect("dir");
        std::fs::write(
            good.join("tool.json"),
            r#"{"description":"say it","command":"cmd.exe","args":["/c","echo","{text}"],
                "parameters":{"type":"object","properties":{"text":{"type":"string"}}}}"#,
        )
        .expect("manifest");
        let bad = tmp.join("broken");
        std::fs::create_dir_all(&bad).expect("dir");
        std::fs::write(bad.join("tool.json"), "{not json").expect("manifest");
        let off = tmp.join("off");
        std::fs::create_dir_all(&off).expect("dir");
        std::fs::write(off.join("tool.json"), r#"{"command":"x"}"#).expect("manifest");
        let (tools, problems) = tools_in(&tmp, &["OFF".to_owned()]);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo", "named after its folder");
        assert_eq!(problems.len(), 1, "{problems:?}");
        #[cfg(windows)]
        {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("rt");
            let (code, out, _) = rt
                .block_on(run(&tools[0], &json!({"text": "你好"})))
                .expect("run");
            assert_eq!(code, 0);
            assert!(!out.trim().is_empty());
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
