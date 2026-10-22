//! Office programs beyond Word / Excel / PowerPoint: OneNote, Outlook (classic), Access,
//! Publisher, Project and Visio (§11.7).
//!
//! These programs do not fit the `document.*` contract (a notebook, a mailbox or a database is not
//! a document with paragraphs), so each gets its own small tool set — `onenote.*`, `outlook.*`,
//! `access.*`, `publisher.*`, `project.*`, `visio.*` — modelled on the mature MCP servers for the
//! same programs (see docs/调研-Office扩展应用-2026-09-30.md). The app registers a program's tools
//! only when the program is installed (`oa_platform_windows::installed`).
//!
//! All calls run on one STA thread of their own ([`AppHost`]), separate from the Word / Excel /
//! PowerPoint workers, and every tool is a row in a table ([`Spec`]): a name, a JSON schema, a risk
//! and a function that runs on that thread with the program's `Application` object.
//!
//! What is attached to:
//! - OneNote, Outlook, Project, Visio, Publisher: the running instance if there is one (the user's
//!   notebooks, mailbox, plan or drawing are the point), otherwise a new one that is made visible
//!   — nothing is ever quit, the program stays the user's;
//! - Access: always a private hidden instance, used only for its database engine (`DBEngine`), so
//!   a database the user has open in Access is never switched or closed. Each call opens the
//!   database file and closes it again.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use oa_office::OfficeError;
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::dispatch::{Arg, Dispatch, Out};
use crate::session::StaState;
use crate::sta::StaWorker;

pub(crate) mod access;
#[cfg(test)]
mod live_tests;
pub(crate) mod onenote;
pub(crate) mod outlook;
pub(crate) mod project;
pub(crate) mod publisher;
pub(crate) mod publisher_edit;
#[cfg(test)]
mod publisher_live;
pub(crate) mod visio;
pub(crate) mod visio_more;

/// A program with its own tool set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ExtApp {
    OneNote,
    /// Classic Outlook. The new Outlook for Windows has no object model.
    Outlook,
    Access,
    Publisher,
    Project,
    Visio,
}

impl ExtApp {
    /// Every program, in tile order.
    pub const ALL: [ExtApp; 6] = [
        ExtApp::OneNote,
        ExtApp::Outlook,
        ExtApp::Access,
        ExtApp::Publisher,
        ExtApp::Project,
        ExtApp::Visio,
    ];

    /// Automation ProgID.
    pub fn prog_id(self) -> &'static str {
        match self {
            ExtApp::OneNote => "OneNote.Application",
            ExtApp::Outlook => "Outlook.Application",
            ExtApp::Access => "Access.Application",
            ExtApp::Publisher => "Publisher.Application",
            ExtApp::Project => "MSProject.Application",
            ExtApp::Visio => "Visio.Application",
        }
    }

    /// Tile id and tool namespace.
    pub fn key(self) -> &'static str {
        match self {
            ExtApp::OneNote => "onenote",
            ExtApp::Outlook => "outlook",
            ExtApp::Access => "access",
            ExtApp::Publisher => "publisher",
            ExtApp::Project => "project",
            ExtApp::Visio => "visio",
        }
    }

    /// Product name (not translated).
    pub fn name(self) -> &'static str {
        match self {
            ExtApp::OneNote => "OneNote",
            ExtApp::Outlook => "Outlook",
            ExtApp::Access => "Access",
            ExtApp::Publisher => "Publisher",
            ExtApp::Project => "Project",
            ExtApp::Visio => "Visio",
        }
    }

    /// From a tile id.
    pub fn from_key(key: &str) -> Option<ExtApp> {
        ExtApp::ALL.into_iter().find(|a| a.key() == key)
    }

    /// Names of this program's tools, in the order they are offered.
    pub fn tool_names(self) -> Vec<&'static str> {
        self.specs().iter().map(|s| s.name).collect()
    }

    fn specs(self) -> &'static [Spec] {
        match self {
            ExtApp::OneNote => onenote::SPECS,
            ExtApp::Outlook => outlook::SPECS,
            ExtApp::Access => access::SPECS,
            ExtApp::Publisher => publisher::SPECS,
            ExtApp::Project => project::SPECS,
            ExtApp::Visio => visio::SPECS,
        }
    }

    /// When the model is offered these tools: mail and databases are sources for any document;
    /// the document programs only when the panel is not docked to Word / Excel / PowerPoint (their
    /// own windows count as "other"), so the tool list stays short while editing there.
    pub fn mask(self) -> AppMask {
        match self {
            ExtApp::Outlook | ExtApp::Access => AppMask::ALWAYS,
            ExtApp::OneNote | ExtApp::Publisher | ExtApp::Project | ExtApp::Visio => AppMask::OTHER,
        }
    }

    /// The program's one-line lead in the skill index.
    fn lead(self) -> &'static str {
        match self {
            ExtApp::OneNote => {
                "OneNote notebooks: onenote.list finds sections and pages, then read, search or write them"
            }
            ExtApp::Outlook => {
                "Outlook mail, calendar and contacts: drafts are written with outlook.draft_mail; sending is a separate outlook.send_mail the user approves"
            }
            ExtApp::Access => {
                "Access databases (.accdb/.mdb): access.query runs SELECT only, access.execute makes changes"
            }
            ExtApp::Publisher => {
                "Publisher publications: positions and sizes in points from the page's top-left; format_text sets font, size, colour and alignment"
            }
            ExtApp::Project => "Project plans: tasks and resources of the active plan",
            ExtApp::Visio => {
                "Visio drawings: visio.draw_diagram draws a whole flowchart or org chart from nodes and edges in one call"
            }
        }
    }

    /// What the skill index tells the model about this program's tools: a lead, then every tool
    /// name, generated from the tool table so no tool can be left out of the index.
    pub fn skill_line(self) -> String {
        format!("{} - tools: {}", self.lead(), self.tool_names().join(", "))
    }
}

/// What a tool function hands back: the JSON for the model, and an item count for the step card.
pub(crate) struct Done {
    pub(crate) content: Value,
    pub(crate) count: Option<usize>,
}

impl Done {
    pub(crate) fn new(content: Value) -> Self {
        Self { content, count: None }
    }

    pub(crate) fn counted(content: Value, count: usize) -> Self {
        Self {
            content,
            count: Some(count),
        }
    }
}

/// Runs on the STA thread with the program's `Application` object.
pub(crate) type RunFn = fn(&Dispatch, &Value) -> Result<Done, OfficeError>;

/// One tool, as data.
pub(crate) struct Spec {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    pub(crate) schema: fn() -> Value,
    /// The argument check before the approval (`check_of::<Args>`: the arguments parse).
    pub(crate) check: fn(&Value) -> Result<(), OfficeError>,
    pub(crate) risk: fn(&Value) -> Risk,
    /// English msgid of the step-card title (translated when shown).
    pub(crate) title: &'static str,
    pub(crate) run: RunFn,
    /// Output carries text from outside the user's control (mail, shared notebooks).
    pub(crate) untrusted: bool,
}

/// JSON schema of an args type (normalized: an object schema, without `$schema` or `title`).
pub(crate) fn schema_of<T: schemars::JsonSchema>() -> Value {
    oa_agent::args::schema_of::<T>()
}

/// A [`Spec::check`]: the arguments parse as `T`, as the tool's run will parse them.
pub(crate) fn check_of<T: DeserializeOwned>(v: &Value) -> Result<(), OfficeError> {
    args::<T>(v).map(drop)
}

/// Risk that does not depend on the arguments.
pub(crate) fn read(_: &Value) -> Risk {
    Risk::Read
}
pub(crate) fn edit(_: &Value) -> Risk {
    Risk::EditDoc
}
pub(crate) fn save(_: &Value) -> Risk {
    Risk::SaveFile
}
pub(crate) fn destructive(_: &Value) -> Risk {
    Risk::Destructive
}

/// Parse tool arguments, naming the problem and where it is for the model (the shared toolkit:
/// strict first, then with objects sent as JSON strings decoded).
pub(crate) fn args<T: DeserializeOwned>(v: &Value) -> Result<T, OfficeError> {
    oa_agent::args::parse::<T>(v.clone()).map_err(|e| match e {
        ToolError::InvalidArgs(m) => {
            OfficeError::InvalidArgument(format!("{m}. Check field names and values against the schema."))
        }
        other => OfficeError::InvalidArgument(other.to_string()),
    })
}

// ---- small object-model helpers shared by the programs -------------------------------------

/// `obj.Item(i)` as an object; `None` for an empty slot (Project's blank task rows).
pub(crate) fn item(collection: &Dispatch, index: Arg<'_>) -> Result<Option<Dispatch>, OfficeError> {
    Ok(match collection.call("Item", &[index])? {
        Out::Object(d) => Some(d),
        Out::Value(_) => None,
    })
}

/// A property as display text: strings as they are, numbers without a trailing `.0`.
pub(crate) fn text_of(d: &Dispatch, name: &str) -> Result<String, OfficeError> {
    Ok(match d.val(name)? {
        Value::String(s) => s,
        Value::Null => String::new(),
        Value::Number(n) => n.as_i64().map_or_else(|| n.to_string(), |i| i.to_string()),
        other => other.to_string(),
    })
}

/// A property that some versions lack: `None` instead of an error.
pub(crate) fn optional(d: &Dispatch, name: &str) -> Option<Value> {
    d.val(name).ok()
}

/// A count the model gave (or its default), checked against its range: refused with the range,
/// never clamped into it.
pub(crate) fn count_in(
    name: &str,
    value: Option<u32>,
    default: u32,
    min: u32,
    max: u32,
) -> Result<u32, OfficeError> {
    let v = value.unwrap_or(default);
    if (min..=max).contains(&v) {
        Ok(v)
    } else {
        Err(OfficeError::InvalidArgument(format!(
            "{name} {v} is out of range: {min}-{max}"
        )))
    }
}

/// A measurement the model gave, checked against its range (`unit` names it in the message).
pub(crate) fn number_in(name: &str, value: f64, min: f64, max: f64, unit: &str) -> Result<f64, OfficeError> {
    if value.is_finite() && (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(OfficeError::InvalidArgument(format!(
            "{name} {value} {unit} is out of range: {min}-{max} {unit}"
        )))
    }
}

/// Cap text for the model, on a character boundary, saying so when it was cut.
pub(crate) fn cap(text: &str, max_chars: usize) -> (String, bool) {
    match text.char_indices().nth(max_chars) {
        Some((i, _)) => (text[..i].to_owned(), true),
        None => (text.to_owned(), false),
    }
}

/// OLE Automation date (days since 1899-12-30, time as the fraction) → `YYYY-MM-DD HH:MM`, in the
/// program's local time as Office stores it. Negative dates (before 1899) and the Outlook "none"
/// date 4501-01-01 come back empty.
pub(crate) fn ole_date(v: &Value) -> String {
    let Some(days) = v.as_f64() else {
        return v.as_str().unwrap_or_default().to_owned();
    };
    if !(0.0..949_998.0).contains(&days) {
        return String::new();
    }
    // Round to the minute first so 23:59:59.9 does not print as 23:59 of the wrong day.
    let total_min = (days * 1440.0).round() as i64;
    let (day, min) = (total_min.div_euclid(1440), total_min.rem_euclid(1440));
    // 1899-12-30 is day 0; civil-from-days on the 1970 epoch (day 25569).
    let z = day - 25_569 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    if y >= 4501 {
        return String::new();
    }
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", min / 60, min % 60)
}

/// Checks a date the model wrote (`YYYY-MM-DD` or `YYYY-MM-DD HH:MM`) and returns it in the form
/// Office parses in every locale.
pub(crate) fn check_date(s: &str) -> Result<String, OfficeError> {
    let s = s.trim().replace('T', " ");
    let bad = || {
        OfficeError::InvalidArgument(format!(
            "date '{s}' must look like 2026-10-01 or 2026-10-01 09:30"
        ))
    };
    let (date, time) = s
        .split_once(' ')
        .map_or((s.as_str(), None), |(d, t)| (d, Some(t.trim())));
    let parts: Vec<&str> = date.split('-').collect();
    let [y, m, d] = parts.as_slice() else {
        return Err(bad());
    };
    let (y, m, d): (u32, u32, u32) = (
        y.parse().map_err(|_| bad())?,
        m.parse().map_err(|_| bad())?,
        d.parse().map_err(|_| bad())?,
    );
    if !(1900..=4000).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(bad());
    }
    let time = match time {
        None | Some("") => "00:00".to_owned(),
        Some(t) => {
            let hm: Vec<&str> = t.split(':').collect();
            let (h, mi): (u32, u32) = match hm.as_slice() {
                [h, mi] | [h, mi, _] => (h.parse().map_err(|_| bad())?, mi.parse().map_err(|_| bad())?),
                _ => return Err(bad()),
            };
            if h > 23 || mi > 59 {
                return Err(bad());
            }
            format!("{h:02}:{mi:02}")
        }
    };
    Ok(format!("{y:04}-{m:02}-{d:02} {time}"))
}

/// An absolute Windows path the model gave for a file to create or open.
pub(crate) fn check_path(p: &str, extensions: &[&str]) -> Result<String, OfficeError> {
    let path = std::path::Path::new(p.trim());
    if !path.is_absolute() {
        return Err(OfficeError::InvalidArgument(format!(
            "path '{p}' must be absolute: put the file in the user's Desktop or Documents folder named in the system prompt (…\\file.{})",
            extensions.first().copied().unwrap_or("ext")
        )));
    }
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !extensions.is_empty() && !extensions.contains(&ext.as_str()) {
        return Err(OfficeError::InvalidArgument(format!(
            "path '{p}' must end in .{}",
            extensions.join(" / .")
        )));
    }
    Ok(path.display().to_string())
}

// ---- the STA host --------------------------------------------------------------------------

thread_local! {
    /// The run control of the tool running on this STA thread.
    static CONTROL: std::cell::RefCell<Option<oa_office::RunControl>> = const { std::cell::RefCell::new(None) };
}

/// Whether the user cancelled the step the running tool belongs to (checked between the pieces
/// of a long tool, such as the operations of `publisher.edit`).
pub(crate) fn cancelled() -> bool {
    CONTROL.with(|c| {
        c.borrow()
            .as_ref()
            .is_some_and(oa_office::RunControl::is_cancelled)
    })
}

/// A file a tool writes must lie in a folder the agent may touch (`security.allowed_dirs` and the
/// Desktop in the foreground, the output folder in the background) — the policy the document and
/// file tools follow. With no folders configured (tests) nothing is refused.
fn check_write_path(ctx: &ToolContext, path: &str) -> Result<(), ToolError> {
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    match ctx.mode {
        oa_agent::WorkMode::Background => {
            roots.extend(ctx.output_dir.iter().map(|d| d.as_path().to_path_buf()))
        }
        oa_agent::WorkMode::Foreground => {
            roots.extend(ctx.allowed_dirs.iter().cloned());
            if !roots.is_empty()
                && let Some(home) = std::env::var_os("USERPROFILE")
            {
                roots.push(std::path::Path::new(&home).join("Desktop"));
            }
        }
    }
    path_in_roots(&roots, path).map_err(ToolError::InvalidArgs)
}

/// Whether `path` lies inside one of `roots` (case-insensitive, no `..`); no roots allow all.
fn path_in_roots(roots: &[std::path::PathBuf], path: &str) -> Result<(), String> {
    if roots.is_empty() {
        return Ok(());
    }
    let norm = |p: &std::path::Path| p.to_string_lossy().to_lowercase().replace('/', "\\");
    let target = norm(std::path::Path::new(path.trim()));
    if target.split('\\').any(|s| s == "..") {
        return Err(format!("“{path}”: `..` is not allowed in paths"));
    }
    let inside = roots.iter().any(|r| {
        let r = norm(r);
        let r = r.trim_end_matches('\\');
        target == r || target.starts_with(&format!("{r}\\"))
    });
    if inside {
        Ok(())
    } else {
        Err(format!(
            "“{path}” is outside the folders the agent may write to: {}",
            roots
                .iter()
                .map(|r| r.display().to_string())
                .collect::<Vec<_>>()
                .join("; ")
        ))
    }
}

/// The STA thread every app tool runs on, started on first use.
pub struct AppHost {
    worker: Mutex<Option<StaWorker>>,
    timeout_ms: u32,
}

/// How long a tool waits for its program before giving up (cold starts of Project or Visio take
/// a while; the message filter already retries "busy" answers inside this).
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

impl AppHost {
    /// `timeout_ms`: how long a busy program is retried (`office.com_timeout_s`).
    pub fn new(timeout_ms: u32) -> Arc<Self> {
        Arc::new(Self {
            worker: Mutex::new(None),
            timeout_ms,
        })
    }

    /// Queue `job` on the STA thread; the answer comes back through the returned channel.
    fn submit<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut StaState) -> Result<T, OfficeError> + Send + 'static,
    ) -> tokio::sync::oneshot::Receiver<Result<T, OfficeError>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut slot = self.worker.lock();
        if slot.is_none() {
            match StaWorker::spawn("oa-office-apps".into(), self.timeout_ms) {
                Ok(w) => *slot = Some(w),
                Err(e) => {
                    let _ = tx.send(Err(OfficeError::Com(format!("cannot start the COM thread: {e}"))));
                    return rx;
                }
            }
        }
        let tx = Arc::new(Mutex::new(Some(tx)));
        let reply = Arc::clone(&tx);
        let sent = slot.as_ref().is_some_and(|w| {
            w.run(Box::new(move |st| {
                let result = job(st);
                if let Some(tx) = reply.lock().take() {
                    let _ = tx.send(result);
                }
            }))
        });
        if !sent {
            // The thread is gone (it only stops when dropped, so this is a crash): start over next time.
            *slot = None;
            if let Some(tx) = tx.lock().take() {
                let _ = tx.send(Err(OfficeError::Disconnected));
            }
        }
        rx
    }

    /// Run a tool function against `app`, reconnecting once when the program was closed since.
    fn call(
        &self,
        app: ExtApp,
        run: RunFn,
        args: Value,
    ) -> tokio::sync::oneshot::Receiver<Result<Done, OfficeError>> {
        self.call_with(app, run, args, None)
    }

    /// [`AppHost::call`] with the step's run control: long tools ([`cancelled`]) stop between
    /// their pieces when the user cancels.
    fn call_with(
        &self,
        app: ExtApp,
        run: RunFn,
        args: Value,
        control: Option<oa_office::RunControl>,
    ) -> tokio::sync::oneshot::Receiver<Result<Done, OfficeError>> {
        self.submit(move |st| {
            CONTROL.with(|c| *c.borrow_mut() = control);
            let first = application(st, app).and_then(|d| run(&d, &args));
            match first {
                Err(OfficeError::Disconnected) => {
                    st.ext_apps.remove(app.key());
                    application(st, app).and_then(|d| run(&d, &args))
                }
                other => other,
            }
        })
    }

    /// Create a blank document in `app` and show it (the app tile). Returns what was created.
    pub fn create_blank(&self, app: ExtApp) -> tokio::sync::oneshot::Receiver<Result<String, OfficeError>> {
        self.submit(move |st| match blank(st, app) {
            Err(OfficeError::Disconnected) => {
                st.ext_apps.remove(app.key());
                blank(st, app)
            }
            other => other,
        })
    }
}

fn blank(st: &mut StaState, app: ExtApp) -> Result<String, OfficeError> {
    if app == ExtApp::Access {
        // A database needs a file: a new, visible Access of its own opens one in Documents.
        return access::create_blank();
    }
    let d = application(st, app)?;
    match app {
        ExtApp::OneNote => onenote::create_blank(&d),
        ExtApp::Outlook => outlook::create_blank(&d),
        ExtApp::Publisher => publisher::create_blank(&d),
        ExtApp::Project => project::create_blank(&d),
        ExtApp::Visio => visio::create_blank(&d),
        ExtApp::Access => access::create_blank(),
    }
}

/// The program's `Application`, cached on the STA thread.
fn application(st: &mut StaState, app: ExtApp) -> Result<Dispatch, OfficeError> {
    if let Some(d) = st.ext_apps.get(app.key()) {
        return Ok(d.clone());
    }
    let d = match app {
        // A private hidden instance: the user's open database is never touched.
        ExtApp::Access => crate::attach::new_instance(app.prog_id())?,
        ExtApp::OneNote => onenote::typed(&crate::attach::application(app.prog_id())?),
        _ => crate::attach::application(app.prog_id())?,
    };
    match app {
        // Programs whose documents the user works in: a freshly started one must be seen.
        ExtApp::Project | ExtApp::Visio => {
            let _ = d.put("Visible", Arg::Bool(true));
        }
        _ => {}
    }
    st.ext_apps.insert(app.key(), d.clone());
    Ok(d)
}

/// Office error → tool error: the one mapping the document tools use too
/// ([`oa_agent::args::office_error`]), except for a lost connection.
///
/// For the document tools `Disconnected` means the user closed the document window, which only
/// the user can undo. Here it means the host's COM thread went away or the program dropped the
/// connection again right after [`AppHost::call`] reconnected: the next call starts a fresh
/// thread and connects anew, so the model may simply retry.
fn tool_error(e: OfficeError) -> ToolError {
    match e {
        OfficeError::Disconnected => ToolError::Retryable(
            "the connection to the program was lost; it is made again on the next call, so retry \
             the same call once"
                .into(),
        ),
        other => oa_agent::args::office_error(other),
    }
}

/// One [`Spec`] bound to the host.
struct AppTool {
    app: ExtApp,
    spec: &'static Spec,
    host: Arc<AppHost>,
}

impl Tool for AppTool {
    fn name(&self) -> &'static str {
        self.spec.name
    }

    fn description(&self) -> &'static str {
        self.spec.description
    }

    fn schema(&self) -> Value {
        (self.spec.schema)()
    }

    fn check(&self, args: &Value) -> Result<(), ToolError> {
        (self.spec.check)(args).map_err(tool_error)
    }

    fn apps(&self) -> AppMask {
        self.app.mask()
    }

    fn risk(&self, args: &Value) -> Risk {
        (self.spec.risk)(args)
    }

    fn title(&self, _args: &Value) -> String {
        oa_i18n::t(self.spec.title)
    }

    fn untrusted(&self) -> bool {
        self.spec.untrusted
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            if ctx.control.is_cancelled() {
                return Err(ToolError::Cancelled);
            }
            if (self.spec.risk)(&args) == Risk::SaveFile
                && let Some(path) = args.get("path").and_then(Value::as_str)
            {
                check_write_path(ctx, path)?;
            }
            let rx = self
                .host
                .call_with(self.app, self.spec.run, args, Some(ctx.control.clone()));
            let done = match tokio::time::timeout(CALL_TIMEOUT, rx).await {
                Err(_) => {
                    return Err(ToolError::Retryable(format!(
                        "{} did not answer within {} s",
                        self.app.name(),
                        CALL_TIMEOUT.as_secs()
                    )));
                }
                Ok(Err(_)) => return Err(ToolError::Fatal("the COM thread stopped".into())),
                Ok(Ok(result)) => result.map_err(tool_error)?,
            };
            let title = oa_i18n::t(self.spec.title);
            Ok(ToolOutput {
                content: done.content.to_string(),
                summary: match done.count {
                    Some(n) => format!("{title} · {n}"),
                    None => title,
                },
                undo: None,
                snapshot: None,
            })
        })
    }
}

/// The tools of every program in `apps`, all on one shared host.
pub fn tools(host: &Arc<AppHost>, apps: &[ExtApp]) -> Vec<Arc<dyn Tool>> {
    let mut out: Vec<Arc<dyn Tool>> = Vec::new();
    for app in apps {
        for spec in app.specs() {
            out.push(Arc::new(AppTool {
                app: *app,
                spec,
                host: Arc::clone(host),
            }));
        }
    }
    out
}

/// Tool names per program (tests, the manual).
pub fn tool_names(app: ExtApp) -> Vec<&'static str> {
    app.specs().iter().map(|s| s.name).collect()
}

/// Every step-card title msgid (the translation completeness test reads these).
pub fn title_msgids() -> Vec<&'static str> {
    ExtApp::ALL
        .into_iter()
        .flat_map(|a| a.specs().iter().map(|s| s.title))
        .collect()
}

#[allow(dead_code)] // kept for future per-program settings; referenced by tests
fn registry_by_name() -> HashMap<&'static str, ExtApp> {
    ExtApp::ALL
        .into_iter()
        .flat_map(|a| a.specs().iter().map(move |s| (s.name, a)))
        .collect()
}

/// Shorthand for building a JSON object from a program's answer.
pub(crate) fn obj(pairs: &[(&str, Value)]) -> Value {
    let mut m = serde_json::Map::new();
    for (k, v) in pairs {
        m.insert((*k).to_owned(), v.clone());
    }
    Value::Object(m)
}

/// `{"ok": true, ...}` answers for tools that change something.
pub(crate) fn ok(pairs: &[(&str, Value)]) -> Value {
    let mut v = obj(pairs);
    if let Value::Object(m) = &mut v {
        m.insert("ok".into(), json!(true));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_namespaced_by_its_program_and_unique() {
        let by_name = registry_by_name();
        let total: usize = ExtApp::ALL.iter().map(|a| a.specs().len()).sum();
        assert_eq!(by_name.len(), total, "duplicate tool names");
        for (name, app) in by_name {
            assert!(
                name.starts_with(&format!("{}.", app.key())),
                "{name} should start with {}.",
                app.key()
            );
        }
    }

    #[test]
    fn every_tool_has_an_object_schema_and_an_example() {
        for app in ExtApp::ALL {
            for s in app.specs() {
                let schema = (s.schema)();
                assert_eq!(schema["type"], "object", "{}: schema must be an object", s.name);
                assert!(
                    s.description.len() > 40,
                    "{}: describe the tool for the model",
                    s.name
                );
                assert!(!s.title.is_empty());
            }
        }
    }

    #[test]
    fn sending_mail_and_changing_databases_always_ask() {
        let find = |name: &str| {
            ExtApp::ALL
                .iter()
                .flat_map(|a| a.specs().iter())
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("{name} missing"))
        };
        assert_eq!((find("outlook.send_mail").risk)(&json!({})), Risk::Destructive);
        assert_eq!((find("access.execute").risk)(&json!({})), Risk::Destructive);
        assert_eq!((find("access.query").risk)(&json!({})), Risk::Read);
        assert_eq!((find("outlook.read_mail").risk)(&json!({})), Risk::Read);
        assert!(find("outlook.read_mail").untrusted, "mail is outside text");
    }

    #[test]
    fn ole_dates_print_as_local_minutes() {
        assert_eq!(ole_date(&json!(0.0)), "1899-12-30 00:00");
        assert_eq!(ole_date(&json!(46_296.375)), "2026-10-01 09:00");
        assert_eq!(
            ole_date(&json!(46_296.999_999)),
            "2026-10-02 00:00",
            "rounds to the minute"
        );
        assert_eq!(ole_date(&json!(949_998.0)), "", "Outlook's 'none' date");
        assert_eq!(ole_date(&json!(-1.0)), "");
        assert_eq!(ole_date(&json!("x")), "x");
    }

    #[test]
    fn dates_from_the_model_are_normalized_or_refused() {
        assert_eq!(check_date("2026-10-01").ok().as_deref(), Some("2026-10-01 00:00"));
        assert_eq!(
            check_date("2026-10-1T9:05").ok().as_deref(),
            Some("2026-10-01 09:05")
        );
        assert_eq!(
            check_date("2026-10-01 09:05:30").ok().as_deref(),
            Some("2026-10-01 09:05")
        );
        assert!(check_date("10/01/2026").is_err());
        assert!(check_date("2026-13-01").is_err());
        assert!(check_date("2026-10-01 25:00").is_err());
    }

    #[test]
    fn paths_must_be_absolute_with_a_known_extension() {
        assert!(check_path(r"C:\x\a.accdb", &["accdb", "mdb"]).is_ok());
        assert!(check_path(r"C:\x\a.ACCDB", &["accdb"]).is_ok());
        assert!(check_path("a.accdb", &["accdb"]).is_err());
        assert!(check_path(r"C:\x\a.txt", &["accdb", "mdb"]).is_err());
        assert!(check_path(r"C:\x\a", &[]).is_ok());
    }

    #[test]
    fn capping_keeps_whole_characters() {
        assert_eq!(cap("中文abc", 2), ("中文".to_owned(), true));
        assert_eq!(cap("ab", 5), ("ab".to_owned(), false));
    }

    #[test]
    fn colours_in_app_arguments_are_read_or_refused_when_parsed() {
        #[derive(serde::Deserialize)]
        struct Args {
            color: oa_office::Color,
        }
        let ok: Args = args(&json!({ "color": "#1F4E79" })).expect("hex");
        assert_eq!(ok.color.rgb(), (0x1F, 0x4E, 0x79));
        let named: Args = args(&json!({ "color": "red" })).expect("a name is a colour now");
        assert_eq!(named.color.visio_formula(), "RGB(255,0,0)");
        assert_eq!(
            named.color.bgr(),
            0x0000_00FF,
            "Publisher's COLORREF: red in the low byte"
        );
        let e = args::<Args>(&json!({ "color": "#12345" }))
            .err()
            .expect("refused");
        assert!(e.to_string().contains("#RRGGBB"), "{e}");
    }

    #[test]
    fn counts_and_measures_are_refused_outside_their_range_not_clamped() {
        assert_eq!(count_in("limit", None, 20, 1, 200).ok(), Some(20));
        assert_eq!(count_in("limit", Some(200), 20, 1, 200).ok(), Some(200));
        let e = count_in("limit", Some(500), 20, 1, 200).unwrap_err().to_string();
        assert!(e.contains("limit 500 is out of range: 1-200"), "{e}");
        assert!(count_in("limit", Some(0), 20, 1, 200).is_err());
        assert!(number_in("line_weight", 100.0, 0.0, 72.0, "pt").is_err());
        assert_eq!(number_in("line_weight", 2.5, 0.0, 72.0, "pt").ok(), Some(2.5));
        assert!(number_in("rounding", -1.0, 0.0, 10.0, "in").is_err());
    }

    #[test]
    fn every_tool_is_in_its_program_s_skill_line() {
        for app in ExtApp::ALL {
            let line = app.skill_line();
            for name in app.tool_names() {
                assert!(line.contains(name), "{name} missing from: {line}");
            }
        }
        assert!(ExtApp::OneNote.skill_line().contains("onenote.export"));
    }

    /// Step cards show the title translated: every title has a translation in each built-in
    /// language (the scanner in oa-i18n only finds literal `tr("…")` calls).
    #[test]
    fn every_step_title_is_translated() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../oa-i18n/locales");
        for locale in ["zh-CN", "ja-JP", "ko-KR"] {
            let po = std::fs::read_to_string(dir.join(format!("{locale}.po"))).expect("po");
            let catalog = oa_i18n::Catalog::from_po(&oa_i18n::po::parse_po(&po).expect("parse"));
            let missing: Vec<&str> = ExtApp::ALL
                .iter()
                .flat_map(|a| a.specs().iter())
                .map(|s| s.title)
                .filter(|t| catalog.get(None, t).is_none_or(str::is_empty))
                .collect();
            assert!(missing.is_empty(), "{locale}: {missing:?}");
        }
    }

    /// The tool contract (docs/design/13-工具接口契约.md) over every program tool; today's known
    /// violations are in `contract_allowlist.txt`, which may only shrink.
    #[test]
    #[allow(clippy::print_stdout)] // the violations found, for `--nocapture`
    fn every_app_tool_keeps_the_contract_or_is_a_known_exception() {
        let host = AppHost::new(1000);
        let mut found = Vec::new();
        for tool in tools(&host, &ExtApp::ALL) {
            found.extend(oa_agent::contract::check_tool(tool.as_ref()));
        }
        found.sort();
        for v in &found {
            println!("{}  # {}", v.entry(), v.detail);
        }
        if let Err(problems) = oa_agent::contract::ratchet(&found, include_str!("contract_allowlist.txt")) {
            panic!("the tool contract changed:\n{problems}");
        }
    }

    #[test]
    fn malformed_arguments_are_refused_before_the_program_is_asked() {
        let host = AppHost::new(1000);
        let all = tools(&host, &ExtApp::ALL);
        let find = |name: &str| {
            all.iter()
                .find(|t| t.name() == name)
                .unwrap_or_else(|| panic!("{name} missing"))
        };
        let e = find("outlook.send_mail")
            .check(&json!({}))
            .expect_err("no entry id")
            .to_string();
        assert!(e.contains("missing field"), "{e}");
        let e = find("publisher.format_text")
            .check(&json!({ "shape": "Text Box 1", "colour": "red" }))
            .expect_err("typo")
            .to_string();
        assert!(e.contains("colour"), "{e}");
    }

    #[test]
    fn program_errors_mean_what_they_mean_for_the_document_tools() {
        assert!(matches!(
            tool_error(OfficeError::NotResponding),
            ToolError::Fatal(_)
        ));
        // A lost connection is the host's own failure here (its COM thread or a dropped
        // connection), not a closed document window: the next call reconnects.
        match tool_error(OfficeError::Disconnected) {
            ToolError::Retryable(m) => {
                assert!(m.contains("retry") && !m.contains("window"), "{m}");
            }
            other => panic!("a lost connection must be retryable, got {other:?}"),
        }
        assert!(matches!(
            tool_error(OfficeError::UnknownSession),
            ToolError::Fatal(_)
        ));
        assert!(matches!(
            tool_error(OfficeError::InvalidArgument("x".into())),
            ToolError::InvalidArgs(_)
        ));
        assert!(matches!(
            tool_error(OfficeError::Busy(5)),
            ToolError::Retryable(_)
        ));
        assert!(matches!(
            tool_error(OfficeError::Unsupported("x".into())),
            ToolError::Retryable(_)
        ));
    }

    #[test]
    fn written_files_stay_in_the_allowed_folders() {
        let roots = vec![std::path::PathBuf::from(r"C:\Users\me\Documents")];
        assert!(path_in_roots(&roots, r"C:\Users\me\Documents\a.pdf").is_ok());
        assert!(path_in_roots(&roots, r"c:/users/ME/documents/sub/a.pub").is_ok());
        assert!(path_in_roots(&roots, r"C:\Users\me\DocumentsX\a.pdf").is_err());
        assert!(path_in_roots(&roots, r"C:\Windows\a.pdf").is_err());
        assert!(path_in_roots(&roots, r"C:\Users\me\Documents\..\a.pdf").is_err());
        assert!(path_in_roots(&[], r"C:\anything.pdf").is_ok());
    }

    #[test]
    fn tile_ids_round_trip() {
        for app in ExtApp::ALL {
            assert_eq!(ExtApp::from_key(app.key()), Some(app));
        }
        assert_eq!(ExtApp::from_key("word"), None);
    }
}
