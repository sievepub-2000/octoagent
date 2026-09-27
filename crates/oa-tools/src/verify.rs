//! Output verification (§11.3): every artefact a background job produces is read back and
//! inspected before the job may claim success.
//!
//! Two entry points, one for each kind of artefact:
//! * [`verify_summary`] looks at the JSON a `document.read {query:"summary"}` returned for a
//!   finished Office document — Excel error literals (`#REF!` and friends) anywhere in the tree,
//!   an empty Word body, a PowerPoint deck with no slides or no text on any of them.
//! * [`verify_text_file`] re-reads a `file.write` output and checks it is non-empty and, for the
//!   structured formats, still parses.
//!
//! The JSON shape of a summary is whatever the driver happened to produce, so the walk is
//! deliberately loose: every string value is examined, and a structure that cannot be recognised
//! degrades to a plain "is there anything here" check rather than a false failure.

use std::path::Path;

use oa_core::DocKind;
use serde_json::Value;

/// The result of one inspection: `ok` plus, when not, what is wrong (in English, for the model
/// to act on and the log to keep).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub ok: bool,
    pub problems: Vec<String>,
}

impl Verdict {
    /// Everything is fine.
    pub fn ok() -> Self {
        Self {
            ok: true,
            problems: Vec::new(),
        }
    }

    /// One problem found.
    pub fn problem(problem: impl Into<String>) -> Self {
        Self {
            ok: false,
            problems: vec![problem.into()],
        }
    }
}

/// Excel error literals that mean a formula broke: a workbook full of them is not a deliverable.
const EXCEL_ERRORS: &[&str] = &[
    "#REF!", "#VALUE!", "#NAME?", "#DIV/0!", "#N/A", "#NUM!", "#NULL!", "#SPILL!", "#CALC!",
];

/// Inspect a document read summary (the JSON `data` of a Read(Summary)) of a finished job.
///
/// Excel: any cell value that is an error literal is a problem, naming the sheet/cell when the
/// JSON carries them. Word: an empty body text is a problem. PowerPoint: zero slides, or every
/// slide without text, is a problem. Anything the shape does not reveal falls back to a
/// non-empty check.
pub fn verify_summary(kind: DocKind, summary: &Value) -> Verdict {
    match kind {
        DocKind::Excel => verify_excel(summary),
        DocKind::Word => verify_word(summary),
        DocKind::PowerPoint => verify_ppt(summary),
    }
}

/// Excel: hunt error literals through the whole tree, naming the cell when the JSON says where it is.
fn verify_excel(summary: &Value) -> Verdict {
    let mut problems = Vec::new();
    collect_excel_errors(summary, None, None, None, &mut problems);
    if problems.is_empty() && summary_is_empty(summary) {
        problems.push("the workbook summary is empty: no sheet carries any content".into());
    }
    if problems.is_empty() {
        Verdict::ok()
    } else {
        Verdict { ok: false, problems }
    }
}

/// Recursive walk carrying the nearest enclosing `sheet` / `cell` names, so an error deep inside
/// an array of rows can still be named ("Sheet1!B7").
fn collect_excel_errors(
    v: &Value,
    sheet: Option<&str>,
    cell: Option<&String>,
    key: Option<&str>,
    out: &mut Vec<String>,
) {
    match v {
        Value::String(s) => {
            let t = s.trim();
            if EXCEL_ERRORS.contains(&t) {
                let where_ = match (sheet, cell) {
                    (Some(sh), Some(c)) => format!("{sh}!{c}"),
                    (Some(sh), None) => sh.to_owned(),
                    (None, Some(c)) => c.clone(),
                    (None, None) => key.unwrap_or("an unnamed cell").to_owned(),
                };
                out.push(format!("cell {where_} contains the error value {t}"));
            }
        }
        Value::Array(a) => {
            for item in a {
                collect_excel_errors(item, sheet, cell, key, out);
            }
        }
        Value::Object(o) => {
            // Only a real sheet/cell name overrides the inherited one; a sibling `cells` or
            // `value` key must not masquerade as the sheet.
            let sheet = o
                .get("sheet")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    o.get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                })
                .or(sheet);
            let cell = o
                .get("cell")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .or_else(|| cell.cloned());
            for (k, child) in o {
                collect_excel_errors(child, sheet, cell.as_ref(), Some(k), out);
            }
        }
        _ => {}
    }
}

/// Word: the body must contain something.
fn verify_word(summary: &Value) -> Verdict {
    if let Some(text) = summary.get("text").and_then(Value::as_str) {
        return if text.trim().is_empty() {
            Verdict::problem("the document body is empty")
        } else {
            Verdict::ok()
        };
    }
    // No recognised body field: fall back to "is there anything at all".
    if summary_is_empty(summary) {
        Verdict::problem("the document body is empty")
    } else {
        Verdict::ok()
    }
}

/// PowerPoint: at least one slide, and at least one of them with text.
fn verify_ppt(summary: &Value) -> Verdict {
    if let Some(slides) = summary.get("slides").and_then(Value::as_array) {
        if slides.is_empty() {
            return Verdict::problem("the presentation has no slides");
        }
        let any_text = slides.iter().any(slide_has_text);
        if any_text {
            Verdict::ok()
        } else {
            Verdict::problem("every slide is empty: no slide carries any text")
        }
    } else if let Some(n) = summary.get("slide_count").and_then(Value::as_u64) {
        if n == 0 {
            Verdict::problem("the presentation has no slides")
        } else if summary_is_empty(summary) {
            Verdict::problem("every slide is empty: no slide carries any text")
        } else {
            Verdict::ok()
        }
    } else if summary_is_empty(summary) {
        Verdict::problem("the presentation has no slides")
    } else {
        Verdict::ok()
    }
}

/// True when one slide object holds any non-blank text anywhere in it.
fn slide_has_text(slide: &Value) -> bool {
    match slide {
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => a.iter().any(slide_has_text),
        Value::Object(o) => o.iter().any(|(k, v)| match v {
            Value::String(s) => !matches!(k.as_str(), "type" | "kind" | "role") && !s.trim().is_empty(),
            Value::Array(_) | Value::Object(_) => slide_has_text(v),
            _ => false,
        }),
        _ => false,
    }
}

/// Loose emptiness test: no string, array or object content anywhere.
fn summary_is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.iter().all(summary_is_empty),
        Value::Object(o) => o.is_empty() || o.values().all(summary_is_empty),
        _ => false,
    }
}

/// For `file.write` outputs: re-read the file and check it is non-empty and (json) parses /
/// (csv) has consistent columns.
pub fn verify_text_file(path: &Path) -> Verdict {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => return Verdict::problem(format!("{} cannot be read: {e}", path.display())),
    };
    if bytes.is_empty() {
        return Verdict::problem(format!("{} is empty", path.display()));
    }
    let text = match std::str::from_utf8(&bytes) {
        Ok(t) => t.trim_start_matches('\u{feff}'),
        Err(e) => return Verdict::problem(format!("{} is not valid UTF-8: {e}", path.display())),
    };
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if ext == "json" {
        if let Err(e) = serde_json::from_str::<Value>(text) {
            return Verdict::problem(format!("{} does not parse as JSON: {e}", path.display()));
        }
    }
    if ext == "csv" {
        if let Err(e) = csv_column_error(text) {
            return Verdict::problem(format!("{}: {e}", path.display()));
        }
    }
    if text.trim().is_empty() {
        return Verdict::problem(format!("{} holds no text", path.display()));
    }
    Verdict::ok()
}

/// Check that every row of a CSV has the same field count, quoting per RFC 4180 (a comma inside
/// quotes is not a separator). `Ok(())` also covers the empty input — an empty file is caught by
/// the non-empty check, not here.
pub fn csv_column_error(text: &str) -> Result<(), String> {
    let mut expected: Option<usize> = None;
    for (i, line) in text.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        let n = csv_field_count(line);
        match expected {
            None => expected = Some(n),
            Some(e) if n == e => {}
            Some(e) => {
                return Err(format!(
                    "row {} has {} field(s), but the header row has {e}",
                    i + 1,
                    n
                ));
            }
        }
    }
    Ok(())
}

/// Count the fields of one CSV line, honouring double-quoted runs ("a,b" is one field).
fn csv_field_count(line: &str) -> usize {
    let mut fields = 1usize;
    let mut in_quotes = false;
    for c in line.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => fields += 1,
            _ => {}
        }
    }
    fields
}
