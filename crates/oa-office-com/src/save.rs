//! Saving, and where documents live (§8.5).
//!
//! Three rules, and they are the user's rules rather than Office's defaults:
//!
//! 1. **A document that came from a file is saved back to that file.** The user opened
//!    `报告.docx` from somewhere; they expect their file to change, not a copy to appear.
//! 2. **A new document goes to the Desktop.** An unsaved document has no path, and Office would
//!    put it in "Documents" — but the user asked for a file they can see. The name comes from
//!    what they asked for ("标题是历史漫谈" → `历史漫谈.docx`).
//! 3. **The original is only kept when asked.** A backup is a copy of the file *as it was before
//!    this session*, written next to it as `<name> (备份 <timestamp>).<ext>`, and it is made
//!    before the first save, never after.
//!
//!    *One exception (S1):* a document the agent opened from a **PDF** is saved in place by
//!    exporting a PDF over the original again — Word converted the PDF into an editable document
//!    on opening, so the new PDF is laid out by Word, not a copy of the original's layout. Because
//!    that loses something the user never asked to lose, the original PDF is backed up beside
//!    itself before the first in-place save of the session, without being asked, and the save
//!    reports both the backup and the warning ([`oa_office::FROM_PDF_WARNING`]).
//!
//! A document opened from a file keeps that file's format when it is saved in place: .rtf stays
//! RTF, .odt OpenDocument (`wdFormatOpenDocumentText`), .doc Word 97, .txt plain text (UTF-8).
//!
//! Before Word saves or exports a PDF it updates the document's numbering, reference and
//! table-of-contents fields ([`crate::word_layout::update_fields`]), so page numbers and caption
//! numbers are not stale in the file — except with tracked changes on (the update would become
//! revisions) or in a very long document (it could hold Word longer than the hang detector
//! waits); the save then says so. A PDF gets bookmarks from the headings.
//!
//! Office's own `SaveAs` would happily overwrite another file; every path built here is made
//! unique first, so "new file" never silently destroys an existing one.

use std::path::{Path, PathBuf};

use oa_office::{OfficeError, SaveReport, SaveTarget};

use crate::dispatch::{Arg, Dispatch};
use crate::session::Session;

/// `WdSaveFormat.wdFormatPDF` / `XlFixedFormatType.xlTypePDF` / `PpSaveAsFileType.ppSaveAsPDF`.
const WD_FORMAT_PDF: i32 = 17;
/// `WdSaveFormat.wdFormatText` and `wdFormatOpenDocumentText`.
const WD_FORMAT_TEXT: i32 = 2;
const WD_FORMAT_ODT: i32 = 23;
/// `msoEncodingUTF8`: plain text is written as UTF-8, whatever the system code page.
const MSO_ENCODING_UTF8: i32 = 65001;
/// `wdExportCreateHeadingBookmarks`: a PDF outline from the headings.
const WD_EXPORT_HEADING_BOOKMARKS: i32 = 1;
const PP_SAVE_AS_PDF: i32 = 32;

/// Characters Windows forbids in a file name, plus the ones that confuse Office.
const FORBIDDEN: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// The user's Desktop, where new documents go.
///
/// `USERPROFILE\Desktop` is where it is on every Windows install that has not been redirected;
/// when the folder is missing (redirected to OneDrive, for instance) the profile root is used, so
/// a file still lands somewhere the user can find rather than failing.
pub fn desktop_dir() -> PathBuf {
    let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    if let Some(profile) = profile {
        let desktop = profile.join("Desktop");
        if desktop.is_dir() {
            return desktop;
        }
        // OneDrive-redirected desktops live here.
        if let Some(onedrive) = std::env::var_os("OneDrive").map(PathBuf::from) {
            let redirected = onedrive.join("Desktop");
            if redirected.is_dir() {
                return redirected;
            }
        }
        return profile;
    }
    std::env::temp_dir()
}

/// Turn what the user called the document into a usable file name (no extension).
///
/// Keeps the user's own words — including Chinese — and only removes what Windows cannot store.
/// An empty or all-punctuation name falls back to a dated default rather than producing `.docx`
/// with no stem.
pub fn safe_stem(title: &str) -> String {
    let cleaned: String = title
        .trim()
        .chars()
        .map(|c| {
            if FORBIDDEN.contains(&c) || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    // Windows also rejects a trailing dot or space.
    let cleaned = cleaned.trim_end_matches(['.', ' ']).to_owned();
    if cleaned.is_empty() {
        return "新建文档".to_owned();
    }
    // `CON.docx`, `nul.docx`, ... name devices on Windows, on the Desktop as anywhere.
    let first = cleaned
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(first.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (first.len() == 4
            && (first.starts_with("COM") || first.starts_with("LPT"))
            && first.ends_with(|c: char| c.is_ascii_digit() && c != '0'));
    let cleaned = if reserved { format!("_{cleaned}") } else { cleaned };
    // 120 characters leaves room for the extension and a uniqueness suffix inside MAX_PATH.
    cleaned.chars().take(120).collect()
}

/// Default extension for a document kind.
pub fn extension_of(kind: oa_core::DocKind) -> &'static str {
    match kind {
        oa_core::DocKind::Word => "docx",
        oa_core::DocKind::Excel => "xlsx",
        oa_core::DocKind::PowerPoint => "pptx",
    }
}

/// Where a newly created document should be saved: the Desktop, named after the user's title.
pub fn new_document_path(title: &str, kind: oa_core::DocKind) -> PathBuf {
    let path = desktop_dir().join(format!("{}.{}", safe_stem(title), extension_of(kind)));
    unique(&path)
}

/// Make a path unique by appending " (2)", " (3)" … before the extension.
///
/// Saving a "new" document must never overwrite one the user already has.
pub fn unique(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    for n in 2..1000u32 {
        let candidate = if ext.is_empty() {
            parent.join(format!("{stem} ({n})"))
        } else {
            parent.join(format!("{stem} ({n}).{ext}"))
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    path.to_path_buf()
}

/// Path of the backup for `original`: `<name> (备份 YYYYMMDD-HHMMSS).<ext>`, next to it.
pub fn backup_path(original: &Path, stamp: &str) -> PathBuf {
    let stem = original
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = original
        .extension()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = original
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let name = if ext.is_empty() {
        format!("{stem} (备份 {stamp})")
    } else {
        format!("{stem} (备份 {stamp}).{ext}")
    };
    unique(&parent.join(name))
}

/// Copy `original` beside itself as a backup, returning where it went.
///
/// Called before the first save of a session, and only when the user asked for the original to be
/// kept — silently duplicating everyone's files would be its own kind of damage.
pub fn make_backup(original: &Path, stamp: &str) -> Result<PathBuf, OfficeError> {
    if !original.is_file() {
        return Err(OfficeError::InvalidArgument(format!(
            "{} does not exist, so it cannot be backed up",
            original.display()
        )));
    }
    let target = backup_path(original, stamp);
    std::fs::copy(original, &target).map_err(|e| {
        OfficeError::InvalidArgument(format!("could not back up {}: {e}", original.display()))
    })?;
    Ok(target)
}

/// `WdSaveFormat` for a file name's extension; unknown extensions get the default (.docx).
pub(crate) fn word_format_for(path: &str) -> i32 {
    word_known_format(path).unwrap_or(16) // wdFormatDocumentDefault (.docx)
}

/// `WdSaveFormat` of an extension we know exactly, `None` for anything else.
fn word_known_format(path: &str) -> Option<i32> {
    let ext = Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    Some(match ext.as_str() {
        "docx" => 16,            // wdFormatDocumentDefault
        "doc" => 0,              // wdFormatDocument97
        "dot" => 1,              // wdFormatTemplate97
        "txt" => WD_FORMAT_TEXT, // wdFormatText
        "rtf" => 6,              // wdFormatRTF
        "htm" | "html" => 8,     // wdFormatHTML
        "docm" => 13,            // wdFormatXMLDocumentMacroEnabled
        "dotx" => 14,            // wdFormatXMLTemplate
        "dotm" => 15,            // wdFormatXMLTemplateMacroEnabled
        "odt" => WD_FORMAT_ODT,  // wdFormatOpenDocumentText
        "pdf" => WD_FORMAT_PDF,  // wdFormatPDF
        _ => return None,
    })
}

/// The extensions `document.open` hands to Word.
pub const WORD_OPENS: &[&str] = &[
    "docx", "docm", "doc", "dotx", "rtf", "odt", "txt", "htm", "html", "pdf",
];

/// `SaveAs2(FileName, FileFormat[, …, Encoding])`: plain text gets UTF-8, everything else its
/// format alone. Word's alerts are off for the call: a format with fewer features than Word's own
/// (RTF, ODT, .doc) may otherwise stop to ask whether to keep it.
fn save_as2(s: &Session, path: &str, format: i32) -> Result<(), OfficeError> {
    let mut args = vec![Arg::Str(path), Arg::I32(format)];
    if format == WD_FORMAT_TEXT {
        // LockComments … SaveAsAOCELetter (10 arguments), then Encoding.
        args.extend(std::iter::repeat_with(|| Arg::Missing).take(9));
        args.push(Arg::I32(MSO_ENCODING_UTF8));
    }
    with_alerts_off(s, || {
        s.document
            .call("SaveAs2", &args)
            .or_else(|_| s.document.call("SaveAs", &[Arg::Str(path), Arg::I32(format)]))
            .map(drop)
    })
}

/// Run `f` with Word's alerts off (`wdAlertsNone`), putting the user's setting back after.
fn with_alerts_off<T>(s: &Session, f: impl FnOnce() -> Result<T, OfficeError>) -> Result<T, OfficeError> {
    let previous = s.application.val("DisplayAlerts").ok().and_then(|v| v.as_i64());
    let _ = s.application.put("DisplayAlerts", Arg::I32(0));
    let out = f();
    if let Some(level) = previous {
        let _ = s
            .application
            .put("DisplayAlerts", Arg::I32(i32::try_from(level).unwrap_or(-1)));
    }
    out
}

/// `Document.ExportAsFixedFormat` as PDF with a heading outline: OutputFileName, ExportFormat,
/// OpenAfterExport, OptimizeFor (print), Range (all), From, To, Item (content), IncludeDocProps,
/// KeepIRM, CreateBookmarks, DocStructureTags.
fn export_pdf(s: &Session, path: &str) -> Result<(), OfficeError> {
    s.document
        .call(
            "ExportAsFixedFormat",
            &[
                Arg::Str(path),
                Arg::I32(WD_FORMAT_PDF),
                Arg::Bool(false),
                Arg::I32(0),
                Arg::I32(0),
                Arg::Missing,
                Arg::Missing,
                Arg::I32(0),
                Arg::Bool(true),
                Arg::Bool(true),
                Arg::I32(WD_EXPORT_HEADING_BOOKMARKS),
                Arg::Bool(true),
            ],
        )
        .map(drop)
}

/// Word keeps the PDF it converted open (and locked) as the document's file: before the first
/// in-place save the converted document is saved once as a working .docx in the temp folder,
/// which lets go of the PDF. The user's file stays the PDF; the working copy is only Word's.
fn release_pdf(s: &Session, original: &Path) -> Result<(), OfficeError> {
    let full = s.document.string("FullName").unwrap_or_default();
    if !Path::new(&full)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
    {
        return Ok(());
    }
    let folder = std::env::temp_dir().join("OctoAgent").join("pdf-edits");
    std::fs::create_dir_all(&folder)
        .map_err(|e| OfficeError::Com(format!("cannot create {}: {e}", folder.display())))?;
    let stem = original
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".into());
    let work = unique(&folder.join(format!("{stem}.docx")));
    save_as2(s, &work.display().to_string(), 16)
}

/// Export a PDF over `original`, the PDF the document was converted from. Word refuses to write
/// to the file it opened ("read-only", measured 2026-10-09), so the PDF is exported next to it
/// first and then moved over it.
fn export_pdf_over(s: &Session, original: &Path) -> Result<(), OfficeError> {
    let stem = original
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".into());
    let fresh = unique(&original.with_file_name(format!("{stem} (OctoAgent).pdf")));
    export_pdf(s, &fresh.display().to_string())?;
    let moved = std::fs::rename(&fresh, original).or_else(|_| {
        std::fs::copy(&fresh, original).map(drop)?;
        std::fs::remove_file(&fresh)
    });
    moved.map_err(|e| {
        OfficeError::Com(format!(
            "the new PDF is at {}, but it could not replace {}: {e}",
            fresh.display(),
            original.display()
        ))
    })
}

/// Refresh the fields before a save or export (see the module docs); the warnings say when it
/// did not happen.
fn refresh_fields(s: &Session) -> Vec<String> {
    let length = s.document.obj("Content").and_then(|c| c.int("End")).unwrap_or(0);
    if length > crate::word_layout::LONG_DOCUMENT {
        return vec![
            "the fields and tables of contents were not refreshed before saving (a very long document); run update_fields first if numbers changed".into(),
        ];
    }
    // The updates are one undo record of their own, which the batch's undo accounts for
    // (`word_edit::undo`): loose, they would sit on Word's undo stack above the agent's batch and
    // the next undo would take back a field update instead of the batch.
    let record = crate::word_edit::UndoRecord::start(&s.application, "OctoAgent: update fields");
    let recorded = record.is_active();
    let refreshed = crate::word_layout::update_fields(&s.document);
    record.end();
    match refreshed {
        Ok((warnings, updated)) => {
            if recorded && updated > 0 {
                crate::word_edit::note_field_refresh(s.id);
            }
            warnings
        }
        Err(e) => vec![format!("the fields could not be refreshed before saving: {e}")],
    }
}

/// Save a Word document.
pub(crate) fn word(s: &Session, target: &SaveTarget) -> Result<SaveReport, OfficeError> {
    let mut report = SaveReport {
        warnings: refresh_fields(s),
        backup: None,
    };
    match target {
        SaveTarget::Save => match s.opened.as_deref().filter(|o| o.from_pdf) {
            Some(opened) => {
                // The exception to rule 3 (module docs): back the PDF up once, then export over it.
                if opened.backup.borrow().is_none() {
                    let stamp = backup_stamp();
                    let copy = make_backup(&opened.path, &stamp)?;
                    *opened.backup.borrow_mut() = Some(copy);
                }
                report.backup = opened.backup.borrow().as_ref().map(|p| p.display().to_string());
                release_pdf(s, &opened.path)?;
                export_pdf_over(s, &opened.path)?;
                // Word still holds the converted document; it is in its file now.
                let _ = s.document.put("Saved", Arg::Bool(true));
                report.warnings.push(oa_office::FROM_PDF_WARNING.to_owned());
            }
            None => word_save_in_place(s)?,
        },
        SaveTarget::SaveAs { path } => {
            // The format is always passed: without it the legacy `SaveAs` fallback writes the old
            // binary .doc format and refuses a .docx name (0x800A1896, measured 2026-09-25 on a
            // hidden background document).
            if word_known_format(path) == Some(WD_FORMAT_PDF) {
                export_pdf(s, path)?;
            } else {
                save_as2(s, path, word_format_for(path))?;
            }
        }
        SaveTarget::ExportPdf { path } => export_pdf(s, path)?,
    }
    Ok(report)
}

/// `YYYYMMDD-HHMMSS` in local time, for a backup's name (the format `document.save` uses).
fn backup_stamp() -> String {
    // SAFETY: GetLocalTime only returns a SYSTEMTIME by value.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// `XlFileFormat` for an extension (learn.microsoft.com/office/vba/api/excel.xlfileformat).
pub(crate) fn excel_format_for(path: &str) -> i32 {
    let ext = Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "xlsm" => 52, // xlOpenXMLWorkbookMacroEnabled
        "xlsb" => 50, // xlExcel12
        "xls" => 56,  // xlExcel8
        "csv" => 62,  // xlCSVUTF8 (keeps Chinese text)
        "txt" => 42,  // xlUnicodeText
        "xltx" => 54, // xlOpenXMLTemplate
        _ => 51,      // xlOpenXMLWorkbook (.xlsx)
    }
}

/// `PpSaveAsFileType` for an extension (learn.microsoft.com/office/vba/api/powerpoint.ppsaveasfiletype).
pub(crate) fn ppt_format_for(path: &str) -> i32 {
    let ext = Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "ppt" => 1,   // ppSaveAsPresentation
        "pptm" => 25, // ppSaveAsOpenXMLPresentationMacroEnabled
        "ppsx" => 28, // ppSaveAsOpenXMLShow
        "potx" => 26, // ppSaveAsOpenXMLTemplate
        "pdf" => PP_SAVE_AS_PDF,
        _ => 24, // ppSaveAsOpenXMLPresentation (.pptx)
    }
}

/// Save an Excel workbook.
pub(crate) fn excel(s: &Session, target: &SaveTarget) -> Result<(), OfficeError> {
    match target {
        SaveTarget::Save => save_in_place(&s.document, s.kind, "Save"),
        SaveTarget::SaveAs { path } => {
            // The format always follows the extension (without it Excel writes .xlsx content under
            // a .xls/.csv name and warns about the mismatch). Its "keep this format?" prompts are
            // answered by the format we pass, so alerts are off for the call.
            let format = excel_format_for(path);
            let previous = s.application.boolean("DisplayAlerts").unwrap_or(true);
            let _ = s.application.put("DisplayAlerts", Arg::Bool(false));
            let result = s
                .document
                .call("SaveAs", &[Arg::Str(path), Arg::I32(format)])
                .or_else(|e| {
                    if format == 62 {
                        s.document.call("SaveAs", &[Arg::Str(path), Arg::I32(6)])
                    } else {
                        Err(e)
                    }
                });
            let _ = s.application.put("DisplayAlerts", Arg::Bool(previous));
            result.map(|_| ())
        }
        SaveTarget::ExportPdf { path } => s
            .document
            .call("ExportAsFixedFormat", &[Arg::I32(0), Arg::Str(path)])
            .map(|_| ()),
    }
}

/// Save a PowerPoint presentation.
pub(crate) fn powerpoint(s: &Session, target: &SaveTarget) -> Result<(), OfficeError> {
    match target {
        SaveTarget::Save => save_in_place(&s.document, s.kind, "Save"),
        SaveTarget::SaveAs { path } => s
            .document
            .call("SaveAs", &[Arg::Str(path), Arg::I32(ppt_format_for(path))])
            .map(|_| ()),
        SaveTarget::ExportPdf { path } => s
            .document
            .call("SaveAs", &[Arg::Str(path), Arg::I32(PP_SAVE_AS_PDF)])
            .map(|_| ()),
    }
}

/// Word's in-place save.
///
/// `Document.Save` in a hidden Word instance opened an interactive "Save As – Web Page" dialog
/// instead of saving (measured 2026-09-25, twice in a row, on a document created and saved as
/// .docx in the same hidden instance) — and a dialog nobody can see blocks the automation thread
/// until the watchdog ends the instance. `SaveAs2` with the document's own full name and an
/// explicit format writes the same file without any dialog, so that is used whenever the format
/// is known exactly; other formats (e.g. .odt) keep `Document.Save`, which preserves them.
fn word_save_in_place(s: &Session) -> Result<(), OfficeError> {
    let full = s.document.string("FullName").unwrap_or_default();
    let has_folder = !s.document.string("Path").unwrap_or_default().is_empty();
    match word_known_format(&full).filter(|_| has_folder) {
        Some(WD_FORMAT_PDF) => export_pdf(s, &full),
        Some(format) => save_as2(s, &full, format),
        None => save_in_place(&s.document, s.kind, "Save"),
    }
}

/// `Document.Save` — but a document that has never been saved has nowhere to go.
///
/// Office would pop a "Save as" dialog in that case and block the automation thread until someone
/// clicks it. Refusing with a clear message instead is what lets the caller pick a Desktop path
/// and call `SaveAs`.
fn save_in_place(document: &Dispatch, kind: oa_core::DocKind, method: &str) -> Result<(), OfficeError> {
    let path = document.string("Path").unwrap_or_default();
    if path.is_empty() {
        return Err(OfficeError::InvalidArgument(format!(
            "this {} has never been saved, so it has no file to save into — save it somewhere first",
            match kind {
                oa_core::DocKind::Word => "document",
                oa_core::DocKind::Excel => "workbook",
                oa_core::DocKind::PowerPoint => "presentation",
            }
        )));
    }
    document.call(method, &[])?;
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn word_save_format_follows_the_extension() {
        assert_eq!(word_format_for(r"C:\x\报告.docx"), 16);
        assert_eq!(word_format_for("a.DOCX"), 16, "case-insensitive");
        assert_eq!(word_format_for("a.doc"), 0);
        assert_eq!(word_format_for("a.pdf"), WD_FORMAT_PDF);
        assert_eq!(word_format_for("no-extension"), 16);
    }

    #[test]
    fn excel_and_powerpoint_formats_follow_the_extension() {
        assert_eq!(excel_format_for("a.xlsx"), 51);
        assert_eq!(excel_format_for("a.XLS"), 56);
        assert_eq!(excel_format_for("a.csv"), 62);
        assert_eq!(excel_format_for("a.xlsm"), 52);
        assert_eq!(ppt_format_for("a.pptx"), 24);
        assert_eq!(ppt_format_for("a.ppt"), 1);
        assert_eq!(ppt_format_for("a.pdf"), PP_SAVE_AS_PDF);
    }

    #[test]
    fn only_exactly_known_word_formats_are_resaved_with_saveas2() {
        assert_eq!(word_known_format(r"C:\x\报告.docx"), Some(16));
        assert_eq!(word_known_format("a.docm"), Some(13), "macros are kept");
        assert_eq!(word_known_format("a.rtf"), Some(6), "wdFormatRTF");
        assert_eq!(
            word_known_format("a.ODT"),
            Some(23),
            "wdFormatOpenDocumentText (read from Word 2021's type library)"
        );
        assert_eq!(word_known_format("a.txt"), Some(WD_FORMAT_TEXT));
        assert_eq!(
            word_known_format("a.wpd"),
            None,
            "an unknown format keeps Document.Save"
        );
        for ext in WORD_OPENS {
            assert!(
                word_known_format(&format!("x.{ext}")).is_some(),
                "{ext} opens in Word and saves back in its own format"
            );
        }
        assert_eq!(
            word_known_format("文档1"),
            None,
            "an unsaved document has no extension"
        );
    }

    use super::*;

    #[test]
    fn a_title_becomes_a_usable_file_name() {
        assert_eq!(safe_stem("历史漫谈"), "历史漫谈");
        assert_eq!(
            safe_stem("  第一季度 / 报告  "),
            "第一季度 报告",
            "the slash is replaced, not dropped"
        );
        assert_eq!(safe_stem("a<b>c:d\"e|f?g*h"), "a b c d e f g h");
        assert_eq!(safe_stem("trailing dot."), "trailing dot");
        assert_eq!(safe_stem("   "), "新建文档");
        assert_eq!(
            safe_stem("...").as_str(),
            "新建文档",
            "a name of only dots has no stem left"
        );
        assert!(safe_stem(&"字".repeat(500)).chars().count() <= 120);
    }

    #[test]
    fn extensions_follow_the_document_kind() {
        assert_eq!(extension_of(oa_core::DocKind::Word), "docx");
        assert_eq!(extension_of(oa_core::DocKind::Excel), "xlsx");
        assert_eq!(extension_of(oa_core::DocKind::PowerPoint), "pptx");
    }

    #[test]
    fn a_new_path_is_made_unique_rather_than_overwriting() {
        let dir = tempfile::tempdir().expect("temp dir");
        let taken = dir.path().join("报告.docx");
        std::fs::write(&taken, b"existing").expect("write");
        let next = unique(&taken);
        assert_eq!(next.file_name().and_then(|s| s.to_str()), Some("报告 (2).docx"));
        assert!(!next.exists());
        // A free path is returned unchanged.
        let free = dir.path().join("别的.docx");
        assert_eq!(unique(&free), free);
    }

    #[test]
    fn a_backup_sits_next_to_the_original_and_keeps_its_contents() {
        let dir = tempfile::tempdir().expect("temp dir");
        let original = dir.path().join("合同.docx");
        std::fs::write(&original, b"original bytes").expect("write");
        let backup = make_backup(&original, "20260912-153000").expect("backup");
        assert_eq!(
            backup.parent(),
            original.parent(),
            "the backup stays beside the original"
        );
        assert_eq!(
            backup.file_name().and_then(|s| s.to_str()),
            Some("合同 (备份 20260912-153000).docx")
        );
        assert_eq!(std::fs::read(&backup).expect("read"), b"original bytes");
        assert!(original.exists(), "the original is untouched");
    }

    #[test]
    fn backing_up_a_missing_file_is_an_error_not_a_silent_no_op() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("nope.docx");
        assert!(make_backup(&missing, "x").is_err());
    }

    #[test]
    fn a_new_document_is_named_after_the_users_title_and_lands_on_the_desktop() {
        // A title no real Desktop has, so the de-duplication suffix never kicks in.
        let path = new_document_path("oa-test 历史漫谈 7f3c", oa_core::DocKind::Word);
        assert_eq!(
            path.file_name().and_then(|s| s.to_str()),
            Some("oa-test 历史漫谈 7f3c.docx")
        );
        assert_eq!(path.parent(), Some(desktop_dir().as_path()));
    }
}
