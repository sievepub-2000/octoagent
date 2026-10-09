//! The Markdown `write_text` reads in Word (S1): headings `#` … `######`, bulleted (`- `, `* `,
//! `+ `) and numbered (`1. `, `1) `) lists with two spaces of indent per level, quotes (`> `) and
//! pipe tables (a `| a | b |` line followed by a `|---|---|` line, then rows).
//!
//! Pure text work: the paragraphs to write (markers removed, a table row as its cells separated by
//! tabs, ready for `Range.ConvertToTable`), what each paragraph is, and where the tables are. The
//! Word side (styles, lists, tables) is in `word_edit::write_text`. Inline `**bold**` is handled
//! there on the joined text, after this.

/// What one written paragraph is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineKind {
    /// Ordinary text.
    Body,
    /// Heading 1-6.
    Heading(u8),
    /// A bulleted list item at level 1-9.
    Bullet(u8),
    /// A numbered list item at level 1-9.
    Numbered(u8),
    /// A quotation.
    Quote,
    /// A row of a table (its cells separated by tabs).
    TableRow,
}

/// A table among the written paragraphs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TableSpan {
    /// Index of its first row among the paragraphs.
    pub(crate) first: usize,
    /// Rows (paragraphs).
    pub(crate) rows: usize,
    /// Columns (the widest row).
    pub(crate) columns: usize,
}

/// `text` read as Markdown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Parsed {
    /// The paragraphs to write, markers removed.
    pub(crate) lines: Vec<String>,
    /// What each paragraph is (same length as `lines`).
    pub(crate) kinds: Vec<LineKind>,
    /// The tables, in order.
    pub(crate) tables: Vec<TableSpan>,
}

impl Parsed {
    /// The text to write: the paragraphs joined by Word's paragraph mark.
    pub(crate) fn text(&self) -> String {
        self.lines.join("\r")
    }

    /// Whether anything but body text was found.
    pub(crate) fn has_structure(&self) -> bool {
        self.kinds.iter().any(|k| *k != LineKind::Body)
    }
}

/// Deepest list level Word has.
const MAX_LEVEL: usize = 9;

/// Read `text` (paragraphs separated by `\r`) as Markdown.
pub(crate) fn parse(text: &str) -> Parsed {
    let raw: Vec<&str> = text.split('\r').collect();
    let mut out = Parsed::default();
    let mut i = 0;
    while i < raw.len() {
        if let Some(header) = table_row(raw[i])
            && raw.get(i + 1).is_some_and(|l| is_separator(l))
        {
            let mut rows = vec![header];
            let mut j = i + 2;
            while let Some(row) = raw.get(j).and_then(|l| table_row(l)) {
                rows.push(row);
                j += 1;
            }
            let columns = rows.iter().map(Vec::len).max().unwrap_or(1);
            out.tables.push(TableSpan {
                first: out.lines.len(),
                rows: rows.len(),
                columns,
            });
            for mut row in rows {
                row.resize(columns, String::new());
                out.lines.push(row.join("\t"));
                out.kinds.push(LineKind::TableRow);
            }
            i = j;
            continue;
        }
        let (kind, line) = classify(raw[i]);
        out.lines.push(line);
        out.kinds.push(kind);
        i += 1;
    }
    out
}

/// One line that is not part of a table.
fn classify(line: &str) -> (LineKind, String) {
    let trimmed = line.trim_start();
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    let rest = &trimmed[hashes.min(trimmed.len())..];
    if (1..=6).contains(&hashes) && rest.starts_with(' ') && !rest.trim().is_empty() {
        let text = rest.trim().trim_end_matches('#').trim_end().to_owned();
        return (LineKind::Heading(u8::try_from(hashes).unwrap_or(1)), text);
    }
    let indent: usize = line
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 2 } else { 1 })
        .sum();
    let level = u8::try_from((indent / 2 + 1).min(MAX_LEVEL)).unwrap_or(1);
    for marker in ["- ", "* ", "+ "] {
        if let Some(item) = trimmed.strip_prefix(marker)
            && !item.trim().is_empty()
        {
            return (LineKind::Bullet(level), item.trim().to_owned());
        }
    }
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits) {
        let after = &trimmed[digits..];
        for marker in [". ", ") "] {
            if let Some(item) = after.strip_prefix(marker)
                && !item.trim().is_empty()
            {
                return (LineKind::Numbered(level), item.trim().to_owned());
            }
        }
    }
    if let Some(quote) = trimmed.strip_prefix('>') {
        let quote = quote.strip_prefix(' ').unwrap_or(quote);
        if !quote.trim().is_empty() {
            return (LineKind::Quote, quote.trim_end().to_owned());
        }
    }
    (LineKind::Body, line.to_owned())
}

/// The cells of a `| a | b |` line, or `None` when the line is not one.
fn table_row(line: &str) -> Option<Vec<String>> {
    let t = line.trim();
    if t.len() < 2 || !t.starts_with('|') || !t.ends_with('|') {
        return None;
    }
    let inner = &t[1..t.len() - 1];
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cell.push('|');
                chars.next();
            }
            '|' => cells.push(std::mem::take(&mut cell)),
            '\t' => cell.push(' '),
            other => cell.push(other),
        }
    }
    cells.push(cell);
    Some(cells.into_iter().map(|c| c.trim().to_owned()).collect())
}

/// A `|---|:---:|` line under a table's header row.
fn is_separator(line: &str) -> bool {
    let Some(cells) = table_row(line) else {
        return false;
    };
    !cells.is_empty()
        && cells.iter().all(|c| {
            let c = c.trim();
            let c = c.strip_prefix(':').unwrap_or(c);
            let c = c.strip_suffix(':').unwrap_or(c);
            !c.is_empty() && c.chars().all(|ch| ch == '-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_one_to_six_lose_their_markers() {
        let p =
            parse("# 年度总结\r正文一段\r## 工作回顾\r### 细节 ###\r#不是标题\r#### 第四级\r####### 太深");
        assert_eq!(
            p.lines,
            vec![
                "年度总结",
                "正文一段",
                "工作回顾",
                "细节",
                "#不是标题",
                "第四级",
                "####### 太深"
            ]
        );
        assert_eq!(
            p.kinds,
            vec![
                LineKind::Heading(1),
                LineKind::Body,
                LineKind::Heading(2),
                LineKind::Heading(3),
                LineKind::Body,
                LineKind::Heading(4),
                LineKind::Body
            ]
        );
        assert!(p.tables.is_empty());
    }

    #[test]
    fn lists_and_quotes_keep_their_levels() {
        let p = parse(
            "- 甲\r  - 甲一\r* 乙\r1. 第一\r2) 第二\r    3. 深\r> 引文\r**粗体** 开头\r-1 不是列表\r2024年计划",
        );
        assert_eq!(
            p.kinds,
            vec![
                LineKind::Bullet(1),
                LineKind::Bullet(2),
                LineKind::Bullet(1),
                LineKind::Numbered(1),
                LineKind::Numbered(1),
                LineKind::Numbered(3),
                LineKind::Quote,
                LineKind::Body,
                LineKind::Body,
                LineKind::Body
            ]
        );
        assert_eq!(p.lines[1], "甲一");
        assert_eq!(p.lines[5], "深");
        assert_eq!(p.lines[6], "引文");
        assert_eq!(p.lines[7], "**粗体** 开头", "bold markers are not a bullet");
        assert!(p.has_structure());
        assert!(!parse("只是正文\r第二段").has_structure());
    }

    #[test]
    fn a_pipe_table_needs_its_separator_line() {
        let p = parse("## 方法\r| 季度 | 完成率 |\r|---|:---:|\r| Q1 | 90% |\r| Q2 | 95% \\| 98% |\r正文");
        assert_eq!(
            p.tables,
            vec![TableSpan {
                first: 1,
                rows: 3,
                columns: 2
            }]
        );
        assert_eq!(p.lines[1], "季度\t完成率");
        assert_eq!(p.lines[3], "Q2\t95% | 98%");
        assert_eq!(p.lines[4], "正文");
        assert_eq!(p.kinds[1], LineKind::TableRow);
        assert_eq!(p.text().matches('\r').count(), 4);
        // A lone pipe line, or pipes without the separator, stay text.
        let q = parse("| 不是表 |\r正文 | 也不是");
        assert!(q.tables.is_empty());
        assert_eq!(q.kinds, vec![LineKind::Body, LineKind::Body]);
    }

    #[test]
    fn short_rows_are_padded_to_the_widest() {
        let p = parse("| a | b | c |\r|---|---|---|\r| 1 |");
        assert_eq!(p.tables[0].columns, 3);
        assert_eq!(p.lines[1], "1\t\t");
    }
}
