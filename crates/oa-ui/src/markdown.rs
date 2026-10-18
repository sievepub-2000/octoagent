//! Markdown → [`MdBlock`] list (ADR-0002 §4).
//!
//! `StyledText` renders a CommonMark subset (emphasis, links, inline code, lists) but not
//! headings, code blocks or tables, so the source is split into top-level blocks here and the
//! unsupported kinds are drawn by `MdView` itself.

use std::rc::Rc;

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use slint::{ModelRc, SharedString, StyledText, VecModel};

use crate::MdBlock;

fn empty() -> MdBlock {
    MdBlock {
        kind: SharedString::new(),
        styled: StyledText::default(),
        text: SharedString::new(),
        lang: SharedString::new(),
        cells: ModelRc::from(Rc::new(VecModel::<SharedString>::default())),
        cols: 0,
    }
}

fn strings(v: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::from(Rc::new(VecModel::from(
        v.into_iter().map(SharedString::from).collect::<Vec<_>>(),
    )))
}

/// Markdown source of a paragraph / list / quote → styled text (plain text if it does not parse).
fn styled(source: &str) -> StyledText {
    let linked = link_wiki_pages(source);
    StyledText::from_markdown(&linked).unwrap_or_else(|_| StyledText::from_plain_text(&linked))
}

/// `[[page]]` → `[page](kb:page)` so knowledge-base references become clickable links.
fn link_wiki_pages(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(start) = rest.find("[[") {
        let Some(end) = rest[start + 2..].find("]]") else {
            break;
        };
        let name = &rest[start + 2..start + 2 + end];
        out.push_str(&rest[..start]);
        // `[[page|alias]]` and `[[page#section]]` keep their display text.
        let label = name.split('|').next_back().unwrap_or(name);
        let target = name.split(['|', '#']).next().unwrap_or(name);
        out.push_str(&format!("[{label}](kb:{target})"));
        rest = &rest[start + 2 + end + 2..];
    }
    out.push_str(rest);
    out
}

/// Plain text of a block (headings, code, table cells).
fn plain(md: &str) -> String {
    let mut out = String::new();
    for e in Parser::new_ext(md, options()) {
        match e {
            Event::Text(t) | Event::Code(t) | Event::Html(t) | Event::InlineHtml(t) => out.push_str(&t),
            Event::SoftBreak | Event::HardBreak => out.push(' '),
            _ => {}
        }
    }
    out.trim().to_owned()
}

fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH
}

/// Split Markdown into the blocks the UI draws.
pub fn to_blocks(md: &str) -> Vec<MdBlock> {
    let mut blocks = Vec::new();
    let mut depth = 0usize; // nesting depth: only top-level blocks are emitted
    let mut start = 0usize;
    let mut kind: Option<&'static str> = None;
    let mut lang = String::new();
    let mut cells: Vec<String> = Vec::new();
    let mut cols = 0usize;
    let mut in_head = false;

    for (event, range) in Parser::new_ext(md, options()).into_offset_iter() {
        match &event {
            Event::Start(tag) => {
                if depth == 0 {
                    match tag {
                        Tag::Paragraph => {
                            kind = Some("para");
                            start = range.start;
                        }
                        Tag::List(_) => {
                            kind = Some("list");
                            start = range.start;
                        }
                        Tag::BlockQuote(_) => {
                            kind = Some("quote");
                            start = range.start;
                        }
                        Tag::Heading { level, .. } => {
                            kind = Some(match level {
                                HeadingLevel::H1 => "h1",
                                HeadingLevel::H2 => "h2",
                                _ => "h3",
                            });
                            start = range.start;
                        }
                        Tag::CodeBlock(info) => {
                            kind = Some("code");
                            start = range.start;
                            lang = match info {
                                pulldown_cmark::CodeBlockKind::Fenced(l) => {
                                    l.split_whitespace().next().unwrap_or("").to_owned()
                                }
                                pulldown_cmark::CodeBlockKind::Indented => String::new(),
                            };
                        }
                        Tag::Table(aligns) => {
                            kind = Some("table");
                            start = range.start;
                            cols = aligns.len();
                            cells.clear();
                        }
                        _ => {}
                    }
                }
                if matches!(tag, Tag::TableHead) {
                    in_head = true;
                }
                depth += 1;
            }
            Event::End(tag_end) => {
                depth = depth.saturating_sub(1);
                if matches!(tag_end, TagEnd::TableHead) {
                    in_head = false;
                }
                if depth == 0 {
                    if let Some(k) = kind.take() {
                        let source = md.get(start..range.end).unwrap_or_default();
                        blocks.push(build(k, source, &lang, &cells, cols));
                        lang.clear();
                        cells.clear();
                        cols = 0;
                    }
                }
            }
            Event::Rule if depth == 0 => blocks.push(MdBlock {
                kind: "hr".into(),
                ..empty()
            }),
            Event::Html(html) if depth == 0 => {
                blocks.push(MdBlock {
                    kind: "para".into(),
                    styled: StyledText::from_plain_text(html.trim()),
                    text: html.trim().into(),
                    ..empty()
                });
            }
            _ => {}
        }
        // Table cells are collected while inside the table (depth > 0).
        if kind == Some("table") {
            if let Event::End(TagEnd::TableCell) = &event {
                let text = plain(md.get(range.clone()).unwrap_or_default());
                cells.push(text);
                let _ = in_head;
            }
        }
    }
    // An unterminated block at the end of a stream (open code fence, half-typed paragraph).
    if let Some(k) = kind {
        let source = md.get(start..).unwrap_or_default();
        blocks.push(build(k, source, &lang, &cells, cols));
    }
    blocks
}

fn build(kind: &str, source: &str, lang: &str, cells: &[String], cols: usize) -> MdBlock {
    match kind {
        "para" | "quote" | "list" => {
            let body = match kind {
                "quote" => strip_quote_markers(source),
                "list" => tighten_list(source),
                _ => source.to_owned(),
            };
            MdBlock {
                // Lists are drawn as paragraphs.
                kind: if kind == "quote" { "quote" } else { "para" }.into(),
                styled: styled(&body),
                text: body.as_str().into(),
                ..empty()
            }
        }
        "code" => {
            let body = strip_fence(source);
            MdBlock {
                kind: "code".into(),
                text: body.as_str().into(),
                lang: lang.into(),
                ..empty()
            }
        }
        "table" => MdBlock {
            kind: "table".into(),
            cells: strings(cells.to_vec()),
            cols: i32::try_from(cols).unwrap_or(0),
            ..empty()
        },
        heading => MdBlock {
            kind: heading.into(),
            text: plain(source).as_str().into(),
            ..empty()
        },
    }
}

/// A list without the blank lines between its items. In a "loose" list (items separated by
/// blank lines, as models often write long numbered answers) every item holds a paragraph, and
/// `StyledText` starts a new line for it after the item's number: "18." stood alone above
/// "**南京**…" (2026-10-18). Blank lines inside fenced code are kept.
fn tighten_list(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut fence: Option<&str> = None;
    for line in source.split_inclusive('\n') {
        let t = line.trim_start();
        let marker = if t.starts_with("```") {
            Some("```")
        } else if t.starts_with("~~~") {
            Some("~~~")
        } else {
            None
        };
        match (fence, marker) {
            (None, Some(m)) => fence = Some(m),
            (Some(open), Some(m)) if open == m => fence = None,
            _ => {}
        }
        if fence.is_none() && marker.is_none() && line.trim().is_empty() {
            continue;
        }
        out.push_str(line);
    }
    out
}

/// Remove the leading `>` of every quoted line.
fn strip_quote_markers(source: &str) -> String {
    source
        .lines()
        .map(|l| {
            l.trim_start()
                .strip_prefix('>')
                .map_or(l, |r| r.strip_prefix(' ').unwrap_or(r))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Contents of a fenced or indented code block.
fn strip_fence(source: &str) -> String {
    let trimmed = source.trim_end();
    let mut lines: Vec<&str> = trimmed.lines().collect();
    let fenced = lines.first().is_some_and(|l| {
        let t = l.trim_start();
        t.starts_with("```") || t.starts_with("~~~")
    });
    if fenced {
        lines.remove(0);
        if lines.last().is_some_and(|l| {
            let t = l.trim();
            t.starts_with("```") || t.starts_with("~~~")
        }) {
            lines.pop();
        }
        return lines.join("\n");
    }
    // Indented block: drop the four-space indent.
    lines
        .iter()
        .map(|l| l.strip_prefix("    ").unwrap_or(l))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    fn kinds(md: &str) -> Vec<String> {
        to_blocks(md).into_iter().map(|b| b.kind.to_string()).collect()
    }

    #[test]
    fn splits_a_mixed_document() {
        let md = "# Title\n\nA paragraph with *emphasis*.\n\n```rust\nfn main() {}\n```\n\n> quoted\n\n---\n\n| a | b |\n|---|---|\n| 1 | 2 |\n";
        assert_eq!(kinds(md), ["h1", "para", "code", "quote", "hr", "table"]);
        let blocks = to_blocks(md);
        assert_eq!(blocks[0].text, "Title");
        assert_eq!(blocks[2].text, "fn main() {}");
        assert_eq!(blocks[2].lang, "rust");
        assert_eq!(blocks[5].cols, 2);
        assert_eq!(blocks[5].cells.row_count(), 4);
        assert_eq!(blocks[5].cells.row_data(0).unwrap(), "a");
        assert_eq!(blocks[5].cells.row_data(3).unwrap(), "2");
    }

    #[test]
    fn nested_lists_stay_one_block() {
        assert_eq!(kinds("- one\n  - nested\n- two\n"), ["para"]);
    }

    #[test]
    fn wiki_links_become_kb_links_but_not_inside_code() {
        assert_eq!(
            link_wiki_pages("see [[Gong Wen]] now"),
            "see [Gong Wen](kb:Gong Wen) now"
        );
        assert_eq!(
            link_wiki_pages("[[a|b]] and [[c#d]]"),
            "[b](kb:a) and [c#d](kb:c)"
        );
        let blocks = to_blocks("```\n[[not a link]]\n```\n");
        assert_eq!(
            blocks[0].text, "[[not a link]]",
            "code blocks keep their text verbatim"
        );
    }

    #[test]
    fn unterminated_fence_while_streaming() {
        let blocks = to_blocks("text\n\n```py\nprint(1)");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1].kind, "code");
        assert_eq!(blocks[1].text, "print(1)");
    }

    #[test]
    fn empty_input_has_no_blocks() {
        assert!(to_blocks("").is_empty());
    }

    /// The text `StyledText` lays out, one line per paragraph (from its debug form).
    fn lines(block: &MdBlock) -> Vec<String> {
        let debug = format!("{:?}", block.styled);
        debug
            .split("text: \"")
            .skip(1)
            .map(|rest| rest.split("\", formatting").next().unwrap_or_default().to_owned())
            .collect()
    }

    #[test]
    fn a_list_item_starts_on_the_line_of_its_number() {
        // Loose (blank lines between items), bold-leading, two-digit numbers.
        let md =
            "17. **杭州**（约1252万）：数字经济\n\n18. **南京**（约954万）：六朝古都\n\n19. 武汉：九省通衢\n";
        let blocks = to_blocks(md);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].kind.as_str(), "para");
        let numbered = lines(&blocks[0]);
        assert_eq!(numbered.len(), 3, "{numbered:?}");
        assert!(numbered[0].starts_with("17. 杭州"), "{numbered:?}");
        assert!(numbered[1].starts_with("18. 南京（约954万）"), "{numbered:?}");
        assert!(numbered[2].starts_with("19. 武汉"), "{numbered:?}");

        // Bullets, loose, bold-leading.
        let bullets = to_blocks("- **甲**：一\n\n- **乙**：二\n");
        let bulleted = lines(&bullets[0]);
        assert_eq!(bulleted.len(), 2, "{bulleted:?}");
        assert!(
            bulleted.iter().all(|l| l.contains('甲') || l.contains('乙')),
            "no line holds only a bullet: {bulleted:?}"
        );

        // A tight list stays as it was.
        let tight = to_blocks("1. **a**\n2. b\n");
        assert_eq!(lines(&tight[0]).len(), 2);
    }

    #[test]
    fn tightening_keeps_blank_lines_inside_code() {
        let src = "1. a\n\n   ```\n   x\n\n   y\n   ```\n\n2. b\n";
        assert_eq!(tighten_list(src), "1. a\n   ```\n   x\n\n   y\n   ```\n2. b\n");
    }
}
