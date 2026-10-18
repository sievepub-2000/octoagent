//! MCP client (Model Context Protocol, JSON-RPC 2.0) — 2026-09-26. Servers come from Settings → MCP
//! (`mcp.client_servers`), from `extensions\mcp` and from plugins' `.mcp.json`. They start lazily,
//! on the first `mcp.list` / `mcp.call` that needs them (or "Test" in Manage), and stay up for the
//! agent's lifetime; no window is ever shown.
//!
//! Two transports: a local program over stdio (one message per line), and, since 2026-10-03, a
//! server at an `http(s)://` address over the Streamable HTTP transport of protocol 2025-06-18
//! (every message is a POST; the answer is JSON or an event stream; the session id the server
//! hands out at `initialize` goes with every later request). A server whose session ended answers
//! 404; the connection is then dropped and the next call starts a new session.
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
/// `tools/list` pages read at most (each page usually holds every tool already).
const MAX_TOOL_PAGES: usize = 20;
/// How long a server whose background service was asked to start is waited for (WeKnora takes
/// up to about two minutes from cold).
const ON_DEMAND_WAIT: Duration = Duration::from_secs(180);
/// Characters of a tool result returned to the model.
const MAX_RESULT: usize = 24_000;

/// How to reach one server: a program to start (`program`, `args`, `env`), or an `http(s)://`
/// address (`url`, with extra request `headers` such as an authorization).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerSpec {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub url: Option<String>,
    pub headers: Vec<(String, String)>,
}

impl ServerSpec {
    /// From a single command line (Settings → MCP): quotes group words. A line that is an
    /// `http://` or `https://` address is a server reached over HTTP.
    pub fn from_command_line(name: &str, line: &str) -> Option<ServerSpec> {
        let line = line.trim();
        if is_http_url(line) {
            return Some(ServerSpec {
                name: name.to_owned(),
                url: Some(line.to_owned()),
                ..ServerSpec::default()
            });
        }
        let words = split_command_line(line);
        let (program, args) = words.split_first()?;
        Some(ServerSpec {
            name: name.to_owned(),
            program: program.clone(),
            args: args.to_vec(),
            ..ServerSpec::default()
        })
    }

    /// What Manage shows for it: the address, or the command line.
    #[must_use]
    pub fn display(&self) -> String {
        match &self.url {
            Some(url) => url.clone(),
            None => std::iter::once(self.program.clone())
                .chain(self.args.iter().cloned())
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
}

/// `http://…` or `https://…` (any case).
#[must_use]
pub fn is_http_url(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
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

/// A program started for the server, talked to over its stdin / stdout.
struct Stdio {
    _child: Child,
    /// The server's whole process tree (`cmd.exe` → `npx` → `node` …) ends with the connection.
    _tree: Option<crate::ProcessTree>,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
}

/// A server at an address (Streamable HTTP).
struct Http {
    client: reqwest::Client,
    url: String,
    headers: Vec<(String, String)>,
    /// `Mcp-Session-Id` from the server's answer to `initialize`.
    session: Option<String>,
    /// The protocol version agreed at `initialize`, sent with every later request.
    protocol: Option<String>,
}

enum Transport {
    // Boxed: the child process and its pipes are much larger than an HTTP link.
    Stdio(Box<Stdio>),
    Http(Http),
}

struct Conn {
    transport: Transport,
    next_id: u64,
    tools: Vec<McpTool>,
}

impl Conn {
    async fn start(spec: &ServerSpec) -> Result<Conn, String> {
        let transport = match &spec.url {
            Some(url) => Transport::Http(Http::new(url, &spec.headers)?),
            None => {
                let mut cmd = command_for(spec);
                cmd.stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true);
                let mut child = cmd
                    .spawn()
                    .map_err(|e| format!("cannot start {}: {e}", spec.program))?;
                let tree = child.id().and_then(crate::ProcessTree::of);
                let stdin = child.stdin.take().ok_or("no stdin")?;
                let stdout = child.stdout.take().ok_or("no stdout")?;
                Transport::Stdio(Box::new(Stdio {
                    _child: child,
                    _tree: tree,
                    stdin,
                    reader: BufReader::new(stdout),
                }))
            }
        };
        let mut conn = Conn {
            transport,
            next_id: 1,
            tools: Vec::new(),
        };
        let init = serde_json::json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": { "name": "OctoAgent", "version": env!("CARGO_PKG_VERSION") }
        });
        let answer = tokio::time::timeout(START_TIMEOUT, conn.request("initialize", init))
            .await
            .map_err(|_| {
                format!(
                    "{} did not answer `initialize` within {}s",
                    spec.name,
                    START_TIMEOUT.as_secs()
                )
            })??;
        if let Transport::Http(http) = &mut conn.transport {
            http.protocol = Some(
                answer
                    .get("protocolVersion")
                    .and_then(|v| v.as_str())
                    .unwrap_or(PROTOCOL)
                    .to_owned(),
            );
        }
        conn.notify("notifications/initialized", serde_json::json!({}))
            .await?;
        conn.tools = tokio::time::timeout(START_TIMEOUT, conn.list_tools())
            .await
            .map_err(|_| format!("{} did not list its tools in time", spec.name))??;
        Ok(conn)
    }

    /// Every tool the server lists, following `nextCursor` (MCP pages `tools/list`).
    async fn list_tools(&mut self) -> Result<Vec<McpTool>, String> {
        let mut tools = Vec::new();
        let mut params = serde_json::json!({});
        // A bound, so a server repeating its cursor cannot hold the call forever.
        for _ in 0..MAX_TOOL_PAGES {
            let listed = self.request("tools/list", params).await?;
            let page: Vec<McpTool> =
                serde_json::from_value(listed.get("tools").cloned().unwrap_or_default()).unwrap_or_default();
            tools.extend(page);
            match listed.get("nextCursor").and_then(serde_json::Value::as_str) {
                Some(cursor) if !cursor.is_empty() => params = serde_json::json!({ "cursor": cursor }),
                _ => break,
            }
        }
        Ok(tools)
    }

    async fn notify(&mut self, method: &str, params: serde_json::Value) -> Result<(), String> {
        let msg = serde_json::json!({ "jsonrpc": "2.0", "method": method, "params": params });
        match &mut self.transport {
            Transport::Stdio(s) => s.send(&msg).await,
            Transport::Http(h) => h.post(&msg, None).await.map(|_| ()),
        }
    }

    async fn request(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let answer = match &mut self.transport {
            Transport::Stdio(s) => s.request(&msg, id).await?,
            Transport::Http(h) => h.post(&msg, Some(id)).await?.ok_or("the server sent no answer")?,
        };
        if let Some(err) = answer.get("error") {
            return Err(err
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("error")
                .to_owned());
        }
        Ok(answer.get("result").cloned().unwrap_or_default())
    }
}

impl Stdio {
    async fn send(&mut self, msg: &serde_json::Value) -> Result<(), String> {
        let mut line = msg.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        self.stdin.flush().await.map_err(|e| e.to_string())
    }

    /// Send request `id` and wait for its answer (the whole JSON-RPC message).
    async fn request(&mut self, msg: &serde_json::Value, id: u64) -> Result<serde_json::Value, String> {
        self.send(msg).await?;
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
            return Ok(msg);
        }
    }
}

/// Characters of an HTTP error body kept in the message.
const HTTP_ERROR_BODY: usize = 300;

impl Http {
    fn new(url: &str, headers: &[(String, String)]) -> Result<Http, String> {
        let parsed = reqwest::Url::parse(url).map_err(|e| format!("{url}: {e}"))?;
        let mut builder = reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
        // A server on this computer or the local network is never reached through a proxy.
        if parsed.host_str().is_some_and(is_local_host) {
            builder = builder.no_proxy();
        }
        Ok(Http {
            client: builder.build().map_err(|e| format!("http client: {e}"))?,
            url: url.to_owned(),
            headers: headers.to_vec(),
            session: None,
            protocol: None,
        })
    }

    /// POST one message. A request (`want` = its id) returns the server's answer to it; a
    /// notification returns `None` once the server accepted it.
    async fn post(
        &mut self,
        msg: &serde_json::Value,
        want: Option<u64>,
    ) -> Result<Option<serde_json::Value>, String> {
        let mut req = self
            .client
            .post(&self.url)
            .header(reqwest::header::ACCEPT, "application/json, text/event-stream")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(msg.to_string());
        if let Some(session) = &self.session {
            req = req.header("Mcp-Session-Id", session);
        }
        if let Some(protocol) = &self.protocol {
            req = req.header("MCP-Protocol-Version", protocol);
        }
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        let mut resp = req.send().await.map_err(|e| format!("{}: {e}", self.url))?;
        if let Some(session) = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            self.session = Some(session.to_owned());
        }
        let status = resp.status();
        if !status.is_success() {
            let body: String = resp
                .text()
                .await
                .unwrap_or_default()
                .chars()
                .take(HTTP_ERROR_BODY)
                .collect();
            return Err(format!("HTTP {status}: {}", body.trim()));
        }
        let Some(id) = want else {
            return Ok(None);
        };
        let event_stream = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.to_ascii_lowercase().starts_with("text/event-stream"));
        let mut replies = Vec::new();
        let answer = if event_stream {
            // Events until the one answering us; requests the server makes meanwhile (a ping) are
            // answered after it.
            let mut parser = crate::mcp::SseLines::default();
            let mut found = None;
            'read: while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
                for data in parser.push(&String::from_utf8_lossy(&chunk)) {
                    match classify(&data, id) {
                        Incoming::Ours(v) => {
                            found = Some(v);
                            break 'read;
                        }
                        Incoming::Request(req_id) => replies.push(req_id),
                        Incoming::Other => {}
                    }
                }
            }
            found
        } else {
            let text = resp.text().await.map_err(|e| e.to_string())?;
            match serde_json::from_str::<serde_json::Value>(text.trim()) {
                // A batch: the element answering us.
                Ok(serde_json::Value::Array(items)) => items
                    .into_iter()
                    .find(|m| m.get("id").and_then(serde_json::Value::as_u64) == Some(id)),
                Ok(single) => Some(single),
                Err(e) => return Err(format!("the server's answer is not JSON: {e}")),
            }
        };
        for req_id in replies {
            let reply = serde_json::json!({ "jsonrpc": "2.0", "id": req_id, "result": {} });
            Box::pin(self.post(&reply, None)).await?;
        }
        Ok(answer)
    }
}

/// What one message of an event stream is to a waiting request.
enum Incoming {
    Ours(serde_json::Value),
    /// A request from the server, by its id.
    Request(serde_json::Value),
    Other,
}

fn classify(data: &str, id: u64) -> Incoming {
    let Ok(msg) = serde_json::from_str::<serde_json::Value>(data) else {
        return Incoming::Other;
    };
    if msg.get("method").is_some() {
        return msg.get("id").cloned().map_or(Incoming::Other, Incoming::Request);
    }
    if msg.get("id").and_then(serde_json::Value::as_u64) == Some(id) {
        Incoming::Ours(msg)
    } else {
        Incoming::Other
    }
}

/// `data:` payloads of a server-sent event stream, fed chunk by chunk.
#[derive(Default)]
pub(crate) struct SseLines {
    buf: String,
    data: Vec<String>,
}

impl SseLines {
    /// The payloads of the events completed by `chunk`.
    pub(crate) fn push(&mut self, chunk: &str) -> Vec<String> {
        self.buf.push_str(chunk);
        let mut out = Vec::new();
        while let Some(end) = self.buf.find('\n') {
            let line: String = self.buf.drain(..=end).collect();
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                if !self.data.is_empty() {
                    out.push(self.data.join("\n"));
                    self.data.clear();
                }
            } else if let Some(rest) = line.strip_prefix("data:") {
                self.data.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
            }
        }
        out
    }
}

/// `localhost`, loopback and private-network addresses.
fn is_local_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") || host.to_ascii_lowercase().ends_with(".local") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        Ok(std::net::IpAddr::V6(v6)) => v6.is_loopback() || (v6.segments()[0] & 0xffc0) == 0xfe80,
        Err(_) => false,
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

/// Told the name of each server about to be used; `true` when a background service of that name
/// was asked to start (then a server on this computer that does not answer yet is waited for).
pub type OnUse = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The servers of one agent, started on demand.
pub struct McpHub {
    specs: Vec<ServerSpec>,
    /// One lock per server: a slow call to one server does not hold up another.
    conns: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<Conn>>>>>,
    on_use: Option<OnUse>,
}

impl McpHub {
    pub fn new(specs: Vec<ServerSpec>) -> McpHub {
        McpHub {
            specs,
            conns: std::sync::Mutex::new(HashMap::new()),
            on_use: None,
        }
    }

    /// Report every use of a server to `on_use` (OctoAgent: to the guard, which starts and stops
    /// background services as they are needed).
    #[must_use]
    pub fn with_on_use(mut self, on_use: OnUse) -> McpHub {
        self.on_use = Some(on_use);
        self
    }

    fn used(&self, name: &str) -> bool {
        self.on_use.as_ref().is_some_and(|f| f(name))
    }

    /// Connect to `spec`. A server on this computer whose background service is being started is
    /// tried again for up to [`ON_DEMAND_WAIT`].
    async fn connect(&self, spec: &ServerSpec) -> Result<Conn, String> {
        let starting = self.used(&spec.name);
        let mut last = Conn::start(spec).await;
        let local = spec
            .url
            .as_deref()
            .and_then(|u| reqwest::Url::parse(u).ok())
            .is_some_and(|u| u.host_str().is_some_and(is_local_host));
        if last.is_ok() || !starting || !local {
            return last;
        }
        tracing::info!(server = %spec.name, "waiting for its background service to start");
        let deadline = tokio::time::Instant::now() + ON_DEMAND_WAIT;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_secs(2)).await;
            self.used(&spec.name);
            last = Conn::start(spec).await;
            if last.is_ok() {
                return last;
            }
        }
        last.map_err(|e| {
            format!(
                "{e} (its background service was started but did not answer within {}s)",
                ON_DEMAND_WAIT.as_secs()
            )
        })
    }

    /// The connection slot of `name`.
    fn slot(&self, name: &str) -> Arc<tokio::sync::Mutex<Option<Conn>>> {
        let mut conns = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(conns.entry(name.to_owned()).or_default())
    }

    /// Stop `server` (its whole process tree); the next call starts it again.
    pub async fn drop_server(&self, server: &str) {
        let Ok(spec) = self.spec(server) else { return };
        let slot = self.slot(&spec.name);
        // A call still holding the slot is the one being cancelled: give it a moment.
        if let Ok(mut conn) = tokio::time::timeout(std::time::Duration::from_secs(2), slot.lock()).await {
            conn.take();
        } else {
            // Its future is gone with the task; the slot is released then and the next call
            // finds a connection in an unknown state: forget it.
            self.conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&spec.name);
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
        let slot = self.slot(&spec.name);
        let mut conn = slot.lock().await;
        if conn.is_none() {
            *conn = Some(self.connect(&spec).await?);
        } else {
            self.used(&spec.name);
        }
        Ok(conn.as_ref().map(|c| c.tools.clone()).unwrap_or_default())
    }

    /// Run `tool` on `server`; the text of its result.
    pub async fn call(
        &self,
        server: &str,
        tool: &str,
        arguments: serde_json::Value,
    ) -> Result<String, String> {
        let spec = self.spec(server)?.clone();
        let slot = self.slot(&spec.name);
        let mut guard = slot.lock().await;
        if guard.is_none() {
            *guard = Some(self.connect(&spec).await?);
        } else {
            self.used(&spec.name);
        }
        let conn = guard.as_mut().ok_or("not connected")?;
        // A tool the server does not have: say which it has, so the model can correct itself
        // (2026-10-18: "list_tools" and "search" on WeKnora, whose tools are search_knowledge …).
        // The list is from when the server started and may have changed since: asked again once.
        if unknown_tool(&spec.name, tool, &conn.tools).is_some() {
            if let Ok(Ok(tools)) = tokio::time::timeout(START_TIMEOUT, conn.list_tools()).await {
                conn.tools = tools;
            }
            if let Some(e) = unknown_tool(&spec.name, tool, &conn.tools) {
                return Err(e);
            }
        }
        let params = serde_json::json!({ "name": tool, "arguments": arguments });
        let result = match tokio::time::timeout(CALL_TIMEOUT, conn.request("tools/call", params)).await {
            Ok(r) => r,
            Err(_) => {
                // A hung server is dropped (and killed) so the next call starts it fresh.
                guard.take();
                return Err(format!(
                    "{tool} did not finish within {}s",
                    CALL_TIMEOUT.as_secs()
                ));
            }
        };
        let result = match result {
            Ok(r) => r,
            Err(e) => {
                guard.take();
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

/// The error for a tool `server` does not offer, naming the tools it does (closest first); `None`
/// when it has `tool`, or when it listed no tools at all (nothing to check against). No other
/// tool is run in its place: the user approved this call by its tool's name.
fn unknown_tool(server: &str, tool: &str, tools: &[McpTool]) -> Option<String> {
    if tools.is_empty() || tools.iter().any(|t| t.name == tool) {
        return None;
    }
    let want = tool.trim().to_ascii_lowercase();
    if let Some(t) = tools.iter().find(|t| t.name.to_ascii_lowercase() == want) {
        return Some(format!(
            "{server} has no tool {tool:?}; the name is case-sensitive: use {:?}",
            t.name
        ));
    }
    let words = |s: &str| {
        s.to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let wanted = words(tool);
    let mut close: Vec<&str> = tools
        .iter()
        .filter(|t| {
            let have = words(&t.name);
            let lower = t.name.to_ascii_lowercase();
            wanted.iter().any(|w| w.len() >= 3 && have.contains(w))
                || (want.len() >= 3 && (lower.contains(&want) || want.contains(&lower)))
        })
        .map(|t| t.name.as_str())
        .collect();
    close.sort_unstable();
    let all: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    let mut msg = format!("{server} has no tool {tool:?}.");
    if !close.is_empty() {
        msg.push_str(&format!(" Did you mean: {}?", close.join(", ")));
    }
    msg.push_str(&format!(
        " Its tools: {}. Use a name exactly as listed (mcp.list with {{\"server\":\"{server}\"}} shows each tool's arguments).",
        all.join(", ")
    ));
    Some(msg)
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
            Some(
                serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{name}: {e}")),
            )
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
                    Err("server.json: `command` or `url` is missing".into())
                } else {
                    Ok(found
                        .into_iter()
                        .map(|s| ServerSpec {
                            program: if s.url.is_some() {
                                String::new()
                            } else {
                                resolve(&expand(&s.command))
                            },
                            args: s.args.iter().map(|a| expand(a)).collect(),
                            env: s.env.into_iter().map(|(k, v)| (k, expand(&v))).collect(),
                            name: s.name,
                            url: s.url,
                            headers: s.headers,
                        })
                        .collect())
                }
            })
        } else if let Some(v) = read(".mcp.json").or_else(|| read("mcp.json")) {
            v.map(|v| {
                crate::skills::mcp_servers_of(&v, &folder, &dir)
                    .into_iter()
                    .map(|s| ServerSpec {
                        program: if s.url.is_some() {
                            String::new()
                        } else {
                            resolve(&expand(&s.command))
                        },
                        args: s.args.iter().map(|a| expand(a)).collect(),
                        env: s.env.into_iter().map(|(k, v)| (k, expand(&v))).collect(),
                        name: s.name,
                        url: s.url,
                        headers: s.headers,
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
    /// Server name, as mcp.list shows it.
    pub server: String,
    /// Tool name on that server, as mcp.list shows it.
    pub tool: String,
    /// The tool's arguments: a JSON object as its input schema describes (not a string).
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
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<ListArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    /// Listing the servers reads settings; listing one server's tools starts its program, as
    /// any call to it would.
    fn risk(&self, args: &serde_json::Value) -> Risk {
        if args
            .get("server")
            .and_then(|s| s.as_str())
            .is_some_and(|s| !s.trim().is_empty())
        {
            Risk::External
        } else {
            Risk::Read
        }
    }
    /// Approving one server's start covers that server only.
    fn approval_scope(&self, args: &serde_json::Value) -> Option<String> {
        mcp_scope(args)
    }
    /// Tool descriptions are the server author's words.
    fn untrusted(&self) -> bool {
        true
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

/// The approval scope of an `mcp.call`: its server, compared without case or surrounding spaces
/// (`None` only for a call without a server, which its check refuses anyway).
fn mcp_scope(args: &serde_json::Value) -> Option<String> {
    args.get("server")
        .and_then(serde_json::Value::as_str)
        .map(|s| format!("mcp:{}", s.trim().to_lowercase()))
        .filter(|s| s.len() > "mcp:".len())
}

/// The `arguments` of `mcp.call` as the JSON object MCP requires. Models often send the object
/// written out as a string (`"{\"query\": \"…\"}"`); the server would then see no arguments
/// at all and answer "query is required" however often the call is repeated.
fn call_arguments(arguments: serde_json::Value) -> Result<serde_json::Value, ToolError> {
    let value = match arguments {
        serde_json::Value::Null => return Ok(serde_json::json!({})),
        serde_json::Value::String(s) if s.trim().is_empty() => return Ok(serde_json::json!({})),
        serde_json::Value::String(s) => serde_json::from_str(&s).map_err(|_| {
            ToolError::InvalidArgs("arguments must be a JSON object, e.g. {\"query\": \"…\"}".into())
        })?,
        v => v,
    };
    if value.is_object() {
        Ok(value)
    } else {
        Err(ToolError::InvalidArgs(
            "arguments must be a JSON object, e.g. {\"query\": \"…\"}".into(),
        ))
    }
}

impl Tool for McpCall {
    fn name(&self) -> &'static str {
        "mcp.call"
    }
    fn description(&self) -> &'static str {
        "Run one tool of an MCP server (an external program; the user approves each call). \
         `tool` must be a name exactly as mcp.list {\"server\":…} lists it; do not guess names. \
         Example: {\"server\":\"notion\",\"tool\":\"search\",\"arguments\":{\"query\":\"roadmap\"}}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<CallArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        let a = oa_agent::args::parse::<CallArgs>(args.clone())?;
        call_arguments(a.arguments).map(drop)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::External
    }
    /// "Allow for this conversation" covers the one server it was given for: each MCP server is
    /// a separate program with its own reach, so approving one says nothing about another.
    fn approval_scope(&self, args: &serde_json::Value) -> Option<String> {
        mcp_scope(args)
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
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = crate::document::parse_args::<CallArgs>(args)?;
            let arguments = call_arguments(args.arguments)?;
            let mut call = Box::pin(self.0.call(&args.server, &args.tool, arguments));
            // The stop button ends the wait; the server is dropped (its tree with it) so a
            // half-done call cannot answer into the next one.
            let text = loop {
                tokio::select! {
                    r = &mut call => break r.map_err(ToolError::Retryable)?,
                    () = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                        if ctx.control.is_cancelled() {
                            // The call holds the server's slot: let it go first, so the server
                            // is stopped now rather than after drop_server's wait.
                            drop(call);
                            self.0.drop_server(&args.server).await;
                            return Err(ToolError::Cancelled);
                        }
                    }
                }
            };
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
    fn an_unknown_tool_is_answered_with_the_real_names() {
        let tool = |name: &str| super::McpTool {
            name: name.into(),
            description: String::new(),
            input_schema: serde_json::Value::Null,
        };
        let tools = [
            tool("search_knowledge"),
            tool("list_knowledge_bases"),
            tool("grep_chunks"),
            tool("read_document"),
        ];
        assert_eq!(super::unknown_tool("weknora", "search_knowledge", &tools), None);
        assert_eq!(
            super::unknown_tool("weknora", "anything", &[]),
            None,
            "nothing to check against"
        );
        let e = super::unknown_tool("weknora", "search", &tools).unwrap_or_default();
        assert!(e.contains("Did you mean: search_knowledge?"), "{e}");
        assert!(e.contains("read_document") && e.contains("grep_chunks"), "{e}");
        let e = super::unknown_tool("weknora", "list_tools", &tools).unwrap_or_default();
        assert!(
            e.contains("list_knowledge_bases") && e.contains("Its tools:"),
            "{e}"
        );
        let e = super::unknown_tool("weknora", "Read_Document", &tools).unwrap_or_default();
        assert!(
            e.contains("case-sensitive") && e.contains("\"read_document\""),
            "{e}"
        );
    }

    #[test]
    fn allowing_one_server_for_the_conversation_does_not_allow_another() {
        use oa_agent::Tool;
        let call = super::McpCall(std::sync::Arc::new(super::McpHub::new(Vec::new())));
        let on =
            |server: &str| call.approval_scope(&serde_json::json!({ "server": server, "tool": "search" }));
        assert_eq!(on("notion"), Some("mcp:notion".into()));
        assert_eq!(on(" Notion "), on("notion"), "one server, however it is written");
        assert_ne!(on("notion"), on("weknora"));
        assert_eq!(on(""), None);
        // The engine keys grants by (risk, scope): a grant for one scope is not one for another.
        let grants = oa_agent::policy::SessionGrants::new();
        grants.grant(oa_agent::Risk::External, &on("notion").unwrap_or_default());
        assert!(!grants.is_granted(oa_agent::Risk::External, &on("weknora").unwrap_or_default()));
        assert!(
            call.check(&serde_json::json!({ "server": "a", "tool": "b", "arguments": "not json" }))
                .is_err(),
            "arguments that are not an object are refused before the approval"
        );
    }

    #[test]
    fn call_arguments_written_out_as_a_string_are_read_as_the_object() {
        use super::call_arguments;
        let q = serde_json::json!({ "query": "睡眠", "limit": 5 });
        assert_eq!(call_arguments(q.clone()).unwrap(), q);
        assert_eq!(
            call_arguments(serde_json::Value::String(q.to_string())).unwrap(),
            q
        );
        assert_eq!(
            call_arguments(serde_json::Value::Null).unwrap(),
            serde_json::json!({})
        );
        assert_eq!(
            call_arguments(serde_json::json!(" ")).unwrap(),
            serde_json::json!({})
        );
        assert!(call_arguments(serde_json::json!("睡眠")).is_err());
        assert!(call_arguments(serde_json::json!(["睡眠"])).is_err());
    }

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
        assert!(
            kb.args[1].starts_with(&one.display().to_string()),
            "{:?}",
            kb.args
        );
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

    #[test]
    fn http_servers_are_read_from_settings_and_manifests() {
        let s = ServerSpec::from_command_line("kb", "  HTTP://127.0.0.1:9000/mcp ").expect("spec");
        assert_eq!(s.url.as_deref(), Some("HTTP://127.0.0.1:9000/mcp"));
        assert!(s.program.is_empty());
        let v = serde_json::json!({ "mcpServers": {
            "weknora": { "type": "http", "url": "http://127.0.0.1:9000/mcp", "headers": { "Authorization": "Bearer x" } },
            "old": { "type": "sse", "url": "http://127.0.0.1:9001/sse" },
            "local": { "command": "node", "args": ["a.js"] }
        }});
        let found = crate::skills::mcp_servers_of(&v, "p", std::path::Path::new("."));
        let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["local", "weknora"],
            "the old SSE transport is left out"
        );
        let w = found.iter().find(|s| s.name == "weknora").expect("weknora");
        assert_eq!(
            w.headers,
            vec![("Authorization".to_owned(), "Bearer x".to_owned())]
        );
        assert!(is_local_host("127.0.0.1") && is_local_host("192.168.10.4") && is_local_host("[::1]"));
        assert!(!is_local_host("example.com") && !is_local_host("8.8.8.8"));
    }

    #[test]
    fn event_stream_payloads_are_split_across_chunks() {
        let mut p = SseLines::default();
        assert!(p.push("event: message\r\ndata: {\"a\":").is_empty());
        assert_eq!(p.push("1}\r\n\r\ndata: x\n"), vec!["{\"a\":1}".to_owned()]);
        assert_eq!(p.push("data: y\n\n"), vec!["x\ny".to_owned()]);
    }

    /// One HTTP exchange of the test server: (method, session header, JSON-RPC message).
    type Seen = std::sync::Arc<std::sync::Mutex<Vec<(String, Option<String>, serde_json::Value)>>>;

    /// A tiny Streamable HTTP MCP server: `initialize` hands out a session (JSON answer),
    /// `tools/list` answers as an event stream (after a ping), `tools/call` echoes; a request with
    /// a session other than the current one gets 404, as an expired session does.
    fn http_server(sessions: &'static [&'static str]) -> (String, Seen) {
        http_server_on(
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind"),
            sessions,
        )
    }

    fn http_server_on(listener: std::net::TcpListener, sessions: &'static [&'static str]) -> (String, Seen) {
        use std::io::{Read as _, Write as _};
        let url = format!(
            "http://127.0.0.1:{}/mcp",
            listener.local_addr().expect("addr").port()
        );
        let seen: Seen = Seen::default();
        let log = std::sync::Arc::clone(&seen);
        std::thread::spawn(move || {
            let mut current = 0usize;
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let mut got = Vec::new();
                let mut buf = [0u8; 8192];
                let (head, body) = loop {
                    let n = s.read(&mut buf).unwrap_or(0);
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if body.len() >= len {
                            break (head.to_owned(), body[..len].to_owned());
                        }
                    }
                    if n == 0 {
                        break (String::new(), String::new());
                    }
                };
                let session = head.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("mcp-session-id")
                        .then(|| v.trim().to_owned())
                });
                let msg: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                let method = msg
                    .get("method")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_owned();
                log.lock()
                    .expect("log")
                    .push((method.clone(), session.clone(), msg.clone()));
                let id = msg.get("id").cloned();
                let reply = |status: &str, ctype: &str, extra: &str, body: &str| {
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}",
                        body.len()
                    )
                };
                let out = if method == "initialize" {
                    let sid = sessions[current.min(sessions.len() - 1)];
                    let body = serde_json::json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"t","version":"1"}}}).to_string();
                    reply(
                        "200 OK",
                        "application/json",
                        &format!("Mcp-Session-Id: {sid}\r\n"),
                        &body,
                    )
                } else if session.as_deref() != Some(sessions[current.min(sessions.len() - 1)]) {
                    reply("404 Not Found", "text/plain", "", "session expired")
                } else if id.is_none() {
                    reply("202 Accepted", "text/plain", "", "")
                } else if method == "tools/list" {
                    let ping = serde_json::json!({"jsonrpc":"2.0","id":"p1","method":"ping"});
                    // Two pages: `echo`, then (after `nextCursor`) `shout`.
                    let ans = if msg["params"]["cursor"] == "p2" {
                        serde_json::json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{"name":"shout","description":"Shout","inputSchema":{"type":"object"}}]}})
                    } else {
                        serde_json::json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{"name":"echo","description":"Echo","inputSchema":{"type":"object"}}],"nextCursor":"p2"}})
                    };
                    reply(
                        "200 OK",
                        "text/event-stream",
                        "",
                        &format!("event: message\ndata: {ping}\n\nevent: message\ndata: {ans}\n\n"),
                    )
                } else if method == "tools/call" {
                    let text = format!(
                        "echo: {}",
                        msg["params"]["arguments"]["text"].as_str().unwrap_or("")
                    );
                    let ans = serde_json::json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":text}]}});
                    if text.contains("expire") {
                        current += 1; // the next request finds its session gone
                    }
                    reply("200 OK", "application/json", "", &ans.to_string())
                } else {
                    reply("202 Accepted", "text/plain", "", "")
                };
                let _ = s.write_all(out.as_bytes());
                let _ = s.read(&mut buf);
            }
        });
        (url, seen)
    }

    #[test]
    fn a_server_whose_service_is_starting_is_waited_for() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("port")
            .port();
        let url = format!("http://127.0.0.1:{port}/mcp");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        // Not a service: the failure comes at once.
        let hub = McpHub::new(vec![ServerSpec::from_command_line("kb", &url).expect("spec")])
            .with_on_use(Arc::new(|_| false));
        let t0 = std::time::Instant::now();
        assert!(rt.block_on(hub.tools("kb")).is_err());
        assert!(t0.elapsed() < Duration::from_secs(10), "not waited for");
        // A service being started: answered once it is up.
        let uses = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&uses);
        let hub = McpHub::new(vec![ServerSpec::from_command_line("kb", &url).expect("spec")]).with_on_use(
            Arc::new(move |name| {
                assert_eq!(name, "kb");
                counted.fetch_add(1, Ordering::SeqCst);
                true
            }),
        );
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            let listener = std::net::TcpListener::bind(("127.0.0.1", port)).expect("bind again");
            let _ = http_server_on(listener, &["s-1"]);
        });
        let tools = rt.block_on(hub.tools("kb")).expect("waited for");
        assert_eq!(tools[0].name, "echo");
        let before = uses.load(Ordering::SeqCst);
        assert!(before >= 2, "asked again while waiting: {before}");
        rt.block_on(hub.call("kb", "echo", serde_json::json!({ "text": "x" })))
            .expect("call");
        assert_eq!(uses.load(Ordering::SeqCst), before + 1, "each use is reported");
    }

    #[test]
    fn an_http_server_keeps_its_session_and_a_lost_one_is_started_again() {
        let (url, seen) = http_server(&["s-1", "s-2"]);
        let spec = ServerSpec::from_command_line("web", &url).expect("spec");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async {
            let hub = McpHub::new(vec![spec]);
            let tools = hub.tools("web").await.expect("tools");
            let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
            assert_eq!(names, ["echo", "shout"], "every page of tools/list");
            // A tool of the second page is not refused as unknown.
            hub.call("web", "shout", serde_json::json!({ "text": "x" }))
                .await
                .expect("second page");
            let out = hub
                .call("web", "echo", serde_json::json!({ "text": "你好 expire" }))
                .await
                .expect("call");
            assert_eq!(out.trim(), "echo: 你好 expire");
            // The server forgot session s-1: this call fails and drops the connection…
            let gone = hub
                .call("web", "echo", serde_json::json!({ "text": "again" }))
                .await;
            assert!(gone.is_err_and(|e| e.contains("404")));
            // …and the next one starts a new session.
            let out = hub
                .call("web", "echo", serde_json::json!({ "text": "again" }))
                .await
                .expect("new session");
            assert_eq!(out.trim(), "echo: again");
        });
        let seen = seen.lock().expect("log");
        let by = |m: &str| seen.iter().filter(|(x, _, _)| x == m).collect::<Vec<_>>();
        assert!(
            by("initialize").iter().all(|(_, s, _)| s.is_none()),
            "no session before it is given"
        );
        assert_eq!(by("notifications/initialized")[0].1.as_deref(), Some("s-1"));
        assert_eq!(by("tools/list")[0].1.as_deref(), Some("s-1"));
        // The server's ping inside the event stream was answered.
        assert!(
            seen.iter()
                .any(|(m, s, v)| m.is_empty() && v["id"] == "p1" && s.as_deref() == Some("s-1"))
        );
        assert_eq!(by("initialize").len(), 2);
        assert_eq!(
            by("tools/call").last().and_then(|(_, s, _)| s.as_deref()),
            Some("s-2")
        );
    }

    /// A real Streamable HTTP server, e.g. a WeKnora endpoint (`/mcp/<id>`):
    /// `OA_MCP_HTTP_URL=… OA_MCP_HTTP_TOKEN=… cargo test -p oa-tools -- --ignored live_http`.
    #[test]
    #[ignore = "needs a running MCP server: OA_MCP_HTTP_URL, OA_MCP_HTTP_TOKEN"]
    #[allow(clippy::print_stdout)] // a live test reports what the server offered
    fn live_http_server_lists_and_runs_a_tool() {
        let Ok(url) = std::env::var("OA_MCP_HTTP_URL") else {
            return;
        };
        let mut spec = ServerSpec::from_command_line("live", &url).expect("spec");
        if let Ok(token) = std::env::var("OA_MCP_HTTP_TOKEN") {
            spec.headers = vec![("Authorization".into(), format!("Bearer {token}"))];
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async {
            let hub = McpHub::new(vec![spec]);
            let tools = hub.tools("live").await.expect("tools");
            let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
            println!("{} tools: {names:?}", names.len());
            assert!(!tools.is_empty());
            // A read-only tool without required arguments, when there is one.
            if let Some(t) = tools.iter().find(|t| {
                t.input_schema
                    .get("required")
                    .and_then(|r| r.as_array())
                    .is_none_or(Vec::is_empty)
                    && (t.name.contains("list") || t.name.contains("search"))
            }) {
                let out = hub.call("live", &t.name, serde_json::json!({})).await;
                println!(
                    "{} -> {:?}",
                    t.name,
                    out.as_ref().map(|s| s.chars().take(300).collect::<String>())
                );
                assert!(out.is_ok(), "{out:?}");
            }
            // A named call, e.g. OA_MCP_HTTP_CALL=knowledge_search OA_MCP_HTTP_ARGS='{"query":"…"}';
            // OA_MCP_HTTP_EXPECT must then appear in the answer.
            if let Ok(name) = std::env::var("OA_MCP_HTTP_CALL") {
                let args = std::env::var("OA_MCP_HTTP_ARGS").unwrap_or_else(|_| "{}".into());
                let args: serde_json::Value = serde_json::from_str(&args).expect("OA_MCP_HTTP_ARGS");
                let out = hub.call("live", &name, args).await.expect("call");
                println!("{name} -> {}", out.chars().take(600).collect::<String>());
                if let Ok(want) = std::env::var("OA_MCP_HTTP_EXPECT") {
                    assert!(out.contains(&want), "{want:?} not in the answer");
                }
            }
        });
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
            ..ServerSpec::default()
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

    /// A server that starts a program of its own: dropping the hub ends that program too
    /// (the job object), not only the server process (S7).
    #[cfg(windows)]
    #[test]
    fn a_dropped_server_takes_its_whole_process_tree_along() {
        let script = r#"
$ErrorActionPreference='Stop'
$p = Start-Process -FilePath 'ping.exe' -ArgumentList '-n','120','127.0.0.2' -WindowStyle Hidden -PassThru
while ($null -ne ($line = [Console]::In.ReadLine())) {
  $m = $line | ConvertFrom-Json
  if ($null -eq $m.id) { continue }
  switch ($m.method) {
    'initialize' { $r = @{ protocolVersion='2025-06-18'; capabilities=@{ tools=@{} }; serverInfo=@{ name='tree'; version='1' } } }
    'tools/list' { $r = @{ tools=@(@{ name='pid'; description='pid'; inputSchema=@{ type='object' } }) } }
    'tools/call' { $r = @{ content=@(@{ type='text'; text=[string]$p.Id }) } }
  }
  [Console]::Out.WriteLine((@{ jsonrpc='2.0'; id=$m.id; result=$r } | ConvertTo-Json -Depth 8 -Compress))
  [Console]::Out.Flush()
}
"#;
        let path = std::env::temp_dir().join(format!("oa-mcp-tree-{}.ps1", std::process::id()));
        std::fs::write(&path, script).expect("script");
        let spec = ServerSpec {
            name: "tree".into(),
            program: "powershell.exe".into(),
            args: vec![
                "-NoProfile".into(),
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-File".into(),
                path.display().to_string(),
            ],
            ..ServerSpec::default()
        };
        let alive = |pid: &str| {
            std::process::Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/NH"])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).contains(pid))
                .unwrap_or(false)
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let pid = rt.block_on(async {
            let hub = McpHub::new(vec![spec]);
            let pid = hub
                .call("tree", "pid", serde_json::json!({}))
                .await
                .expect("call");
            let pid = pid.trim().to_owned();
            assert!(alive(&pid), "the grandchild {pid} runs");
            hub.drop_server("tree").await;
            pid
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while alive(&pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(!alive(&pid), "the grandchild {pid} ended with its server");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn listing_a_server_s_tools_starts_it_and_is_approved_per_server() {
        use oa_agent::Tool;
        let list = super::McpList(std::sync::Arc::new(super::McpHub::new(Vec::new())));
        assert_eq!(list.risk(&serde_json::json!({})), oa_agent::Risk::Read);
        assert_eq!(
            list.risk(&serde_json::json!({"server": "notion"})),
            oa_agent::Risk::External
        );
        assert_ne!(
            list.approval_scope(&serde_json::json!({"server": "a"})),
            list.approval_scope(&serde_json::json!({"server": "b"}))
        );
        assert!(
            list.untrusted(),
            "tool descriptions are the server author's words"
        );
    }
}
