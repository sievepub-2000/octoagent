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

use std::path::PathBuf;

use oa_core::DocKind;
use oa_office::{EditOp, ReadQuery, SaveTarget, Target};
use serde::{Deserialize, Serialize};

/// Arguments of `document.read`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ReadArgs {
    /// What to read. Start with `summary` — it returns the structure and the text.
    pub query: ReadQuery,
}

/// Arguments of `document.edit`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EditArgs {
    /// Operations applied in order, as one undo step.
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

// The path helpers live in `oa-office-com` (they are needed on the driver's side too); these are
// thin re-exports so a tool does not have to depend on the COM crate just to build a file name.
#[cfg(windows)]
use oa_office_com::save::{desktop_dir as desktop, extension_of, safe_stem, unique};

#[cfg(not(windows))]
fn desktop() -> PathBuf {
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

/// Turn the tool's save arguments into the driver's request.
pub fn save_target_of(args: &SaveArgs, kind: DocKind) -> SaveTarget {
    match &args.target {
        SaveWhere::InPlace => SaveTarget::Save,
        SaveWhere::As { path } => SaveTarget::SaveAs { path: resolve_save_path(path, kind).display().to_string() },
        SaveWhere::Pdf { path } => {
            // A PDF keeps its own extension whatever the document kind is.
            let raw = PathBuf::from(path.trim());
            let has_folder = raw.parent().is_some_and(|p| !p.as_os_str().is_empty());
            let with_dir = if has_folder { raw } else { desktop().join(raw) };
            let pdf = if with_dir.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
                with_dir
            } else {
                with_dir.with_extension("pdf")
            };
            SaveTarget::ExportPdf { path: unique(&pdf).display().to_string() }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_name_lands_on_the_desktop_with_the_right_extension() {
        let path = resolve_save_path("历史漫谈", DocKind::Word);
        assert_eq!(path.parent(), Some(desktop().as_path()));
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("docx"));
        assert_eq!(path.file_stem().and_then(|s| s.to_str()), Some("历史漫谈"));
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
        let args = SaveArgs { target: SaveWhere::Pdf { path: "演示稿".into() }, keep_original: false };
        let SaveTarget::ExportPdf { path } = save_target_of(&args, DocKind::PowerPoint) else {
            panic!("a pdf request must produce a pdf export");
        };
        assert!(path.ends_with(".pdf"), "{path}");
    }

    #[test]
    fn saving_in_place_carries_no_path() {
        let args = SaveArgs { target: SaveWhere::InPlace, keep_original: false };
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
        assert_eq!(as_new.target, SaveWhere::As { path: "报告.docx".into() });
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
    fn backup_stamps_sort_chronologically() {
        let date = time::Date::from_calendar_date(2026, time::Month::September, 12).expect("date");
        let early = date.with_hms(9, 5, 3).expect("time").assume_utc();
        let late = date.with_hms(15, 30, 0).expect("time").assume_utc();
        assert_eq!(backup_stamp(early), "20260912-090503", "single digits are zero-padded");
        assert!(backup_stamp(early) < backup_stamp(late), "names must sort in time order");
    }
}
