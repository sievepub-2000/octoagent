//! Plain text and Markdown as lines: decoding that remembers the encoding and line ends, the
//! edit operations of `text.edit`, and Markdown headings as sections.
//!
//! Line numbers start at 1. Operations run in order, each on the result of the one before.
//! Out-of-range lines, a missing heading or text that is not found are refused with the valid
//! range, never clipped.

use serde::{Deserialize, Serialize};

/// How a file's text is stored, so a change writes it back the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// GB18030 (a superset of GBK / GB2312), what Chinese Windows writes as "ANSI".
    Gb18030,
}

/// A decoded text file.
#[derive(Clone, Debug, PartialEq)]
pub struct TextDoc {
    pub encoding: Encoding,
    /// `\r\n` or `\n`, as the file mostly uses.
    pub eol: &'static str,
    pub lines: Vec<String>,
    /// Whether the last line ends with a line break.
    pub final_newline: bool,
}

/// Decode file bytes: BOMs first, then UTF-8, then GB18030.
pub fn decode(bytes: &[u8]) -> Result<TextDoc, String> {
    let (encoding, text): (Encoding, String) = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        (Encoding::Utf8Bom, String::from_utf8_lossy(rest).into_owned())
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        (
            Encoding::Utf16Le,
            encoding_rs::UTF_16LE
                .decode_without_bom_handling(rest)
                .0
                .into_owned(),
        )
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        (
            Encoding::Utf16Be,
            encoding_rs::UTF_16BE
                .decode_without_bom_handling(rest)
                .0
                .into_owned(),
        )
    } else if let Ok(s) = std::str::from_utf8(bytes) {
        (Encoding::Utf8, s.to_owned())
    } else {
        let (s, _, bad) = encoding_rs::GB18030.decode(bytes);
        if bad {
            return Err("the file is not text in a known encoding (UTF-8, UTF-16, GBK)".into());
        }
        (Encoding::Gb18030, s.into_owned())
    };
    if text.contains('\0') {
        return Err("the file holds binary data, not text".into());
    }
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count();
    let eol = if crlf * 2 > lf { "\r\n" } else { "\n" };
    let final_newline = text.ends_with('\n');
    let body = text
        .strip_suffix('\n')
        .map_or(text.as_str(), |t| t.strip_suffix('\r').unwrap_or(t));
    let lines = if body.is_empty() && !final_newline {
        Vec::new()
    } else {
        body.split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
            .collect()
    };
    Ok(TextDoc {
        encoding,
        eol,
        lines,
        final_newline,
    })
}

impl TextDoc {
    /// A new, empty UTF-8 document with Windows line ends.
    pub fn new_file() -> Self {
        Self {
            encoding: Encoding::Utf8,
            eol: "\r\n",
            lines: Vec::new(),
            final_newline: true,
        }
    }

    pub fn text(&self) -> String {
        let mut s = self.lines.join(self.eol);
        if self.final_newline && !self.lines.is_empty() {
            s.push_str(self.eol);
        }
        s
    }

    /// The bytes to write, in the file's own encoding.
    pub fn encode(&self) -> Vec<u8> {
        let text = self.text();
        match self.encoding {
            Encoding::Utf8 => text.into_bytes(),
            Encoding::Utf8Bom => [&[0xEF, 0xBB, 0xBF][..], text.as_bytes()].concat(),
            Encoding::Utf16Le => [0xFF, 0xFE]
                .into_iter()
                .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
                .collect(),
            Encoding::Utf16Be => [0xFE, 0xFF]
                .into_iter()
                .chain(text.encode_utf16().flat_map(u16::to_be_bytes))
                .collect(),
            Encoding::Gb18030 => encoding_rs::GB18030.encode(&text).0.into_owned(),
        }
    }

    /// Lines `from..=to` with their numbers ("  12| text"), clipped to `max_chars` characters. A
    /// first line longer than that is cut rather than left out, so a one-line file still reads.
    pub fn numbered(&self, from: usize, to: usize, max_chars: usize) -> (String, bool) {
        let width = to.to_string().len();
        let mut out = String::new();
        let mut used = 0;
        for (i, line) in self
            .lines
            .iter()
            .enumerate()
            .take(to)
            .skip(from.saturating_sub(1))
        {
            let row = format!("{:>width$}| {line}\n", i + 1);
            let n = row.chars().count();
            if used + n > max_chars {
                if out.is_empty() {
                    out = row.chars().take(max_chars.saturating_sub(2)).collect();
                    out.push_str("…\n");
                }
                return (out, true);
            }
            used += n;
            out.push_str(&row);
        }
        (out, false)
    }
}

// ── Markdown sections ──────────────────────────────────────────────────────────────────────

/// A heading of a Markdown file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Heading {
    pub level: usize,
    pub title: String,
    /// Line of the heading.
    pub line: usize,
    /// Last line of its section (up to the next heading of the same or a higher level).
    pub end: usize,
}

/// The ATX headings (`#` … `######`) outside fenced code blocks.
pub fn outline(lines: &[String]) -> Vec<Heading> {
    let mut found: Vec<Heading> = Vec::new();
    let mut fence: Option<&str> = None;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        for f in ["```", "~~~"] {
            if t.starts_with(f) {
                fence = match fence {
                    Some(open) if open == f => None,
                    None => Some(f),
                    other => other,
                };
            }
        }
        if fence.is_some() || t.starts_with("```") || t.starts_with("~~~") {
            continue;
        }
        let level = t.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&level) && (t[level..].starts_with([' ', '\t']) || t[level..].is_empty()) {
            let title = t[level..].trim().trim_end_matches('#').trim().to_owned();
            found.push(Heading {
                level,
                title,
                line: i + 1,
                end: lines.len(),
            });
        }
    }
    for i in 0..found.len() {
        if let Some(next) = found[i + 1..].iter().find(|h| h.level <= found[i].level) {
            found[i].end = next.line - 1;
        }
    }
    found
}

/// The section whose heading reads `title` (case-insensitive, `#` marks optional).
pub fn find_section<'a>(headings: &'a [Heading], title: &str) -> Result<&'a Heading, String> {
    let want = title.trim().trim_start_matches('#').trim().to_lowercase();
    let hits: Vec<&Heading> = headings
        .iter()
        .filter(|h| h.title.to_lowercase() == want)
        .collect();
    match hits.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "no heading {title:?}; headings: {}",
            headings
                .iter()
                .map(|h| format!("{:?} (line {})", h.title, h.line))
                .collect::<Vec<_>>()
                .join(", ")
        )),
        many => Err(format!(
            "{} headings read {title:?} (lines {}); use replace_lines with the line numbers",
            many.len(),
            many.iter()
                .map(|h| h.line.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

// ── edit operations ────────────────────────────────────────────────────────────────────────

/// One change of `text.edit`. Line numbers count from 1 and refer to the text as the operations
/// before this one left it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum TextOp {
    /// Replace lines from..=to with `text` (which may hold several lines, or be empty).
    ReplaceLines {
        /// First line to replace (from 1).
        from: usize,
        /// Last line to replace.
        to: usize,
        /// The new lines ("\n" between them).
        text: String,
    },
    /// Insert `text` after line `after` (0: at the very top).
    InsertLines {
        /// Line the new text goes after (0: before the first line).
        after: usize,
        /// The new lines.
        text: String,
    },
    /// Delete lines from..=to.
    DeleteLines {
        /// First line to delete (from 1).
        from: usize,
        /// Last line to delete.
        to: usize,
    },
    /// Add `text` at the end.
    Append {
        /// The lines to add.
        text: String,
    },
    /// Replace `find` with `replace`: the first match, the `occurrence`-th (from 1), or `all`.
    FindReplace {
        /// Text to look for (may span lines with "\n").
        find: String,
        /// Text to put in its place.
        replace: String,
        /// Which match to replace, from 1 (default the first).
        #[serde(default)]
        occurrence: Option<usize>,
        /// Replace every match.
        #[serde(default)]
        all: bool,
        /// Default true.
        #[serde(default)]
        match_case: Option<bool>,
    },
    /// Markdown: replace the body of the section under `heading` (the heading line stays unless
    /// `with_heading` is true, then `text` replaces it too).
    ReplaceSection {
        /// The heading's text ("Budget" or "## Budget"), as file.info lists it.
        heading: String,
        /// The new body.
        text: String,
        /// Replace the heading line too.
        #[serde(default)]
        with_heading: bool,
    },
    /// Markdown: add `text` at the end of the section under `heading`.
    AppendToSection {
        /// The heading's text, as file.info lists it.
        heading: String,
        /// The lines to add.
        text: String,
    },
}

/// What one operation changed, for the result and the dry run.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Change {
    pub op: &'static str,
    /// Lines of the result that hold the new text ("4-6"; "" when lines were only removed).
    pub lines: String,
    pub before: String,
    pub after: String,
}

fn split_text(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let t = text
        .strip_suffix('\n')
        .map_or(text, |t| t.strip_suffix('\r').unwrap_or(t));
    t.split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
        .collect()
}

fn range_ok(lines: &[String], from: usize, to: usize) -> Result<(), String> {
    let n = lines.len();
    if from == 0 || to < from || to > n {
        return Err(format!(
            "lines {from}-{to} are outside the text, which has lines 1-{n}"
        ));
    }
    Ok(())
}

const SNIPPET: usize = 400;

fn snippet(lines: &[String]) -> String {
    let s = lines.join("\n");
    if s.chars().count() <= SNIPPET {
        return s;
    }
    let cut: String = s.chars().take(SNIPPET).collect();
    format!("{cut}…")
}

fn span(start: usize, count: usize) -> String {
    match count {
        0 => String::new(),
        1 => start.to_string(),
        _ => format!("{start}-{}", start + count - 1),
    }
}

/// Splice `new` over lines `from..=to` (1-based; `to = from - 1` inserts).
fn splice(doc: &mut TextDoc, from: usize, to: usize, new: Vec<String>, op: &'static str) -> Change {
    let count = new.len();
    let old: Vec<String> = doc.lines.splice(from - 1..to, new).collect();
    Change {
        op,
        lines: span(from, count),
        before: snippet(&old),
        after: snippet(&doc.lines[from - 1..from - 1 + count]),
    }
}

/// Apply `ops` in order; nothing is applied when one of them fails.
pub fn apply(doc: &TextDoc, ops: &[TextOp], markdown: bool) -> Result<(TextDoc, Vec<Change>), String> {
    let mut out = doc.clone();
    let mut changes = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let n = i + 1;
        let c = apply_one(&mut out, op, markdown).map_err(|e| format!("operation {n}: {e}"))?;
        changes.push(c);
    }
    if out.lines.is_empty() {
        out.final_newline = doc.final_newline;
    }
    Ok((out, changes))
}

fn apply_one(doc: &mut TextDoc, op: &TextOp, markdown: bool) -> Result<Change, String> {
    match op {
        TextOp::ReplaceLines { from, to, text } => {
            range_ok(&doc.lines, *from, *to)?;
            Ok(splice(doc, *from, *to, split_text(text), "replace_lines"))
        }
        TextOp::InsertLines { after, text } => {
            if *after > doc.lines.len() {
                return Err(format!(
                    "cannot insert after line {after}: the text has {} lines",
                    doc.lines.len()
                ));
            }
            Ok(splice(doc, after + 1, *after, split_text(text), "insert_lines"))
        }
        TextOp::DeleteLines { from, to } => {
            range_ok(&doc.lines, *from, *to)?;
            Ok(splice(doc, *from, *to, Vec::new(), "delete_lines"))
        }
        TextOp::Append { text } => {
            let at = doc.lines.len() + 1;
            Ok(splice(doc, at, at - 1, split_text(text), "append"))
        }
        TextOp::FindReplace {
            find,
            replace,
            occurrence,
            all,
            match_case,
        } => find_replace(doc, find, replace, *occurrence, *all, match_case.unwrap_or(true)),
        TextOp::ReplaceSection {
            heading,
            text,
            with_heading,
        } => {
            if !markdown {
                return Err("sections exist only in Markdown files (.md)".into());
            }
            let h = find_section(&outline(&doc.lines), heading)?.clone();
            let from = if *with_heading { h.line } else { h.line + 1 };
            let mut new = split_text(text);
            // Keep a blank line before the next heading, as Markdown is usually written.
            if h.end < doc.lines.len() && new.last().is_some_and(|l| !l.trim().is_empty()) {
                new.push(String::new());
            }
            Ok(splice(doc, from, h.end, new, "replace_section"))
        }
        TextOp::AppendToSection { heading, text } => {
            if !markdown {
                return Err("sections exist only in Markdown files (.md)".into());
            }
            let h = find_section(&outline(&doc.lines), heading)?.clone();
            // After the section's last non-blank line.
            let mut end = h.end;
            while end > h.line && doc.lines[end - 1].trim().is_empty() {
                end -= 1;
            }
            Ok(splice(doc, end + 1, end, split_text(text), "append_to_section"))
        }
    }
}

fn find_replace(
    doc: &mut TextDoc,
    find: &str,
    replace: &str,
    occurrence: Option<usize>,
    all: bool,
    match_case: bool,
) -> Result<Change, String> {
    if find.is_empty() {
        return Err("`find` is empty".into());
    }
    if all && occurrence.is_some() {
        return Err("give either `all` or `occurrence`, not both".into());
    }
    let text = doc.lines.join("\n");
    let (hay, needle) = if match_case {
        (text.clone(), find.to_owned())
    } else {
        (text.to_lowercase(), find.to_lowercase())
    };
    // Lower-casing can change byte lengths outside ASCII; match on the original then.
    let (hay, needle) = if hay.len() == text.len() && needle.len() == find.len() {
        (hay, needle)
    } else {
        (text.clone(), find.to_owned())
    };
    let hits: Vec<usize> = hay.match_indices(&needle).map(|(i, _)| i).collect();
    if hits.is_empty() {
        return Err(format!("{find:?} was not found"));
    }
    let chosen: Vec<usize> = if all {
        hits.clone()
    } else {
        let k = occurrence.unwrap_or(1);
        match hits.get(k.saturating_sub(1)) {
            Some(&at) if k > 0 => vec![at],
            _ => {
                return Err(format!(
                    "{find:?} occurs {} time(s); occurrence {k} does not exist",
                    hits.len()
                ));
            }
        }
    };
    let first_line = text[..chosen[0]].matches('\n').count() + 1;
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for &at in &chosen {
        out.push_str(&text[last..at]);
        out.push_str(replace);
        last = at + find.len();
    }
    out.push_str(&text[last..]);
    doc.lines = if out.is_empty() {
        Vec::new()
    } else {
        out.split('\n').map(str::to_owned).collect()
    };
    Ok(Change {
        op: "find_replace",
        lines: format!("{first_line}"),
        before: format!("{} match(es) of {find:?}", chosen.len()),
        after: snippet(&doc.lines[first_line - 1..(first_line).min(doc.lines.len())]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(s: &str) -> TextDoc {
        decode(s.as_bytes()).expect("decode")
    }

    #[test]
    fn encodings_and_line_ends_survive_a_round_trip() {
        let crlf = doc("a\r\nb\r\n");
        assert_eq!(
            (crlf.eol, crlf.lines.len(), crlf.final_newline),
            ("\r\n", 2, true)
        );
        assert_eq!(crlf.encode(), b"a\r\nb\r\n");
        let gbk = encoding_rs::GB18030.encode("你好\n世界").0.into_owned();
        let d = decode(&gbk).expect("gbk");
        assert_eq!(d.encoding, Encoding::Gb18030);
        assert_eq!(d.lines, ["你好", "世界"]);
        assert_eq!(d.encode(), gbk);
        let bom = [&[0xEF, 0xBB, 0xBF][..], "x".as_bytes()].concat();
        assert_eq!(decode(&bom).expect("bom").encode(), bom);
        let u16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("记事本\r\n".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let d = decode(&u16).expect("utf16");
        assert_eq!(
            (d.encoding, d.lines.as_slice()),
            (Encoding::Utf16Le, &["记事本".to_owned()][..])
        );
        assert_eq!(d.encode(), u16);
        assert!(decode(b"\0\x01\x02").is_err(), "binary");
        assert!(doc("").lines.is_empty());
    }

    #[test]
    fn a_line_longer_than_the_limit_is_cut_not_dropped() {
        let long = "汉".repeat(500);
        let d = doc(&format!("{long}\nnext\n"));
        let (body, truncated) = d.numbered(1, 2, 200);
        assert!(truncated);
        assert!(body.starts_with("1| 汉"), "{body}");
        assert!(body.chars().count() <= 200, "{}", body.chars().count());
        // Characters, not bytes: 60 Chinese characters fit in 100.
        let short = doc(&format!("{}\n", "汉".repeat(60)));
        assert!(!short.numbered(1, 1, 100).1);
    }

    #[test]
    fn line_operations_run_in_order_and_refuse_out_of_range() {
        let d = doc("one\ntwo\nthree\n");
        let (out, changes) = apply(
            &d,
            &[
                TextOp::ReplaceLines {
                    from: 2,
                    to: 2,
                    text: "TWO\nTWO-B".into(),
                },
                TextOp::InsertLines {
                    after: 0,
                    text: "zero".into(),
                },
                TextOp::DeleteLines { from: 5, to: 5 },
                TextOp::Append { text: "end".into() },
            ],
            false,
        )
        .expect("apply");
        assert_eq!(out.text(), "zero\none\nTWO\nTWO-B\nend\n");
        assert_eq!(changes[0].lines, "2-3");
        assert_eq!(changes[0].before, "two");
        let err = apply(&d, &[TextOp::DeleteLines { from: 3, to: 9 }], false).expect_err("range");
        assert!(err.contains("1-3"), "{err}");
        assert!(
            apply(
                &d,
                &[TextOp::InsertLines {
                    after: 4,
                    text: "x".into()
                }],
                false
            )
            .is_err()
        );
    }

    #[test]
    fn find_replace_picks_one_or_all() {
        let d = doc("cat dog\nCat\n");
        let fr = |occurrence, all, mc| TextOp::FindReplace {
            find: "cat".into(),
            replace: "fox".into(),
            occurrence,
            all,
            match_case: mc,
        };
        assert_eq!(
            apply(&d, &[fr(None, false, None)], false)
                .expect("first")
                .0
                .text(),
            "fox dog\nCat\n"
        );
        assert_eq!(
            apply(&d, &[fr(None, true, Some(false))], false)
                .expect("all")
                .0
                .text(),
            "fox dog\nfox\n"
        );
        assert!(
            apply(&d, &[fr(Some(2), false, None)], false).is_err(),
            "only one case-sensitive match"
        );
        let zh = doc("第一章 开始\n第一章 结束\n");
        let op = TextOp::FindReplace {
            find: "第一章".into(),
            replace: "第1章".into(),
            occurrence: Some(2),
            all: false,
            match_case: None,
        };
        assert_eq!(
            apply(&zh, &[op], false).expect("zh").0.text(),
            "第一章 开始\n第1章 结束\n"
        );
    }

    #[test]
    fn markdown_sections_are_found_outside_code_and_replaced() {
        let md = doc("# Title\n\nintro\n\n## A\n\na1\n\n```\n# not a heading\n```\n\n## B\n\nb1\n");
        let o = outline(&md.lines);
        let titles: Vec<&str> = o.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(titles, ["Title", "A", "B"]);
        assert_eq!((o[1].line, o[1].end), (5, 12));
        assert_eq!(o[0].end, md.lines.len(), "the top heading holds everything");
        let (out, _) = apply(
            &md,
            &[
                TextOp::ReplaceSection {
                    heading: "## a".into(),
                    text: "\nnew a\n".into(),
                    with_heading: false,
                },
                TextOp::AppendToSection {
                    heading: "B".into(),
                    text: "b2".into(),
                },
            ],
            true,
        )
        .expect("sections");
        assert_eq!(
            out.text(),
            "# Title\n\nintro\n\n## A\n\nnew a\n\n## B\n\nb1\nb2\n"
        );
        assert!(find_section(&o, "C").expect_err("missing").contains("\"A\""));
        let plain = TextOp::ReplaceSection {
            heading: "A".into(),
            text: String::new(),
            with_heading: false,
        };
        assert!(apply(&md, &[plain], false).is_err(), "no sections in .txt");
    }
}
