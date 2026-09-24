//! Plain-text sources: txt/md as-is, csv → Markdown table, json → code block.

use super::{ConvertedDoc, Converter, SourceHint};
use crate::error::KbError;

/// TXT / MD / CSV / JSON converter.
pub struct TextConverter;

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn split_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        if in_quotes {
            if c == '"' {
                if it.peek() == Some(&'"') {
                    cur.push('"');
                    it.next();
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            in_quotes = true;
        } else if c == ',' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    fields.push(cur);
    fields
}

fn csv_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

fn csv_to_markdown(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return "（空文件）\n".to_string();
    }
    let limit = lines.len().min(500);
    let mut out = String::new();
    let header = split_csv_line(lines[0]);
    out.push_str("| ");
    out.push_str(
        &header
            .iter()
            .map(|h| csv_cell(h))
            .collect::<Vec<_>>()
            .join(" | "),
    );
    out.push_str(" |\n|");
    for _ in &header {
        out.push_str(" --- |");
    }
    out.push('\n');
    for line in &lines[1..limit] {
        let fields = split_csv_line(line);
        out.push_str("| ");
        out.push_str(
            &fields
                .iter()
                .map(|f| csv_cell(f))
                .collect::<Vec<_>>()
                .join(" | "),
        );
        out.push_str(" |\n");
    }
    if lines.len() > limit {
        out.push_str(&format!(
            "\n（表格已截断，仅显示前 {limit} 行，共 {} 行）\n",
            lines.len()
        ));
    }
    out
}

fn json_to_markdown(text: &str) -> String {
    let pretty = match serde_json::from_str::<serde_json::Value>(text) {
        Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| text.to_string()),
        Err(_) => text.to_string(),
    };
    format!("```json\n{pretty}\n```\n")
}

impl Converter for TextConverter {
    fn name(&self) -> &'static str {
        "text"
    }

    fn accepts(&self, mime: &str, ext: &str) -> bool {
        matches!(
            ext,
            "txt" | "md" | "markdown" | "csv" | "json" | "log" | "text"
        ) || mime == "application/json"
            || mime.starts_with("text/")
    }

    fn convert(&self, bytes: &[u8], hint: &SourceHint) -> Result<ConvertedDoc, KbError> {
        let raw = String::from_utf8_lossy(bytes).into_owned();
        let text = raw.trim_start_matches('\u{FEFF}');
        let text = normalize_newlines(text);
        let ext = hint
            .file_name
            .as_deref()
            .and_then(|n| {
                std::path::Path::new(n)
                    .extension()
                    .map(|e| e.to_string_lossy().to_lowercase())
            })
            .unwrap_or_default();
        let mime = hint
            .content_type
            .as_deref()
            .map(|c| c.split(';').next().unwrap_or("").trim().to_lowercase())
            .unwrap_or_default();
        let stem = hint
            .file_name
            .as_deref()
            .and_then(|n| {
                std::path::Path::new(n)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "文本资料".to_string());
        let (title, markdown) = if ext == "csv" {
            (stem, csv_to_markdown(&text))
        } else if ext == "json" || mime == "application/json" {
            (stem, json_to_markdown(&text))
        } else {
            (stem, text.clone())
        };
        Ok(ConvertedDoc {
            title,
            markdown,
            attachments: Vec::new(),
        })
    }
}
