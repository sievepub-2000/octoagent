//! PDF → Markdown via pdf-extract, one `## 第 N 页` section per page. Pages without a text
//! layer (scans) are read by OCR when the host provides it ([`PdfOcr`], E2).

use std::sync::Arc;

use super::{ConvertedDoc, Converter, SourceHint};
use crate::error::KbError;

/// OCR of PDF pages: the PDF's bytes and 0-based page numbers in, one text per page out (same
/// order). On Windows the app renders the pages with `Windows.Data.Pdf` and reads them with
/// `Windows.Media.Ocr`.
pub type PdfOcr = Arc<dyn Fn(&[u8], &[usize]) -> Result<Vec<String>, String> + Send + Sync>;

/// PDF converter. Without OCR, a PDF with no text at all is rejected with `Unsupported`.
#[derive(Clone, Default)]
pub struct PdfConverter {
    pub ocr: Option<PdfOcr>,
}

/// Text shorter than this (non-space characters) counts as no text layer.
const MIN_PAGE_CHARS: usize = 8;

fn has_text(page: &str) -> bool {
    page.chars().filter(|c| !c.is_whitespace()).count() >= MIN_PAGE_CHARS
}

impl Converter for PdfConverter {
    fn name(&self) -> &'static str {
        "pdf-extract"
    }

    fn accepts(&self, mime: &str, ext: &str) -> bool {
        mime == "application/pdf" || ext == "pdf"
    }

    fn convert(&self, bytes: &[u8], hint: &SourceHint) -> Result<ConvertedDoc, KbError> {
        // pdf-extract panics on some malformed files; a bad PDF must be an error, not a crash.
        let mut pages = std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem_by_pages(bytes))
            .map_err(|_| KbError::Convert("the PDF is damaged (text extraction crashed)".into()))?
            .map_err(|e| KbError::Convert(format!("pdf text extraction failed: {e}")))?;
        let scanned: Vec<usize> = (0..pages.len()).filter(|&i| !has_text(&pages[i])).collect();
        if let (Some(ocr), false) = (&self.ocr, scanned.is_empty()) {
            match ocr(bytes, &scanned) {
                Ok(texts) => {
                    for (&i, text) in scanned.iter().zip(texts) {
                        if has_text(&text) {
                            pages[i] = text;
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, pages = scanned.len(), "OCR of scanned PDF pages failed")
                }
            }
        }
        if pages.iter().all(|p| p.trim().is_empty()) {
            return Err(KbError::Unsupported(if self.ocr.is_some() {
                "no text could be read from this PDF, not even by OCR".into()
            } else {
                "scanned pdf needs OCR".into()
            }));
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A PDF whose pages carry the given text (`None` = a page with no text layer).
    fn pdf(pages: &[Option<&str>]) -> Vec<u8> {
        let mut objs: Vec<String> = Vec::new();
        let n = pages.len();
        // 1 catalog, 2 pages, 3 font, then per page: page object and its content stream.
        objs.push("<< /Type /Catalog /Pages 2 0 R >>".into());
        let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
        objs.push(format!(
            "<< /Type /Pages /Kids [{}] /Count {n} >>",
            kids.join(" ")
        ));
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
        for (i, text) in pages.iter().enumerate() {
            let content = 5 + 2 * i;
            objs.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 3 0 R >> >> /Contents {content} 0 R >>"
            ));
            let stream = text.map_or(String::new(), |t| format!("BT /F1 12 Tf 20 200 Td ({t}) Tj ET"));
            objs.push(format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ));
        }
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
        }
        let xref = out.len();
        out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1));
        for off in offsets {
            out.push_str(&format!("{off:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        ));
        out.into_bytes()
    }

    fn hint() -> SourceHint {
        SourceHint {
            file_name: Some("scan.pdf".into()),
            ..SourceHint::default()
        }
    }

    #[test]
    fn scanned_pages_are_read_by_ocr_and_text_pages_are_kept() {
        let bytes = pdf(&[Some("Quarterly report summary"), None]);
        let asked = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let ocr: PdfOcr = Arc::new(move |_, pages| {
            seen.lock().extend_from_slice(pages);
            Ok(pages
                .iter()
                .map(|p| format!("第 {} 页扫描出的文字内容", p + 1))
                .collect())
        });
        let doc = PdfConverter { ocr: Some(ocr) }.convert(&bytes, &hint()).unwrap();
        assert_eq!(
            *asked.lock(),
            vec![1],
            "only the page without text is sent to OCR"
        );
        assert!(
            doc.markdown.contains("Quarterly report summary"),
            "{}",
            doc.markdown
        );
        assert!(
            doc.markdown.contains("## 第 2 页\n\n第 2 页扫描出的文字内容"),
            "{}",
            doc.markdown
        );
    }

    #[test]
    fn without_ocr_a_scan_is_refused_and_a_failed_ocr_is_not_fatal() {
        let scan = pdf(&[None]);
        assert!(matches!(
            PdfConverter::default().convert(&scan, &hint()),
            Err(KbError::Unsupported(_))
        ));
        let broken: PdfOcr = Arc::new(|_, _| Err("no OCR language".into()));
        let mixed = pdf(&[Some("Some text on the first page"), None]);
        let doc = PdfConverter { ocr: Some(broken) }
            .convert(&mixed, &hint())
            .unwrap();
        assert!(doc.markdown.contains("Some text on the first page"));
    }
}
