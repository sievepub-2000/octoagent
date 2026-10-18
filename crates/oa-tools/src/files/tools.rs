//! The file tools: `file.info`, `file.read`, `text.edit`, `pdf.edit`, `image.edit`, `file.show`.
//!
//! Paths go through the same folder policy as `file.copy` / `file.move`. Every edit takes
//! `dry_run`, writes the whole result in one go after a backup (one undo step on the step card)
//! and checks what it wrote.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput, WorkMode};
use serde::{Deserialize, Serialize};

use super::{FileKind, image_ops, kind_of, pdf, rtf, text, verify_output};

type ToolFuture<'a> = Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>>;

/// Most characters `file.read` returns by default, and at most.
const READ_DEFAULT: usize = 20_000;
const READ_MAX: usize = 60_000;

fn existing(ctx: &ToolContext, raw: &str) -> Result<PathBuf, ToolError> {
    let p = crate::file_ops::resolve(ctx, raw)?;
    if !p.is_file() {
        return Err(ToolError::InvalidArgs(format!(
            "“{}” does not exist (or is a folder)",
            p.display()
        )));
    }
    Ok(p)
}

fn read_bytes(p: &Path) -> Result<Vec<u8>, ToolError> {
    std::fs::read(p).map_err(|e| ToolError::Retryable(format!("{}: {e}", p.display())))
}

fn json_out(content: serde_json::Value, summary: String, undo: Option<oa_office::UndoToken>) -> ToolOutput {
    ToolOutput {
        content: content.to_string(),
        summary,
        undo,
        snapshot: None,
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

fn arg_path(args: &serde_json::Value) -> String {
    args.get("path")
        .and_then(|p| p.as_str())
        .map(|p| file_name(Path::new(p)))
        .unwrap_or_default()
}

fn retry(e: String) -> ToolError {
    ToolError::Retryable(e)
}

/// Write `bytes` to `path` after a backup, and check the result.
fn commit(path: &Path, bytes: &[u8]) -> Result<(oa_office::UndoToken, super::Verified), ToolError> {
    let undo = super::backup(path).map_err(ToolError::Fatal)?;
    super::write_atomic(path, bytes).map_err(retry)?;
    let verified =
        verify_output(path).map_err(|e| ToolError::Fatal(format!("written, but the check failed: {e}")))?;
    Ok((undo, verified))
}

// ── file.info ──────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InfoArgs {
    /// Absolute path, or a name on the Desktop / in the output folder.
    pub path: String,
}

/// `file.info`
pub struct FileInfo;

fn info_of(p: &Path) -> Result<serde_json::Value, ToolError> {
    let bytes = read_bytes(p)?;
    let mut v = serde_json::json!({"path": p.display().to_string(), "size": bytes.len()});
    match kind_of(p) {
        k @ (FileKind::Text | FileKind::Markdown) => {
            let d = text::decode(&bytes).map_err(retry)?;
            v["kind"] = (if k == FileKind::Markdown {
                "markdown"
            } else {
                "text"
            })
            .into();
            v["encoding"] = serde_json::to_value(d.encoding).unwrap_or_default();
            v["line_ends"] = (if d.eol == "\r\n" { "crlf" } else { "lf" }).into();
            v["lines"] = d.lines.len().into();
            v["characters"] = d.lines.iter().map(|l| l.chars().count()).sum::<usize>().into();
            if k == FileKind::Markdown {
                v["outline"] = serde_json::to_value(text::outline(&d.lines)).unwrap_or_default();
            }
        }
        FileKind::Rtf => {
            let t = rtf::to_text(&bytes).map_err(retry)?;
            v["kind"] = "rtf".into();
            v["paragraphs"] = t.lines().count().into();
            v["characters"] = t.chars().count().into();
        }
        FileKind::Pdf => {
            let i = pdf::info(&bytes).map_err(retry)?;
            v["kind"] = "pdf".into();
            v["pdf"] = serde_json::to_value(i).unwrap_or_default();
        }
        FileKind::Image => {
            let img =
                image::load_from_memory(&bytes).map_err(|e| retry(format!("not a readable image: {e}")))?;
            v["kind"] = "image".into();
            v["width"] = img.width().into();
            v["height"] = img.height().into();
            v["color"] = format!("{:?}", img.color()).into();
        }
        FileKind::Office => {
            v["kind"] = "office".into();
            v["hint"] = "open it with document.open to read and edit it in Word / Excel / PowerPoint".into();
        }
        FileKind::Other => v["kind"] = "other".into(),
    }
    Ok(v)
}

impl Tool for FileInfo {
    fn name(&self) -> &'static str {
        "file.info"
    }
    fn description(&self) -> &'static str {
        "Describe a file before reading or changing it: kind, size; text and Markdown: encoding, \
         line ends, line count and (Markdown) the heading outline with line ranges; PDF: pages, \
         title; image: width and height. Example: {\"path\":\"C:\\\\Users\\\\me\\\\Desktop\\\\notes.md\"}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<InfoArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<InfoArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn looks_at(&self, args: &serde_json::Value) -> Vec<String> {
        args["path"].as_str().map(str::to_owned).into_iter().collect()
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf("Looking at {}", &[&arg_path(args)])
    }
    fn untrusted(&self) -> bool {
        // Headings and titles are the file's own text.
        true
    }
    fn run<'a>(&'a self, ctx: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = crate::document::parse_args::<InfoArgs>(args)?;
            let p = existing(ctx, &args.path)?;
            let v = info_of(&p)?;
            Ok(json_out(v, oa_i18n::t("Described"), None))
        })
    }
}

// ── file.read ──────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    /// Absolute path, or a name on the Desktop / in the output folder.
    pub path: String,
    /// Text / Markdown: first line to return (from 1).
    #[serde(default)]
    pub from_line: Option<usize>,
    /// Text / Markdown: last line to return.
    #[serde(default)]
    pub to_line: Option<usize>,
    /// Markdown: only the section under this heading.
    #[serde(default)]
    pub section: Option<String>,
    /// PDF: only these pages (from 1).
    #[serde(default)]
    pub pages: Vec<usize>,
    /// Most characters to return (default 20000, at most 60000).
    #[serde(default)]
    pub max_chars: Option<usize>,
}

/// `file.read`
pub struct FileRead;

fn read_file(p: &Path, a: &ReadArgs) -> Result<serde_json::Value, ToolError> {
    let max = a.max_chars.unwrap_or(READ_DEFAULT).clamp(200, READ_MAX);
    let bytes = read_bytes(p)?;
    match kind_of(p) {
        k @ (FileKind::Text | FileKind::Markdown) => {
            let d = text::decode(&bytes).map_err(retry)?;
            let n = d.lines.len();
            let (from, to) = if let Some(s) = &a.section {
                if k != FileKind::Markdown {
                    return Err(ToolError::InvalidArgs(
                        "sections exist only in Markdown files (.md)".into(),
                    ));
                }
                let o = text::outline(&d.lines);
                let h = text::find_section(&o, s).map_err(ToolError::InvalidArgs)?;
                (h.line, h.end)
            } else {
                (a.from_line.unwrap_or(1), a.to_line.unwrap_or(n))
            };
            if n > 0 && (from == 0 || from > to || to > n) {
                return Err(ToolError::InvalidArgs(format!(
                    "lines {from}-{to} are outside the file, which has lines 1-{n}"
                )));
            }
            let (body, truncated) = d.numbered(from, to, max);
            let shown_to = from + body.lines().count().saturating_sub(1);
            Ok(serde_json::json!({
                "path": p.display().to_string(), "lines": n, "from_line": from,
                "to_line": if truncated { shown_to } else { to }, "truncated": truncated,
                "text": body,
                "note": "each line starts with its number and `| `; text.edit takes these numbers"
            }))
        }
        FileKind::Rtf => {
            let t = rtf::to_text(&bytes).map_err(retry)?;
            let truncated = t.chars().count() > max;
            let body: String = t.chars().take(max).collect();
            Ok(serde_json::json!({
                "path": p.display().to_string(), "truncated": truncated, "text": body,
                "note": "RTF text without formatting; to change it keep its formatting by opening it in WordPad (file.show) or Word (document.open)"
            }))
        }
        FileKind::Pdf => {
            let texts = pdf::page_texts(&bytes).map_err(retry)?;
            let total = texts.len();
            if let Some(bad) = a.pages.iter().find(|&&p| p == 0 || p > total) {
                return Err(ToolError::InvalidArgs(format!(
                    "page {bad} does not exist; the PDF has pages 1-{total}"
                )));
            }
            let wanted: Vec<usize> = if a.pages.is_empty() {
                (1..=total).collect()
            } else {
                a.pages.clone()
            };
            let mut pages = Vec::new();
            let mut used = 0;
            let mut truncated = false;
            for n in wanted {
                let full = texts[n - 1].trim();
                let len = full.chars().count();
                let cut: String;
                let t = if used + len <= max {
                    full
                } else if pages.is_empty() {
                    // A first page longer than the limit is cut, not left out.
                    truncated = true;
                    cut = full.chars().take(max).collect();
                    cut.as_str()
                } else {
                    truncated = true;
                    break;
                };
                used += len;
                pages.push(serde_json::json!({
                    "page": n,
                    "text": t,
                    "scanned": t.chars().filter(|c| !c.is_whitespace()).count() < 8,
                }));
            }
            Ok(serde_json::json!({
                "path": p.display().to_string(), "pages": total, "truncated": truncated, "content": pages,
                "note": "pages marked scanned have no text layer; open the PDF with document.open (Word) to work on its text"
            }))
        }
        FileKind::Image => Err(ToolError::InvalidArgs(
            "an image has no text; file.info gives its size, desktop.screenshot can describe what it shows"
                .into(),
        )),
        FileKind::Office => Err(ToolError::InvalidArgs(
            "open Word / Excel / PowerPoint files with document.open, then read them with document.read"
                .into(),
        )),
        FileKind::Other => Err(ToolError::InvalidArgs(format!(
            "{} is not a text, Markdown, RTF or PDF file",
            file_name(p)
        ))),
    }
}

impl Tool for FileRead {
    fn name(&self) -> &'static str {
        "file.read"
    }
    fn description(&self) -> &'static str {
        "Read a file on disk without opening a program: text, Markdown, CSV, JSON, HTML with line \
         numbers (all, a line range, or one Markdown section), RTF as plain text, PDF page by \
         page. Call file.info first for a long file. Example: \
         {\"path\":\"C:\\\\Users\\\\me\\\\Desktop\\\\notes.md\",\"section\":\"Budget\"}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<ReadArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<ReadArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn looks_at(&self, args: &serde_json::Value) -> Vec<String> {
        args["path"].as_str().map(str::to_owned).into_iter().collect()
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf("Reading {}", &[&arg_path(args)])
    }
    fn untrusted(&self) -> bool {
        true
    }
    fn run<'a>(&'a self, ctx: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = crate::document::parse_args::<ReadArgs>(args)?;
            let p = existing(ctx, &args.path)?;
            let v = read_file(&p, &args)?;
            Ok(json_out(v, oa_i18n::t("Read"), None))
        })
    }
}

// ── text.edit ──────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextEditArgs {
    /// A .txt / .md / .csv / … file; it is created when it does not exist and `create` is true.
    pub path: String,
    /// The changes, applied in order (one undo step).
    pub ops: Vec<text::TextOp>,
    /// Report what would change without writing anything.
    #[serde(default)]
    pub dry_run: bool,
    /// Create the file (UTF-8) when it does not exist.
    #[serde(default)]
    pub create: bool,
}

/// `text.edit`
pub struct TextEdit;

fn text_target(ctx: &ToolContext, a: &TextEditArgs) -> Result<PathBuf, ToolError> {
    let p = crate::file_ops::resolve(ctx, &a.path)?;
    // A file open in the editor beside the panel changes there, where the user sees it: writing
    // it on disk underneath would be invisible, and the editor would save its old text over it.
    if ctx.mode == WorkMode::Foreground
        && !a.dry_run
        && let Some(w) = ctx.services.text_window()
        && title_names(&w.title(), &file_name(&p))
    {
        return Err(ToolError::InvalidArgs(format!(
            "{} is open in the editor beside the panel ({}); change it there with editor.edit so the user sees it",
            file_name(&p),
            w.title()
        )));
    }
    let kind = kind_of(&p);
    if !matches!(kind, FileKind::Text | FileKind::Markdown) {
        return Err(ToolError::InvalidArgs(match kind {
            FileKind::Rtf => "RTF keeps its formatting only in WordPad or Word: show it with file.show, or open it with document.open".into(),
            FileKind::Office => "edit Word / Excel / PowerPoint files with document.open and document.edit".into(),
            FileKind::Pdf => "pages of a PDF change with pdf.edit; its text is edited in Word (document.open)".into(),
            _ => format!("{} is not a plain-text or Markdown file", file_name(&p)),
        }));
    }
    if !p.is_file() && !a.create {
        return Err(ToolError::InvalidArgs(format!(
            "“{}” does not exist; pass \"create\": true to make it",
            p.display()
        )));
    }
    if a.ops.is_empty() {
        return Err(ToolError::InvalidArgs("`ops` is empty".into()));
    }
    Ok(p)
}

/// Whether a window title ("*notes.md - Notepad") shows the file `name`: the name as a whole word,
/// so "a.txt" is not found in "data.txt - Notepad".
fn title_names(title: &str, name: &str) -> bool {
    let (title, name) = (title.to_lowercase(), name.to_lowercase());
    if name.is_empty() {
        return false;
    }
    let part = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-'));
    title.match_indices(&name).any(|(at, _)| {
        !part(title[..at].chars().next_back()) && !part(title[at + name.len()..].chars().next())
    })
}

impl Tool for TextEdit {
    fn name(&self) -> &'static str {
        "text.edit"
    }
    fn description(&self) -> &'static str {
        "Change a text or Markdown file, keeping its encoding and line ends: lines by number \
         (from file.read), append, find/replace, Markdown sections by heading. Ops run in order, \
         one undo step; dry_run previews. Example: {\"path\":\"C:\\\\notes.md\",\"ops\":[{\"op\":\
         \"replace_section\",\"heading\":\"Budget\",\"text\":\"Total: 120\"},{\"op\":\"find_replace\",\
         \"find\":\"2025\",\"replace\":\"2026\",\"all\":true}]}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<TextEditArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<TextEditArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, args: &serde_json::Value) -> Risk {
        if args.get("dry_run").and_then(serde_json::Value::as_bool) == Some(true) {
            Risk::Read
        } else {
            Risk::EditDoc
        }
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf("Editing {}", &[&arg_path(args)])
    }
    fn run<'a>(&'a self, ctx: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = crate::document::parse_args::<TextEditArgs>(args)?;
            let p = text_target(ctx, &args)?;
            let doc = if p.is_file() {
                text::decode(&read_bytes(&p)?).map_err(retry)?
            } else {
                text::TextDoc::new_file()
            };
            let markdown = kind_of(&p) == FileKind::Markdown;
            let (new, changes) = text::apply(&doc, &args.ops, markdown).map_err(ToolError::InvalidArgs)?;
            let mut v = serde_json::json!({
                "path": p.display().to_string(),
                "lines_before": doc.lines.len(), "lines_after": new.lines.len(),
                "changes": changes, "dry_run": args.dry_run,
            });
            if args.dry_run {
                return Ok(json_out(v, oa_i18n::t("Checked, nothing written"), None));
            }
            let (undo, verified) = commit(&p, &new.encode())?;
            v["verified"] = serde_json::to_value(verified).unwrap_or_default();
            let summary = oa_i18n::tf("{} change(s) written", &[&changes.len().to_string()]);
            Ok(json_out(v, summary, Some(undo)))
        })
    }
}

// ── pdf.edit / image.edit: shared output rules ─────────────────────────────────────────────

/// Where an edit of `src` writes: `output` when given, else `src` itself when `overwrite`, else a
/// new file beside it ("plan-edited.pdf"). An existing file other than `src` is never replaced.
fn output_path(
    ctx: &ToolContext,
    src: &Path,
    output: Option<&str>,
    overwrite: bool,
) -> Result<PathBuf, ToolError> {
    let out = match output {
        Some(o) => crate::file_ops::resolve(ctx, o)?,
        None if overwrite => src.to_path_buf(),
        None => {
            let stem = src
                .file_stem()
                .map_or_else(|| "file".into(), |s| s.to_string_lossy().into_owned());
            let ext = super::extension(src);
            let dir = src.parent().unwrap_or(Path::new("."));
            let mut n = 1;
            loop {
                let name = if n == 1 {
                    format!("{stem}-edited.{ext}")
                } else {
                    format!("{stem}-edited-{n}.{ext}")
                };
                let p = dir.join(name);
                if !p.exists() {
                    break p;
                }
                n += 1;
            }
        }
    };
    if out != src && out.exists() {
        return Err(ToolError::InvalidArgs(format!(
            "“{}” already exists; choose another output",
            out.display()
        )));
    }
    if out == src && !overwrite {
        return Err(ToolError::InvalidArgs(
            "the output is the original file; pass \"overwrite\": true only if the user asked to change it"
                .into(),
        ));
    }
    Ok(out)
}

fn edit_risk(args: &serde_json::Value) -> Risk {
    if args.get("dry_run").and_then(serde_json::Value::as_bool) == Some(true) {
        Risk::Read
    } else if args.get("overwrite").and_then(serde_json::Value::as_bool) == Some(true) {
        Risk::EditDoc
    } else {
        Risk::SaveFile
    }
}

// ── pdf.edit ───────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PdfEditArgs {
    /// Absolute path of the file.
    pub path: String,
    /// The changes, applied in order (one undo step).
    pub ops: Vec<pdf::PdfOp>,
    /// Where to write; default: a new file beside the original ("name-edited.pdf").
    #[serde(default)]
    pub output: Option<String>,
    /// Change the original file itself (only when the user asked for that).
    #[serde(default)]
    pub overwrite: bool,
    /// Report what would change without writing anything.
    #[serde(default)]
    pub dry_run: bool,
}

/// `pdf.edit`
pub struct PdfEdit;

impl Tool for PdfEdit {
    fn name(&self) -> &'static str {
        "pdf.edit"
    }
    fn description(&self) -> &'static str {
        "Change the pages of a PDF without a PDF program: rotate, delete, or keep only some pages \
         (to save them as their own file). Pages count from 1 in the original. The result goes to \
         a new file unless overwrite is true. Example: {\"path\":\"C:\\\\scan.pdf\",\"ops\":[{\"op\":\
         \"rotate\",\"pages\":[2],\"degrees\":90},{\"op\":\"delete_pages\",\"pages\":[5]}]}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<PdfEditArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<PdfEditArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, args: &serde_json::Value) -> Risk {
        edit_risk(args)
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf("Editing {}", &[&arg_path(args)])
    }
    fn run<'a>(&'a self, ctx: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = crate::document::parse_args::<PdfEditArgs>(args)?;
            let src = existing(ctx, &args.path)?;
            if kind_of(&src) != FileKind::Pdf {
                return Err(ToolError::InvalidArgs(format!(
                    "{} is not a PDF",
                    file_name(&src)
                )));
            }
            if args.ops.is_empty() {
                return Err(ToolError::InvalidArgs("`ops` is empty".into()));
            }
            let out = output_path(ctx, &src, args.output.as_deref(), args.overwrite)?;
            if super::extension(&out) != "pdf" {
                return Err(ToolError::InvalidArgs("the output must be a .pdf file".into()));
            }
            let before = pdf::info(&read_bytes(&src)?).map_err(retry)?.pages;
            let (bytes, pages) = pdf::edit(&read_bytes(&src)?, &args.ops).map_err(ToolError::InvalidArgs)?;
            let mut v = serde_json::json!({
                "path": src.display().to_string(), "output": out.display().to_string(),
                "pages_before": before, "pages_after": pages, "dry_run": args.dry_run,
            });
            if args.dry_run {
                return Ok(json_out(v, oa_i18n::t("Checked, nothing written"), None));
            }
            let (undo, verified) = commit(&out, &bytes)?;
            v["verified"] = serde_json::to_value(verified).unwrap_or_default();
            let summary = oa_i18n::tf("Saved {}", &[&file_name(&out)]);
            Ok(json_out(v, summary, Some(undo)))
        })
    }
}

// ── image.edit ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImageEditArgs {
    /// Absolute path of the file.
    pub path: String,
    /// The changes, applied in order (one undo step).
    pub ops: Vec<image_ops::ImageOp>,
    /// Where to write; its extension picks the format (png, jpg, gif, bmp, webp). Default: a new
    /// file beside the original ("photo-edited.jpg").
    #[serde(default)]
    pub output: Option<String>,
    /// Change the original file itself (only when the user asked for that).
    #[serde(default)]
    pub overwrite: bool,
    /// Report what would change without writing anything.
    #[serde(default)]
    pub dry_run: bool,
}

/// `image.edit`
pub struct ImageEdit;

impl Tool for ImageEdit {
    fn name(&self) -> &'static str {
        "image.edit"
    }
    fn description(&self) -> &'static str {
        "Edit a picture file: resize, scale, crop, rotate, flip, grayscale, invert, brightness, \
         contrast, blur, sharpen, hue; save as png / jpg / gif / bmp / webp by the output's \
         extension. The result goes to a new file unless overwrite is true. Example: \
         {\"path\":\"C:\\\\photo.jpg\",\"ops\":[{\"op\":\"resize\",\"width\":800},{\"op\":\"contrast\",\
         \"value\":15}],\"output\":\"C:\\\\photo-small.png\"}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<ImageEditArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        let a = crate::document::parse_args::<ImageEditArgs>(args.clone())?;
        for (i, op) in a.ops.iter().enumerate() {
            op.validate()
                .map_err(|e| ToolError::InvalidArgs(format!("operation {}: {e}", i + 1)))?;
        }
        Ok(())
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, args: &serde_json::Value) -> Risk {
        edit_risk(args)
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf("Editing {}", &[&arg_path(args)])
    }
    fn run<'a>(&'a self, ctx: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = crate::document::parse_args::<ImageEditArgs>(args)?;
            let src = existing(ctx, &args.path)?;
            if kind_of(&src) != FileKind::Image {
                return Err(ToolError::InvalidArgs(format!(
                    "{} is not a picture file",
                    file_name(&src)
                )));
            }
            if args.ops.is_empty() {
                return Err(ToolError::InvalidArgs("`ops` is empty".into()));
            }
            let out = output_path(ctx, &src, args.output.as_deref(), args.overwrite)?;
            let format = image_ops::format_for(&super::extension(&out)).map_err(ToolError::InvalidArgs)?;
            let bytes = read_bytes(&src)?;
            // Decoding and filtering a large photo takes a moment: off the async workers.
            let ops = args.ops.clone();
            let (encoded, steps, w, h) = tokio::task::spawn_blocking(move || -> Result<_, String> {
                let img =
                    image::load_from_memory(&bytes).map_err(|e| format!("not a readable image: {e}"))?;
                let (w, h) = (img.width(), img.height());
                let (img, steps) = image_ops::apply(img, &ops)?;
                Ok((image_ops::encode(&img, format)?, steps, w, h))
            })
            .await
            .map_err(|e| ToolError::Fatal(e.to_string()))?
            .map_err(ToolError::InvalidArgs)?;
            let mut v = serde_json::json!({
                "path": src.display().to_string(), "output": out.display().to_string(),
                "before": {"width": w, "height": h}, "steps": steps, "dry_run": args.dry_run,
            });
            if args.dry_run {
                return Ok(json_out(v, oa_i18n::t("Checked, nothing written"), None));
            }
            let (undo, verified) = commit(&out, &encoded)?;
            v["verified"] = serde_json::to_value(verified).unwrap_or_default();
            let summary = oa_i18n::tf("Saved {}", &[&file_name(&out)]);
            Ok(json_out(v, summary, Some(undo)))
        })
    }
}

// ── editor.read / editor.edit: the editor beside the panel, live ───────────────────────────

/// The live editor tools, offered while the panel is docked to a plain editor (registered by the
/// app next to `register_all`, which offers only tools for every program).
pub fn editor_tools() -> Vec<std::sync::Arc<dyn Tool>> {
    vec![std::sync::Arc::new(EditorRead), std::sync::Arc::new(EditorEdit)]
}

fn docked_editor(ctx: &ToolContext) -> Result<Box<dyn oa_agent::TextWindow>, ToolError> {
    ctx.services.text_window().ok_or_else(|| {
        ToolError::InvalidArgs(
            "the panel is not docked to Notepad, WordPad or another plain editor; open the file with file.show first"
                .into(),
        )
    })
}

fn is_markdown_title(title: &str) -> bool {
    let t = title.to_lowercase();
    t.contains(".md") || t.contains(".markdown")
}

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditorReadArgs {
    /// First line to return (from 1).
    #[serde(default)]
    pub from_line: Option<usize>,
    /// Last line to return.
    #[serde(default)]
    pub to_line: Option<usize>,
    /// Markdown: only the section under this heading.
    #[serde(default)]
    pub section: Option<String>,
    /// Most characters to return (default 20000, at most 60000).
    #[serde(default)]
    pub max_chars: Option<usize>,
}

/// `editor.read`
pub struct EditorRead;

impl Tool for EditorRead {
    fn name(&self) -> &'static str {
        "editor.read"
    }
    fn description(&self) -> &'static str {
        "Read the text in the editor the panel is docked to (Notepad, WordPad…) as it is on screen \
         now, with line numbers, the Markdown outline and where the user's cursor is. Read before \
         editor.edit. Example: {\"section\":\"Budget\"}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<EditorReadArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<EditorReadArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::OTHER
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, _args: &serde_json::Value) -> String {
        oa_i18n::t("Reading the editor")
    }
    fn untrusted(&self) -> bool {
        true
    }
    fn run<'a>(&'a self, ctx: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let a = crate::document::parse_args::<EditorReadArgs>(args)?;
            let w = docked_editor(ctx)?;
            let (title, now, sel) = tokio::task::spawn_blocking(move || {
                let text = w.text();
                (w.title(), text, w.selection())
            })
            .await
            .map_err(|e| ToolError::Fatal(e.to_string()))?;
            let now = now.map_err(retry)?;
            let doc = text::decode(now.as_bytes()).map_err(retry)?;
            let n = doc.lines.len();
            let (from, to) = match &a.section {
                Some(s) => {
                    let o = text::outline(&doc.lines);
                    let h = text::find_section(&o, s).map_err(ToolError::InvalidArgs)?;
                    (h.line, h.end)
                }
                None => (a.from_line.unwrap_or(1), a.to_line.unwrap_or(n)),
            };
            if n > 0 && (from == 0 || from > to || to > n) {
                return Err(ToolError::InvalidArgs(format!(
                    "lines {from}-{to} are outside the text, which has lines 1-{n}"
                )));
            }
            let max = a.max_chars.unwrap_or(READ_DEFAULT).clamp(200, READ_MAX);
            let (body, truncated) = doc.numbered(from, to, max);
            // The user's cursor as a line number, so the agent knows where they are working.
            let cursor = sel.map(|(start, end)| {
                let line = now.chars().take(start).filter(|&c| c == '\n').count() + 1;
                let selected: String = now
                    .chars()
                    .skip(start)
                    .take(end.saturating_sub(start))
                    .take(500)
                    .collect();
                serde_json::json!({"line": line, "selected": selected})
            });
            let mut v = serde_json::json!({
                "editor": title, "lines": n, "from_line": from, "truncated": truncated, "text": body,
                "user_cursor": cursor,
                "note": "each line starts with its number and `| `; editor.edit takes these numbers"
            });
            if is_markdown_title(&title) {
                v["outline"] = serde_json::to_value(text::outline(&doc.lines)).unwrap_or_default();
            }
            Ok(json_out(v, oa_i18n::t("Read"), None))
        })
    }
}

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditorEditArgs {
    /// The changes, applied in order and typed into the window as the user watches.
    pub ops: Vec<text::TextOp>,
    /// Report what would change without touching the window.
    #[serde(default)]
    pub dry_run: bool,
}

/// `editor.edit`
pub struct EditorEdit;

impl Tool for EditorEdit {
    fn name(&self) -> &'static str {
        "editor.edit"
    }
    fn description(&self) -> &'static str {
        "Change the text in the editor the panel is docked to (Notepad, WordPad…) live: the user \
         sees it typed and can keep editing elsewhere at the same time. Same operations as \
         text.edit (lines from editor.read, append, find/replace, Markdown sections); one undo \
         step. Example: {\"ops\":[{\"op\":\"append\",\"text\":\"## Next steps\\n- call Ann\"}]}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<EditorEditArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<EditorEditArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::OTHER
    }
    fn risk(&self, args: &serde_json::Value) -> Risk {
        if args.get("dry_run").and_then(serde_json::Value::as_bool) == Some(true) {
            Risk::Read
        } else {
            Risk::EditDoc
        }
    }
    fn title(&self, _args: &serde_json::Value) -> String {
        oa_i18n::t("Writing in the editor")
    }
    fn run<'a>(&'a self, ctx: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let a = crate::document::parse_args::<EditorEditArgs>(args)?;
            if a.ops.is_empty() {
                return Err(ToolError::InvalidArgs("`ops` is empty".into()));
            }
            let w = docked_editor(ctx)?;
            let markdown = is_markdown_title(&w.title());
            if a.dry_run {
                let now = tokio::task::spawn_blocking(move || w.text())
                    .await
                    .map_err(|e| ToolError::Fatal(e.to_string()))?
                    .map_err(retry)?;
                let doc = text::decode(now.as_bytes()).map_err(retry)?;
                let (_, changes) = text::apply(&doc, &a.ops, markdown).map_err(ToolError::InvalidArgs)?;
                return Ok(json_out(
                    serde_json::json!({"changes": changes, "dry_run": true}),
                    oa_i18n::t("Checked, nothing written"),
                    None,
                ));
            }
            let (mode, control, progress) =
                (ctx.write_mode.clone(), ctx.control.clone(), ctx.progress.clone());
            let ops = a.ops.clone();
            let window = w.window_id();
            let report = tokio::task::spawn_blocking(move || {
                super::live::edit_live(w.as_ref(), &ops, markdown, &mode, &control, &progress, &|ms| {
                    std::thread::sleep(std::time::Duration::from_millis(ms))
                })
            })
            .await
            .map_err(|e| ToolError::Fatal(e.to_string()))?
            .map_err(ToolError::InvalidArgs)?;
            if report.cancelled && report.typed_chars == 0 {
                return Err(ToolError::Cancelled);
            }
            let undo = (report.before != report.after).then(|| oa_office::UndoToken::EditorText {
                window,
                before: report.before.clone(),
                after: report.after.clone(),
            });
            let summary = oa_i18n::tf("{} change(s) written", &[&report.changes.len().to_string()]);
            let v = serde_json::to_value(&report).unwrap_or_default();
            Ok(json_out(v, summary, undo))
        })
    }
}

// ── file.show ──────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShowArgs {
    /// Absolute path of the file.
    pub path: String,
}

/// Extensions `file.show` opens: documents and pictures only, never programs or scripts.
pub fn showable(path: &Path) -> bool {
    matches!(
        kind_of(path),
        FileKind::Text | FileKind::Markdown | FileKind::Rtf | FileKind::Pdf | FileKind::Image
    )
}

/// `file.show`
pub struct FileShow;

impl Tool for FileShow {
    fn name(&self) -> &'static str {
        "file.show"
    }
    fn description(&self) -> &'static str {
        "Open a text, Markdown, RTF, PDF or picture file in front of the user in its own program \
         (Notepad, WordPad, Paint, the PDF reader) and dock the panel beside it, so they can watch \
         and work in it; then change a text file there with editor.edit. Word / Excel / PowerPoint: document.open. Example: \
         {\"path\":\"C:\\\\Users\\\\me\\\\Desktop\\\\letter.rtf\"}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<ShowArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<ShowArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf("Opening {}", &[&arg_path(args)])
    }
    fn run<'a>(&'a self, ctx: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = crate::document::parse_args::<ShowArgs>(args)?;
            if ctx.mode == WorkMode::Background {
                return Err(ToolError::InvalidArgs(
                    "nothing is shown in background mode; read the file with file.read".into(),
                ));
            }
            let p = existing(ctx, &args.path)?;
            if !showable(&p) {
                return Err(ToolError::InvalidArgs(format!(
                    "{} is not a text, Markdown, RTF, PDF or picture file",
                    file_name(&p)
                )));
            }
            ctx.services.show_file(&p).map_err(ToolError::Retryable)?;
            Ok(json_out(
                serde_json::json!({"path": p.display().to_string(), "shown": true,
                    "note": "the program opens in front of the user; the panel docks beside it"}),
                oa_i18n::tf("Opened {}", &[&file_name(&p)]),
                None,
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_file_is_told_by_its_whole_name_in_the_title() {
        assert!(title_names("notes.md - Notepad", "Notes.md"));
        assert!(title_names("*计划.txt - 记事本", "计划.txt"));
        assert!(!title_names("data.txt - Notepad", "a.txt"));
        assert!(!title_names("a.txt.bak - Notepad", "a.txt"));
    }

    #[test]
    fn only_documents_and_pictures_are_shown() {
        for ok in ["a.txt", "b.MD", "c.rtf", "d.pdf", "e.png"] {
            assert!(showable(Path::new(ok)), "{ok}");
        }
        for no in ["setup.exe", "run.bat", "x.lnk", "y.docx", "z"] {
            assert!(!showable(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn reading_a_markdown_section_and_pdf_pages() {
        let d = std::env::temp_dir().join(format!("oa-files-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("dir");
        let md = d.join("n.md");
        std::fs::write(&md, "# T\n\n## A\nx\n## B\ny\n").expect("md");
        let a = |section: Option<&str>, from: Option<usize>, pages: Vec<usize>| ReadArgs {
            path: String::new(),
            from_line: from,
            to_line: None,
            section: section.map(str::to_owned),
            pages,
            max_chars: None,
        };
        let v = read_file(&md, &a(Some("B"), None, vec![])).expect("section");
        assert_eq!(v["text"], "5| ## B\n6| y\n");
        assert!(read_file(&md, &a(None, Some(9), vec![])).is_err());
        let pdf_path = d.join("p.pdf");
        std::fs::write(&pdf_path, pdf::tests::sample(2)).expect("pdf");
        let v = read_file(&pdf_path, &a(None, None, vec![2])).expect("pdf");
        assert_eq!(v["pages"], 2);
        assert!(
            v["content"][0]["text"]
                .as_str()
                .is_some_and(|t| t.contains("Page 2"))
        );
        assert!(read_file(&pdf_path, &a(None, None, vec![3])).is_err());
        let info = info_of(&md).expect("info");
        assert_eq!(info["outline"][1]["title"], "A");
        let _ = std::fs::remove_dir_all(&d);
    }
}
