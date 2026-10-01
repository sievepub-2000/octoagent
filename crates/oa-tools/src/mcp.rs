//! MCP client over stdio (Model Context Protocol, JSON-RPC 2.0, one message per line) —
//! 2026-09-26. Servers come from Settings → MCP (`mcp.client_servers`) and from plugins'
//! `.mcp.json`. They start lazily, on the first `mcp.list` / `mcp.call` that needs them (or
//! "Test" in Manage), and stay up for the agent's lifetime; no window is ever shown.
//!
//! `mcp.list` shows servers and their tools; `mcp.call` runs one tool — `Risk::External`, so it
//! always asks the user first (an MCP server is an external program).

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const PROTOCOL: &str = "2025-06-18";
const START_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(180);
/// Characters of a tool result returned to the model.
const MAX_RESULT: usize = 24_000;

/// How to start one server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerSpec {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl ServerSpec {
    /// From a single command line (Settings → MCP): quotes group words.
    pub fn from_command_line(name: &str, line: &str) -> Option<ServerSpec> {
        let words = split_command_line(line);
        let (program, args) = words.split_first()?;
        Some(ServerSpec {
            name: name.to_owned(),
            program: program.clone(),
            args: args.to_vec(),
            env: Vec::new(),
        })
    }
}

/// Split a command line on whitespace, keeping "quoted parts" together.
pub fn split_command_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in line.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if started || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// A tool a server offers.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct McpTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "inputSchema")]
    pub input_schema: serde_json::Value,
}

struct Conn {
    _child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    next_id: u64,
    tools: Vec<McpTool>,
}

impl Conn {
    async fn start(spec: &ServerSpec) -> Result<Conn, String> {
        let mut cmd = command_for(spec);
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", spec.program))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let mut conn = Conn {
            _child: child,
            stdin,
            reader: BufReader::new(stdout),
            next_id: 1,
            tools: Vec::new(),
        };
        let init = serde_json::json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": { "name": "OctoAgent", "version": env!("CARGO_PKG_VERSION") }
        });
        tokio::time::timeout(START_TIMEOUT, conn.request("initialize", init))
            .await
            .map_err(|_| {
                format!(
                    "{} did not answer `initialize` within {}s",
                    spec.name,
                    START_TIMEOUT.as_secs()
                )
            })??;
        conn.notify("notifications/initialized", serde_json::json!({}))
            .await?;
        let listed = tokio::time::timeout(START_TIMEOUT, conn.request("tools/list", serde_json::json!({})))
            .await
            .map_err(|_| format!("{} did not list its tools in time", spec.name))??;
        conn.tools =
            serde_json::from_value(listed.get("tools").cloned().unwrap_or_default()).unwrap_or_default();
        Ok(conn)
    }

    async fn send(&mut self, msg: &serde_json::Value) -> Result<(), String> {
        let mut line = msg.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        self.stdin.flush().await.map_err(|e| e.to_string())
    }

    async fn notify(&mut self, method: &str, params: serde_json::Value) -> Result<(), String> {
        self.send(&serde_json::json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
    }

    async fn request(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await?;
        let mut line = String::new();
        loop {
            line.clear();
            let n = self
                .reader
                .read_line(&mut line)
                .await
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("the server closed its output".into());
            }
            let Ok(msg) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                continue;
            }; // log lines on stdout
            // A request from the server (e.g. ping): answer it, keep waiting for ours.
            if msg.get("method").is_some() {
                if let Some(req_id) = msg.get("id").cloned() {
                    let reply = serde_json::json!({ "jsonrpc": "2.0", "id": req_id, "result": {} });
                    self.send(&reply).await?;
                }
                continue;
            }
            if msg.get("id").and_then(serde_json::Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(err) = msg.get("error") {
                return Err(err
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("error")
                    .to_owned());
            }
            return Ok(msg.get("result").cloned().unwrap_or_default());
        }
    }
}

fn command_for(spec: &ServerSpec) -> Command {
    // `npx`, `uvx`, `node` scripts… are often .cmd shims, which only cmd.exe can start.
    let bare =
        !spec.program.contains(['\\', '/']) && std::path::Path::new(&spec.program).extension().is_none();
    let mut cmd = if cfg!(windows) && bare {
        let mut c = Command::new("cmd.exe");
        c.arg("/D").arg("/C").arg(&spec.program).args(&spec.args);
        c
    } else {
        let mut c = Command::new(&spec.program);
        c.args(&spec.args);
        c
    };
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

/// The servers of one agent, started on demand.
pub struct McpHub {
    specs: Vec<ServerSpec>,
    conns: tokio::sync::Mutex<HashMap<String, Conn>>,
}

impl McpHub {
    pub fn new(specs: Vec<ServerSpec>) -> McpHub {
        McpHub {
            specs,
            conns: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    pub fn names(&self) -> Vec<String> {
        self.specs.iter().map(|s| s.name.clone()).collect()
    }

    fn spec(&self, name: &str) -> Result<&ServerSpec, String> {
        self.specs
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| {
                format!(
                    "no MCP server named {name:?}; configured: {}",
                    self.names().join(", ")
                )
            })
    }

    /// Tools of `server`, starting it if needed.
    pub async fn tools(&self, server: &str) -> Result<Vec<McpTool>, String> {
        let spec = self.spec(server)?.clone();
        let mut conns = self.conns.lock().await;
        if !conns.contains_key(&spec.name) {
            let conn = Conn::start(&spec).await?;
            conns.insert(spec.name.clone(), conn);
        }
        Ok(conns.get(&spec.name).map(|c| c.tools.clone()).unwrap_or_default())
    }

    /// Run `tool` on `server`; the text of its result.
    pub async fn call(
        &self,
        server: &str,
        tool: &str,
        arguments: serde_json::Value,
    ) -> Result<String, String> {
        let spec = self.spec(server)?.clone();
        let mut conns = self.conns.lock().await;
        if !conns.contains_key(&spec.name) {
            let conn = Conn::start(&spec).await?;
            conns.insert(spec.name.clone(), conn);
        }
        let conn = conns.get_mut(&spec.name).ok_or("not connected")?;
        let params = serde_json::json!({ "name": tool, "arguments": arguments });
        let result = match tokio::time::timeout(CALL_TIMEOUT, conn.request("tools/call", params)).await {
            Ok(r) => r,
            Err(_) => {
                // A hung server is dropped (and killed) so the next call starts it fresh.
                conns.remove(&spec.name);
                return Err(format!(
                    "{tool} did not finish within {}s",
                    CALL_TIMEOUT.as_secs()
                ));
            }
        };
        let result = match result {
            Ok(r) => r,
            Err(e) => {
                conns.remove(&spec.name);
                return Err(e);
            }
        };
        let text = result_text(&result);
        if result.get("isError").and_then(serde_json::Value::as_bool) == Some(true) {
            return Err(text);
        }
        Ok(text)
    }

    /// Start a server once and report its tools (Manage → MCP → Test).
    pub async fn probe(spec: &ServerSpec) -> Result<Vec<McpTool>, String> {
        Conn::start(spec).await.map(|c| c.tools)
    }
}

/// The text parts of a `tools/call` result (other parts are named, not inlined).
fn result_text(result: &serde_json::Value) -> String {
    let mut s = String::new();
    for part in result
        .get("content")
        .and_then(|c| c.as_array())
        .into_iter()
        .flatten()
    {
        match part.get("type").and_then(|t| t.as_str()) {
            Some("text") => s.push_str(part.get("text").and_then(|t| t.as_str()).unwrap_or("")),
            Some(other) => s.push_str(&format!("[{other} content]")),
            None => {}
        }
        s.push('\n');
    }
    if s.trim().is_empty() {
        if let Some(sc) = result.get("structuredContent") {
            s = sc.to_string();
        }
    }
    if s.chars().count() > MAX_RESULT {
        s = s.chars().take(MAX_RESULT).collect();
        s.push_str("\n…(truncated)");
    }
    s
}

/// MCP servers installed as folders of `extensions\mcp` (layout decision 2026-10-01), sorted by
/// name, plus the folders that could not be read and why. A folder holds either `server.json`
/// (`{"name": "...", "command": "...", "args": [...], "env": {...}}`, `name` defaulting to the
/// folder's) or a Claude-style `.mcp.json` / `mcp.json` with several servers. A relative command is
/// looked up in the folder first, and `${SERVER_ROOT}` in arguments and variables is the folder.
/// `disabled` lists folder names that are switched off.
pub fn servers_in(root: &std::path::Path, disabled: &[String]) -> (Vec<(String, ServerSpec)>, Vec<String>) {
    let mut out = Vec::new();
    let mut problems = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else {
        return (out, problems);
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
        let read = |name: &str| -> Option<Result<serde_json::Value, String>> {
            let path = dir.join(name);
            let text = std::fs::read_to_string(&path).ok()?;
            Some(serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{name}: {e}")))
        };
        let root_text = dir.display().to_string();
        let expand = |s: &str| s.replace("${SERVER_ROOT}", &root_text);
        let resolve = |command: &str| {
            let c = std::path::Path::new(command);
            if c.is_relative() && dir.join(c).is_file() {
                dir.join(c).display().to_string()
            } else {
                command.to_owned()
            }
        };
        let specs: Result<Vec<ServerSpec>, String> = if let Some(v) = read("server.json") {
            v.and_then(|v| {
                let mut wrapped = serde_json::Map::new();
                let name = v
                    .get("name")
                    .and_then(|n| n.as_str())
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or(&folder)
                    .to_owned();
                wrapped.insert(name, v);
                let all = serde_json::json!({ "mcpServers": wrapped });
                let found = crate::skills::mcp_servers_of(&all, &folder, &dir);
                if found.is_empty() {
                    Err("server.json: `command` is missing".into())
                } else {
                    Ok(found
                        .into_iter()
                        .map(|s| ServerSpec {
                            name: s.name,
                            program: resolve(&expand(&s.command)),
                            args: s.args.iter().map(|a| expand(a)).collect(),
                            env: s.env.into_iter().map(|(k, v)| (k, expand(&v))).collect(),
                        })
                        .collect())
                }
            })
        } else if let Some(v) = read(".mcp.json").or_else(|| read("mcp.json")) {
            v.map(|v| {
                crate::skills::mcp_servers_of(&v, &folder, &dir)
                    .into_iter()
                    .map(|s| ServerSpec {
                        name: s.name,
                        program: resolve(&expand(&s.command)),
                        args: s.args.iter().map(|a| expand(a)).collect(),
                        env: s.env.into_iter().map(|(k, v)| (k, expand(&v))).collect(),
                    })
                    .collect()
            })
        } else {
            Err("no server.json or .mcp.json".into())
        };
        match specs {
            Ok(list) => out.extend(list.into_iter().map(|s| (folder.clone(), s))),
            Err(e) => problems.push(format!("{}: {e}", dir.display())),
        }
    }
    out.sort_by_key(|(_, s)| s.name.to_lowercase());
    (out, problems)
}

// ── tools ──────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub struct ListArgs {
    /// Server name; leave out to list the servers.
    #[serde(default)]
    pub server: Option<String>,
}

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub struct CallArgs {
    pub server: String,
    pub tool: String,
    /// The tool's arguments, as its input schema describes.
    #[serde(default)]
    pub arguments: serde_json::Value,
}

/// `mcp.list`
pub struct McpList(pub Arc<McpHub>);
/// `mcp.call`
pub struct McpCall(pub Arc<McpHub>);

impl Tool for McpList {
    fn name(&self) -> &'static str {
        "mcp.list"
    }
    fn description(&self) -> &'static str {
        "List the connected MCP servers, or the tools of one server (name, description, input \
         schema). Call it before mcp.call. Example: {\"server\":\"notion\"}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<ListArgs>()
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, args: &serde_json::Value) -> String {
        match args.get("server").and_then(|s| s.as_str()) {
            Some(s) => oa_i18n::tf("Listing the MCP tools of {}", &[s]),
            None => oa_i18n::t("Listing the MCP servers"),
        }
    }
    fn run<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = crate::document::parse_args::<ListArgs>(args)?;
            let content = match args.server.as_deref().filter(|s| !s.trim().is_empty()) {
                None => serde_json::json!({ "servers": self.0.names() }),
                Some(server) => {
                    let tools = self.0.tools(server).await.map_err(ToolError::Retryable)?;
                    let list: Vec<serde_json::Value> = tools
                        .iter()
                        .map(|t| serde_json::json!({ "name": t.name, "description": t.description.chars().take(300).collect::<String>(), "input_schema": t.input_schema }))
                        .collect();
                    serde_json::json!({ "server": server, "tools": list })
                }
            };
            Ok(ToolOutput {
                content: content.to_string(),
                summary: oa_i18n::t("Listed"),
                undo: None,
                snapshot: None,
            })
        })
    }
}

impl Tool for McpCall {
    fn name(&self) -> &'static str {
        "mcp.call"
    }
    fn description(&self) -> &'static str {
        "Run one tool of an MCP server (an external program; the user approves each call). \
         Example: {\"server\":\"notion\",\"tool\":\"search\",\"arguments\":{\"query\":\"roadmap\"}}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<CallArgs>()
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::External
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf(
            "Calling MCP: {} · {}",
            &[
                args.get("server").and_then(|s| s.as_str()).unwrap_or(""),
                args.get("tool").and_then(|s| s.as_str()).unwrap_or(""),
            ],
        )
    }
    fn untrusted(&self) -> bool {
        // Whatever the MCP server returns.
        true
    }
    fn run<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = crate::document::parse_args::<CallArgs>(args)?;
            let arguments = if args.arguments.is_null() {
                serde_json::json!({})
            } else {
                args.arguments
            };
            let text = self
                .0
                .call(&args.server, &args.tool, arguments)
                .await
                .map_err(ToolError::Retryable)?;
            let summary = oa_i18n::tf(
                "{} returned {} characters",
                &[&args.tool, &text.chars().count().to_string()],
            );
            Ok(ToolOutput {
                content: text,
                summary,
                undo: None,
                snapshot: None,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn server_folders_are_read() {
        let tmp = std::env::temp_dir().join(format!("oa-mcp-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let one = tmp.join("kb");
        std::fs::create_dir_all(&one).expect("dir");
        std::fs::write(one.join("server.exe"), b"").expect("program");
        std::fs::write(
            one.join("server.json"),
            r#"{"command":"server.exe","args":["--data","${SERVER_ROOT}\\data"],"env":{"A":"1"}}"#,
        )
        .expect("server.json");
        let many = tmp.join("pack");
        std::fs::create_dir_all(&many).expect("dir");
        std::fs::write(
            many.join(".mcp.json"),
            r#"{"mcpServers":{"a":{"command":"node","args":["a.js"]},"b":{"command":"node","args":["b.js"]}}}"#,
        )
        .expect(".mcp.json");
        let off = tmp.join("off");
        std::fs::create_dir_all(&off).expect("dir");
        std::fs::write(off.join("server.json"), r#"{"command":"x"}"#).expect("server.json");
        let empty = tmp.join("empty");
        std::fs::create_dir_all(&empty).expect("dir");
        let (servers, problems) = servers_in(&tmp, &["off".to_owned()]);
        let names: Vec<&str> = servers.iter().map(|(_, s)| s.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b", "kb"]);
        let kb = &servers[2].1;
        assert!(kb.program.ends_with("server.exe") && std::path::Path::new(&kb.program).is_absolute());
        assert!(kb.args[1].starts_with(&one.display().to_string()), "{:?}", kb.args);
        assert_eq!(problems.len(), 1, "{problems:?}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    use super::*;

    #[test]
    fn command_lines_split_with_quotes() {
        assert_eq!(
            split_command_line(r#"npx -y "@scope/server" --dir "C:\My Files""#),
            vec!["npx", "-y", "@scope/server", "--dir", r"C:\My Files"]
        );
        assert_eq!(
            split_command_line("  node  server.js "),
            vec!["node", "server.js"]
        );
        assert!(ServerSpec::from_command_line("x", "   ").is_none());
    }

    #[test]
    fn results_keep_text_and_name_other_parts() {
        let r = serde_json::json!({ "content": [{ "type": "text", "text": "hello" }, { "type": "image", "data": "…" }] });
        assert_eq!(result_text(&r), "hello\n[image content]\n");
    }

    /// A real round trip against a tiny MCP server written in PowerShell (Windows only).
    #[cfg(windows)]
    #[test]
    fn a_stdio_server_lists_and_runs_its_tools() {
        let script = r#"
$ErrorActionPreference='Stop'
while ($null -ne ($line = [Console]::In.ReadLine())) {
  $m = $line | ConvertFrom-Json
  if ($null -eq $m.id) { continue }
  switch ($m.method) {
    'initialize' { $r = @{ protocolVersion='2025-06-18'; capabilities=@{ tools=@{} }; serverInfo=@{ name='echo'; version='1' } } }
    'tools/list' { $r = @{ tools=@(@{ name='echo'; description='Echo text'; inputSchema=@{ type='object' } }) } }
    'tools/call' { $r = @{ content=@(@{ type='text'; text=('echo: ' + $m.params.arguments.text) }) } }
  }
  [Console]::Out.WriteLine((@{ jsonrpc='2.0'; id=$m.id; result=$r } | ConvertTo-Json -Depth 8 -Compress))
  [Console]::Out.Flush()
}
"#;
        let path = std::env::temp_dir().join(format!("oa-mcp-echo-{}.ps1", std::process::id()));
        std::fs::write(&path, script).expect("script");
        let spec = ServerSpec {
            name: "echo".into(),
            program: "powershell.exe".into(),
            args: vec![
                "-NoProfile".into(),
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-File".into(),
                path.display().to_string(),
            ],
            env: Vec::new(),
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async {
            let hub = McpHub::new(vec![spec]);
            let tools = hub.tools("echo").await.expect("tools");
            assert_eq!(tools[0].name, "echo");
            let out = hub
                .call("echo", "echo", serde_json::json!({ "text": "你好" }))
                .await
                .expect("call");
            assert_eq!(out.trim(), "echo: 你好");
        });
        let _ = std::fs::remove_file(&path);
    }
}
