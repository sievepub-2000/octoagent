//! PDF → Markdown via pdf-extract, one `## 第 N 页` section per page.

use super::{ConvertedDoc, Converter, SourceHint};
use crate::error::KbError;

/// Text-layer PDF converter. Scanned PDFs (no text) need OCR and are
/// rejected with `Unsupported`.
pub struct PdfConverter;

impl Converter for PdfConverter {
    fn name(&self) -> &'static str {
        "pdf-extract"
    }

    fn accepts(&self, mime: &str, ext: &str) -> bool {
        mime == "application/pdf" || ext == "pdf"
    }

    fn convert(&self, bytes: &[u8], hint: &SourceHint) -> Result<ConvertedDoc, KbError> {
        let pages = pdf_extract::extract_text_from_mem_by_pages(bytes)
            .map_err(|e| KbError::Convert(format!("pdf text extraction failed: {e}")))?;
        let non_empty: Vec<&String> = pages
            .iter()
            .filter(|p| !p.trim().is_empty())
            .collect();
        if non_empty.is_empty() {
            return Err(KbError::Unsupported("scanned pdf needs OCR".into()));
        }
        let mut md = String::new();
        for (i, page) in pages.iter().enumerate() {
            if page.trim().is_empty() {
                continue;
            }
            md.push_str(&format!("## 第 {} 页\n\n", i + 1));
            md.push_str(page.trim());
            md.push_str("\n\n");
        }
        let title = hint
            .file_name
            .as_deref()
            .map(|n| {
                std::path::Path::new(n)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| n.to_string())
            })
            .unwrap_or_else(|| "未命名 PDF".to_string());
        Ok(ConvertedDoc {
            title,
            markdown: md.trim().to_string() + "\n",
            attachments: Vec::new(),
        })
    }
}
