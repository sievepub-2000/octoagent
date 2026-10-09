//! Pure rules of Word's long-document vocabulary (S1): the field tokens of header and footer text,
//! heading-numbering schemes, the names Word accepts for bookmarks and caption labels, and the
//! link addresses a hyperlink may point to.
//!
//! Everything here is checked before a batch touches the document ([`crate::EditOp::validate`]),
//! so a mistake is refused with the rule that was broken instead of failing half way through.

use crate::vocab::{NumberingPreset, Numerals};

/// A field a header or footer token stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldToken {
    /// `{page}`: the page number (`PAGE`).
    Page,
    /// `{pages}`: the number of pages of the document (`NUMPAGES`).
    Pages,
    /// `{section}`: the section number (`SECTION`).
    Section,
    /// `{section_pages}`: the number of pages of the section (`SECTIONPAGES`).
    SectionPages,
    /// `{chapter}`: the text of the current Heading 1 (`STYLEREF`), for running heads.
    Chapter,
}

/// Tokens a header or footer text may contain, with what they stand for.
pub const TOKENS: &[(&str, FieldToken)] = &[
    ("page", FieldToken::Page),
    ("pages", FieldToken::Pages),
    ("section", FieldToken::Section),
    ("section_pages", FieldToken::SectionPages),
    ("chapter", FieldToken::Chapter),
];

impl FieldToken {
    /// The field code, for the tokens whose code does not depend on the document (`{chapter}`
    /// names the localized Heading 1 style, which only Word knows).
    pub fn code(self) -> Option<&'static str> {
        match self {
            FieldToken::Page => Some("PAGE"),
            FieldToken::Pages => Some("NUMPAGES"),
            FieldToken::Section => Some("SECTION"),
            FieldToken::SectionPages => Some("SECTIONPAGES"),
            FieldToken::Chapter => None,
        }
    }
}

/// One piece of a header or footer text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    /// Literal text.
    Text(String),
    /// A field.
    Field(FieldToken),
}

/// Split a header or footer text into literal text and fields: `"第 {page} 页 共 {pages} 页"`
/// → text, PAGE, text, NUMPAGES, text. `{{` and `}}` are literal braces; a brace that does not
/// open a `{name}` is literal too. An unknown `{name}` is refused, listing the tokens.
pub fn parse_tokens(text: &str) -> Result<Vec<Piece>, String> {
    let (pieces, unknown) = parse_lenient(text);
    match unknown.first() {
        Some(name) => Err(unknown_token(name)),
        None => Ok(pieces),
    }
}

/// The refusal for an unknown `{name}`: it lists the tokens.
pub fn unknown_token(name: &str) -> String {
    format!(
        "“{{{name}}}” is not a header/footer token; use {} (write {{{{ for a literal brace)",
        TOKENS
            .iter()
            .map(|(n, _)| format!("{{{n}}}"))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// Like [`parse_tokens`], but an unknown `{name}` stays literal text (as every header and footer
/// call written before the tokens existed has it) and is reported in the second part.
pub fn parse_lenient(text: &str) -> (Vec<Piece>, Vec<String>) {
    let mut out = Vec::new();
    let mut unknown = Vec::new();
    let mut literal = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if rest.starts_with("{{") {
            literal.push('{');
            rest = &rest[2..];
            continue;
        }
        if rest.starts_with("}}") {
            literal.push('}');
            rest = &rest[2..];
            continue;
        }
        if c == '{'
            && let Some(close) = rest.find('}')
        {
            let name = &rest[1..close];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphabetic() || c == '_') {
                let key = name.to_ascii_lowercase();
                if let Some((_, token)) = TOKENS.iter().find(|(n, _)| *n == key) {
                    if !literal.is_empty() {
                        out.push(Piece::Text(std::mem::take(&mut literal)));
                    }
                    out.push(Piece::Field(*token));
                } else {
                    unknown.push(name.to_owned());
                    literal.push_str(&rest[..=close]);
                }
                rest = &rest[close + 1..];
                continue;
            }
        }
        literal.push(c);
        rest = &rest[c.len_utf8()..];
    }
    if !literal.is_empty() {
        out.push(Piece::Text(literal));
    }
    (out, unknown)
}

/// Whether a header or footer text shows the page number (it is then centred, as page numbers
/// usually are).
pub fn shows_page_number(pieces: &[Piece]) -> bool {
    pieces.iter().any(|p| matches!(p, Piece::Field(FieldToken::Page)))
}

/// One level of a heading numbering scheme, fully specified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LevelSpec {
    /// The number's text with `%1` … `%9`, e.g. "第%1章".
    pub format: String,
    /// How this level's own number is written.
    pub numerals: Numerals,
}

fn level(format: &str, numerals: Numerals) -> LevelSpec {
    LevelSpec {
        format: format.to_owned(),
        numerals,
    }
}

/// The levels of a preset (empty for `none`).
pub fn preset_levels(preset: NumberingPreset) -> Vec<LevelSpec> {
    use Numerals::{Arabic, Chinese, Legal};
    match preset {
        NumberingPreset::Chapter => vec![
            level("第%1章", Arabic),
            level("%1.%2", Arabic),
            level("%1.%2.%3", Arabic),
        ],
        NumberingPreset::ChapterCn => vec![
            level("第%1章", Chinese),
            level("%1.%2", Legal),
            level("%1.%2.%3", Legal),
        ],
        NumberingPreset::Decimal => vec![
            level("%1", Arabic),
            level("%1.%2", Arabic),
            level("%1.%2.%3", Arabic),
        ],
        NumberingPreset::ReportCn => vec![
            level("%1、", Chinese),
            level("（%2）", Chinese),
            level("%3.", Arabic),
            level("（%4）", Arabic),
        ],
        NumberingPreset::None => Vec::new(),
    }
}

/// Most characters of a level's number format (Word's own limit is about this).
pub const MAX_FORMAT_CHARS: usize = 30;

/// Check one level's format: it shows its own number (`%n` for level `n`), refers to no deeper
/// level, and is short.
pub fn check_level_format(n: usize, format: &str) -> Result<(), String> {
    if format.trim().is_empty() {
        return Err(format!("level {n}: the format is empty; e.g. \"%{n}\""));
    }
    if format.chars().count() > MAX_FORMAT_CHARS {
        return Err(format!(
            "level {n}: the format is longer than {MAX_FORMAT_CHARS} characters"
        ));
    }
    if !format.contains(&format!("%{n}")) {
        return Err(format!(
            "level {n} format “{format}” lacks %{n}, the level's own number (e.g. \"第%1章\" for level 1, \"%1.%2\" for level 2)"
        ));
    }
    let bytes: Vec<char> = format.chars().collect();
    for w in bytes.windows(2) {
        if w[0] == '%'
            && let Some(d) = w[1].to_digit(10)
            && (d == 0 || d as usize > n)
        {
            return Err(format!(
                "level {n} format “{format}” uses %{d}; a level shows only its own and higher levels (%1 … %{n})"
            ));
        }
    }
    Ok(())
}

/// Most characters of a bookmark name (Word's limit).
pub const MAX_BOOKMARK_CHARS: usize = 40;

/// A bookmark name Word accepts: 1-40 letters, digits and underscores, starting with a letter
/// (Chinese characters are letters).
pub fn check_bookmark_name(name: &str) -> Result<(), String> {
    let count = name.chars().count();
    let first_ok = name.chars().next().is_some_and(char::is_alphabetic);
    let rest_ok = name.chars().all(|c| c.is_alphanumeric() || c == '_');
    if count == 0 || count > MAX_BOOKMARK_CHARS || !first_ok || !rest_ok {
        return Err(format!(
            "bookmark name “{name}”: 1-{MAX_BOOKMARK_CHARS} letters, digits or underscores, starting with a letter (e.g. fig_1, 结论)"
        ));
    }
    Ok(())
}

/// A caption label Word can number (the identifier of a `SEQ` field): 1-40 letters, digits and
/// underscores, no spaces, e.g. 图, 表, Figure.
pub fn check_caption_label(label: &str) -> Result<(), String> {
    let count = label.chars().count();
    let first_ok = label.chars().next().is_some_and(char::is_alphabetic);
    let rest_ok = label.chars().all(|c| c.is_alphanumeric() || c == '_');
    if count == 0 || count > MAX_BOOKMARK_CHARS || !first_ok || !rest_ok {
        return Err(format!(
            "caption label “{label}”: one word of letters or digits without spaces (e.g. 图, 表, 公式, Figure)"
        ));
    }
    Ok(())
}

/// Link schemes a hyperlink may use.
pub const LINK_SCHEMES: &[&str] = &["http://", "https://", "mailto:"];

/// A web or mail address a hyperlink may point to: http, https or mailto, no spaces. Local files,
/// network shares and scripts are refused (a click on them runs or leaks something).
pub fn check_url(url: &str) -> Result<(), String> {
    let lower = url.trim().to_ascii_lowercase();
    let scheme_ok = LINK_SCHEMES.iter().any(|s| lower.starts_with(s));
    if !scheme_ok || url.trim().len() > 2000 || url.trim().chars().any(char::is_whitespace) {
        return Err(format!(
            "link “{url}”: only http://, https:// and mailto: addresses (no spaces) can be linked; use bookmark for a place in the document"
        ));
    }
    Ok(())
}

/// A default bookmark stem for a caption label: fig for 图/Figure, tab for 表/Table, eq for
/// 公式/Equation, otherwise the label itself when it is a valid name, else "cap".
pub fn caption_bookmark_stem(label: &str) -> String {
    match label.to_lowercase().as_str() {
        "图" | "figure" | "fig" | "图片" => "fig".into(),
        "表" | "table" | "tab" | "表格" => "tab".into(),
        "公式" | "equation" | "eq" => "eq".into(),
        other if check_bookmark_name(&format!("{other}_1")).is_ok() => other.to_owned(),
        _ => "cap".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_footer_tokens_become_fields() {
        let pieces = parse_tokens("第 {page} 页 共 {pages} 页").unwrap();
        assert_eq!(
            pieces,
            vec![
                Piece::Text("第 ".into()),
                Piece::Field(FieldToken::Page),
                Piece::Text(" 页 共 ".into()),
                Piece::Field(FieldToken::Pages),
                Piece::Text(" 页".into()),
            ]
        );
        assert!(shows_page_number(&pieces));
        assert_eq!(
            parse_tokens("{Chapter}").unwrap(),
            vec![Piece::Field(FieldToken::Chapter)]
        );
        assert_eq!(
            parse_tokens("{{page}} a{b { c").unwrap(),
            vec![Piece::Text("{page} a{b { c".into())],
            "doubled braces and stray braces are literal"
        );
        let e = parse_tokens("{date}").unwrap_err();
        assert!(e.contains("{date}") && e.contains("{section_pages}"), "{e}");
        assert_eq!(FieldToken::SectionPages.code(), Some("SECTIONPAGES"));
        assert_eq!(FieldToken::Chapter.code(), None);
        assert!(!shows_page_number(&parse_tokens("年度报告").unwrap()));
    }

    #[test]
    fn an_unknown_brace_word_stays_literal_text_when_read_leniently() {
        let (pieces, unknown) = parse_lenient("{Confidential} 2025 {page}");
        assert_eq!(unknown, ["Confidential"]);
        assert_eq!(
            pieces,
            [
                Piece::Text("{Confidential} 2025 ".into()),
                Piece::Field(FieldToken::Page)
            ]
        );
        assert_eq!(
            parse_lenient("plain {2025}"),
            (vec![Piece::Text("plain {2025}".into())], vec![])
        );
    }

    #[test]
    fn presets_have_valid_levels() {
        for preset in NumberingPreset::ALL {
            for (i, l) in preset_levels(*preset).iter().enumerate() {
                check_level_format(i + 1, &l.format).unwrap();
            }
        }
        assert!(preset_levels(NumberingPreset::None).is_empty());
        assert_eq!(
            preset_levels(NumberingPreset::ChapterCn)[0].numerals,
            Numerals::Chinese
        );
    }

    #[test]
    fn a_level_format_shows_its_own_number_and_no_deeper_one() {
        assert!(check_level_format(1, "第%1章").is_ok());
        assert!(check_level_format(2, "%1.%2").is_ok());
        let e = check_level_format(2, "%1").unwrap_err();
        assert!(e.contains("lacks %2"), "{e}");
        let e = check_level_format(1, "%1.%2").unwrap_err();
        assert!(e.contains("uses %2"), "{e}");
        assert!(check_level_format(1, "").is_err());
        assert!(check_level_format(1, &"%1".repeat(20)).is_err());
    }

    #[test]
    fn names_labels_and_links_are_checked() {
        assert!(check_bookmark_name("fig_1").is_ok());
        assert!(check_bookmark_name("结论").is_ok());
        for bad in ["", "1abc", "has space", "_hidden", &"a".repeat(41)] {
            assert!(check_bookmark_name(bad).is_err(), "{bad}");
        }
        assert!(check_caption_label("图").is_ok());
        assert!(check_caption_label("Figure").is_ok());
        assert!(check_caption_label("My Figure").is_err());
        assert!(check_caption_label("图\\1").is_err());
        assert!(check_url("https://example.com/a?b=1").is_ok());
        assert!(check_url("mailto:me@example.com").is_ok());
        for bad in [
            "file:///c:/x",
            "\\\\server\\share",
            "javascript:alert(1)",
            "https://a b",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
        assert_eq!(caption_bookmark_stem("图"), "fig");
        assert_eq!(caption_bookmark_stem("Table"), "tab");
        assert_eq!(caption_bookmark_stem("算法"), "算法");
    }
}
