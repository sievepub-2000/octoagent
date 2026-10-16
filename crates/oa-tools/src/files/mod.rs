//! Files outside Office: plain text, Markdown, RTF, PDF and images (2026-10-16).
//!
//! The working rules come from CLI-Anything (HKUDS, see `docs/评估-CLI-Anything-2026-10-16.md`),
//! rebuilt here in Rust on the typed tool contract instead of as Python harnesses:
//!
//! * **look before you change**: `file.info` and `file.read` describe and read a file (outline,
//!   pages, encoding, line numbers) so edits can name exact lines, sections and pixels;
//! * **dry run**: every edit tool takes `dry_run` and then reports what would change without
//!   writing anything;
//! * **one step, one undo**: an edit writes the whole result at once, after a backup that the step
//!   card's undo restores ([`oa_office::UndoToken::FileBackup`]);
//! * **check the output**: what was written is read back and checked ([`verify_output`]); the
//!   same check runs after `document.save` writes a Word / Excel / PowerPoint / PDF file;
//! * **the real program in front**: `file.show` opens a file in its own program (Notepad,
//!   WordPad, Paint, the PDF reader) and docks the panel beside it.
//!
//! Formats are told apart by extension and checked by content; nothing here starts a program.

pub mod image_ops;
pub mod live;
pub mod pdf;
pub mod rtf;
pub mod text;
pub mod tools;

use std::path::{Path, PathBuf};

/// What a file is, by extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    /// txt, log, csv, tsv, json, xml, html, ini, … (edited as lines)
    Text,
    /// md, markdown (lines, plus headings as sections)
    Markdown,
    Rtf,
    Pdf,
    Image,
    /// docx, xlsx, pptx, … (document.open)
    Office,
    Other,
}

/// Extensions read and edited as plain text.
pub const TEXT_EXTS: &[&str] = &[
    "txt", "text", "log", "csv", "tsv", "json", "jsonl", "xml", "html", "htm", "ini", "cfg", "conf", "toml",
    "yaml", "yml", "srt",
];
/// Extensions handled as images.
pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp"];
const OFFICE_EXTS: &[&str] = &[
    "docx", "docm", "doc", "dotx", "odt", "xlsx", "xlsm", "xls", "xlsb", "ods", "pptx", "pptm", "ppt", "odp",
];

pub fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn kind_of(path: &Path) -> FileKind {
    let ext = extension(path);
    match ext.as_str() {
        "md" | "markdown" => FileKind::Markdown,
        "rtf" => FileKind::Rtf,
        "pdf" => FileKind::Pdf,
        e if TEXT_EXTS.contains(&e) => FileKind::Text,
        e if IMAGE_EXTS.contains(&e) => FileKind::Image,
        e if OFFICE_EXTS.contains(&e) => FileKind::Office,
        _ => FileKind::Other,
    }
}

// ── backups for undo ───────────────────────────────────────────────────────────────────────

/// Folder of the backups taken before an edit (one file per step).
fn backup_dir() -> PathBuf {
    std::env::temp_dir().join("OctoAgent").join("undo")
}

/// Copy `path` aside before it is changed, and return the undo token that puts it back. A file
/// that does not exist yet gets a token with no backup: undo then removes the new file.
pub fn backup(path: &Path) -> Result<oa_office::UndoToken, String> {
    let backup = if path.is_file() {
        let dir = backup_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = path
            .file_name()
            .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
        let dest = dir.join(format!("{stamp}-{name}"));
        std::fs::copy(path, &dest).map_err(|e| format!("backup of {}: {e}", path.display()))?;
        Some(dest.to_string_lossy().into_owned())
    } else {
        None
    };
    Ok(oa_office::UndoToken::FileBackup {
        path: path.to_string_lossy().into_owned(),
        backup,
    })
}

/// Undo a [`backup`]: copy the backup back, or hand a file that was new to `remove` (the app
/// moves it to the Recycle Bin).
pub fn restore(
    token: &oa_office::UndoToken,
    remove: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let oa_office::UndoToken::FileBackup { path, backup } = token else {
        return Err("not a file step".into());
    };
    let path = Path::new(path);
    match backup {
        Some(b) => std::fs::copy(b, path)
            .map(|_| ())
            .map_err(|e| format!("restoring {}: {e}", path.display())),
        None if path.exists() => remove(path),
        None => Ok(()),
    }
}

/// Write `bytes` to `path` through a temporary file next to it, so a failed write never leaves a
/// half-written file behind.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    let tmp = dir.join(format!(".{name}.octoagent-tmp"));
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

// ── output checks ──────────────────────────────────────────────────────────────────────────

/// What [`verify_output`] found.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Verified {
    pub output: String,
    /// The format the content shows ("pdf", "docx", "png", "text" …).
    pub format: String,
    pub file_size: u64,
    /// Pages of a PDF, when counted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<usize>,
}

/// Check that `path` holds what its extension promises: it exists, is not empty, and starts the
/// way such a file starts (PDF header, an OOXML / ODF package with its main part, an OLE compound
/// file, RTF, a decodable image, UTF-8 text…). The check CLI-Anything asks of every export;
/// "the program said it saved" is not enough.
pub fn verify_output(path: &Path) -> Result<Verified, String> {
    let meta = std::fs::metadata(path).map_err(|_| format!("{} was not written", path.display()))?;
    if meta.len() == 0 {
        return Err(format!("{} is empty", path.display()));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let ext = extension(path);
    let ok = |format: &str| Verified {
        output: path.to_string_lossy().into_owned(),
        format: format.to_owned(),
        file_size: meta.len(),
        pages: None,
    };
    let bad = |what: &str| Err(format!("{} is not a valid {what} file", path.display()));
    match ext.as_str() {
        "pdf" => {
            if !bytes.starts_with(b"%PDF-") {
                return bad("PDF");
            }
            let mut v = ok("pdf");
            v.pages = pdf::count_pages(&bytes);
            Ok(v)
        }
        "docx" | "docm" | "dotx" => {
            package(&bytes, "word/document.xml").map_or_else(|| bad("Word"), |()| Ok(ok(&ext)))
        }
        "xlsx" | "xlsm" => package(&bytes, "xl/workbook.xml").map_or_else(|| bad("Excel"), |()| Ok(ok(&ext))),
        "pptx" | "pptm" => {
            package(&bytes, "ppt/presentation.xml").map_or_else(|| bad("PowerPoint"), |()| Ok(ok(&ext)))
        }
        "odt" | "ods" | "odp" => {
            package(&bytes, "content.xml").map_or_else(|| bad("OpenDocument"), |()| Ok(ok(&ext)))
        }
        "doc" | "xls" | "ppt" => {
            if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
                Ok(ok(&ext))
            } else {
                bad("Office 97-2003")
            }
        }
        "rtf" => {
            if bytes.starts_with(b"{\\rtf") {
                Ok(ok("rtf"))
            } else {
                bad("RTF")
            }
        }
        e if IMAGE_EXTS.contains(&e) => image::load_from_memory(&bytes)
            .map(|_| ok(&ext))
            .map_err(|e| format!("{} is not a readable image: {e}", path.display())),
        e if TEXT_EXTS.contains(&e) || matches!(e, "md" | "markdown") => text::decode(&bytes)
            .map(|_| ok("text"))
            .map_err(|e| format!("{}: {e}", path.display())),
        _ => Ok(ok(&ext)),
    }
}

/// `Some(())` when `bytes` is a zip package holding `part`.
fn package(bytes: &[u8], part: &str) -> Option<()> {
    let zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()?;
    zip.index_for_name(part).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oa-files-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("tmp");
        d
    }

    #[test]
    fn kinds_by_extension() {
        assert_eq!(kind_of(Path::new("a.MD")), FileKind::Markdown);
        assert_eq!(kind_of(Path::new("a.txt")), FileKind::Text);
        assert_eq!(kind_of(Path::new("a.rtf")), FileKind::Rtf);
        assert_eq!(kind_of(Path::new("a.pdf")), FileKind::Pdf);
        assert_eq!(kind_of(Path::new("a.jpeg")), FileKind::Image);
        assert_eq!(kind_of(Path::new("a.docx")), FileKind::Office);
        assert_eq!(kind_of(Path::new("a.exe")), FileKind::Other);
    }

    #[test]
    fn backup_and_restore_put_the_old_file_back_or_remove_a_new_one() {
        let d = tmp("undo");
        let f = d.join("a.txt");
        std::fs::write(&f, "old").expect("write");
        let token = backup(&f).expect("backup");
        std::fs::write(&f, "new").expect("write");
        restore(&token, |_| Err("not called".into())).expect("restore");
        assert_eq!(std::fs::read_to_string(&f).expect("read"), "old");

        let g = d.join("new.txt");
        let token = backup(&g).expect("backup");
        std::fs::write(&g, "x").expect("write");
        restore(&token, |p| std::fs::remove_file(p).map_err(|e| e.to_string())).expect("restore");
        assert!(!g.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn outputs_are_checked_by_content() {
        let d = tmp("verify");
        let pdf = d.join("a.pdf");
        std::fs::write(&pdf, "not a pdf").expect("write");
        assert!(verify_output(&pdf).is_err());
        let docx = d.join("a.docx");
        {
            let f = std::fs::File::create(&docx).expect("create");
            let mut z = zip::ZipWriter::new(f);
            z.start_file("word/document.xml", zip::write::SimpleFileOptions::default())
                .expect("part");
            std::io::Write::write_all(&mut z, b"<w:document/>").expect("write");
            z.finish().expect("zip");
        }
        let v = verify_output(&docx).expect("docx");
        assert_eq!(v.format, "docx");
        let xlsx = d.join("a.xlsx");
        std::fs::copy(&docx, &xlsx).expect("copy");
        assert!(verify_output(&xlsx).is_err(), "a Word package is not a workbook");
        assert!(verify_output(&d.join("missing.pdf")).is_err());
        let empty = d.join("e.rtf");
        std::fs::write(&empty, "").expect("write");
        assert!(verify_output(&empty).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
