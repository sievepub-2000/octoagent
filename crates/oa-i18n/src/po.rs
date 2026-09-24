//! Minimal GNU gettext PO parser (no third-party PO crate).
//!
//! Supported: `#` comments and `#,` flags (only `fuzzy` is honoured),
//! `msgctxt`, `msgid`, `msgid_plural`, `msgstr` / `msgstr[N]`, multi-line
//! string continuations, standard C escapes (`\n \t \r \" \\ \a \b \f \v \0`
//! and octal `\NNN`), and the header entry (`msgid ""`).

use std::collections::BTreeMap;

use crate::error::I18nError;

/// One translation unit of a PO file.
#[derive(Clone, Debug, PartialEq)]
pub struct PoEntry {
    /// Optional message context.
    pub msgctxt: Option<String>,
    /// Source string (the msgid used by the UI).
    pub msgid: String,
    /// Plural source string, when the entry is plural.
    pub msgid_plural: Option<String>,
    /// Translations; index `N` of `msgstr[N]`, single `msgstr` becomes index 0.
    pub msgstr: Vec<String>,
    /// `#, fuzzy` flag: fuzzy entries never participate in translation.
    pub fuzzy: bool,
}

/// A parsed PO file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PoFile {
    /// Header key/value pairs (from the entry whose msgid is empty).
    pub header: BTreeMap<String, String>,
    /// All entries, including the header entry.
    pub entries: Vec<PoEntry>,
}

/// Parse a PO document. Errors carry the 1-based line number.
pub fn parse_po(text: &str) -> Result<PoFile, I18nError> {
    Parser::new(text).run()
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Msgctxt,
    Msgid,
    MsgidPlural,
    Msgstr(Option<usize>),
}

struct Parser<'a> {
    lines: Vec<&'a str>,
    idx: usize,
    file: PoFile,
    // Current entry under construction.
    ctxt: Option<String>,
    id: Option<String>,
    plural: Option<String>,
    trans: Vec<(Option<usize>, String)>,
    fuzzy: bool,
    entry_line: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            lines: text.lines().collect(),
            idx: 0,
            file: PoFile::default(),
            ctxt: None,
            id: None,
            plural: None,
            trans: Vec::new(),
            fuzzy: false,
            entry_line: 0,
        }
    }

    fn run(mut self) -> Result<PoFile, I18nError> {
        while self.idx < self.lines.len() {
            let raw = self.lines[self.idx].trim_end_matches('\r');
            let line_no = self.idx + 1;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                self.finish_entry()?;
                self.idx += 1;
                continue;
            }
            if trimmed.starts_with('#') {
                self.finish_entry()?;
                self.collect_flags(trimmed);
                self.idx += 1;
                continue;
            }
            match Self::field_of(trimmed) {
                Some(field) => {
                    // Split off the keyword token itself (`msgstr[0]` is longer than `msgstr`).
                    let kw_len = trimmed.split_whitespace().next().map_or(0, str::len);
                    let rest = &trimmed[kw_len..];
                    let value = self.parse_string(rest, line_no)?;
                    self.assign(field, value, line_no)?;
                    self.idx += 1;
                }
                None => {
                    return Err(I18nError::Parse {
                        line: line_no,
                        msg: format!("unexpected syntax: {}", Self::preview(trimmed)),
                    });
                }
            }
        }
        self.finish_entry()?;
        Ok(self.file)
    }

    fn preview(s: &str) -> String {
        let mut out: String = s.chars().take(40).collect();
        if out.chars().count() < s.chars().count() {
            out.push_str("...");
        }
        out
    }

    fn field_of(s: &str) -> Option<Field> {
        let head = s.split_whitespace().next()?;
        match head {
            "msgctxt" => Some(Field::Msgctxt),
            "msgid" => Some(Field::Msgid),
            // `msgid_plural` must be matched before the `msgid` prefix.
            "msgid_plural" => Some(Field::MsgidPlural),
            "msgstr" => Some(Field::Msgstr(None)),
            _ => head
                .strip_prefix("msgstr[")?
                .strip_suffix(']')
                .and_then(|n| n.parse::<usize>().ok())
                .map(|n| Field::Msgstr(Some(n))),
        }
    }

    fn collect_flags(&mut self, comment: &str) {
        if let Some(flags) = comment.strip_prefix("#,") {
            for flag in flags.split(',') {
                if flag.trim() == "fuzzy" {
                    self.fuzzy = true;
                }
            }
        }
    }

    /// Consume a (possibly multi-line) string starting at the current line.
    /// `rest` is the text after the keyword on the first line.
    fn parse_string(&mut self, rest: &str, line_no: usize) -> Result<String, I18nError> {
        let mut out = String::new();
        self.parse_into(&mut out, rest, line_no)?;
        // Continuation lines: consecutive quoted strings.
        while self.idx + 1 < self.lines.len() {
            let next = self.lines[self.idx + 1].trim_end_matches('\r');
            let trimmed = next.trim_start();
            if trimmed.starts_with('"') {
                self.idx += 1;
                self.parse_into(&mut out, trimmed, self.idx + 1)?;
            } else {
                break;
            }
        }
        Ok(out)
    }

    fn parse_into(&self, out: &mut String, rest: &str, line_no: usize) -> Result<(), I18nError> {
        let rest = rest.trim_start();
        let Some(body) = rest.strip_prefix('"') else {
            return Err(I18nError::Parse {
                line: line_no,
                msg: format!("expected a quoted string, found {}", Self::preview(rest)),
            });
        };
        let mut chars = body.chars();
        loop {
            match chars.next() {
                None => {
                    return Err(I18nError::Parse {
                        line: line_no,
                        msg: "unterminated string".to_string(),
                    });
                }
                Some('"') => {
                    let tail = chars.as_str().trim_end();
                    if !tail.is_empty() {
                        return Err(I18nError::Parse {
                            line: line_no,
                            msg: format!("trailing data after string: {}", Self::preview(tail)),
                        });
                    }
                    return Ok(());
                }
                Some('\\') => self.push_escape(out, &mut chars, line_no)?,
                Some(c) => out.push(c),
            }
        }
    }

    fn push_escape(
        &self,
        out: &mut String,
        chars: &mut std::str::Chars<'_>,
        line_no: usize,
    ) -> Result<(), I18nError> {
        let c = chars.next().ok_or_else(|| I18nError::Parse {
            line: line_no,
            msg: "input ends inside an escape sequence".to_string(),
        })?;
        match c {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            'a' => out.push('\u{07}'),
            'b' => out.push('\u{08}'),
            'f' => out.push('\u{0C}'),
            'v' => out.push('\u{0B}'),
            '0'..='7' => {
                let mut val: u32 = c as u32 - '0' as u32;
                for _ in 0..2 {
                    match chars.clone().next() {
                        Some(d) if ('0'..='7').contains(&d) => {
                            chars.next();
                            val = val * 8 + (d as u32 - '0' as u32);
                        }
                        _ => break,
                    }
                }
                let ch = char::from_u32(val).ok_or_else(|| I18nError::Parse {
                    line: line_no,
                    msg: format!("invalid octal escape \\{c}..."),
                })?;
                out.push(ch);
            }
            other => {
                return Err(I18nError::Parse {
                    line: line_no,
                    msg: format!("unsupported escape \\{other}"),
                });
            }
        }
        Ok(())
    }

    fn assign(&mut self, field: Field, value: String, line_no: usize) -> Result<(), I18nError> {
        match field {
            Field::Msgctxt => {
                if self.id.is_some() || self.trans.iter().any(|(i, _)| *i == Some(0)) {
                    return Err(I18nError::Parse {
                        line: line_no,
                        msg: "msgctxt must come before msgid".to_string(),
                    });
                }
                if self.ctxt.is_some() {
                    return Err(I18nError::Parse {
                        line: line_no,
                        msg: "duplicate msgctxt".to_string(),
                    });
                }
                self.ctxt = Some(value);
            }
            Field::Msgid => {
                if self.id.is_some() {
                    self.finish_entry()?;
                }
                self.entry_line = line_no;
                self.id = Some(value);
            }
            Field::MsgidPlural => {
                if self.id.is_none() {
                    return Err(I18nError::Parse {
                        line: line_no,
                        msg: "msgid_plural without msgid".to_string(),
                    });
                }
                if self.plural.is_some() {
                    return Err(I18nError::Parse {
                        line: line_no,
                        msg: "duplicate msgid_plural".to_string(),
                    });
                }
                self.plural = Some(value);
            }
            Field::Msgstr(idx) => {
                if self.id.is_none() {
                    return Err(I18nError::Parse {
                        line: line_no,
                        msg: "msgstr without msgid".to_string(),
                    });
                }
                if let Some(i) = idx {
                    if i == 0 && self.trans.iter().any(|(k, _)| *k == Some(0)) {
                        return Err(I18nError::Parse {
                            line: line_no,
                            msg: "duplicate msgstr[0]".to_string(),
                        });
                    }
                } else if self.trans.iter().any(|(k, _)| *k == Some(0)) {
                    return Err(I18nError::Parse {
                        line: line_no,
                        msg: "duplicate msgstr".to_string(),
                    });
                }
                self.trans.push((idx, value));
            }
        }
        Ok(())
    }

    fn finish_entry(&mut self) -> Result<(), I18nError> {
        let Some(id) = self.id.take() else {
            // Nothing pending: drop stray flags/comments.
            self.ctxt = None;
            self.plural = None;
            self.trans.clear();
            self.fuzzy = false;
            return Ok(());
        };
        let plural = self.plural.take();
        let mut trans = std::mem::take(&mut self.trans);
        let fuzzy = std::mem::take(&mut self.fuzzy);
        let ctxt = self.ctxt.take();
        // Normalise: plain `msgstr` is index 0.
        for (key, _) in &mut trans {
            if key.is_none() {
                *key = Some(0);
            }
        }
        trans.sort_by_key(|(i, _)| i.unwrap_or(usize::MAX));
        let mut msgstr: Vec<String> = trans.into_iter().map(|(_, v)| v).collect();
        if msgstr.is_empty() {
            msgstr.push(String::new());
        }
        // Entries are stored as-is; the header entry (empty msgid) additionally
        // fills `PoFile::header`.
        if id.is_empty() {
            // Header entry: parse "Key: value\n" lines.
            let mut header = BTreeMap::new();
            for raw in msgstr.first().map(String::as_str).unwrap_or("").lines() {
                if let Some((k, v)) = raw.split_once(':') {
                    let k = k.trim();
                    if !k.is_empty() {
                        header.insert(k.to_string(), v.trim().to_string());
                    }
                }
            }
            self.file.header = header;
        }
        self.file.entries.push(PoEntry {
            msgctxt: ctxt,
            msgid: id,
            msgid_plural: plural,
            msgstr,
            fuzzy,
        });
        Ok(())
    }
}

impl PoFile {
    /// Number of non-header entries.
    pub fn entry_count(&self) -> usize {
        self.entries.iter().filter(|e| !e.msgid.is_empty()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_entry() {
        let po = parse_po("msgid \"Send\"\nmsgstr \"发送\"\n").expect("parses");
        assert_eq!(po.entries.len(), 1);
        assert_eq!(po.entries[0].msgid, "Send");
        assert_eq!(po.entries[0].msgstr, vec!["发送"]);
        assert!(!po.entries[0].fuzzy);
    }

    #[test]
    fn parses_header_and_entries() {
        let src = "msgid \"\"\nmsgstr \"\"\n\"Language: zh-CN\\n\"\n\nmsgid \"Send\"\nmsgstr \"发送\"\n";
        let po = parse_po(src).expect("parses");
        assert_eq!(po.header.get("Language").map(String::as_str), Some("zh-CN"));
        assert_eq!(po.entries.len(), 2);
        assert_eq!(po.entries[1].msgid, "Send");
        assert_eq!(po.entry_count(), 1);
    }

    #[test]
    fn builtin_po_parses_completely() {
        let po = parse_po(crate::BUILTIN_ZH_PO).expect("builtin po parses");
        assert!(!po.header.is_empty(), "header missing: {:?}", po.entries.len());
        let cat = crate::Catalog::from_po(&po);
        assert_eq!(cat.len(), po.entry_count(), "catalog dropped entries");
        assert_eq!(cat.get(None, "Send"), Some("发送"));
    }

    #[test]
    fn syntax_error_has_line() {
        let err = parse_po("msgid \"a\"\nbogus\n").expect_err("must fail");
        match err {
            I18nError::Parse { line, .. } => assert_eq!(line, 2),
            other => panic!("unexpected {other:?}"),
        }
    }
}
