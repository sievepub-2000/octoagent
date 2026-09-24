//! HTML → Markdown: encoding detection, dom_smoothie readability, htmd.

use dom_smoothie::Readability;

use super::{
    ConvertedDoc, Converter, SourceHint, charset_from_content_type, decode_with_label,
    detect_html_text, meta_charset,
};
use crate::error::KbError;

/// Web-page converter (§12.5): readability extraction then Markdown.
pub struct HtmlConverter;

impl Converter for HtmlConverter {
    fn name(&self) -> &'static str {
        "html-readability"
    }

    fn accepts(&self, mime: &str, ext: &str) -> bool {
        mime == "text/html"
            || mime == "application/xhtml+xml"
            || matches!(ext, "html" | "htm" | "xhtml")
    }

    fn convert(&self, bytes: &[u8], hint: &SourceHint) -> Result<ConvertedDoc, KbError> {
        // 1. Encoding: Content-Type charset → <meta charset> → detection.
        let charset = hint
            .content_type
            .as_deref()
            .and_then(charset_from_content_type)
            .or_else(|| {
                // Peek as lossy text to find a meta charset even when the
                // declared charset is missing/wrong.
                let peek = String::from_utf8_lossy(bytes).into_owned();
                meta_charset(&peek)
            });
        let text = match charset {
            Some(ref label) => {
                let decoded = decode_with_label(bytes, label);
                // A wrong declaration can yield replacement chars; fall back
                // to detection when the result looks damaged.
                if decoded.matches('\u{FFFD}').count() > 3 {
                    detect_html_text(bytes)
                } else {
                    decoded
                }
            }
            None => detect_html_text(bytes),
        };

        // 2. Readability extraction (no script execution: dom_smoothie
        //    never runs page scripts). Keep a copy of the source text for
        //    the <title> fallback (StrTendril consumes its input).
        let source_text = text.clone();
        let url = hint.url.as_deref();
        let mut reader = Readability::new(text, url, None)
            .map_err(|e| KbError::Convert(format!("readability init failed: {e}")))?;
        let article = reader
            .parse()
            .map_err(|e| KbError::Convert(format!("readability parse failed: {e}")))?;

        // 3. HTML fragment → Markdown.
        let content = article.content.to_string();
        let markdown = htmd::convert(&content)
            .map_err(|e| KbError::Convert(format!("html-to-markdown failed: {e}")))?;
        let markdown = markdown.trim().to_string() + "\n";

        let title = {
            let t = article.title.trim();
            if t.is_empty() {
                fallback_title(&source_text)
            } else {
                t.to_string()
            }
        };        Ok(ConvertedDoc {
            title,
            markdown,
            attachments: Vec::new(),
        })
    }
}

fn fallback_title(html: &str) -> String {
    static TITLE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = TITLE
        .get_or_init(|| {
            // Infallible: the pattern is a compile-time constant.
            #[allow(clippy::expect_used)]
            regex::Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("valid title regex")
        });
    re.captures(html)
        .and_then(|c| c.get(1))
        .map(|m| html_unescape(m.as_str()).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "未命名网页".to_string())
}

/// Minimal HTML entity unescape for titles.
pub(crate) fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}
