//! Putting OCR words back into lines of text. Windows' engine returns Chinese as one "word"
//! per character or short run; spaces go only between Latin words.

/// A CJK character (ideographs, kana, hangul, CJK punctuation and full-width forms).
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3000..=0x303F | 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF | 0xFF00..=0xFFEF)
}

/// Joins the words of one line: a space between two words unless either side is CJK.
pub(crate) fn join_words<'a>(words: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for w in words.into_iter().map(str::trim).filter(|w| !w.is_empty()) {
        let joins = out.chars().next_back().is_some_and(is_cjk) || w.chars().next().is_some_and(is_cjk);
        if !out.is_empty() && !joins {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::join_words;

    #[test]
    fn chinese_joins_tight_and_latin_keeps_spaces() {
        assert_eq!(join_words(["季", "度", "报", "告"]), "季度报告");
        assert_eq!(join_words(["Quarterly", "report"]), "Quarterly report");
        assert_eq!(
            join_words(["使用", "Rust", "编写", "OctoAgent", "2026"]),
            "使用Rust编写OctoAgent 2026"
        );
        assert_eq!(join_words(["合计：", "1,234", "元"]), "合计：1,234元");
        assert_eq!(join_words(["", "  a ", "b"]), "a b");
    }
}
