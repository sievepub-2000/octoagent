//! The document tool set (§10.4): the whole vocabulary an agent has for operating a document.
//!
//! One tool set covers every application, because the agent should not have to know whether it is
//! driving Word or Notepad — it asks for an *edit*, and the layer below picks the channel (Office
//! object model, or the keyboard for editors that have none). The six tools are deliberately few
//! and wide rather than many and narrow: a model picks the right one out of a handful far more reliably
//! than out of fifty, and the breadth lives in the `EditOp` argument, whose JSON Schema is
//! generated from the same Rust type the driver executes.
//!
//! | Tool | What it is for |
//! |---|---|
//! | `document.read` | look at the attached document before changing it |
//! | `document.edit` | one batch of edits, applied as a single undo step |
//! | `document.save` | save in place, save as, or export a PDF |
//! | `document.create` | a new document, named, on the Desktop |
//! | `document.open` | an existing file (Word: docx, doc, rtf, odt, txt, html, pdf) |
//! | `document.locate` | show the user where a change landed |
//!
//! The six tools implement [`oa_agent::Tool`] on top of the message-based driver contract: a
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
    DocInfo, DocSession, EditOp, EditReport, OfficeDriver, OfficeError, OfficeRequest, OfficeResponse,
    ReadQuery, SaveTarget, Target,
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

/// The user's Documents folder ("Documents" in a path means it).
#[cfg(windows)]
pub(crate) fn documents() -> PathBuf {
    oa_office_com::save::documents_dir()
}

/// The user's Documents folder ("Documents" in a path means it).
#[cfg(not(windows))]
pub(crate) fn documents() -> PathBuf {
    std::env::temp_dir().join("Documents")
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
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    /// What to read. Start with `summary` — it returns the structure and the text.
    pub query: ReadQuery,
}

/// Arguments of `document.edit`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditArgs {
    /// Operations in order, one undo step; paragraph/slide numbers are those of your last read.
    ///
    /// Paragraph numbers (Word) and slide numbers (PowerPoint) in every operation refer to the
    /// document as it was before this call (as your last read showed it): deleting paragraph 4 or
    /// slide 4 does not renumber what later operations name. A slide number past the original end
    /// is accepted only after an operation of this call added slides (add_slide,
    /// duplicate_slide): it then names the slide at that position at that moment. If any operation
    /// fails, the whole call is undone and the document is unchanged; in PowerPoint a few changes
    /// cannot be taken back (formatting, designs, cleared animations, macros) and the error then
    /// lists them.
    pub ops: Vec<EditOp>,
    /// Name of the step in the undo list, in the user's language, e.g. "插入目录".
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
    As {
        /// File name or full path; a missing extension gets the document's own.
        path: String,
    },
    /// Export a PDF beside the document; the document itself is not saved.
    Pdf {
        /// PDF file name or full path.
        path: String,
    },
}

/// Arguments of `document.save`.
///
/// The JSON is flat (`{"where":"as","path":"…","keep_original":true}`). `#[serde(flatten)]`
/// cannot refuse unknown fields, so deserialisation goes through [`SaveArgsRepr`], which can.
#[derive(Clone, Debug, PartialEq, Serialize, schemars::JsonSchema)]
pub struct SaveArgs {
    #[serde(flatten)]
    pub target: SaveWhere,
    /// Copy the file as it was before this session, next to it, before saving.
    /// Only set this when the user asked to keep the original.
    #[serde(default)]
    pub keep_original: bool,
    /// Replace a file that already exists at the `as` / `pdf` path. Only after the user agreed:
    /// without it a save to an existing file is refused.
    #[serde(default)]
    pub overwrite: bool,
}

/// `where` of [`SaveArgsRepr`].
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SaveKind {
    InPlace,
    As,
    Pdf,
}

/// The flat wire form of [`SaveArgs`], with unknown fields refused.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveArgsRepr {
    #[serde(rename = "where")]
    kind: SaveKind,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    keep_original: bool,
    #[serde(default)]
    overwrite: bool,
}

impl<'de> Deserialize<'de> for SaveArgs {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let repr = SaveArgsRepr::deserialize(d)?;
        let path = |kind: &str| {
            repr.path.clone().ok_or_else(|| {
                serde::de::Error::custom(format!(
                    "missing field `path` (\"where\":\"{kind}\" needs the file name)"
                ))
            })
        };
        let target = match repr.kind {
            // A path next to in_place was always ignored; it still is (the save reports a
            // warning, see `in_place_path_warning`), so calls that worked keep working.
            SaveKind::InPlace => SaveWhere::InPlace,
            SaveKind::As => SaveWhere::As { path: path("as")? },
            SaveKind::Pdf => SaveWhere::Pdf { path: path("pdf")? },
        };
        Ok(SaveArgs {
            target,
            keep_original: repr.keep_original,
            overwrite: repr.overwrite,
        })
    }
}

/// The warning a save earns for a `path` next to `"where":"in_place"`, which is ignored.
fn in_place_path_warning(args: &serde_json::Value) -> Option<String> {
    let in_place = args.get("where").and_then(serde_json::Value::as_str) == Some("in_place");
    let path = args.get("path").and_then(serde_json::Value::as_str)?;
    in_place.then(|| {
        format!(
            "path “{path}” is ignored with \"where\":\"in_place\"; to save under that name use \"where\":\"as\""
        )
    })
}

/// Arguments of `document.create`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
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
                    ..args.clone()
                },
                _ => SaveArgs {
                    target: SaveWhere::Pdf { path: name },
                    ..args.clone()
                },
            };
            return refuse_existing(save_target_in(&local, kind, &folder), args.overwrite);
        }
    }
    // Background (or a bare name): the file name only, in the default folder.
    let local = match &args.target {
        SaveWhere::As { path } => SaveArgs {
            target: SaveWhere::As {
                path: file_name_of(path),
            },
            ..args.clone()
        },
        SaveWhere::Pdf { path } => SaveArgs {
            target: SaveWhere::Pdf {
                path: file_name_of(path),
            },
            ..args.clone()
        },
        SaveWhere::InPlace => args.clone(),
    };
    refuse_existing(save_target_in(&local, kind, &output_base(ctx)), args.overwrite)
}

/// A save to a file that already exists needs the user's word (S2b, 2026-10-18): the model asks
/// them, then calls again with `overwrite`. Saving in place is the document's own file and is
/// never refused.
fn refuse_existing(target: SaveTarget, overwrite: bool) -> Result<SaveTarget, ToolError> {
    let path = match &target {
        SaveTarget::SaveAs { path } | SaveTarget::ExportPdf { path } => path,
        SaveTarget::Save => return Ok(target),
    };
    if !overwrite && std::path::Path::new(path).exists() {
        return Err(ToolError::InvalidArgs(format!(
            "{path} already exists. Ask the user whether to replace it, and only if they agree \
             call again with \"overwrite\":true; otherwise save under another name"
        )));
    }
    Ok(target)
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
            path: base.join(save_file_name(path, kind)).display().to_string(),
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
                path: pdf.display().to_string(),
            }
        }
    }
}

/// [`resolve_save_path`] with an explicit base folder (the background output folder, the Desktop…).
/// A model-supplied folder — absolute or not — is dropped and only the file name is kept, so a
/// background save can never escape the folder the user chose.
fn resolve_save_path_in(path: &str, kind: DocKind, base: &std::path::Path) -> PathBuf {
    unique(&base.join(save_file_name(path, kind)))
}

/// The file name of a save: the last part of what the model wrote, with the kind's extension
/// when it has none.
fn save_file_name(path: &str, kind: DocKind) -> PathBuf {
    let raw = PathBuf::from(path.trim());
    let name = raw
        .file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(safe_stem(path)));
    match name.extension() {
        Some(_) => name,
        None => name.with_extension(extension_of(kind)),
    }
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
// The six tools (§10.3)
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

/// Register the tool set: the document tools, the file tools (§11.2), `office.describe`, the
/// on-demand reference `document.capabilities` and the gated object-model call `office.invoke`
/// (D8). The registry is the only place the tool set is listed.
pub fn register_all(reg: &mut oa_agent::registry::ToolRegistry) {
    reg.register(Arc::new(DocumentRead));
    reg.register(Arc::new(DocumentEdit));
    reg.register(Arc::new(DocumentSave));
    reg.register(Arc::new(DocumentCreate));
    reg.register(Arc::new(DocumentOpen));
    reg.register(Arc::new(DocumentLocate));
    reg.register(Arc::new(crate::file::FileWrite));
    reg.register(Arc::new(DocumentRename));
    reg.register(Arc::new(DocumentClose));
    reg.register(Arc::new(crate::file_ops::FileCopy));
    reg.register(Arc::new(crate::file_ops::FileMove));
    reg.register(Arc::new(crate::file_ops::FileDelete));
    reg.register(Arc::new(crate::file_ops::FileList));
    reg.register(Arc::new(crate::files::tools::FileInfo));
    reg.register(Arc::new(crate::files::tools::FileRead));
    reg.register(Arc::new(crate::files::tools::TextEdit));
    reg.register(Arc::new(crate::files::tools::PdfEdit));
    reg.register(Arc::new(crate::files::tools::ImageEdit));
    reg.register(Arc::new(crate::files::tools::FileShow));
    reg.register(Arc::new(crate::describe::OfficeDescribe));
    reg.register(Arc::new(crate::capabilities::DocumentCapabilities));
    reg.register(Arc::new(crate::invoke::OfficeInvoke));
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

/// Map a driver error onto what the agent may do about it (§10.5): the one mapping every tool
/// shares, [`oa_agent::args::office_error`] (the program tools of `oa-office-com` use it too).
pub(crate) fn map_office_error(e: OfficeError) -> ToolError {
    oa_agent::args::office_error(e)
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
        ReadQuery::Format { .. } => oa_i18n::t("formatting"),
        ReadQuery::Layout => oa_i18n::t("sections and page layout"),
        ReadQuery::Styles => oa_i18n::t("styles"),
        _ => oa_i18n::t("contents"),
    }
}

/// What one edit operation did, in the user's language (literal msgids, so the translation
/// check sees every one).
fn op_done_label(tag: &str) -> String {
    match tag {
        "delete" => oa_i18n::t("Deleted"),
        "format_text" => oa_i18n::t("Formatted text"),
        "format_paragraph" => oa_i18n::t("Formatted paragraphs"),
        "apply_style" => oa_i18n::t("Applied a style"),
        "list_format" => oa_i18n::t("Changed the list formatting"),
        "find_replace" => oa_i18n::t("Replaced text"),
        "insert_table" => oa_i18n::t("Inserted a table"),
        "insert_image" => oa_i18n::t("Inserted a picture"),
        "insert_break" => oa_i18n::t("Inserted a break"),
        "header_footer" => oa_i18n::t("Set the header and footer"),
        "page_setup" => oa_i18n::t("Changed the page setup"),
        "insert_toc" => oa_i18n::t("Inserted a table of contents"),
        "comment" => oa_i18n::t("Added a comment"),
        "track_changes" => oa_i18n::t("Switched tracked changes"),
        "define_style" => oa_i18n::t("Defined a style"),
        "heading_numbering" => oa_i18n::t("Numbered the headings"),
        "section_setup" => oa_i18n::t("Set up a section"),
        "insert_caption" => oa_i18n::t("Inserted a caption"),
        "insert_cross_reference" => oa_i18n::t("Inserted a cross-reference"),
        "bookmark" => oa_i18n::t("Added a bookmark"),
        "hyperlink" => oa_i18n::t("Added a link"),
        "insert_note" => oa_i18n::t("Inserted a note"),
        "update_fields" => oa_i18n::t("Updated the fields"),
        "write_range" => oa_i18n::t("Wrote cells"),
        "set_formula" => oa_i18n::t("Set a formula"),
        "format_cells" => oa_i18n::t("Formatted cells"),
        "sort" => oa_i18n::t("Sorted"),
        "auto_filter" => oa_i18n::t("Switched the filter"),
        "conditional_format" => oa_i18n::t("Added a conditional format"),
        "create_table" => oa_i18n::t("Created a table"),
        "create_chart" => oa_i18n::t("Created a chart"),
        "format_chart" => oa_i18n::t("Formatted a chart"),
        "create_pivot" => oa_i18n::t("Created a pivot table"),
        "add_sheet" => oa_i18n::t("Added a sheet"),
        "rename_sheet" => oa_i18n::t("Renamed a sheet"),
        "delete_sheet" => oa_i18n::t("Deleted a sheet"),
        "freeze_panes" => oa_i18n::t("Froze the panes"),
        "add_slide" => oa_i18n::t("Added a slide"),
        "add_text_box" => oa_i18n::t("Added a text box"),
        "add_shape" => oa_i18n::t("Drew a shape"),
        "set_notes" => oa_i18n::t("Wrote speaker notes"),
        "delete_slide" => oa_i18n::t("Deleted a slide"),
        "move_slide" => oa_i18n::t("Moved a slide"),
        "duplicate_slide" => oa_i18n::t("Duplicated a slide"),
        "apply_design" => oa_i18n::t("Applied a design"),
        "add_animation" => oa_i18n::t("Added an animation"),
        "clear_animations" => oa_i18n::t("Cleared animations"),
        "set_transition" => oa_i18n::t("Set a transition"),
        "format_shape" => oa_i18n::t("Changed a shape"),
        "add_connector" => oa_i18n::t("Connected two shapes"),
        "draw_diagram" => oa_i18n::t("Drew a diagram"),
        "arrange_shapes" => oa_i18n::t("Arranged shapes"),
        "add_freeform" => oa_i18n::t("Drew a freeform"),
        "add_smart_art" => oa_i18n::t("Added a SmartArt graphic"),
        "add_chart" => oa_i18n::t("Added a chart"),
        "set_background" => oa_i18n::t("Set the background"),
        "morph_to" => oa_i18n::t("Made a Morph step"),
        "move_animation" => oa_i18n::t("Moved an animation"),
        "run_macro" => oa_i18n::t("Ran a macro"),
        "add_macro_module" => oa_i18n::t("Added a VBA module"),
        _ => oa_i18n::t("Edited the document"),
    }
}

/// The step card's summary of an applied edit, in the user's language. The model still gets the
/// driver's English summary in the tool's content.
fn edit_card_summary(tags: &[&str], report: &EditReport) -> String {
    let mut summary = match tags {
        ["write_text"] => oa_i18n::tf("Wrote {} characters", &[&report.chars_written.to_string()]),
        [one] => op_done_label(one),
        many => oa_i18n::tf("{} changes", &[&many.len().to_string()]),
    };
    // Excel says so when part of a batch cannot be undone; the card must say it too.
    if report.summary.contains(oa_office::NOT_FULLY_UNDONE) {
        summary.push(' ');
        summary.push_str(&oa_i18n::t("(cannot be fully undone)"));
    }
    summary
}

/// Where a save went, for the step card and for the model's JSON. An in-place save has no path
/// of its own, so it is named by what it was: back into the file the document came from.
fn save_target_label(target: &SaveTarget) -> String {
    match target {
        SaveTarget::Save => "in_place".into(),
        SaveTarget::SaveAs { path } | SaveTarget::ExportPdf { path } => path.clone(),
    }
}

/// The document's file. The drivers report `path` as Office does (`Document.Path`): the folder,
/// with the file name in `name`; a full file path is taken as it is.
fn doc_file(info: &DocInfo) -> Option<String> {
    let path = info.path.as_deref().map(str::trim).filter(|p| !p.is_empty())?;
    let p = std::path::Path::new(path);
    if p.is_file() || info.name.trim().is_empty() {
        return Some(path.to_owned());
    }
    Some(p.join(&info.name).display().to_string())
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

    fn schema_for(&self, app: Option<oa_core::AppKind>) -> serde_json::Value {
        static CACHE: std::sync::OnceLock<[serde_json::Value; 4]> = std::sync::OnceLock::new();
        cached_schema(&CACHE, schema_of::<ReadArgs>, app)
    }

    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        parse_doc_args::<ReadArgs>(args.clone()).map(drop)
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
            let args = parse_doc_args::<ReadArgs>(args)?;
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
        "Apply a batch of edits to the attached document as ONE undo step; `label` (in the user's \
         language) names it in the undo list. The schema lists what the docked program supports; \
         call document.capabilities for an operation's fields, units, allowed values and examples. \
         Example: {\"ops\":[{\"op\":\"write_text\",\"target\":{\"target\":\"document\"},\
         \"at\":\"end\",\"text\":\"Chapter 1\"}],\"label\":\"add an opening\"}"
    }

    fn schema(&self) -> serde_json::Value {
        schema_of::<EditArgs>()
    }

    fn schema_for(&self, app: Option<oa_core::AppKind>) -> serde_json::Value {
        static CACHE: std::sync::OnceLock<[serde_json::Value; 4]> = std::sync::OnceLock::new();
        cached_schema(&CACHE, schema_of::<EditArgs>, app)
    }

    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        parse_edit_args(args.clone()).map(drop)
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
            // What can be checked without the document is checked before the driver sees it
            // (the engine did so already, before the approval; a script's or a workflow's call is
            // checked here too): the answer is an argument error the model fixes, nothing changed.
            let args = parse_edit_args(args)?;
            let tags: Vec<&'static str> = args.ops.iter().map(EditOp::tag).collect();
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
                OfficeResponse::Applied(report) => {
                    let mut content = serde_json::json!({
                        "summary": report.summary,
                        "chars_written": report.chars_written,
                        "affected": report.affected,
                        "changes": report.changes,
                    });
                    if !report.warnings.is_empty() {
                        content["warnings"] = serde_json::json!(report.warnings);
                    }
                    Ok(ToolOutput {
                        content: content.to_string(),
                        summary: edit_card_summary(&tags, &report),
                        undo: Some(report.undo),
                        snapshot: report.snapshot,
                    })
                }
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
        "Save the attached document: `in_place` to its own file, `as` a new file (a bare name \
         goes to the Desktop) or `pdf`. An existing file is refused: ask the user, and set \
         `overwrite` only if they agree to replace it. `keep_original` only when the user asked \
         to keep the original. Background mode saves into the output folder. Example: \
         {\"where\":\"in_place\",\"keep_original\":false}"
    }

    fn schema(&self) -> serde_json::Value {
        schema_of::<SaveArgs>()
    }

    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<SaveArgs>(args)
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, args: &serde_json::Value) -> Risk {
        // Every save writes a file; replacing a file the user already has is not an ordinary save.
        match decode::<SaveArgs>(args.clone()) {
            Ok(a) if a.overwrite && !matches!(a.target, SaveWhere::InPlace) => Risk::Destructive,
            _ => Risk::SaveFile,
        }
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
            let warning = in_place_path_warning(&args);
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
                (Some(info), true) => backup_of(doc_file(info).as_deref())?,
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
            let reply = submit(
                ctx,
                OfficeRequest::Save {
                    session: doc.session,
                    target: target.clone(),
                },
            )
            .await?;
            // The driver may have more to tell: a backup it made itself (a document opened from a
            // PDF), fields it could not refresh, a layout that changed.
            let report = match reply {
                OfficeResponse::SavedWith(report) => report,
                _ => oa_office::SaveReport::default(),
            };
            let backup = backup.or(report.backup);
            let mut warnings: Vec<String> = warning.into_iter().collect();
            warnings.extend(report.warnings);
            let mut content = serde_json::json!({
                "saved": true,
                "target": save_target_label(&target),
                "backup": backup,
            });
            // The program saying it saved is not enough: the file must be there and be what its
            // extension says (CLI-Anything's output check; a PDF also has its pages counted).
            let written = match &target {
                SaveTarget::SaveAs { path } | SaveTarget::ExportPdf { path } => Some(PathBuf::from(path)),
                SaveTarget::Save => info.as_ref().and_then(doc_file).map(PathBuf::from),
            };
            if let Some(path) = written {
                match crate::files::verify_output(&path) {
                    Ok(v) => content["verified"] = serde_json::to_value(v).unwrap_or_default(),
                    Err(e) => warnings.push(format!("the saved file did not pass its check: {e}")),
                }
            }
            if !warnings.is_empty() {
                content["warnings"] = serde_json::json!(warnings);
            }
            Ok(ToolOutput {
                content: content.to_string(),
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

    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<CreateArgs>(args)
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

/// Arguments of `document.open`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenArgs {
    /// Full path of the file (or a name on the Desktop), e.g. "D:\\报告\\初稿.rtf".
    ///
    /// Word opens docx, docm, doc, dotx, rtf, odt, txt, htm, html and pdf (a PDF is converted into
    /// an editable document; saving it in place writes a PDF again after backing up the original).
    /// Excel opens xlsx, xlsm, xls, xlsb, xltx, csv (with the system's separators; saved back as
    /// CSV, which keeps only the active sheet's values) and ods (saved back as OpenDocument).
    /// The file must be inside the folders the agent may use.
    pub path: String,
    /// Open it read-only (the user only wants it read or exported).
    #[serde(default)]
    pub read_only: bool,
}

/// The extensions `document.open` gives to Word (`oa_office_com::save::WORD_OPENS` says the same;
/// a test compares them).
pub const WORD_OPEN_EXTENSIONS: &[&str] = &[
    "docx", "docm", "doc", "dotx", "rtf", "odt", "txt", "htm", "html", "pdf",
];

/// The extensions `document.open` gives to Excel (`oa_office_com::save::EXCEL_OPENS` says the
/// same; a test compares them).
pub const EXCEL_OPEN_EXTENSIONS: &[&str] = &["xlsx", "xlsm", "xls", "xlsb", "xltx", "csv", "ods"];

/// The extensions `document.open` gives to PowerPoint (`oa_office_com::save::PPT_OPENS` says the
/// same; a test compares them).
pub const PPT_OPEN_EXTENSIONS: &[&str] = &["pptx", "pptm", "ppt", "potx", "ppsx", "odp"];

/// Every extension `document.open` takes, for refusals.
fn openable() -> String {
    format!(
        "{} (Word), {} (Excel) and {} (PowerPoint)",
        WORD_OPEN_EXTENSIONS.join(", "),
        EXCEL_OPEN_EXTENSIONS.join(", "),
        PPT_OPEN_EXTENSIONS.join(", ")
    )
}

/// The program a file opens in, from its extension; refusals name what can be opened.
pub fn open_kind_of(path: &std::path::Path) -> Result<DocKind, ToolError> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if WORD_OPEN_EXTENSIONS.contains(&ext.as_str()) {
        return Ok(DocKind::Word);
    }
    if EXCEL_OPEN_EXTENSIONS.contains(&ext.as_str()) {
        return Ok(DocKind::Excel);
    }
    if PPT_OPEN_EXTENSIONS.contains(&ext.as_str()) {
        return Ok(DocKind::PowerPoint);
    }
    Err(ToolError::InvalidArgs(format!(
        "{}: document.open opens {} files",
        path.display(),
        openable()
    )))
}

/// `document.open` — open an existing file in its program and switch this task to it.
pub struct DocumentOpen;

impl Tool for DocumentOpen {
    fn name(&self) -> &'static str {
        "document.open"
    }

    fn description(&self) -> &'static str {
        "Open an existing file in its program and switch this task to it (Word: docx, doc, rtf, \
         odt, txt, html, pdf; Excel: xlsx, xlsm, xls, csv, ods; PowerPoint: pptx, pptm, ppt, \
         odp). The file keeps its format when saved in place; a PDF is converted to an editable \
         document and saved back as PDF after a backup. Allowed folders only. Example: \
         {\"path\":\"D:\\\\docs\\\\draft.rtf\",\"read_only\":false}"
    }

    fn schema(&self) -> serde_json::Value {
        schema_of::<OpenArgs>()
    }

    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        let a = parse_args::<OpenArgs>(args.clone())?;
        open_kind_of(std::path::Path::new(a.path.trim().trim_matches('"'))).map(drop)
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, _args: &serde_json::Value) -> Risk {
        // Opening reads a file inside the allowed folders; every change and save after it has its
        // own risk and approval.
        Risk::Read
    }

    fn title(&self, args: &serde_json::Value) -> String {
        let name = args
            .get("path")
            .and_then(|p| p.as_str())
            .map(|p| file_name_of(p.trim().trim_matches('"')))
            .filter(|n| !n.trim().is_empty());
        match name {
            Some(n) => oa_i18n::tf("Opening {}", &[&n]),
            None => oa_i18n::t("Opening a document"),
        }
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse_args::<OpenArgs>(args)?;
            let path = crate::file_ops::resolve(ctx, &args.path)?;
            let kind = open_kind_of(&path)?;
            if !path.is_file() {
                return Err(ToolError::InvalidArgs(format!(
                    "there is no file {} (file.list shows what a folder holds)",
                    path.display()
                )));
            }
            let background = ctx.mode == WorkMode::Background;
            let reply = submit(
                ctx,
                OfficeRequest::Open {
                    kind,
                    path: path.display().to_string(),
                    read_only: args.read_only,
                    visible: !background,
                },
            )
            .await?;
            let (session, info, window, warnings) = match reply {
                OfficeResponse::Opened {
                    session,
                    info,
                    window,
                    warnings,
                } => (session, info, window, warnings),
                _ => return Err(ToolError::Fatal("unexpected driver reply".into())),
            };
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| info.name.clone());
            // As for a created document: dock in the foreground, never in the background (§11.1).
            let docked = match &window {
                Some(w) if !background => match ctx.services.dock_to(w) {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!(error = %e, "could not dock the panel to the opened document");
                        false
                    }
                },
                _ => false,
            };
            ctx.doc.set(Some(AttachedDoc {
                session,
                app: info.app,
                kind,
                label: format!("{} · {}", kind_name(kind), name),
                window: window.clone(),
            }));
            let mut content = serde_json::json!({
                "opened": true,
                "name": name,
                "path": path.display().to_string(),
                "kind": kind_name(kind).to_lowercase(),
                "read_only": info.read_only,
                "docked": docked,
                "mode": if background { "background" } else { "foreground" },
            });
            if !warnings.is_empty() {
                content["warnings"] = serde_json::json!(warnings);
            }
            Ok(ToolOutput {
                content: content.to_string(),
                summary: oa_i18n::tf("Opened {}", &[&name]),
                undo: None,
                snapshot: None,
            })
        })
    }
}

/// Arguments of `document.rename`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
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
        "Rename the open document (or move it with a full path): it is saved under the new name and \
         the old file goes to the Recycle Bin. A new extension converts the format (e.g. .docx -> .doc \
         or .rtf, .xlsx -> .xls or .csv, .pptx -> .ppt). Example: {\"name\":\"annual-report.docx\"}"
    }

    fn schema(&self) -> serde_json::Value {
        schema_of::<RenameArgs>()
    }

    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<RenameArgs>(args)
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

/// Arguments of `document.close`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloseArgs {
    /// Save changes into the document's own file first (default false). A new document that was
    /// never saved has no file: save it with document.save and a path first.
    #[serde(default)]
    pub save: bool,
    /// Close even though there are unsaved changes, throwing them away (default false). Only when
    /// the user asked for that.
    #[serde(default)]
    pub discard: bool,
}

/// `document.close` — close the attached document; the program window goes too when it has no
/// other document open.
pub struct DocumentClose;

impl Tool for DocumentClose {
    fn name(&self) -> &'static str {
        "document.close"
    }

    fn description(&self) -> &'static str {
        "Close the open document. When the program has no other document open, its window closes \
         too. Unsaved changes are refused unless save:true (into its own file) or discard:true \
         (only when the user said to throw them away). Example: {\"save\":true}"
    }

    fn schema(&self) -> serde_json::Value {
        schema_of::<CloseArgs>()
    }

    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<CloseArgs>(args)
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, args: &serde_json::Value) -> Risk {
        match decode::<CloseArgs>(args.clone()) {
            Ok(a) if a.discard => Risk::Destructive,
            Ok(a) if a.save => Risk::SaveFile,
            _ => Risk::EditDoc,
        }
    }

    fn title(&self, _args: &serde_json::Value) -> String {
        oa_i18n::t("Closing the document")
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse_args::<CloseArgs>(args)?;
            let doc = current(ctx)?;
            let info = match submit(ctx, OfficeRequest::Info { session: doc.session }).await? {
                OfficeResponse::Info(info) => info,
                _ => return Err(ToolError::Fatal("unexpected driver reply".into())),
            };
            let has_file = info.path.as_deref().is_some_and(|p| !p.trim().is_empty());
            if args.save && !has_file {
                return Err(ToolError::InvalidArgs(
                    "this document has never been saved, so it has no file to save into: save it with document.save and a path first".into(),
                ));
            }
            if !info.saved && !args.save && !args.discard {
                return Err(ToolError::InvalidArgs(
                    "the document has unsaved changes: pass save:true to keep them (document.save with a path first for a new document), or discard:true only if the user said to throw them away".into(),
                ));
            }
            submit(
                ctx,
                OfficeRequest::Close {
                    session: doc.session,
                    save: args.save,
                },
            )
            .await?;
            ctx.doc.set(None);
            Ok(ToolOutput {
                content: serde_json::json!({ "closed": true, "name": info.name, "saved": args.save })
                    .to_string(),
                summary: oa_i18n::tf("Closed {}", &[&info.name]),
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

    fn schema_for(&self, app: Option<oa_core::AppKind>) -> serde_json::Value {
        static CACHE: std::sync::OnceLock<[serde_json::Value; 4]> = std::sync::OnceLock::new();
        cached_schema(&CACHE, schema_of::<LocateArgs>, app)
    }

    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        parse_doc_args::<LocateArgs>(args.clone()).map(drop)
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
            let args = parse_doc_args::<LocateArgs>(args)?;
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

// The argument toolkit lives in `oa_agent::args` (D10), shared with every other tool crate; these
// names stay so the tools of this crate (and callers of `oa_tools::document::decode`) keep working.
pub use oa_agent::args::decode;
pub(crate) use oa_agent::args::{parse as parse_args, schema_of};

/// [`parse_args`] for arguments that carry `Target`s or `ReadQuery`s (`document.read`, `.edit`,
/// `.locate`): unknown fields are refused by serde, naming the fields that exist, and for the unit
/// variants (`{"target":"document"}`, `{"query":"summary"}`), which serde lets through with any
/// extra field, by [`oa_office::strict::unit_variant_fields`].
pub(crate) fn parse_doc_args<T: serde::de::DeserializeOwned>(
    args: serde_json::Value,
) -> Result<T, ToolError> {
    let invalid = |m: String| ToolError::InvalidArgs(m);
    match serde_json::from_value::<T>(args.clone()) {
        Ok(v) => {
            oa_office::strict::unit_variant_fields(&args).map_err(invalid)?;
            Ok(v)
        }
        Err(_) => {
            // Both tries failed: the error names the place; otherwise the decoded form parsed.
            let v = parse_args::<T>(args.clone())?;
            oa_office::strict::unit_variant_fields(&oa_agent::args::unstringify(args)).map_err(invalid)?;
            Ok(v)
        }
    }
}

/// `document.edit`'s arguments, checked as far as they can be without the document: they parse
/// (a refused operation is named by its number and tag), there is at least one operation, and
/// every operation passes [`EditOp::validate`]. `check` and `run` both read through here.
fn parse_edit_args(args: serde_json::Value) -> Result<EditArgs, ToolError> {
    let parsed = parse_doc_args::<EditArgs>(args.clone()).map_err(|e| failing_op(&args).unwrap_or(e))?;
    if parsed.ops.is_empty() {
        return Err(ToolError::InvalidArgs(
            "ops must contain at least one operation".into(),
        ));
    }
    for (i, op) in parsed.ops.iter().enumerate() {
        op.validate()
            .map_err(|m| ToolError::InvalidArgs(format!("operation {} ({}): {m}", i + 1, op.tag())))?;
    }
    Ok(parsed)
}

/// The first operation of `args.ops` that does not parse, as "operation 2 (format_text): unknown
/// field `colour`, …": more use to the model than a position in the JSON.
fn failing_op(args: &serde_json::Value) -> Option<ToolError> {
    let ops = oa_agent::args::unstringify(args.get("ops")?.clone());
    ops.as_array()?.iter().enumerate().find_map(|(i, raw)| {
        let raw = oa_agent::args::unstringify(raw.clone());
        let e = serde_json::from_value::<EditOp>(raw.clone()).err()?;
        let tag = raw.get("op").and_then(serde_json::Value::as_str).unwrap_or("?");
        Some(ToolError::InvalidArgs(format!(
            "operation {} ({tag}): {e}",
            i + 1
        )))
    })
}

/// The schema `document.edit`, `.read` or `.locate` shows the model while docked to `app`: only
/// the operations, targets, read queries and formatting fields that program supports
/// ([`oa_office::catalog`]), with terse descriptions ([`oa_agent::args::compact_schema`]); every
/// operation of every program, each labelled with its programs and without field descriptions,
/// when the panel is not docked to Word, Excel or PowerPoint (or works in the background). The
/// rest stays reachable through `document.capabilities`, and arguments are still checked against
/// the full schema.
fn schema_for_app(full: &serde_json::Value, app: Option<oa_core::AppKind>) -> serde_json::Value {
    use oa_office::catalog;
    let kind = app.and_then(oa_core::AppKind::family);
    let mut s = full.clone();
    keep_variants(&mut s, "/$defs/EditOp/oneOf", "op", &catalog::ops_for(kind));
    brief_variants(&mut s, "/$defs/EditOp/oneOf", "op", &catalog::brief_ops_for(kind));
    keep_variants(
        &mut s,
        "/$defs/Target/oneOf",
        "target",
        &catalog::targets_for(kind),
    );
    // document.read and document.locate go out with document.edit, whose schema spells out the
    // targets: theirs refers to it instead of repeating it.
    if s.pointer("/$defs/EditOp").is_none()
        && let Some(target) = s.pointer_mut("/$defs/Target")
    {
        *target = serde_json::json!({
            "type": "object",
            "description": "A target exactly as document.edit takes it, e.g. {\"target\":\"paragraphs\",\"from\":3,\"to\":3}."
        });
    }
    keep_variants(
        &mut s,
        "/$defs/ReadQuery/oneOf",
        "query",
        &catalog::queries_for(kind),
    );
    keep_properties(
        &mut s,
        "/$defs/TextFormat/properties",
        &catalog::text_fields_for(kind),
    );
    keep_properties(
        &mut s,
        "/$defs/ParagraphFormat/properties",
        &catalog::paragraph_fields_for(kind),
    );
    oa_agent::args::prune_defs(&mut s);
    let mut s = oa_agent::args::compact_schema(&s);
    if kind.is_some() {
        // The format fields say what they are by their names (units included: _pt, _chars,
        // _lines); only the ones whose meaning the name does not carry keep a description here.
        keep_descriptions(&mut s, "/$defs/TextFormat/properties", TEXT_FIELDS_DESCRIBED);
        keep_descriptions(
            &mut s,
            "/$defs/ParagraphFormat/properties",
            PARAGRAPH_FIELDS_DESCRIBED,
        );
    }
    if kind == Some(DocKind::Excel) {
        // Excel's vocabulary is the largest: fields whose names say what they are go without.
        drop_descriptions_named(&mut s, EXCEL_FIELDS_UNDESCRIBED);
    }
    if kind == Some(DocKind::PowerPoint) {
        // PowerPoint's shapes (S3): the look and the text frame of a shape spell themselves out
        // in their field names, and the animation and transition lists show the common names
        // (every name is accepted; document.capabilities lists them all).
        drop_descriptions_named(&mut s, PPT_FIELDS_UNDESCRIBED);
        common_only(
            &mut s,
            "AnimEffect",
            oa_office::AnimEffect::COMMON.iter().map(|e| e.as_str()),
        );
        common_only(
            &mut s,
            "TransitionEffect",
            oa_office::TransitionEffect::COMMON.iter().map(|e| e.as_str()),
        );
    }
    if kind != Some(DocKind::Excel) {
        // A shape's look as one line of field names (S3): the full ShapeStyle with its shadow,
        // glow and gradient parts is several KB; arguments are still checked against all of it.
        compact_style(&mut s);
    }
    if kind != Some(DocKind::PowerPoint) {
        // Fields only PowerPoint reads (a table's or a picture's place on a slide, slide sizes).
        for op in ["insert_table", "insert_image", "page_setup"] {
            drop_variant_fields(&mut s, op, PPT_ONLY_FIELDS);
        }
    }
    // "Arguments of `document.edit`" says nothing the tool's description does not.
    if let Some(root) = s.as_object_mut() {
        root.remove("description");
    }
    if kind.is_none() {
        // Every program's vocabulary at once, in the same budget: one line per operation, which
        // says the programs that have it; the field names stand on their own, and
        // document.capabilities has every field's description.
        oa_agent::args::strip_field_descriptions(&mut s);
        label_programs(&mut s, "/$defs/EditOp/oneOf", "op", catalog::OPS);
        label_programs(&mut s, "/$defs/Target/oneOf", "target", catalog::TARGETS);
        label_programs(&mut s, "/$defs/ReadQuery/oneOf", "query", catalog::QUERIES);
    }
    s
}

/// Prefix the description of every variant at `pointer` that not all programs have with the
/// programs that do ("Excel: …"), from the catalog's support matrix.
fn label_programs(
    schema: &mut serde_json::Value,
    pointer: &str,
    tag: &str,
    table: &[oa_office::catalog::Support],
) {
    let Some(variants) = schema
        .pointer_mut(pointer)
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    for v in variants {
        let Some(name) = v
            .pointer(&format!("/properties/{tag}/const"))
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let Some(entry) = table.iter().find(|e| e.name == name) else {
            continue;
        };
        if entry.programs.len() == 3 {
            continue;
        }
        let programs = entry
            .programs
            .iter()
            .map(|k| kind_name(*k))
            .collect::<Vec<_>>()
            .join("/");
        let description = v
            .get("description")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        v["description"] = serde_json::Value::String(format!("{programs}: {description}"));
    }
}

/// Replace the variants at `pointer` whose `tag` is in `names` by one variant that lists their
/// names only: their fields (and summaries) come from document.capabilities (see
/// `oa_office::catalog::BRIEF_OPS`).
fn brief_variants(schema: &mut serde_json::Value, pointer: &str, tag: &str, names: &[&str]) {
    let Some(variants) = schema
        .pointer_mut(pointer)
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    let mut listed = Vec::new();
    variants.retain(|v| {
        match v
            .pointer(&format!("/properties/{tag}/const"))
            .and_then(serde_json::Value::as_str)
            .filter(|n| names.contains(n))
        {
            Some(name) => {
                listed.push(name.to_owned());
                false
            }
            None => true,
        }
    });
    if listed.is_empty() {
        return;
    }
    variants.push(serde_json::json!({
        "description": format!(
            "More operations: call document.capabilities {{\"{tag}\":\"<name>\"}} for one's fields before using it."
        ),
        "properties": { tag: { "enum": listed } },
        "required": [tag],
        "type": "object",
    }));
}

/// Fields of `insert_table`, `insert_image` and `page_setup` only PowerPoint reads.
const PPT_ONLY_FIELDS: &[&str] = &[
    "left_pt",
    "top_pt",
    "height_pt",
    "col_widths_pt",
    "merges",
    "cell_fills",
    "name",
    "crop_pt",
    "width_pt",
];

/// Fields of the PowerPoint schema shown without a description (S3): their names say what they
/// are; `document.capabilities` has every description.
const PPT_FIELDS_UNDESCRIBED: &[&str] = &[
    "fill",
    "gradient",
    "picture",
    "no_fill",
    "fill_transparency_pct",
    "line",
    "line_width_pt",
    "dash",
    "no_line",
    "line_transparency_pct",
    "arrow_begin",
    "arrow_end",
    "shadow",
    "glow",
    "soft_edge_pt",
    "bevel",
    "bevel_width_pt",
    "bevel_height_pt",
    "depth_pt",
    "depth_color",
    "material",
    "margins_pt",
    "autofit",
    "orientation",
    "wrap",
    "columns",
    "left_pt",
    "top_pt",
    "width_pt",
    "height_pt",
    "rotation_deg",
    "name",
    "visible",
    "lock_aspect",
    "delay_s",
    "duration_s",
    "repeat",
    "rewind",
    "until_next_click",
    "after_color",
    "color",
    "style",
    "text_frame",
    "format",
    "text",
    "slide",
    "flip",
    "kind",
    "direction",
    "trigger",
    "trigger_shape",
    "by",
    "after",
    "effect",
    "path_pt",
];

/// Show only `common` names of the string enum `$defs/<def>`, saying the rest exist.
fn common_only<'a>(schema: &mut serde_json::Value, def: &str, common: impl Iterator<Item = &'a str>) {
    let Some(d) = schema.pointer_mut(&format!("/$defs/{def}")) else {
        return;
    };
    let names: Vec<serde_json::Value> = common.map(serde_json::Value::from).collect();
    d["enum"] = serde_json::Value::Array(names);
    d["description"] = serde_json::Value::from(
        "Common names; PowerPoint has many more (document.capabilities lists every one)",
    );
}

/// Replace the `ShapeStyle` definition by one object whose description names its fields.
fn compact_style(schema: &mut serde_json::Value) {
    let Some(d) = schema.pointer_mut("/$defs/ShapeStyle") else {
        return;
    };
    *d = serde_json::json!({
        "type": "object",
        "description": "Only what is given changes: fill (colour) | gradient {stops:[{color,position_pct,transparency_pct}],angle_deg,kind} | picture (path) | no_fill; fill_transparency_pct; line, line_width_pt, dash, no_line, line_transparency_pct, arrow_begin, arrow_end (triangle, open, stealth, diamond, oval); shadow {visible,color,blur_pt,offset_x_pt,offset_y_pt,transparency_pct,inner}; glow {color,radius_pt,transparency_pct}; soft_edge_pt; reflection 0-9; bevel (circle, slope, angle, soft_round, convex, art_deco …), bevel_width_pt, bevel_height_pt, depth_pt, depth_color, rotation_3d_deg [x,y,z], material (matte, plastic, metal, soft_metal, flat, clear …)"
    });
    oa_agent::args::prune_defs(schema);
}
/// Remove `fields` from the properties of the `document.edit` operation `op`.
fn drop_variant_fields(schema: &mut serde_json::Value, op: &str, fields: &[&str]) {
    let Some(variants) = schema
        .pointer_mut("/$defs/EditOp/oneOf")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    for v in variants {
        if v.pointer("/properties/op/const")
            .and_then(serde_json::Value::as_str)
            != Some(op)
        {
            continue;
        }
        // insert_image's width_pt is Word's too.
        let keep_width = op == "insert_image";
        if let Some(props) = v.get_mut("properties").and_then(serde_json::Value::as_object_mut) {
            for f in fields {
                if !(keep_width && *f == "width_pt") {
                    props.remove(*f);
                }
            }
        }
    }
}

/// Character-format fields whose description the per-program schema keeps.
const TEXT_FIELDS_DESCRIBED: &[&str] = &[
    "font",
    "east_asian_font",
    "size",
    "size_name",
    "size_steps",
    "size_delta",
    "underline",
    "emphasis",
];
/// Paragraph-format fields whose description the per-program schema keeps.
const PARAGRAPH_FIELDS_DESCRIBED: &[&str] = &[
    "alignment",
    "first_line_indent_chars",
    "hanging_indent_chars",
    "line_spacing",
    "line_spacing_pt",
    "space_before_lines",
    "outline_level",
];

/// Fields of the Excel schema shown without a description: their names (units included) say what
/// they are; `document.capabilities` has every description.
const EXCEL_FIELDS_UNDESCRIBED: &[&str] = &[
    "sheet",
    "source_sheet",
    "dest_sheet",
    "name",
    "title",
    "anchor",
    "left_pt",
    "top_pt",
    "width_pt",
    "height_pt",
    "row_height_pt",
    "column_width_chars",
    "column_width",
    "descending",
    "has_header",
    "english",
    "autofit",
    "autofit_rows",
    "wrap",
    "shrink_to_fit",
    "fill",
    "gradient",
    "h_align",
    "v_align",
    "indent",
    "merge",
    "orientation_deg",
    "border_color",
    "caption",
    "field",
    "edge",
    "style",
    "weight",
    "color",
    "dest_cell",
    "paragraph",
    "sentence",
    "word",
    "occurrence",
    "plot_by",
    "chart_type",
    "axis",
    "x_values",
    "rows",
    "columns",
    "filters",
    "calculated",
    "group",
    "step",
    "by",
    "column",
    "percentiles",
    "bins",
    "dest",
    "r1c1",
    "new_sheet",
    "aggregate",
    "match_case",
    "whole_word",
    "format",
    "target",
    "at",
    "top_left",
];

/// Drop the description of every property (at any depth) named in `names`.
fn drop_descriptions_named(schema: &mut serde_json::Value, names: &[&str]) {
    match schema {
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::Object(props)) = map.get_mut("properties") {
                for (name, prop) in props.iter_mut() {
                    if names.contains(&name.as_str())
                        && let Some(p) = prop.as_object_mut()
                    {
                        p.remove("description");
                    }
                }
            }
            for v in map.values_mut() {
                drop_descriptions_named(v, names);
            }
        }
        serde_json::Value::Array(items) => {
            for v in items {
                drop_descriptions_named(v, names);
            }
        }
        _ => {}
    }
}

/// Drop the descriptions of the properties at `pointer` not named in `keep`.
fn keep_descriptions(schema: &mut serde_json::Value, pointer: &str, keep: &[&str]) {
    if let Some(props) = schema
        .pointer_mut(pointer)
        .and_then(serde_json::Value::as_object_mut)
    {
        for (name, prop) in props.iter_mut() {
            if !keep.contains(&name.as_str())
                && let Some(p) = prop.as_object_mut()
            {
                p.remove("description");
            }
        }
    }
}

/// Keep only the variants of the tagged enum at `pointer` whose `tag` is in `names`.
fn keep_variants(schema: &mut serde_json::Value, pointer: &str, tag: &str, names: &[&str]) {
    if let Some(variants) = schema
        .pointer_mut(pointer)
        .and_then(serde_json::Value::as_array_mut)
    {
        variants.retain(|v| {
            v.pointer(&format!("/properties/{tag}/const"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|name| names.contains(&name))
        });
    }
}

/// Keep only the properties at `pointer` named in `names`.
fn keep_properties(schema: &mut serde_json::Value, pointer: &str, names: &[String]) {
    if let Some(props) = schema
        .pointer_mut(pointer)
        .and_then(serde_json::Value::as_object_mut)
    {
        props.retain(|name, _| names.contains(name));
    }
}

/// [`schema_for_app`] computed once per document family (and once for "every program").
fn cached_schema(
    cache: &'static std::sync::OnceLock<[serde_json::Value; 4]>,
    full: fn() -> serde_json::Value,
    app: Option<oa_core::AppKind>,
) -> serde_json::Value {
    let all = cache.get_or_init(|| {
        let full = full();
        [
            schema_for_app(&full, None),
            schema_for_app(&full, Some(oa_core::AppKind::Word)),
            schema_for_app(&full, Some(oa_core::AppKind::Excel)),
            schema_for_app(&full, Some(oa_core::AppKind::PowerPoint)),
        ]
    });
    let i = match app.and_then(oa_core::AppKind::family) {
        None => 0,
        Some(DocKind::Word) => 1,
        Some(DocKind::Excel) => 2,
        Some(DocKind::PowerPoint) => 3,
    };
    all[i].clone()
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
    fn the_document_file_is_its_folder_and_name() {
        let dir = std::env::temp_dir().join(format!("oa-docfile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("报告.docx");
        std::fs::write(&file, b"x").expect("write");
        let info = |path: Option<String>| DocInfo {
            app: oa_core::AppKind::Word,
            kind: DocKind::Word,
            app_version: String::new(),
            name: "报告.docx".into(),
            path,
            saved: true,
            read_only: false,
            protected_view: false,
            units: 1,
            size_hint: 1,
        };
        let want = Some(file.display().to_string());
        assert_eq!(
            doc_file(&info(Some(dir.display().to_string()))),
            want,
            "Office's folder"
        );
        assert_eq!(
            doc_file(&info(Some(file.display().to_string()))),
            want,
            "a full path"
        );
        assert_eq!(doc_file(&info(None)), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn open_and_the_driver_agree_on_what_word_opens() {
        assert_eq!(WORD_OPEN_EXTENSIONS, oa_office_com::save::WORD_OPENS);
        for ext in WORD_OPEN_EXTENSIONS {
            let p = PathBuf::from(format!("x.{}", ext.to_uppercase()));
            assert_eq!(open_kind_of(&p).ok(), Some(DocKind::Word), "{ext}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn open_and_the_driver_agree_on_what_excel_opens() {
        assert_eq!(EXCEL_OPEN_EXTENSIONS, oa_office_com::save::EXCEL_OPENS);
        for ext in EXCEL_OPEN_EXTENSIONS {
            let p = PathBuf::from(format!("x.{}", ext.to_uppercase()));
            assert_eq!(open_kind_of(&p).ok(), Some(DocKind::Excel), "{ext}");
        }
        let e = open_kind_of(&PathBuf::from("x.key")).unwrap_err().to_string();
        assert!(e.contains("ods") && e.contains("odp"), "{e}");
    }

    #[cfg(windows)]
    #[test]
    fn open_and_the_driver_agree_on_what_powerpoint_opens() {
        assert_eq!(PPT_OPEN_EXTENSIONS, oa_office_com::save::PPT_OPENS);
        for ext in PPT_OPEN_EXTENSIONS {
            let p = PathBuf::from(format!("x.{}", ext.to_uppercase()));
            assert_eq!(open_kind_of(&p).ok(), Some(DocKind::PowerPoint), "{ext}");
        }
    }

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
            overwrite: false,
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
            overwrite: false,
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
            overwrite: false,
        };
        let SaveTarget::SaveAs { path } = save_target_in(&args, DocKind::Word, out.path()) else {
            panic!("save-as");
        };
        assert!(PathBuf::from(&path).starts_with(out.path()), "{path}");
        assert!(path.ends_with("evil.docx"), "{path}");
    }

    #[test]
    fn saving_over_an_existing_file_needs_overwrite() {
        let out = tempfile::tempdir().expect("temp dir");
        let ctx = bg_ctx(out.path());
        std::fs::write(out.path().join("报告.docx"), b"old").expect("write");
        std::fs::write(out.path().join("报告.pdf"), b"old").expect("write");
        let save = |target: SaveWhere, overwrite: bool| {
            save_target_for(
                &ctx,
                &SaveArgs {
                    target,
                    keep_original: false,
                    overwrite,
                },
                DocKind::Word,
            )
        };
        let as_ = || SaveWhere::As {
            path: "报告".into()
        };
        let pdf = || SaveWhere::Pdf {
            path: "报告".into()
        };
        let err = save(as_(), false).expect_err("an existing file is refused");
        assert!(err.to_string().contains("overwrite"), "{err}");
        assert!(save(pdf(), false).is_err(), "a PDF too");
        let Ok(SaveTarget::SaveAs { path }) = save(as_(), true) else {
            panic!("with overwrite the same path is used");
        };
        assert_eq!(PathBuf::from(path), out.path().join("报告.docx"));
        assert!(matches!(
            save(
                SaveWhere::As {
                    path: "新的".into()
                },
                false
            ),
            Ok(SaveTarget::SaveAs { .. })
        ));
        assert_eq!(
            save(SaveWhere::InPlace, false).ok(),
            Some(SaveTarget::Save),
            "in place is never refused"
        );
        assert_eq!(
            DocumentSave.risk(&serde_json::json!({ "where": "as", "path": "a", "overwrite": true })),
            Risk::Destructive
        );
        assert_eq!(
            DocumentSave.risk(&serde_json::json!({ "where": "in_place", "overwrite": true })),
            Risk::SaveFile
        );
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
