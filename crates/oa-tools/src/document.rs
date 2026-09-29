//! The document tool set (§10.4): the whole vocabulary an agent has for operating a document.
//!
//! One tool set covers every application, because the agent should not have to know whether it is
//! driving Word or Notepad — it asks for an *edit*, and the layer below picks the channel (Office
//! object model, or the keyboard for editors that have none). The five tools are deliberately few
//! and wide rather than many and narrow: a model picks the right one out of five far more reliably
//! than out of fifty, and the breadth lives in the `EditOp` argument, whose JSON Schema is
//! generated from the same Rust type the driver executes.
//!
//! | Tool | What it is for |
//! |---|---|
//! | `document.read` | look at the attached document before changing it |
//! | `document.edit` | one batch of edits, applied as a single undo step |
//! | `document.save` | save in place, save as, or export a PDF |
//! | `document.create` | a new document, named, on the Desktop |
//! | `document.locate` | show the user where a change landed |
//!
//! The five tools implement [`oa_agent::Tool`] on top of the message-based driver contract: a
//! tool never touches the application directly, it submits an [`oa_office::OfficeRequest`] and
//! awaits the reply. That keeps every tool testable offline against a fake driver, and keeps COM
//! objects on their STA thread.
//!
//! Titles are rendered before the run, and `Tool::title` receives only the arguments — the
//! attached document's name is not among them. A title therefore names the document only when
//! the arguments carry it (a save-as path, a create title); otherwise it says "文档" and the
//! run's summary fills in the name.

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use oa_agent::{AppMask, AttachedDoc, Risk, Tool, ToolContext, ToolError, ToolOutput, WorkMode};
use oa_core::DocKind;
use oa_office::{
    DocInfo, DocSession, EditOp, OfficeDriver, OfficeError, OfficeRequest, OfficeResponse, ReadQuery,
    SaveTarget, Target,
};
use serde::{Deserialize, Serialize};

// The path helpers live in `oa-office-com` (they are needed on the driver's side too); these are
// thin re-exports so a tool does not have to depend on the COM crate just to build a file name.
#[cfg(windows)]
use oa_office_com::save::{extension_of, safe_stem, unique};

/// The Desktop, shared with sibling tools (`file.write` writes there in foreground mode).
#[cfg(windows)]
pub(crate) fn desktop() -> PathBuf {
    oa_office_com::save::desktop_dir()
}

/// The Desktop, shared with sibling tools (`file.write` writes there in foreground mode).
#[cfg(not(windows))]
pub(crate) fn desktop() -> PathBuf {
    std::env::temp_dir()
}
#[cfg(not(windows))]
fn extension_of(kind: DocKind) -> &'static str {
    match kind {
        DocKind::Word => "docx",
        DocKind::Excel => "xlsx",
        DocKind::PowerPoint => "pptx",
    }
}
#[cfg(not(windows))]
fn safe_stem(title: &str) -> String {
    title.trim().to_owned()
}
#[cfg(not(windows))]
fn unique(path: &std::path::Path) -> PathBuf {
    path.to_path_buf()
}

/// Arguments of `document.read`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ReadArgs {
    /// What to read. Start with `summary` — it returns the structure and the text.
    pub query: ReadQuery,
}

/// Arguments of `document.edit`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EditArgs {
    /// Operations applied in order, as one undo step. Paragraph numbers (Word) and slide numbers
    /// (PowerPoint) in every operation refer to the document as it was before this call (as your
    /// last read showed it): deleting paragraph 4 or slide 4 does not renumber what later operations
    /// name. A slide added by this call is not one of those numbers: give its content to
    /// `add_slide` itself, or edit it in a later call. If any operation fails, the whole call is
    /// undone and the document is unchanged; in PowerPoint a few changes cannot be taken back
    /// (formatting, designs, cleared animations, macros) and the error then lists them.
    pub ops: Vec<EditOp>,
    /// Shown in the application's undo list and on the step card, e.g. "插入目录".
    /// Write it in the user's language.
    pub label: String,
}

/// Where a save should go.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "where", rename_all = "snake_case")]
pub enum SaveWhere {
    /// Save back to the file the document came from. This is the default for a document the user
    /// opened: their file is the one they expect to change.
    InPlace,
    /// Save to a new file. A bare name (no folder) lands on the Desktop.
    As { path: String },
    /// Export a PDF beside the document; the document itself is not saved.
    Pdf { path: String },
}

/// Arguments of `document.save`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SaveArgs {
    #[serde(flatten)]
    pub target: SaveWhere,
    /// Copy the file as it was before this session, next to it, before saving.
    /// Only set this when the user asked to keep the original.
    #[serde(default)]
    pub keep_original: bool,
}

/// Arguments of `document.create`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CreateArgs {
    /// `word`, `excel` or `powerpoint`.
    pub kind: DocKind,
    /// What the user called it, e.g. "历史漫谈". Becomes the file name on the Desktop.
    /// Leave it out for a scratch document that is not saved yet.
    #[serde(default)]
    pub title: Option<String>,
    /// Save it to disk straight away. With a title, that is `<Desktop>/<title>.<ext>`.
    #[serde(default = "yes")]
    pub save_now: bool,
    /// Full path of a template file to build the document from (a saved OctoAgent template or an
    /// Office .dotx / .potx / .xltx / .docx / .pptx / .xlsx the user named).
    #[serde(default)]
    pub template: Option<String>,
}

const fn yes() -> bool {
    true
}

/// Arguments of `document.locate`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct LocateArgs {
    /// What to select and scroll into view.
    pub target: Target,
}

/// Resolve what the model asked for into a real path.
///
/// A model will write `"历史漫谈.docx"`, `"报告"` or a full path, more or less at random. All three
/// have to work, and none of them may silently overwrite a file the user already has:
/// * a bare name goes to the Desktop, because that is where the user asked new files to appear;
/// * a missing extension gets the one for the document kind;
/// * an existing path is made unique (`报告 (2).docx`) rather than replaced.
pub fn resolve_save_path(path: &str, kind: DocKind) -> PathBuf {
    let raw = PathBuf::from(path.trim());
    let has_folder = raw.parent().is_some_and(|p| !p.as_os_str().is_empty());
    let with_dir = if has_folder { raw } else { desktop().join(raw) };
    let with_ext = match with_dir.extension() {
        Some(_) => with_dir,
        None => with_dir.with_extension(extension_of(kind)),
    };
    unique(&with_ext)
}

/// Path for a brand-new document the user gave a title.
pub fn new_document_path(title: &str, kind: DocKind) -> PathBuf {
    unique(&desktop().join(format!("{}.{}", safe_stem(title), extension_of(kind))))
}

/// The folder new files land in for this context's mode (§11): the background output folder when
/// the agent works out of sight, the Desktop otherwise.
fn output_base(ctx: &ToolContext) -> PathBuf {
    match ctx.mode {
        WorkMode::Background => ctx
            .output_dir
            .as_ref()
            .map(|d| d.as_path().to_path_buf())
            .unwrap_or_else(desktop),
        WorkMode::Foreground => desktop(),
    }
}

/// Resolve where a new or saved-as file goes, mode included (§11.2).
///
/// Same naming rules as [`new_document_path`] (safe stem, the kind's extension, de-duplication),
/// but the folder depends on the mode: background output goes to the run's output folder, and a
/// model-supplied folder — even an absolute path — is dropped there, keeping every background
/// artefact inside the folder the user chose. Foreground keeps the existing Desktop rules.
pub fn output_path(ctx: &ToolContext, title_or_name: &str, kind: DocKind) -> PathBuf {
    let raw = PathBuf::from(title_or_name.trim());
    let name = match ctx.mode {
        WorkMode::Background => raw
            .file_name()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(safe_stem(title_or_name))),
        WorkMode::Foreground => {
            if raw.parent().is_some_and(|p| !p.as_os_str().is_empty()) {
                raw
            } else {
                desktop().join(raw)
            }
        }
    };
    let with_ext = match name.extension() {
        Some(_) => name,
        None => name.with_extension(extension_of(kind)),
    };
    unique(&output_base(ctx).join(with_ext))
}

/// The attached document, when it is a blank, never-saved document of `kind` that
/// `document.create` can use instead of opening another window.
async fn attached_blank(
    ctx: &ToolContext,
    kind: DocKind,
) -> Option<(DocSession, DocInfo, Option<oa_core::WindowRef>)> {
    let doc = ctx.doc.get().filter(|d| d.kind == kind)?;
    match submit(ctx, OfficeRequest::Info { session: doc.session })
        .await
        .ok()?
    {
        OfficeResponse::Info(info) if is_blank(&info) => Some((doc.session, info, doc.window.clone())),
        _ => None,
    }
}

/// A document nobody has worked on yet: never saved and (next to) empty — Word: at most its final
/// paragraph mark; Excel: at most the one used cell of an empty sheet; PowerPoint: at most one
/// slide with its two empty placeholders.
fn is_blank(info: &DocInfo) -> bool {
    if info.path.as_deref().is_some_and(|p| !p.trim().is_empty()) || info.read_only {
        return false;
    }
    match info.kind {
        DocKind::Word => info.size_hint <= 1,
        DocKind::Excel => info.units <= 1 && info.size_hint <= 1,
        DocKind::PowerPoint => info.units <= 1 && info.size_hint <= 2,
    }
}

/// The driver request for `args` in this context. Foreground: a folder the user named is honoured
/// when it is one of the allowed folders (2026-09-26: "save it to D:\\报告" always went to the
/// Desktop). Background: only the file name counts, the file stays in the output folder.
fn save_target_for(ctx: &ToolContext, args: &SaveArgs, kind: DocKind) -> Result<SaveTarget, ToolError> {
    let named = match &args.target {
        SaveWhere::As { path } | SaveWhere::Pdf { path } => Some(path.as_str()),
        SaveWhere::InPlace => None,
    };
    let has_folder = named.is_some_and(|p| {
        PathBuf::from(p.trim())
            .parent()
            .is_some_and(|d| !d.as_os_str().is_empty())
    });
    if ctx.mode == WorkMode::Foreground && has_folder {
        if let Some(raw) = named {
            let full = crate::file_ops::resolve(ctx, raw)?;
            let folder = full
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| output_base(ctx));
            std::fs::create_dir_all(&folder)
                .map_err(|e| ToolError::Fatal(format!("could not create {}: {e}", folder.display())))?;
            let name = full
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let local = match &args.target {
                SaveWhere::As { .. } => SaveArgs {
                    target: SaveWhere::As { path: name },
                    keep_original: args.keep_original,
                },
                _ => SaveArgs {
                    target: SaveWhere::Pdf { path: name },
                    keep_original: args.keep_original,
                },
            };
            return Ok(save_target_in(&local, kind, &folder));
        }
    }
    // Background (or a bare name): the file name only, in the default folder.
    let local = match &args.target {
        SaveWhere::As { path } => SaveArgs {
            target: SaveWhere::As {
                path: file_name_of(path),
            },
            keep_original: args.keep_original,
        },
        SaveWhere::Pdf { path } => SaveArgs {
            target: SaveWhere::Pdf {
                path: file_name_of(path),
            },
            keep_original: args.keep_original,
        },
        SaveWhere::InPlace => args.clone(),
    };
    Ok(save_target_in(&local, kind, &output_base(ctx)))
}

/// A template file the document may be built from: an existing Office file of the right family
/// inside the folders the agent may use (the template library is one of them).
fn template_path(ctx: &ToolContext, raw: &str, kind: DocKind) -> Result<String, ToolError> {
    let path = crate::file_ops::resolve(ctx, raw)?;
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let fits = match kind {
        DocKind::Word => matches!(ext.as_str(), "dotx" | "dotm" | "dot" | "docx" | "docm" | "doc"),
        DocKind::Excel => matches!(ext.as_str(), "xltx" | "xltm" | "xlt" | "xlsx" | "xlsm" | "xls"),
        DocKind::PowerPoint => matches!(ext.as_str(), "potx" | "potm" | "pot" | "pptx" | "pptm" | "ppt"),
    };
    if !fits {
        return Err(ToolError::InvalidArgs(format!(
            "{} is not a {} template",
            path.display(),
            kind_name(kind)
        )));
    }
    if !path.is_file() {
        return Err(ToolError::InvalidArgs(format!(
            "template {} does not exist",
            path.display()
        )));
    }
    Ok(path.display().to_string())
}

/// Last path component of a model-supplied path (its folder is not honoured here).
fn file_name_of(path: &str) -> String {
    PathBuf::from(path.trim())
        .file_name()
        .map_or_else(|| path.trim().to_owned(), |n| n.to_string_lossy().into_owned())
}

/// Where a never-saved document goes on its first plain "save": `None` when it already has a
/// file. Named after its first non-empty line (its title), else the document's own name.
async fn first_save_path(ctx: &ToolContext, doc: &AttachedDoc, info: &DocInfo) -> Option<String> {
    if info.path.as_deref().is_some_and(|p| !p.trim().is_empty()) {
        return None;
    }
    let first_line = match submit(
        ctx,
        OfficeRequest::Read {
            session: doc.session,
            query: ReadQuery::Paragraphs {
                from: 1,
                to: 3,
                max_chars: 200,
            },
        },
    )
    .await
    {
        Ok(OfficeResponse::Read(r)) => first_text_line(&r.data),
        _ => None,
    };
    let stem = first_line.unwrap_or_else(|| info.name.clone());
    Some(
        resolve_save_path_in(&stem, doc.kind, &output_base(ctx))
            .display()
            .to_string(),
    )
}

/// First non-empty paragraph text of a `Paragraphs` read, shortened to a file-name length.
fn first_text_line(data: &serde_json::Value) -> Option<String> {
    data.get("paragraphs")?
        .as_array()?
        .iter()
        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
        .map(str::trim)
        .find(|t| !t.is_empty())
        .map(|t| t.chars().take(40).collect())
}

/// Turn the tool's save arguments into the driver's request (foreground rules: a bare name goes
/// to the Desktop).
pub fn save_target_of(args: &SaveArgs, kind: DocKind) -> SaveTarget {
    save_target_in(args, kind, &desktop())
}

/// [`save_target_of`] with the folder the current mode saves into (§11.2): background runs pass
/// their output folder, so a bare save-as name lands there instead of on the Desktop.
pub fn save_target_in(args: &SaveArgs, kind: DocKind, base: &std::path::Path) -> SaveTarget {
    match &args.target {
        SaveWhere::InPlace => SaveTarget::Save,
        SaveWhere::As { path } => SaveTarget::SaveAs {
            path: resolve_save_path_in(path, kind, base).display().to_string(),
        },
        SaveWhere::Pdf { path } => {
            // A PDF keeps its own extension whatever the document kind is.
            let raw = PathBuf::from(path.trim());
            let has_folder = raw.parent().is_some_and(|p| !p.as_os_str().is_empty());
            let with_dir = if has_folder { raw } else { base.join(raw) };
            let pdf = if with_dir
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
            {
                with_dir
            } else {
                with_dir.with_extension("pdf")
            };
            SaveTarget::ExportPdf {
                path: unique(&pdf).display().to_string(),
            }
        }
    }
}

/// [`resolve_save_path`] with an explicit base folder (the background output folder, the Desktop…).
/// A model-supplied folder — absolute or not — is dropped and only the file name is kept, so a
/// background save can never escape the folder the user chose.
fn resolve_save_path_in(path: &str, kind: DocKind, base: &std::path::Path) -> PathBuf {
    let raw = PathBuf::from(path.trim());
    let name = raw
        .file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(safe_stem(path)));
    let with_ext = match name.extension() {
        Some(_) => name,
        None => name.with_extension(extension_of(kind)),
    };
    unique(&base.join(with_ext))
}

/// Timestamp used in backup file names: `YYYYMMDD-HHMMSS`.
///
/// Local time, because the name is for the user to read, not for a machine to parse. The format
/// sorts chronologically as plain text, so a folder of backups lists itself in order.
pub fn backup_stamp(now: time::OffsetDateTime) -> String {
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

/// The current local time, falling back to UTC when the platform will not say what the offset is.
pub fn now_local() -> time::OffsetDateTime {
    time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc())
}

// ---------------------------------------------------------------------------
// The five tools (§10.3)
// ---------------------------------------------------------------------------

/// `document.read` — look at the attached document before changing it.
pub struct DocumentRead;

/// `document.edit` — one batch of edits, applied as a single undo step.
pub struct DocumentEdit;

/// `document.save` — save in place, save as, or export a PDF.
pub struct DocumentSave;

/// `document.create` — a new document, named, on the Desktop.
pub struct DocumentCreate;

/// `document.locate` — show the user where a change landed.
pub struct DocumentLocate;

/// Register the tool set: the five document tools plus `file.write` (§11.2). The registry is the
/// only place the tool set is listed.
pub fn register_all(reg: &mut oa_agent::registry::ToolRegistry) {
    reg.register(Arc::new(DocumentRead));
    reg.register(Arc::new(DocumentEdit));
    reg.register(Arc::new(DocumentSave));
    reg.register(Arc::new(DocumentCreate));
    reg.register(Arc::new(DocumentLocate));
    reg.register(Arc::new(crate::file::FileWrite));
    reg.register(Arc::new(DocumentRename));
    reg.register(Arc::new(crate::file_ops::FileCopy));
    reg.register(Arc::new(crate::file_ops::FileMove));
    reg.register(Arc::new(crate::file_ops::FileDelete));
    reg.register(Arc::new(crate::file_ops::FileList));
    reg.register(Arc::new(crate::describe::OfficeDescribe));
}

/// The document every document tool works on.
pub(crate) fn current(ctx: &ToolContext) -> Result<AttachedDoc, ToolError> {
    ctx.doc.get().ok_or_else(|| {
        ToolError::Retryable(
            "No document is attached. Ask the user to dock the panel beside a document, or create \
             one with document.create."
                .into(),
        )
    })
}

/// Submit a request to the Office driver and await its reply.
pub(crate) async fn submit(ctx: &ToolContext, req: OfficeRequest) -> Result<OfficeResponse, ToolError> {
    let driver: &Arc<dyn OfficeDriver> = ctx
        .office
        .as_ref()
        .ok_or_else(|| ToolError::Fatal("Office automation is not available on this machine.".into()))?;
    driver
        .submit(req)
        .await
        .map_err(|_| ToolError::Fatal("The Office driver stopped responding.".into()))
        .and_then(|r| r.map_err(map_office_error))
}

/// Map a driver error onto what the agent may do about it (§10.5).
///
/// Anything the model could fix — a bad argument, an unsupported member, a momentary busy
/// Office — is `Retryable` so the loop can feed the text back and let the model adjust.
/// Anything the *user* must fix (read-only file, closed window) is `Fatal`: retrying would
/// only burn steps.
fn map_office_error(e: OfficeError) -> ToolError {
    match e {
        OfficeError::NotResponding => ToolError::Fatal(
            "The Office window is not responding (Windows reports it hung: it is busy with a long \
             operation or stuck). Do not retry. Stop and tell the user the Office window is not \
             responding and to wait until it responds again (or save their work and restart it)."
                .into(),
        ),
        OfficeError::Busy(ms) => ToolError::Retryable(format!(
            "Office is busy (a dialog is open or the user is editing a cell). Wait a moment and \
             retry the same call. (busy for {ms} ms)"
        )),
        OfficeError::InvalidArgument(t)
        | OfficeError::UnknownMember(t)
        | OfficeError::Unsupported(t)
        | OfficeError::Com(t) => ToolError::Retryable(t),
        OfficeError::ReadOnly(_) | OfficeError::ProtectedView => ToolError::Fatal(
            "The document is read-only (or in Protected View). Tell the user to enable editing, or \
             save a copy with document.save {{where: as}}."
                .into(),
        ),
        OfficeError::Blocked(t) => ToolError::Fatal(t),
        OfficeError::Disconnected | OfficeError::UnknownSession | OfficeError::NotAttachable => {
            ToolError::Fatal("The document window was closed or is no longer reachable.".into())
        }
    }
}

/// The document family's display name, for the title of a document the agent is creating.
fn kind_name(kind: DocKind) -> &'static str {
    match kind {
        DocKind::Word => "Word",
        DocKind::Excel => "Excel",
        DocKind::PowerPoint => "PowerPoint",
    }
}

/// What a read query is about, in the user's language, for the step card.
fn query_label(query: &ReadQuery) -> String {
    match query {
        ReadQuery::Summary => oa_i18n::t("structure and text"),
        ReadQuery::Paragraphs { from, to, .. } => {
            oa_i18n::tf("paragraphs {}–{}", &[&from.to_string(), &to.to_string()])
        }
        ReadQuery::Range { sheet, address, .. } => match sheet {
            Some(s) => oa_i18n::tf("range {}", &[&format!("{s}!{address}")]),
            None => oa_i18n::tf("range {}", &[address]),
        },
        ReadQuery::Slide { index } => oa_i18n::tf("slide {}", &[&index.to_string()]),
        ReadQuery::Find { text, .. } => oa_i18n::tf("finding “{}”", &[text]),
        _ => oa_i18n::t("contents"),
    }
}

/// Where a save went, for the step card and for the model's JSON. An in-place save has no path
/// of its own, so it is named by what it was: back into the file the document came from.
fn save_target_label(target: &SaveTarget) -> String {
    match target {
        SaveTarget::Save => "in_place".into(),
        SaveTarget::SaveAs { path } | SaveTarget::ExportPdf { path } => path.clone(),
    }
}

/// Copy the file as it stands into a backup beside it, before a save overwrites it.
///
/// A document that has never been saved has no file to copy, so there is nothing to back up —
/// that is reported as "no backup" rather than as an error.
#[cfg(windows)]
fn backup_of(path: Option<&str>) -> Result<Option<String>, ToolError> {
    match path {
        Some(p) if !p.is_empty() => {
            oa_office_com::save::make_backup(std::path::Path::new(p), &backup_stamp(now_local()))
                .map(|b| Some(b.display().to_string()))
                .map_err(|e| ToolError::Fatal(format!("could not keep the original: {e}")))
        }
        _ => Ok(None),
    }
}

#[cfg(not(windows))]
fn backup_of(_path: Option<&str>) -> Result<Option<String>, ToolError> {
    // No file-level backup off Windows: the driver owns the file, and copying it here would race it.
    Ok(None)
}

impl Tool for DocumentRead {
    fn name(&self) -> &'static str {
        "document.read"
    }

    fn description(&self) -> &'static str {
        "Read the attached document. Start with `summary` to see its structure and text, then read \
         a narrower range. Results are JSON; `truncated` means ask for less. Example: \
         {\"query\":{\"query\":\"summary\"}}"
    }

    fn schema(&self) -> serde_json::Value {
        schema_of::<ReadArgs>()
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }

    /// A document may come from anyone (a mail attachment, a download): its text is data (G2b).
    fn untrusted(&self) -> bool {
        true
    }

    fn title(&self, args: &serde_json::Value) -> String {
        // The attached document's label is not reachable here (see the module docs), so the
        // document is named generically and the query says what the card is about.
        match decode::<ReadArgs>(args.clone()) {
            Ok(a) => oa_i18n::tf("Reading the document: {}", &[&query_label(&a.query)]),
            Err(_) => oa_i18n::t("Reading the document"),
        }
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse_args::<ReadArgs>(args)?;
            let doc = current(ctx)?;
            let reply = submit(
                ctx,
                OfficeRequest::Read {
                    session: doc.session,
                    query: args.query,
                },
            )
            .await?;
            match reply {
                OfficeResponse::Read(r) => Ok(ToolOutput {
                    content: serde_json::json!({ "truncated": r.truncated, "data": r.data }).to_string(),
                    summary: if r.truncated {
                        oa_i18n::t("Read (the result was cut short; read a smaller part for the rest)")
                    } else {
                        oa_i18n::t("Read")
                    },
                    undo: None,
                    snapshot: None,
                }),
                _ => Err(ToolError::Fatal("unexpected driver reply".into())),
            }
        })
    }
}

impl Tool for DocumentEdit {
    fn name(&self) -> &'static str {
        "document.edit"
    }

    fn description(&self) -> &'static str {
        "Apply a batch of edits to the attached document as ONE undo step. `label` appears in the \
         application's undo list; write it in the user's language. Example: \
         {\"ops\":[{\"op\":\"write_text\",\"target\":{\"target\":\"document\"},\"at\":\"end\",\
         \"text\":\"Chapter 1\",\"style\":null,\"format\":null}],\"label\":\"add an opening\"}"
    }

    fn schema(&self) -> serde_json::Value {
        schema_of::<EditArgs>()
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, args: &serde_json::Value) -> Risk {
        // Deleting a sheet or a slide has no undo in the application, so it is always
        // `Destructive`; so is wiping the whole document body.
        match decode::<EditArgs>(args.clone()) {
            Ok(a) if a.ops.iter().any(is_destructive_op) => Risk::Destructive,
            _ => Risk::EditDoc,
        }
    }

    fn title(&self, args: &serde_json::Value) -> String {
        match decode::<EditArgs>(args.clone()) {
            Ok(a) if !a.label.trim().is_empty() => a.label,
            Ok(a) => oa_i18n::tf("Editing the document ({} changes)", &[&a.ops.len().to_string()]),
            Err(_) => oa_i18n::t("Editing the document"),
        }
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse_args::<EditArgs>(args)?;
            if args.ops.is_empty() {
                return Err(ToolError::InvalidArgs(
                    "ops must contain at least one operation".into(),
                ));
            }
            let doc = current(ctx)?;
            let reply = submit(
                ctx,
                OfficeRequest::Apply {
                    session: doc.session,
                    ops: args.ops,
                    mode: ctx.write_mode.clone(),
                    label: args.label.clone(),
                    control: ctx.control.clone(),
                    progress: ctx.progress.clone(),
                },
            )
            .await?;
            match reply {
                OfficeResponse::Applied(report) if report.cancelled => Err(ToolError::Cancelled),
                OfficeResponse::Applied(report) => Ok(ToolOutput {
                    content: serde_json::json!({
                        "summary": report.summary,
                        "chars_written": report.chars_written,
                        "affected": report.affected,
                    })
                    .to_string(),
                    summary: report.summary,
                    undo: Some(report.undo),
                    snapshot: report.snapshot,
                }),
                _ => Err(ToolError::Fatal("unexpected driver reply".into())),
            }
        })
    }
}

impl Tool for DocumentSave {
    fn name(&self) -> &'static str {
        "document.save"
    }

    fn description(&self) -> &'static str {
        "Save the attached document: `in_place` back to its own file, `as` to a new file (a bare \
         name lands on the Desktop, and an existing name is never overwritten), or `pdf`. Set \
         `keep_original` only when the user asked to keep the original. In background mode files \
         are saved into the output folder and no window is shown. Example: \
         {\"where\":\"in_place\",\"keep_original\":false}"
    }

    fn schema(&self) -> serde_json::Value {
        schema_of::<SaveArgs>()
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, _args: &serde_json::Value) -> Risk {
        // Every save writes a file. A save-as is never a loss because the path is made unique
        // first, so all three targets sit at the same level.
        Risk::SaveFile
    }

    fn title(&self, args: &serde_json::Value) -> String {
        match decode::<SaveArgs>(args.clone()) {
            Ok(a) => match &a.target {
                SaveWhere::InPlace => oa_i18n::t("Saving the document"),
                SaveWhere::As { path } => oa_i18n::tf("Saving as {}", &[path]),
                SaveWhere::Pdf { path } => oa_i18n::tf("Exporting a PDF: {}", &[path]),
            },
            Err(_) => oa_i18n::t("Saving the document"),
        }
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse_args::<SaveArgs>(args)?;
            let doc = current(ctx)?;
            let mut target = save_target_for(ctx, &args, doc.kind)?;
            // One Info request serves both the backup and the "never saved yet" check.
            let info = if args.keep_original || target == SaveTarget::Save {
                match submit(ctx, OfficeRequest::Info { session: doc.session }).await? {
                    OfficeResponse::Info(info) => Some(info),
                    _ => return Err(ToolError::Fatal("unexpected driver reply".into())),
                }
            } else {
                None
            };
            let backup = match (&info, args.keep_original) {
                (Some(info), true) => backup_of(info.path.as_deref())?,
                _ => None,
            };
            // "Save" on a document that has never been saved has no file to go to. Instead of
            // failing (which cost the model a turn and the user a second approval, 2026-09-26),
            // save it under its first line — normally its title — in the usual place.
            if target == SaveTarget::Save {
                if let Some(path) = match &info {
                    Some(info) => first_save_path(ctx, &doc, info).await,
                    None => None,
                } {
                    target = SaveTarget::SaveAs { path };
                }
            }
            submit(
                ctx,
                OfficeRequest::Save {
                    session: doc.session,
                    target: target.clone(),
                },
            )
            .await?;
            Ok(ToolOutput {
                content: serde_json::json!({
                    "saved": true,
                    "target": save_target_label(&target),
                    "backup": backup,
                })
                .to_string(),
                summary: oa_i18n::t("Saved"),
                undo: None,
                snapshot: None,
            })
        })
    }
}

impl Tool for DocumentCreate {
    fn name(&self) -> &'static str {
        "document.create"
    }

    fn description(&self) -> &'static str {
        "Create a new document and switch this task to it. With a `title` it is saved to the \
         Desktop as `<title>.<ext>` (never over an existing file). In background mode the file \
         always goes into the output folder and no window is shown. `template`: a template file to \
         build it from. Example: {\"kind\":\"word\",\"title\":\"a history note\",\"save_now\":true}"
    }

    fn schema(&self) -> serde_json::Value {
        schema_of::<CreateArgs>()
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, args: &serde_json::Value) -> Risk {
        // Writing a named file to disk is a write to the user's Desktop. (The mode is not
        // visible from the arguments alone; `run` decides the background default separately.)
        match decode::<CreateArgs>(args.clone()) {
            Ok(a) if a.save_now && a.title.is_some() => Risk::SaveFile,
            _ => Risk::EditDoc,
        }
    }

    fn title(&self, args: &serde_json::Value) -> String {
        // Read straight out of the JSON rather than through `CreateArgs`: a card title must
        // never be blank, so it may not depend on the whole argument blob parsing cleanly.
        let kind = args.get("kind").and_then(|k| match k.as_str() {
            Some("word") => Some(DocKind::Word),
            Some("excel") => Some(DocKind::Excel),
            Some("powerpoint") => Some(DocKind::PowerPoint),
            // Any other kind still gets a card title; the run fails with the driver's own
            // message rather than the step card going blank.
            Some(_) => Some(DocKind::Word),
            None => None,
        });
        let title = args
            .get("title")
            .and_then(|t| t.as_str())
            .filter(|t| !t.trim().is_empty());
        match (kind, title) {
            (Some(k), Some(t)) => oa_i18n::tf("New {} document “{}”", &[kind_name(k), t]),
            (Some(k), None) => oa_i18n::tf("New {} document", &[kind_name(k)]),
            (None, Some(t)) => oa_i18n::tf("New document “{}”", &[t]),
            (None, None) => oa_i18n::t("New document"),
        }
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse_args::<CreateArgs>(args)?;
            let background = ctx.mode == WorkMode::Background;
            let template = match args.template.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                Some(t) => Some(template_path(ctx, t, args.kind)?),
                None => None,
            };
            // Foreground: the panel is often already docked to a blank document of this kind (the
            // tile just made one). Use it instead of opening a second window the panel is not
            // attached to (2026-09-26: the deck was built in a new window next to the empty one).
            // A template needs a document built from it, so it always gets a new one.
            let reused = if background || template.is_some() {
                None
            } else {
                attached_blank(ctx, args.kind).await
            };
            let is_reused = reused.is_some();
            let (session, info, window) = match reused {
                Some(found) => found,
                None => {
                    let reply = submit(
                        ctx,
                        OfficeRequest::Create {
                            kind: args.kind,
                            template: template.clone(),
                            visible: !background,
                        },
                    )
                    .await?;
                    match reply {
                        OfficeResponse::Created {
                            session,
                            info,
                            window,
                        } => (session, info, window),
                        _ => return Err(ToolError::Fatal("unexpected driver reply".into())),
                    }
                }
            };
            // Background artefacts are files: a background create without a title still saves,
            // under a default name.
            let save_now = args.save_now || background;
            // The default name is in the user's language, like the rest of what they see.
            let untitled = oa_i18n::t("Untitled");
            let title = args
                .title
                .as_deref()
                .filter(|t| !t.trim().is_empty())
                .or(if save_now { Some(untitled.as_str()) } else { None });
            let mut saved_to: Option<String> = None;
            if let Some(t) = title {
                // A named document goes to the Desktop (foreground) or the output folder
                // (background, §11.2). Without a title and without a forced save there is no name
                // to give the file, so `save_now` cannot do anything and is ignored.
                if save_now {
                    let path = output_path(ctx, t, args.kind);
                    let target = SaveTarget::SaveAs {
                        path: path.display().to_string(),
                    };
                    submit(
                        ctx,
                        OfficeRequest::Save {
                            session,
                            target: target.clone(),
                        },
                    )
                    .await?;
                    saved_to = Some(save_target_label(&target));
                }
            }
            let name = saved_to
                .as_deref()
                .and_then(|p| std::path::Path::new(p).file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| info.name.clone());
            // Background mode never touches the user's desktop layout: no docking (§11.1).
            let docked = match &window {
                // Already docked to the reused document.
                Some(_) if is_reused => true,
                Some(w) if !background => match ctx.services.dock_to(w) {
                    Ok(()) => true,
                    // A panel that refused to dock is not a reason to fail the user's document.
                    Err(e) => {
                        tracing::warn!(error = %e, "could not dock the panel to the new document");
                        false
                    }
                },
                _ => false,
            };
            ctx.doc.set(Some(AttachedDoc {
                session,
                app: info.app,
                kind: args.kind,
                label: format!("{} · {}", kind_name(args.kind), name),
                window: window.clone(),
            }));
            Ok(ToolOutput {
                content: serde_json::json!({
                    "created": true,
                    "reused_blank_document": is_reused,
                    "name": name,
                    "path": saved_to,
                    "docked": docked,
                    "mode": if background { "background" } else { "foreground" },
                })
                .to_string(),
                summary: oa_i18n::tf("Created {}", &[&name]),
                undo: None,
                snapshot: None,
            })
        })
    }
}

/// Arguments of `document.rename`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RenameArgs {
    /// New file name, e.g. "年度报告.docx" (same folder), or a full path to move it as well. A
    /// different extension converts the format (docx → pdf is not a rename: use document.save pdf).
    pub name: String,
}

/// `document.rename` — save the open document under a new name, then move the old file to the
/// Recycle Bin (the open window keeps working on the renamed file).
pub struct DocumentRename;

impl Tool for DocumentRename {
    fn name(&self) -> &'static str {
        "document.rename"
    }

    fn description(&self) -> &'static str {
        "Rename the open document (or move it with a full path): it is saved under the new name and          the old file goes to the Recycle Bin. A new extension converts the format (e.g. .docx -> .doc          or .rtf, .xlsx -> .xls or .csv, .pptx -> .ppt). Example: {\"name\":\"annual-report.docx\"}"
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(RenameArgs))
            .unwrap_or_else(|_| serde_json::json!({ "type": "object" }))
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::FileSystem
    }

    fn title(&self, args: &serde_json::Value) -> String {
        match decode::<RenameArgs>(args.clone()) {
            Ok(a) => oa_i18n::tf("Renaming to {}", &[&a.name]),
            Err(_) => oa_i18n::t("Renaming the document"),
        }
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse_args::<RenameArgs>(args)?;
            let doc = current(ctx)?;
            let info = match submit(ctx, OfficeRequest::Info { session: doc.session }).await? {
                OfficeResponse::Info(info) => info,
                _ => return Err(ToolError::Fatal("unexpected driver reply".into())),
            };
            let old = info
                .path
                .as_deref()
                .filter(|p| !p.trim().is_empty())
                .map(|dir| PathBuf::from(dir).join(&info.name));
            // A bare new name stays in the document's own folder.
            let raw = args.name.trim();
            let has_folder = PathBuf::from(raw)
                .parent()
                .is_some_and(|d| !d.as_os_str().is_empty());
            let wanted = if has_folder {
                crate::file_ops::resolve(ctx, raw)?
            } else {
                let dir = old
                    .as_ref()
                    .and_then(|o| o.parent().map(std::path::Path::to_path_buf))
                    .unwrap_or_else(|| output_base(ctx));
                crate::file_ops::resolve(ctx, &dir.join(raw).display().to_string())?
            };
            let wanted = if wanted.extension().is_none() {
                let ext = old.as_ref().and_then(|o| o.extension()).map_or_else(
                    || extension_of(doc.kind).to_owned(),
                    |e| e.to_string_lossy().into_owned(),
                );
                wanted.with_extension(ext)
            } else {
                wanted
            };
            if old.as_ref().is_some_and(|o| {
                o.to_string_lossy()
                    .eq_ignore_ascii_case(&wanted.to_string_lossy())
            }) {
                return Err(ToolError::InvalidArgs(
                    "the document already has that name".into(),
                ));
            }
            if wanted.exists() {
                return Err(ToolError::InvalidArgs(format!(
                    "“{}” already exists; choose another name",
                    wanted.display()
                )));
            }
            if let Some(dir) = wanted.parent() {
                std::fs::create_dir_all(dir)
                    .map_err(|e| ToolError::Fatal(format!("could not create {}: {e}", dir.display())))?;
            }
            let target = SaveTarget::SaveAs {
                path: wanted.display().to_string(),
            };
            submit(
                ctx,
                OfficeRequest::Save {
                    session: doc.session,
                    target,
                },
            )
            .await?;
            // The window now shows the new file; the old one is recycled (restorable).
            let recycled = match &old {
                Some(o) if o.exists() => match ctx.services.recycle(o) {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!(error = %e, "renamed, but the old file could not be recycled");
                        false
                    }
                },
                _ => false,
            };
            let name = wanted
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            ctx.doc.set(Some(AttachedDoc {
                label: format!("{} · {}", kind_name(doc.kind), name),
                ..doc.clone()
            }));
            Ok(ToolOutput {
                content: serde_json::json!({
                    "renamed": true,
                    "path": wanted.display().to_string(),
                    "old_file_recycled": recycled,
                })
                .to_string(),
                summary: oa_i18n::tf("Renamed to {}", &[&name]),
                undo: None,
                snapshot: None,
            })
        })
    }
}

impl Tool for DocumentLocate {
    fn name(&self) -> &'static str {
        "document.locate"
    }

    fn description(&self) -> &'static str {
        "Select a location in the attached document and scroll it into view, so the user can see \
         where a change landed. Only call this when the user asks to see the place: it moves the \
         cursor and the selection, and the user may be editing in the same window right now. In \
         background mode there is no window to scroll and this tool is unavailable. Example: \
         {\"target\":{\"target\":\"paragraphs\",\"from\":3,\"to\":3}}"
    }

    fn schema(&self) -> serde_json::Value {
        schema_of::<LocateArgs>()
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }

    fn title(&self, _args: &serde_json::Value) -> String {
        oa_i18n::t("Going to the change")
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            // Background mode has no window the user could look at (§11.0): refuse so the model
            // stops calling it.
            if ctx.mode == WorkMode::Background {
                return Err(ToolError::Retryable(
                    "document.locate is only available in the foreground mode".into(),
                ));
            }
            let args = parse_args::<LocateArgs>(args)?;
            let doc = current(ctx)?;
            submit(
                ctx,
                OfficeRequest::Select {
                    session: doc.session,
                    target: args.target,
                },
            )
            .await?;
            Ok(ToolOutput {
                content: "{\"selected\":true}".into(),
                summary: oa_i18n::t("Shown"),
                undo: None,
                snapshot: None,
            })
        })
    }
}

/// The schema of an arguments type, or a plain object when generation somehow fails.
///
/// A schema that failed to serialize must not take the process down: the loop only needs a
/// shape to validate against.
pub(crate) fn schema_of<T: schemars::JsonSchema>() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or_else(|_| serde_json::json!({ "type": "object" }))
}

/// Parse a model's arguments, reporting what was wrong in terms the model can act on.
pub(crate) fn parse_args<T: serde::de::DeserializeOwned>(args: serde_json::Value) -> Result<T, ToolError> {
    decode(args).map_err(|e| ToolError::InvalidArgs(e.to_string()))
}

/// Deserialize tool arguments, tolerating one habit of real models: sending a nested object or
/// array as a JSON-encoded *string* (`"query": "{\"query\": \"summary\"}"`; measured with qwen38 on
/// 2026-09-25). Strict parsing is tried first; only if it fails are such strings decoded and the
/// parse retried. `risk`, `title` and `run` all go through here, so the risk of a call is judged on
/// exactly what will run.
pub fn decode<T: serde::de::DeserializeOwned>(args: serde_json::Value) -> Result<T, serde_json::Error> {
    match serde_json::from_value::<T>(args.clone()) {
        Ok(v) => Ok(v),
        Err(first) => serde_json::from_value::<T>(unstringify(args)).map_err(|_| first),
    }
}

/// Replace string values that hold a JSON object or array with the decoded value, recursively.
fn unstringify(v: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::String(s) => {
            let t = s.trim();
            if (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']')) {
                match serde_json::from_str::<Value>(t) {
                    Ok(inner @ (Value::Object(_) | Value::Array(_))) => unstringify(inner),
                    _ => Value::String(s),
                }
            } else {
                Value::String(s)
            }
        }
        Value::Array(a) => Value::Array(a.into_iter().map(unstringify).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, unstringify(v))).collect()),
        other => other,
    }
}

/// An operation the application cannot undo.
fn is_destructive_op(op: &EditOp) -> bool {
    op.is_destructive()
        || matches!(
            op,
            EditOp::Delete {
                target: Target::Document
            }
        )
}

#[cfg(test)]
mod arg_tests {
    use super::*;

    #[test]
    fn nested_objects_sent_as_strings_are_decoded() {
        // Real qwen38 output, 2026-09-25.
        let raw = serde_json::json!({"query": "{\"query\": \"paragraphs\", \"from\": 1, \"to\": 5, \"max_chars\": 500}"});
        let a: ReadArgs = decode(raw).expect("decodes");
        assert!(matches!(
            a.query,
            ReadQuery::Paragraphs {
                from: 1,
                to: 5,
                max_chars: 500
            }
        ));
    }

    #[test]
    fn a_stringified_destructive_op_is_still_judged_destructive() {
        let raw =
            serde_json::json!({"label": "x", "ops": "[{\"op\": \"delete_sheet\", \"name\": \"Sheet1\"}]"});
        assert_eq!(DocumentEdit.risk(&raw), Risk::Destructive);
    }

    #[test]
    fn plain_text_that_merely_looks_like_json_stays_text() {
        // Text the user wants written must not be turned into an object.
        let raw = serde_json::json!({"label": "x", "ops": [{"op": "write_text", "target": {"target": "document"}, "at": "end", "text": "{not json}"}]});
        let a: EditArgs = decode(raw).expect("decodes");
        assert!(matches!(&a.ops[0], EditOp::WriteText { text, .. } if text == "{not json}"));
    }

    #[test]
    fn a_bare_name_lands_on_the_desktop_with_the_right_extension() {
        // A name no real Desktop has, so the de-duplication suffix never kicks in.
        let path = resolve_save_path("oa-test 历史漫谈 7f3c", DocKind::Word);
        assert_eq!(path.parent(), Some(desktop().as_path()));
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("docx"));
        assert_eq!(
            path.file_stem().and_then(|s| s.to_str()),
            Some("oa-test 历史漫谈 7f3c")
        );
    }

    #[test]
    fn an_extension_the_model_supplied_is_kept() {
        let path = resolve_save_path("季度报表.xlsx", DocKind::Excel);
        assert_eq!(path.file_name().and_then(|s| s.to_str()), Some("季度报表.xlsx"));
    }

    #[test]
    fn a_full_path_is_not_moved_to_the_desktop() {
        let dir = tempfile::tempdir().expect("temp dir");
        let asked = dir.path().join("报告.docx");
        let path = resolve_save_path(&asked.display().to_string(), DocKind::Word);
        assert_eq!(path.parent(), Some(dir.path()));
    }

    #[test]
    fn a_pdf_export_keeps_the_pdf_extension_whatever_the_document_is() {
        let args = SaveArgs {
            target: SaveWhere::Pdf {
                path: "演示稿".into(),
            },
            keep_original: false,
        };
        let SaveTarget::ExportPdf { path } = save_target_of(&args, DocKind::PowerPoint) else {
            panic!("a pdf request must produce a pdf export");
        };
        assert!(path.ends_with(".pdf"), "{path}");
    }

    #[test]
    fn saving_in_place_carries_no_path() {
        let blank = |kind, path: Option<&str>, units, size_hint| DocInfo {
            app: oa_core::AppKind::Word,
            kind,
            app_version: String::new(),
            name: "x".into(),
            path: path.map(str::to_owned),
            saved: false,
            read_only: false,
            protected_view: false,
            units,
            size_hint,
        };
        assert!(
            is_blank(&blank(DocKind::Word, None, 1, 1)),
            "a fresh Word document"
        );
        assert!(!is_blank(&blank(DocKind::Word, None, 1, 40)), "has text");
        assert!(
            !is_blank(&blank(DocKind::Word, Some(r"C:\a.docx"), 1, 1)),
            "the user's saved file"
        );
        assert!(
            is_blank(&blank(DocKind::PowerPoint, None, 1, 2)),
            "one slide, two empty placeholders"
        );
        assert!(!is_blank(&blank(DocKind::PowerPoint, None, 3, 6)), "a deck");
        assert!(is_blank(&blank(DocKind::Excel, None, 1, 1)));
        let lines = serde_json::json!({ "paragraphs": [{ "index": 1, "text": "  " }, { "index": 2, "text": "年度总结" }] });
        assert_eq!(
            first_text_line(&lines).as_deref(),
            Some("年度总结"),
            "the first non-empty line names the file"
        );
        assert_eq!(first_text_line(&serde_json::json!({ "paragraphs": [] })), None);
        let args = SaveArgs {
            target: SaveWhere::InPlace,
            keep_original: false,
        };
        assert_eq!(save_target_of(&args, DocKind::Word), SaveTarget::Save);
    }

    #[test]
    fn create_arguments_default_to_saving_the_file() {
        // The model usually omits `save_now`; the user asked for a *file*, so the default is true.
        let args: CreateArgs = serde_json::from_str(r#"{"kind":"word","title":"历史漫谈"}"#).expect("parse");
        assert!(args.save_now);
        assert_eq!(args.title.as_deref(), Some("历史漫谈"));
    }

    #[test]
    fn save_arguments_parse_the_shapes_a_model_actually_writes() {
        let in_place: SaveArgs = serde_json::from_str(r#"{"where":"in_place"}"#).expect("parse");
        assert_eq!(in_place.target, SaveWhere::InPlace);
        assert!(!in_place.keep_original, "backups are opt-in");
        let as_new: SaveArgs =
            serde_json::from_str(r#"{"where":"as","path":"报告.docx","keep_original":true}"#).expect("parse");
        assert_eq!(
            as_new.target,
            SaveWhere::As {
                path: "报告.docx".into()
            }
        );
        assert!(as_new.keep_original);
    }

    #[test]
    fn an_edit_batch_carries_a_label_for_the_undo_list() {
        let args: EditArgs = serde_json::from_str(
            r#"{"label":"插入目录","ops":[{"op":"insert_toc","target":{"target":"document"},"levels":3}]}"#,
        )
        .expect("parse");
        assert_eq!(args.label, "插入目录");
        assert_eq!(args.ops.len(), 1);
        assert!(matches!(args.ops[0], EditOp::InsertToc { levels: 3, .. }));
    }

    #[test]
    fn background_output_path_stays_inside_the_output_dir_even_for_absolute_names() {
        let out = tempfile::tempdir().expect("temp dir");
        let ctx = bg_ctx(out.path());
        let path = output_path(&ctx, "/etc/passwd", DocKind::Word);
        assert_eq!(path.parent(), Some(out.path()), "{}", path.display());
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("docx"));
        let bare = output_path(&ctx, "季度报表", DocKind::Excel);
        assert_eq!(bare.parent(), Some(out.path()));
        assert_eq!(bare.extension().and_then(|e| e.to_str()), Some("xlsx"));
    }

    #[test]
    fn foreground_output_path_keeps_the_desktop_rules() {
        let ctx = fg_ctx();
        let path = output_path(&ctx, "历史漫谈 oa-test 9d21", DocKind::Word);
        assert_eq!(path.parent(), Some(desktop().as_path()));
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("docx"));
        // A full path in the foreground is still honoured (existing behaviour).
        let dir = tempfile::tempdir().expect("temp dir");
        let asked = dir.path().join("报告.docx");
        let kept = output_path(&ctx, &asked.display().to_string(), DocKind::Word);
        assert_eq!(kept.parent(), Some(dir.path()));
    }

    #[test]
    fn background_save_as_lands_in_the_output_dir() {
        let out = tempfile::tempdir().expect("temp dir");
        let args = SaveArgs {
            target: SaveWhere::As {
                path: "C:\\Windows\\evil.docx".into(),
            },
            keep_original: false,
        };
        let SaveTarget::SaveAs { path } = save_target_in(&args, DocKind::Word, out.path()) else {
            panic!("save-as");
        };
        assert!(PathBuf::from(&path).starts_with(out.path()), "{path}");
        assert!(path.ends_with("evil.docx"), "{path}");
    }

    /// A background context whose output folder is `dir`; no driver, no document.
    fn bg_ctx(dir: &std::path::Path) -> oa_agent::ToolContext {
        mode_ctx(oa_agent::WorkMode::Background, Some(dir))
    }

    /// A plain foreground context; no driver, no document.
    fn fg_ctx() -> oa_agent::ToolContext {
        mode_ctx(oa_agent::WorkMode::Foreground, None)
    }

    fn mode_ctx(mode: oa_agent::WorkMode, out: Option<&std::path::Path>) -> oa_agent::ToolContext {
        struct NoHost;
        impl oa_agent::HostServices for NoHost {
            fn ocr_png(&self, _png: &[u8]) -> Result<String, String> {
                Err("no ocr here".into())
            }
            fn clipboard_text(&self) -> Option<String> {
                None
            }
            fn ask_user(&self, _task: oa_core::TaskId, _q: &str, _o: &[String]) -> Result<String, String> {
                Err("no ui here".into())
            }
            fn dock_to(&self, _w: &oa_core::WindowRef) -> Result<(), String> {
                Ok(())
            }
        }
        oa_agent::ToolContext {
            mode,
            output_dir: out.map(|p| Arc::new(p.to_path_buf())),
            session: oa_core::SessionId::new(),
            task: oa_core::TaskId::new(),
            step: oa_core::StepId::new(),
            doc: oa_agent::DocSlot::new(None),
            office: None,
            write_mode: oa_office::WriteMode::Instant,
            control: oa_office::RunControl::new(),
            progress: Arc::new(|_| {}),
            allowed_dirs: Arc::new(Vec::new()),
            services: Arc::new(NoHost),
        }
    }

    #[test]
    fn backup_stamps_sort_chronologically() {
        let date = time::Date::from_calendar_date(2026, time::Month::September, 12).expect("date");
        let early = date.with_hms(9, 5, 3).expect("time").assume_utc();
        let late = date.with_hms(15, 30, 0).expect("time").assume_utc();
        assert_eq!(
            backup_stamp(early),
            "20260912-090503",
            "single digits are zero-padded"
        );
        assert!(
            backup_stamp(early) < backup_stamp(late),
            "names must sort in time order"
        );
    }
}
