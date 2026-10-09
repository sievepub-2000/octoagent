//! `file.write` (§11.2): plain-text artefacts written straight to disk.
//!
//! Office formats go through `document.create` and the driver; everything the agent can produce
//! as text — Markdown notes, CSV tables, HTML pages, JSON data — is written by this tool with no
//! application involved at all. The same rules hold in both modes (§11): background runs write
//! into the run's output folder, foreground runs write to the Desktop. A model-supplied folder is
//! never honoured, only the file name, so a hallucinated `C:\Windows\...` cannot escape.
//!
//! Every write is verified by reading the file back and comparing the bytes, and structured
//! formats are validated *before* the write (JSON must parse, CSV columns must agree), so a
//! "written" reply means the file is really there and really readable.

use std::path::{Path, PathBuf};
use std::pin::Pin;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput, WorkMode};
use serde::{Deserialize, Serialize};

use crate::document::decode;

/// Extensions `file.write` accepts, lower-case. Office formats are deliberately absent: they need
/// the driver, and a model that asks for `.docx` here gets pointed at `document.create`.
const TEXT_EXTS: &[&str] = &["md", "markdown", "txt", "csv", "html", "htm", "json"];

/// Arguments of `file.write`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FileWriteArgs {
    /// File name (no folder). The extension picks the format: .md .txt .csv .html .json
    pub name: String,
    /// Full file content. For .csv, a header row first; for .json, valid JSON.
    pub content: String,
    /// Replace an existing file with the same name in the output folder (default false = make the name unique).
    #[serde(default)]
    pub overwrite: bool,
}

/// `file.write` — write a Markdown / TXT / CSV / HTML / JSON file and verify it.
pub struct FileWrite;

/// What a name's extension means for the writer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Markdown,
    Text,
    Csv,
    Html,
    Json,
}

// `Format::of` reports its complaint as plain text; callers wrap it in `InvalidArgs`.

impl Format {
    /// Parse an extension (any case) into a format, or explain what is allowed.
    fn of(ext: &str) -> Result<Format, String> {
        if ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown") {
            return Ok(Format::Markdown);
        }
        if ext.eq_ignore_ascii_case("txt") {
            return Ok(Format::Text);
        }
        if ext.eq_ignore_ascii_case("csv") {
            return Ok(Format::Csv);
        }
        if ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm") {
            return Ok(Format::Html);
        }
        if ext.eq_ignore_ascii_case("json") {
            return Ok(Format::Json);
        }
        Err(format!(
            "unsupported extension '.{ext}'; file.write accepts {} (for docx/xlsx/pptx use \
             document.create instead)",
            TEXT_EXTS.join(", ")
        ))
    }

    /// CSV gets a UTF-8 BOM so Excel opens Chinese text correctly; everything else is plain UTF-8.
    fn bom(self) -> &'static [u8] {
        match self {
            Format::Csv => "\u{feff}".as_bytes(),
            _ => &[],
        }
    }
}

/// Sanitise a model-supplied name into a file name: only the file name survives (a folder —
/// absolute or not — is dropped), forbidden characters become spaces, and an empty stem or a
/// missing extension is refused rather than guessed at.
fn safe_file_name(name: &str) -> Result<String, ToolError> {
    let raw = PathBuf::from(name.trim());
    let file = raw
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .ok_or_else(|| ToolError::InvalidArgs(format!("`{name}` is not a plain file name")))?;
    let cleaned: String = file
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = cleaned.trim_end_matches(['.', ' ']).to_owned();
    if cleaned.is_empty() {
        return Err(ToolError::InvalidArgs(format!(
            "`{name}` has no usable file name"
        )));
    }
    let stem: String = cleaned.chars().take(120).collect();
    let path = Path::new(&stem);
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return Err(ToolError::InvalidArgs(format!(
            "`{name}` has no extension; file.write accepts {} (for docx/xlsx/pptx use \
             document.create instead)",
            TEXT_EXTS.join(", ")
        )));
    };
    Format::of(ext).map_err(ToolError::InvalidArgs)?;
    Ok(stem)
}

/// The folder `file.write` writes into: the run's output folder in background mode, the Desktop
/// in foreground mode.
/// Write `bom` + `content` to `path`, releasing at most
/// [`oa_office::pace::TEXT_CHARS_PER_SEC`] characters per second; stops early (leaving what was
/// written) when the task is cancelled.
async fn write_paced(path: &Path, bom: &[u8], content: &str, ctx: &ToolContext) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::File::create(path)?;
    file.write_all(bom)?;
    let per_tick = oa_office::pace::chars_per_tick(oa_office::pace::TEXT_CHARS_PER_SEC);
    let chars: Vec<char> = content.chars().collect();
    for (i, slice) in chars.chunks(per_tick).enumerate() {
        if i > 0 {
            file.flush()?;
            tokio::time::sleep(std::time::Duration::from_millis(oa_office::pace::TICK_MS)).await;
            if ctx.control.is_cancelled() {
                return Ok(());
            }
        }
        let piece: String = slice.iter().collect();
        file.write_all(piece.as_bytes())?;
    }
    file.flush()
}

fn target_dir(ctx: &ToolContext) -> PathBuf {
    match ctx.mode {
        WorkMode::Background => ctx
            .output_dir
            .as_ref()
            .map(|d| d.as_path().to_path_buf())
            .unwrap_or_else(crate::document::desktop),
        WorkMode::Foreground => crate::document::desktop(),
    }
}

/// Make a path unique by appending " (2)", " (3)" … before the extension.
///
/// `oa-office-com`'s copy is Windows-only; this one works everywhere so the tool behaves the
/// same on every platform.
fn unique_path(path: &Path) -> PathBuf {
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

/// Validate content *before* it reaches the disk: JSON must parse, CSV columns must agree.
fn validate(format: Format, content: &str) -> Result<(), ToolError> {
    match format {
        Format::Json => {
            serde_json::from_str::<serde_json::Value>(content)
                .map_err(|e| ToolError::InvalidArgs(format!("the .json content does not parse: {e}")))?;
            Ok(())
        }
        Format::Csv => {
            if let Err(e) = crate::verify::csv_column_error(content) {
                return Err(ToolError::InvalidArgs(format!(
                    "the .csv content is inconsistent: {e}"
                )));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

impl Tool for FileWrite {
    fn name(&self) -> &'static str {
        "file.write"
    }

    fn description(&self) -> &'static str {
        "Write a text file (.md .txt .csv .html .json) and read it back to verify. In background \
         mode the file lands in the output folder, in foreground mode on the Desktop; a folder in \
         `name` is ignored. For docx/xlsx/pptx use document.create instead. Example: \
         {\"name\":\"sales.csv\",\"content\":\"city,amount\\nBeijing,120\\n\",\"overwrite\":false}"
    }

    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<FileWriteArgs>()
    }

    /// Everything `run` checks before it touches the disk: the arguments, the file name, the
    /// format and the content's consistency (a .json that does not parse is refused here, before
    /// any approval).
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        let args = crate::document::parse_args::<FileWriteArgs>(args.clone())?;
        let name = safe_file_name(&args.name)?;
        let ext = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_owned();
        let format = Format::of(&ext).map_err(ToolError::InvalidArgs)?;
        validate(format, &args.content)
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, args: &serde_json::Value) -> Risk {
        // Writing a new file is an ordinary save; replacing one the user already has is not.
        match decode::<FileWriteArgs>(args.clone()) {
            Ok(a) if a.overwrite => Risk::Destructive,
            _ => Risk::SaveFile,
        }
    }

    fn title(&self, args: &serde_json::Value) -> String {
        match args
            .get("name")
            .and_then(|n| n.as_str())
            .filter(|n| !n.trim().is_empty())
        {
            Some(n) => oa_i18n::tf("Writing {}", &[n]),
            None => oa_i18n::t("Writing a file"),
        }
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = crate::document::parse_args::<FileWriteArgs>(args)?;
            let name = safe_file_name(&args.name)?;
            let ext = Path::new(&name)
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_owned)
                .unwrap_or_default();
            let format = Format::of(&ext).map_err(ToolError::InvalidArgs)?;
            validate(format, &args.content)?;
            let dir = target_dir(ctx);
            std::fs::create_dir_all(&dir)
                .map_err(|e| ToolError::Fatal(format!("could not prepare {}: {e}", dir.display())))?;
            let path = if args.overwrite {
                dir.join(&name)
            } else {
                unique_path(&dir.join(&name))
            };
            let mut bytes = Vec::new();
            bytes.extend_from_slice(format.bom());
            bytes.extend_from_slice(args.content.as_bytes());
            // Written progressively at no more than 1000 characters per second (`oa_office::pace`).
            write_paced(&path, format.bom(), &args.content, ctx)
                .await
                .map_err(|e| ToolError::Fatal(format!("could not write {}: {e}", path.display())))?;
            if ctx.control.is_cancelled() {
                return Err(ToolError::Cancelled);
            }
            // Read back and compare: a "written" reply must mean the bytes are really there.
            let back = std::fs::read(&path)
                .map_err(|e| ToolError::Fatal(format!("could not read back {}: {e}", path.display())))?;
            if back != bytes {
                return Err(ToolError::Fatal(format!(
                    "{} was written but reads back different ({} vs {} bytes)",
                    path.display(),
                    back.len(),
                    bytes.len()
                )));
            }
            Ok(ToolOutput {
                content: serde_json::json!({
                    "path": path.display().to_string(),
                    "bytes": bytes.len(),
                    "verified": true,
                })
                .to_string(),
                summary: oa_i18n::tf("Wrote {}", &[&name]),
                undo: None,
                snapshot: None,
            })
        })
    }
}
