//! Converters: source bytes → Markdown (§12.5).

pub mod html;
pub mod ooxml;
pub mod pdf;
pub mod text;

use std::path::Path;
use std::sync::Arc;

use crate::error::KbError;

/// Result of a conversion: Markdown plus optional attachment blobs.
#[derive(Clone, Debug, PartialEq)]
pub struct ConvertedDoc {
    /// Best-effort title.
    pub title: String,
    /// Markdown body (no YAML header).
    pub markdown: String,
    /// Attachments: (file name, bytes).
    pub attachments: Vec<(String, Vec<u8>)>,
}

/// Hints for choosing a converter and decoding bytes.
#[derive(Clone, Debug, Default)]
pub struct SourceHint {
    /// Original URL, if the source was a web page.
    pub url: Option<String>,
    /// Original file name, if any.
    pub file_name: Option<String>,
    /// Content type (HTTP header or MIME guess), if known.
    pub content_type: Option<String>,
}

/// One source-to-Markdown converter.
pub trait Converter: Send + Sync {
    /// Stable converter name recorded in the raw YAML header.
    fn name(&self) -> &'static str;
    /// Whether this converter handles the given MIME / lowercase extension
    /// (ext without dot).
    fn accepts(&self, mime: &str, ext: &str) -> bool;
    /// Convert raw bytes.
    fn convert(&self, bytes: &[u8], hint: &SourceHint) -> Result<ConvertedDoc, KbError>;
}

/// Converter injected by the application layer (Office via oa-office,
/// images via platform OCR); this crate must not depend on those.
pub type ExternalConvert = Arc<dyn Fn(&Path) -> Result<ConvertedDoc, KbError> + Send + Sync>;

struct ExternalEntry {
    exts: Vec<String>,
    f: ExternalConvert,
}

/// Registry of built-in and externally injected converters.
pub struct Converters {
    builtin: Vec<Arc<dyn Converter>>,
    external: Vec<ExternalEntry>,
}

impl Converters {
    /// Registry with the built-in HTML / Office Open XML / PDF / text converters.
    pub fn builtin() -> Converters {
        Converters {
            builtin: vec![
                Arc::new(html::HtmlConverter),
                Arc::new(ooxml::OoxmlConverter),
                Arc::new(pdf::PdfConverter::default()),
                Arc::new(text::TextConverter),
            ],
            external: Vec::new(),
        }
    }

    /// Reads PDF pages without a text layer with `ocr` (see [`pdf::PdfOcr`]).
    #[must_use]
    pub fn with_pdf_ocr(mut self, ocr: pdf::PdfOcr) -> Converters {
        for c in &mut self.builtin {
            if c.name() == "pdf-extract" {
                *c = Arc::new(pdf::PdfConverter {
                    ocr: Some(Arc::clone(&ocr)),
                });
            }
        }
        self
    }

    /// Add an external converter for the given lowercase extensions
    /// (e.g. `["docx", "xlsx", "png"]`).
    pub fn with_external(mut self, exts: &[&str], f: ExternalConvert) -> Converters {
        self.external.push(ExternalEntry {
            exts: exts
                .iter()
                .map(|e| e.trim_start_matches('.').to_lowercase())
                .collect(),
            f,
        });
        self
    }

    /// Name of the built-in converter that would handle this mime/ext,
    /// or `None` when only an external converter could.
    pub(crate) fn builtin_name_for(&self, mime: &str, ext: &str) -> Option<&'static str> {
        self.builtin
            .iter()
            .find(|c| c.accepts(mime, ext))
            .map(|c| c.name())
    }

    /// Convert a local file (external converters take priority for their
    /// extensions).
    pub fn convert_file(&self, path: &Path) -> Result<ConvertedDoc, KbError> {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        for e in &self.external {
            if e.exts.contains(&ext) {
                return (e.f)(path);
            }
        }
        let mime = mime_guess::MimeGuess::from_path(path)
            .first_raw()
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = std::fs::read(path)?;
        let hint = SourceHint {
            url: None,
            file_name: path.file_name().map(|s| s.to_string_lossy().into_owned()),
            content_type: Some(mime.clone()),
        };
        let base = mime.split(';').next().unwrap_or("").trim().to_lowercase();
        for c in &self.builtin {
            if c.accepts(&base, &ext) {
                return c.convert(&bytes, &hint);
            }
        }
        Err(KbError::Unsupported(format!(
            "no converter for {} (type {base:?})",
            path.display()
        )))
    }

    /// Convert in-memory bytes using the hints (URL / file name / content type).
    pub fn convert_bytes(&self, bytes: &[u8], hint: &SourceHint) -> Result<ConvertedDoc, KbError> {
        let ext = hint
            .file_name
            .as_deref()
            .and_then(|n| {
                Path::new(n)
                    .extension()
                    .map(|e| e.to_string_lossy().to_lowercase())
            })
            .unwrap_or_default();
        let mime = hint
            .content_type
            .as_deref()
            .map(|c| c.split(';').next().unwrap_or("").trim().to_lowercase())
            .unwrap_or_default();
        for c in &self.builtin {
            if c.accepts(&mime, &ext) {
                return c.convert(bytes, hint);
            }
        }
        Err(KbError::Unsupported(format!(
            "no converter for content type {mime:?} / extension {ext:?}"
        )))
    }
}

/// Extract the charset from a Content-Type header value.
pub(crate) fn charset_from_content_type(content_type: &str) -> Option<String> {
    let (_, param) = content_type.split_once(';')?;
    let param = param.trim();
    let value = param
        .strip_prefix("charset=")
        .or_else(|| param.strip_prefix("charset ="))
        .or_else(|| param.strip_prefix("Charset="))
        .or_else(|| param.strip_prefix("CHARSET="))?;
    let v = value.trim().trim_matches('"').trim_matches('\'').trim();
    if v.is_empty() { None } else { Some(v.to_string()) }
}

/// Decode bytes to a string honoring an explicit charset label.
pub(crate) fn decode_with_label(bytes: &[u8], label: &str) -> String {
    if label.eq_ignore_ascii_case("utf-8") || label.eq_ignore_ascii_case("utf8") {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    if let Some(enc) = encoding_rs::Encoding::for_label(label.as_bytes()) {
        let (cow, _, _) = enc.decode(bytes);
        return cow.into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Detect the encoding of HTML bytes: try UTF-8, then GB18030 (a superset
/// of GBK/GB2312), then lossy UTF-8.
pub(crate) fn detect_html_text(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    let (cow, _, had_errors) = encoding_rs::GB18030.decode(bytes);
    if !had_errors {
        return cow.into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Find `<meta charset=...>` or `<meta http-equiv=content-type ... charset=...>`.
pub(crate) fn meta_charset(text: &str) -> Option<String> {
    static META: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = META.get_or_init(|| {
        // Infallible: the pattern is a compile-time constant.
        #[allow(clippy::expect_used)]
        regex::Regex::new(r#"(?is)<meta[^>]*charset\s*=\s*["']?\s*([a-z0-9_\-:.]+)"#)
            .expect("valid charset regex")
    });
    let head_end = text
        .char_indices()
        .nth(4096)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    re.captures(&text[..head_end])
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}
