//! Setting up WeKnora for OctoAgent, once and again whenever something went missing: a local
//! account, the embedding model, the knowledge base (with PDFs read by the built-in converter),
//! the MCP endpoint, and OctoAgent's `extensions\mcp\weknora\server.json`.
//!
//! The state is `extensions\services\weknora\data\octoagent.json`, the same file
//! `tools/weknora/setup.py provision` wrote, saved after every step. Every run checks what the
//! state names still exists in WeKnora and creates only what does not: a second run makes no
//! change (and no `POST`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::http;

/// The knowledge base OctoAgent creates.
pub const KB_NAME: &str = "OctoAgent 知识库";
/// The account's e-mail address (a local account; WeKnora is reachable from this computer only).
pub const ACCOUNT_EMAIL: &str = "octoagent@localhost.test";
const TIMEOUT: Duration = Duration::from_secs(120);

/// Minutes without use after which the guard stops WeKnora (it uses about 240 MB while idle).
pub const IDLE_STOP_MIN: u32 = 20;

/// WeKnora's `service.toml`, as packaged: started when the agent first uses it (about two minutes
/// from cold), stopped after [`IDLE_STOP_MIN`] minutes without use.
#[must_use]
pub fn service_toml() -> String {
    format!(
        "# WeKnora Lite (Tencent, MIT): knowledge base with document parsing, keyword + vector search\n\
         # and an MCP server (Streamable HTTP) that OctoAgent uses. Only reachable from this computer.\n\
         name = \"weknora\"\n\
         description = \"WeKnora knowledge base at {url} (MCP: /mcp/<endpoint>)\"\n\
         command = \"WeKnora-lite.exe\"\n\
         env_file = \".env.lite\"\n\
         health = \"{url}/health\"\n\
         after = [\"embedding\"]\n\
         # Started when OctoAgent first uses it, stopped after {idle} minutes without use.\n\
         on_demand = true\n\
         idle_stop_min = {idle}\n\
         \n\
         [env]\n\
         NO_PROXY = \"127.0.0.1,localhost\"\n\
         # WeKnora refuses model addresses on this computer unless listed: the local embedding service.\n\
         SSRF_WHITELIST_EXTRA = \"127.0.0.1\"\n",
        url = crate::WEKNORA_URL,
        idle = IDLE_STOP_MIN,
    )
}

/// The local account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub username: String,
    pub email: String,
    pub password: String,
}

/// The MCP endpoint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub id: String,
    pub token: String,
}

/// `data\octoagent.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kb: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<Endpoint>,
    /// When the last full run succeeded (seconds since 1970).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provisioned_at: Option<i64>,
    /// The step that failed last, and why (cleared by a successful run).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl State {
    pub fn load(path: &Path) -> State {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::envfile::write_atomic(path, &text)
    }

    /// Whether everything is set up (the server file is checked separately).
    pub fn complete(&self) -> bool {
        self.account.is_some() && self.model.is_some() && self.kb.is_some() && self.endpoint.is_some()
    }
}

/// Where things are.
#[derive(Clone, Debug)]
pub struct Ctx {
    /// `extensions\services\weknora`.
    pub service_dir: PathBuf,
    /// `extensions\mcp`.
    pub mcp_dir: PathBuf,
    pub weknora_url: String,
    pub embed_health: String,
    pub embed_url: String,
    /// How long to wait for the services to answer.
    pub wait: Duration,
}

impl Ctx {
    /// The usual places under an install's `extensions` folder.
    pub fn under(extensions: &Path) -> Ctx {
        Ctx {
            service_dir: extensions.join("services").join("weknora"),
            mcp_dir: extensions.join("mcp"),
            weknora_url: crate::WEKNORA_URL.to_owned(),
            embed_health: crate::EMBED_HEALTH.to_owned(),
            embed_url: crate::EMBED_URL.to_owned(),
            wait: Duration::from_secs(600),
        }
    }

    pub fn state_path(&self) -> PathBuf {
        self.service_dir.join("data").join("octoagent.json")
    }

    pub fn server_json(&self) -> PathBuf {
        self.mcp_dir.join("weknora").join("server.json")
    }
}

/// A step of the set-up, for messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    OtherRun,
    WaitEmbedding,
    WaitWeknora,
    Account,
    Model,
    KnowledgeBase,
    ParserRules,
    McpEndpoint,
    ServerJson,
}

impl Step {
    pub fn as_str(self) -> &'static str {
        match self {
            Step::OtherRun => "waiting for another set-up to finish",
            Step::WaitEmbedding => "waiting for the embedding service",
            Step::WaitWeknora => "waiting for WeKnora",
            Step::Account => "the local account",
            Step::Model => "the embedding model",
            Step::KnowledgeBase => "the knowledge base",
            Step::ParserRules => "the PDF rule",
            Step::McpEndpoint => "the MCP endpoint",
            Step::ServerJson => "OctoAgent's server.json",
        }
    }
}

/// Why a set-up stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProvisionError {
    pub step: Step,
    pub message: String,
}

impl std::fmt::Display for ProvisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.step.as_str(), self.message)
    }
}

/// What a run changed (empty: everything was already there).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub created: Vec<&'static str>,
    pub server_json_written: bool,
}

fn fail(step: Step, message: impl Into<String>) -> ProvisionError {
    ProvisionError {
        step,
        message: message.into(),
    }
}

/// `data.id` (or `id`) of a WeKnora answer.
fn id_of(v: &Value) -> Option<String> {
    v.get("data")
        .and_then(|d| d.get("id"))
        .or_else(|| v.get("id"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn message_of(status: u16, v: &Value) -> String {
    let m = v
        .get("message")
        .or_else(|| v.get("error").and_then(|e| e.get("message")))
        .and_then(Value::as_str)
        .unwrap_or("");
    format!("HTTP {status} {m}").trim().to_owned()
}

/// Set WeKnora up for OctoAgent (see the module docs). The state is saved after every step.
#[allow(clippy::too_many_lines)] // one step after another, as the module docs list them
pub fn provision(ctx: &Ctx) -> Result<Report, ProvisionError> {
    let path = ctx.state_path();
    // The guard and the app's Set up / repair may start at once: one runs, the other waits and
    // then finds everything there (two would each register an account and the last to save
    // would keep the wrong one).
    let _lock = RunLock::take(path.with_extension("lock"), Instant::now() + ctx.wait)
        .map_err(|e| fail(Step::OtherRun, e))?;
    let mut state = State::load(&path);
    let result = run(ctx, &mut state);
    match &result {
        Ok(_) => {
            state.last_error = None;
            state.provisioned_at = Some(now());
        }
        Err(e) => state.last_error = Some(e.to_string()),
    }
    let _ = state.save(&path);
    result
}

/// A run older than this left its lock behind (it crashed); the lock is taken over.
const LOCK_STALE: Duration = Duration::from_secs(30 * 60);

/// One set-up at a time, across processes: a lock file made with `create_new`, removed when
/// the run ends.
struct RunLock(PathBuf);

impl RunLock {
    fn take(path: PathBuf, deadline: Instant) -> Result<RunLock, String> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(RunLock(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > LOCK_STALE);
                    if stale {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return Err(format!("{} is held by another set-up", path.display()));
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
    }
}

impl Drop for RunLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Whether WeKnora has what `path` names: `200` yes, another `4xx`-or-lower answer no. No
/// answer or a server error stops the step: a passing failure must never make a new model or
/// knowledge base and leave the user's indexed documents behind.
fn exists(answer: Result<(u16, Value), String>, step: Step) -> Result<bool, ProvisionError> {
    match answer {
        Ok((200, _)) => Ok(true),
        Ok((status, v)) if status >= 500 => Err(fail(step, message_of(status, &v))),
        Ok(_) => Ok(false),
        Err(e) => Err(fail(step, e)),
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
        .unwrap_or(0)
}

fn run(ctx: &Ctx, state: &mut State) -> Result<Report, ProvisionError> {
    let path = ctx.state_path();
    let save = |s: &State| s.save(&path).map_err(|e| fail(Step::Account, e));
    let base = ctx.weknora_url.as_str();
    let call = |method: &str, p: &str, body: Option<&Value>, token: Option<&str>| {
        http::request(base, method, p, body, token, TIMEOUT)
    };
    let mut report = Report::default();

    let deadline = Instant::now() + ctx.wait;
    if !http::wait_ok(&ctx.embed_health, deadline) {
        return Err(fail(
            Step::WaitEmbedding,
            format!("{} does not answer", ctx.embed_health),
        ));
    }
    if !http::wait_ok(&format!("{base}/health"), deadline) {
        return Err(fail(Step::WaitWeknora, format!("{base}/health does not answer")));
    }

    // ── the account ──
    if state.account.is_none() {
        let account = Account {
            username: "octoagent".into(),
            email: ACCOUNT_EMAIL.into(),
            password: account_password(),
        };
        let (status, v) = call(
            "POST",
            "/api/v1/auth/register",
            Some(
                &json!({"username": account.username, "email": account.email, "password": account.password}),
            ),
            None,
        )
        .map_err(|e| fail(Step::Account, e))?;
        if !(200..300).contains(&status) {
            return Err(fail(
                Step::Account,
                format!(
                    "{} (an account from an earlier set-up may exist: reset the knowledge base service)",
                    message_of(status, &v)
                ),
            ));
        }
        state.account = Some(account);
        report.created.push("account");
        save(state)?;
    }
    let account = state.account.clone().unwrap_or_default();
    let (status, v) = call(
        "POST",
        "/api/v1/auth/login",
        Some(&json!({"email": account.email, "password": account.password})),
        None,
    )
    .map_err(|e| fail(Step::Account, e))?;
    let token = v
        .get("token")
        .or_else(|| v.get("data").and_then(|d| d.get("token")))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| fail(Step::Account, format!("login: {}", message_of(status, &v))))?;
    let token = Some(token.as_str());

    // ── the embedding model ──
    let model_there = match &state.model {
        Some(id) => exists(
            call("GET", &format!("/api/v1/models/{id}"), None, token),
            Step::Model,
        )?,
        None => false,
    };
    if !model_there {
        let (status, v) = call(
            "POST",
            "/api/v1/models",
            Some(&json!({
                "name": crate::EMBED_MODEL, "display_name": "bge-m3（本机）", "type": "Embedding",
                "source": "remote", "description": "OctoAgent local embedding service",
                "parameters": {"base_url": ctx.embed_url, "api_key": "local", "provider": "generic",
                               "embedding_parameters": {"dimension": crate::EMBED_DIMENSION}}
            })),
            token,
        )
        .map_err(|e| fail(Step::Model, e))?;
        state.model = Some(id_of(&v).ok_or_else(|| fail(Step::Model, message_of(status, &v)))?);
        // A new model means the old knowledge base (if any) points at nothing.
        if state.kb.is_some() {
            state.kb = None;
            state.endpoint = None;
        }
        report.created.push("model");
        save(state)?;
    }

    // ── the knowledge base ──
    let kb_there = match &state.kb {
        Some(id) => exists(
            call("GET", &format!("/api/v1/knowledge-bases/{id}"), None, token),
            Step::KnowledgeBase,
        )?,
        None => false,
    };
    if !kb_there {
        let (status, v) = call(
            "POST",
            "/api/v1/knowledge-bases",
            Some(&json!({
                "name": KB_NAME, "description": "OctoAgent 的增强知识库（WeKnora）",
                "embedding_model_id": state.model,
                "indexing_strategy": {"vector_enabled": true, "keyword_enabled": true, "wiki_enabled": false, "graph_enabled": false}
            })),
            token,
        )
        .map_err(|e| fail(Step::KnowledgeBase, e))?;
        state.kb = Some(id_of(&v).ok_or_else(|| fail(Step::KnowledgeBase, message_of(status, &v)))?);
        state.endpoint = None;
        report.created.push("knowledge base");
        save(state)?;
    }
    let kb_id = state.kb.clone().unwrap_or_default();

    // ── PDFs through the converter built into WeKnora-lite (no Python DocReader here) ──
    let (status, v) = call("GET", &format!("/api/v1/knowledge-bases/{kb_id}"), None, token)
        .map_err(|e| fail(Step::ParserRules, e))?;
    if status == 200 {
        let kb = v.get("data").cloned().unwrap_or_default();
        let mut chunking = kb.get("chunking_config").cloned().unwrap_or_else(|| json!({}));
        let rule = json!({"file_types": ["pdf"], "engine": "anydoc"});
        let rules: Vec<Value> = chunking
            .get("parser_engine_rules")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if !rules.contains(&rule) {
            let mut kept: Vec<Value> = rules
                .into_iter()
                .filter(|r| {
                    !r.get("file_types")
                        .and_then(Value::as_array)
                        .is_some_and(|t| t.iter().any(|x| x == "pdf"))
                })
                .collect();
            kept.push(rule);
            chunking["parser_engine_rules"] = Value::Array(kept);
            let (status, v) = call(
                "PUT",
                &format!("/api/v1/knowledge-bases/{kb_id}"),
                Some(&json!({
                    "name": kb.get("name").cloned().unwrap_or_else(|| json!(KB_NAME)),
                    "description": kb.get("description").cloned().unwrap_or_else(|| json!("")),
                    "config": {"chunking_config": chunking,
                               "image_processing_config": kb.get("image_processing_config").cloned().unwrap_or_else(|| json!({}))}
                })),
                token,
            )
            .map_err(|e| fail(Step::ParserRules, e))?;
            if status != 200 {
                return Err(fail(Step::ParserRules, message_of(status, &v)));
            }
            report.created.push("pdf rule");
        }
    }

    // ── the MCP endpoint ──
    let endpoint_there = match &state.endpoint {
        Some(ep) => match call("GET", "/api/v1/mcp-endpoints", None, token) {
            // Present anywhere in the list (whatever shape the list has).
            Ok((200, v)) => v.to_string().contains(&format!("\"{}\"", ep.id)),
            // The list could not be read: keep what the state says rather than make another.
            _ => true,
        },
        None => false,
    };
    if !endpoint_there {
        let (status, v) = call(
            "POST",
            "/api/v1/mcp-endpoints",
            Some(&json!({"name": "octoagent", "description": "OctoAgent", "knowledge_base_ids": [kb_id]})),
            token,
        )
        .map_err(|e| fail(Step::McpEndpoint, e))?;
        let d = v.get("data").cloned().unwrap_or_default();
        let (Some(id), Some(tok)) = (
            d.get("id").and_then(Value::as_str),
            d.get("token").and_then(Value::as_str),
        ) else {
            return Err(fail(Step::McpEndpoint, message_of(status, &v)));
        };
        state.endpoint = Some(Endpoint {
            id: id.to_owned(),
            token: tok.to_owned(),
        });
        report.created.push("mcp endpoint");
        save(state)?;
    }

    // ── OctoAgent: WeKnora as an MCP server ──
    let ep = state.endpoint.clone().unwrap_or_default();
    let server = serde_json::to_string_pretty(&json!({
        "name": "weknora", "type": "http", "url": format!("{base}/mcp/{}", ep.id),
        "headers": {"Authorization": format!("Bearer {}", ep.token)}
    }))
    .unwrap_or_default()
        + "\n";
    let target = ctx.server_json();
    if std::fs::read_to_string(&target).ok().as_deref() != Some(server.as_str()) {
        crate::envfile::write_atomic(&target, &server).map_err(|e| fail(Step::ServerJson, e))?;
        report.server_json_written = true;
    }
    Ok(report)
}

/// A password WeKnora takes: 8 to 32 characters with a letter and a digit. 36 hex digits were
/// refused (HTTP 400, code 1010), so set-up never got past the account (2026-10-18).
fn account_password() -> String {
    format!("Oa1{}", crate::random_hex(12))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_account_password_meets_weknoras_rules() {
        let p = super::account_password();
        assert!((8..=32).contains(&p.len()), "{p}");
        assert!(p.chars().any(|c| c.is_ascii_alphabetic()), "{p}");
        assert!(p.chars().any(|c| c.is_ascii_digit()), "{p}");
        assert_ne!(p, super::account_password());
    }

    use super::*;

    #[test]
    fn weknora_starts_when_needed_and_stops_when_idle() {
        let t = service_toml();
        let m: toml::Table = toml::from_str(&t).unwrap_or_else(|e| panic!("{e}: {t}"));
        assert_eq!(m["command"].as_str(), Some("WeKnora-lite.exe"));
        assert_eq!(m["health"].as_str(), Some("http://127.0.0.1:8080/health"));
        assert_eq!(m["on_demand"].as_bool(), Some(true));
        assert_eq!(m["idle_stop_min"].as_integer(), Some(20));
        assert_eq!(m["env"]["SSRF_WHITELIST_EXTRA"].as_str(), Some("127.0.0.1"));
    }
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    /// A fake WeKnora (and embedding health) on one port: answers by route, records requests.
    struct Fake {
        port: u16,
        log: Arc<Mutex<Vec<String>>>,
        stop: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Fake {
        fn start(existing: Arc<Mutex<Vec<String>>>) -> Fake {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().expect("addr").port();
            listener.set_nonblocking(true).expect("nb");
            let log: Arc<Mutex<Vec<String>>> = Arc::default();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (log2, stop2) = (Arc::clone(&log), Arc::clone(&stop));
            std::thread::spawn(move || {
                while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
                    let Ok((mut s, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    let _ = s.set_nonblocking(false);
                    let mut buf = vec![0u8; 16384];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let line = req.lines().next().unwrap_or("").to_owned();
                    let route: Vec<&str> = line.split_whitespace().take(2).collect();
                    let (method, path) = (
                        route.first().copied().unwrap_or(""),
                        route.get(1).copied().unwrap_or(""),
                    );
                    log2.lock().expect("log").push(format!("{method} {path}"));
                    // What a real WeKnora would have after this request.
                    let made = match (method, path) {
                        ("POST", "/api/v1/models") => Some("m1"),
                        ("POST", "/api/v1/knowledge-bases") => Some("kb1"),
                        ("POST", "/api/v1/mcp-endpoints") => Some("ep1"),
                        ("PUT", _) => Some("rule"),
                        _ => None,
                    };
                    if let Some(id) = made {
                        existing.lock().expect("existing").push(id.to_owned());
                    }
                    let known = existing.lock().expect("existing").clone();
                    let (status, body): (u16, String) = match (method, path) {
                        ("GET", "/health") => (200, "{}".into()),
                        ("POST", "/api/v1/auth/register") => (200, "{}".into()),
                        ("POST", "/api/v1/auth/login") => (200, r#"{"token":"T"}"#.into()),
                        ("POST", "/api/v1/models") => (201, r#"{"data":{"id":"m1"}}"#.into()),
                        ("POST", "/api/v1/knowledge-bases") => (201, r#"{"data":{"id":"kb1"}}"#.into()),
                        ("POST", "/api/v1/mcp-endpoints") => {
                            (201, r#"{"data":{"id":"ep1","token":"secret"}}"#.into())
                        }
                        ("GET", "/api/v1/mcp-endpoints") => {
                            if known.iter().any(|k| k == "ep1") {
                                (200, r#"{"data":[{"id":"ep1"}]}"#.into())
                            } else {
                                (200, r#"{"data":[]}"#.into())
                            }
                        }
                        ("GET", p)
                            if p.starts_with("/api/v1/models/") && known.iter().any(|k| k == "down") =>
                        {
                            (503, "{}".into())
                        }
                        ("GET", p) if p.starts_with("/api/v1/models/") => {
                            if known.iter().any(|k| p.ends_with(k.as_str())) {
                                (200, "{}".into())
                            } else {
                                (404, "{}".into())
                            }
                        }
                        ("GET", p) if p.starts_with("/api/v1/knowledge-bases/") => {
                            if known.iter().any(|k| p.ends_with(k.as_str())) {
                                let rules = if known.iter().any(|k| k == "rule") {
                                    r#"[{"file_types":["pdf"],"engine":"anydoc"}]"#
                                } else {
                                    "[]"
                                };
                                (
                                    200,
                                    format!(
                                        r#"{{"data":{{"name":"kb","chunking_config":{{"parser_engine_rules":{rules}}}}}}}"#
                                    ),
                                )
                            } else {
                                (404, "{}".into())
                            }
                        }
                        ("PUT", _) => (200, "{}".into()),
                        _ => (404, "{}".into()),
                    };
                    // Chunked, as gin answers larger bodies.
                    let _ = write!(
                        s,
                        "HTTP/1.1 {status} X\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                        body.len()
                    );
                }
            });
            Fake { port, log, stop }
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn a_passing_failure_never_replaces_the_model_or_the_knowledge_base() {
        let existing: Arc<Mutex<Vec<String>>> = Arc::default();
        let fake = Fake::start(Arc::clone(&existing));
        let tmp = tempfile::tempdir().expect("tmp");
        let base = format!("http://127.0.0.1:{}", fake.port);
        let ctx = Ctx {
            service_dir: tmp.path().join("services").join("weknora"),
            mcp_dir: tmp.path().join("mcp"),
            weknora_url: base.clone(),
            embed_health: format!("{base}/health"),
            embed_url: crate::EMBED_URL.into(),
            wait: Duration::from_secs(5),
        };
        provision(&ctx).expect("first run");
        existing.lock().expect("existing").push("down".into());
        let e = provision(&ctx).expect_err("the model lookup fails");
        assert_eq!(e.step, Step::Model, "{e}");
        let state = State::load(&ctx.state_path());
        assert_eq!(
            (state.model.as_deref(), state.kb.as_deref()),
            (Some("m1"), Some("kb1")),
            "kept"
        );
        assert!(
            !fake
                .log
                .lock()
                .expect("log")
                .iter()
                .filter(|l| *l == "POST /api/v1/knowledge-bases")
                .nth(1)
                .is_some(),
            "no second knowledge base"
        );
        assert!(
            !ctx.state_path().with_extension("lock").exists(),
            "the lock is released"
        );
    }

    #[test]
    fn a_second_set_up_waits_for_the_first() {
        let tmp = tempfile::tempdir().expect("tmp");
        let path = tmp.path().join("octoagent.lock");
        let held = RunLock::take(path.clone(), Instant::now()).expect("first");
        assert!(RunLock::take(path.clone(), Instant::now() + Duration::from_millis(600)).is_err());
        drop(held);
        assert!(RunLock::take(path, Instant::now()).is_ok(), "free again");
    }

    #[test]
    fn a_first_run_creates_everything_and_a_second_changes_nothing() {
        let existing: Arc<Mutex<Vec<String>>> = Arc::default();
        let fake = Fake::start(Arc::clone(&existing));
        let tmp = tempfile::tempdir().expect("tmp");
        let base = format!("http://127.0.0.1:{}", fake.port);
        let ctx = Ctx {
            service_dir: tmp.path().join("services").join("weknora"),
            mcp_dir: tmp.path().join("mcp"),
            weknora_url: base.clone(),
            embed_health: format!("{base}/health"),
            embed_url: crate::EMBED_URL.into(),
            wait: Duration::from_secs(5),
        };
        let first = provision(&ctx).expect("first run");
        assert_eq!(
            first.created,
            ["account", "model", "knowledge base", "pdf rule", "mcp endpoint"],
            "{first:?}"
        );
        assert!(first.server_json_written);
        let server = std::fs::read_to_string(ctx.server_json()).expect("server.json");
        assert!(
            server.contains(&format!("{base}/mcp/ep1")) && server.contains("Bearer secret"),
            "{server}"
        );
        let state = State::load(&ctx.state_path());
        assert!(state.complete() && state.last_error.is_none() && state.provisioned_at.is_some());
        // WeKnora now has them all.
        existing
            .lock()
            .expect("e")
            .extend(["m1", "kb1", "ep1", "rule"].map(String::from));
        fake.log.lock().expect("log").clear();
        let second = provision(&ctx).expect("second run");
        assert_eq!(second, Report::default(), "nothing to do");
        let posts = fake
            .log
            .lock()
            .expect("log")
            .iter()
            .filter(|l| l.starts_with("POST") && !l.contains("/auth/login"))
            .count();
        assert_eq!(posts, 0, "{:?}", fake.log.lock().expect("log"));
    }

    #[test]
    fn a_knowledge_base_deleted_in_weknora_is_made_again_with_its_endpoint() {
        let existing: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec!["m1".into()]));
        let fake = Fake::start(Arc::clone(&existing));
        let tmp = tempfile::tempdir().expect("tmp");
        let base = format!("http://127.0.0.1:{}", fake.port);
        let ctx = Ctx {
            service_dir: tmp.path().join("weknora"),
            mcp_dir: tmp.path().join("mcp"),
            weknora_url: base.clone(),
            embed_health: format!("{base}/health"),
            embed_url: crate::EMBED_URL.into(),
            wait: Duration::from_secs(5),
        };
        State {
            account: Some(Account {
                username: "octoagent".into(),
                email: ACCOUNT_EMAIL.into(),
                password: "p".into(),
            }),
            model: Some("m1".into()),
            kb: Some("gone".into()),
            endpoint: Some(Endpoint {
                id: "old".into(),
                token: "t".into(),
            }),
            ..State::default()
        }
        .save(&ctx.state_path())
        .expect("state");
        let r = provision(&ctx).expect("run");
        assert_eq!(r.created, ["knowledge base", "pdf rule", "mcp endpoint"], "{r:?}");
        assert_eq!(State::load(&ctx.state_path()).kb.as_deref(), Some("kb1"));
    }

    #[test]
    fn services_that_do_not_answer_are_named_in_the_error() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ctx = Ctx {
            service_dir: tmp.path().join("weknora"),
            mcp_dir: tmp.path().join("mcp"),
            weknora_url: "http://127.0.0.1:9".into(),
            embed_health: "http://127.0.0.1:9/health".into(),
            embed_url: crate::EMBED_URL.into(),
            wait: Duration::from_millis(10),
        };
        let e = provision(&ctx).unwrap_err();
        assert_eq!(e.step, Step::WaitEmbedding);
        assert!(
            State::load(&ctx.state_path()).last_error.is_some(),
            "the failure is kept for Manage"
        );
    }

    #[test]
    fn the_setup_py_state_file_is_read() {
        let text = r#"{"account":{"username":"octoagent","email":"octoagent@localhost.test","password":"x"},"model":"m","kb":"k","endpoint":{"id":"e","token":"t"}}"#;
        let s: State = serde_json::from_str(text).expect("state");
        assert!(s.complete());
    }

    /// Against the services of an installed OctoAgent (`OA_INSTALL_DIR`, running): an install set
    /// up by `setup.py provision` needs nothing new, and the MCP endpoint answers.
    #[test]
    #[ignore = "needs WeKnora and the embedding service running from OA_INSTALL_DIR"]
    fn live_provision_against_installed_services() {
        let dir = std::env::var("OA_INSTALL_DIR").expect("OA_INSTALL_DIR");
        let tmp = tempfile::tempdir().expect("tmp");
        let mut ctx = Ctx::under(&std::path::Path::new(&dir).join("extensions"));
        ctx.mcp_dir = tmp.path().to_path_buf();
        ctx.wait = Duration::from_secs(300);
        let report = provision(&ctx).unwrap_or_else(|e| panic!("{e}"));
        assert!(report.created.is_empty(), "already set up: {report:?}");
        let server: Value =
            serde_json::from_str(&std::fs::read_to_string(ctx.server_json()).expect("server.json"))
                .expect("json");
        let url = server["url"].as_str().expect("url");
        let token = server["headers"]["Authorization"]
            .as_str()
            .expect("auth")
            .trim_start_matches("Bearer ");
        let (base, path) = http::split_url(url);
        let (status, _) = http::request(&base, "POST", &path,
            Some(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}})),
            Some(token), Duration::from_secs(30)).expect("mcp");
        // 401 would be a wrong token, 404 an unknown endpoint (a strict server may want more Accept types).
        assert!(
            status != 401 && status != 404,
            "the MCP endpoint answers: {status}"
        );
    }
}
