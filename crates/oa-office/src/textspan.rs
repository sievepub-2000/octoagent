//! Addressing text below a whole paragraph, range or shape (D1): the refinements of
//! [`crate::Target::Text`] and the pure arithmetic every driver shares.
//!
//! A text target names a container (a paragraph range, a shape, a cell range …) and then narrows
//! it in a fixed order: cell → paragraph → sentence → word → find → chars. Each step is relative
//! to the result of the one before, so `{"paragraph": 2, "chars": {"start": 0, "len": 1}}` is the
//! first character of the container's second paragraph.
//!
//! Offsets are counted in Unicode characters — what a model reading the text counts — and turned
//! into the UTF-16 units Word, Excel, PowerPoint and Publisher count in by
//! [`char_to_utf16`], so an emoji or a CJK Extension B character before the span cannot shift it.
//!
//! [`find_all`] is the one definition of "occurrence n": `ReadQuery::Find` numbers its hits with
//! it, and a text target's `find.occurrence` picks from the same list.

use serde::{Deserialize, Serialize};

use crate::OfficeError;

/// Most places one text target may change at once (`find.all`): the same bound as a Word
/// replace-all, for the same reason — one opaque call over a whole document.
pub const MAX_HITS: usize = 500;

/// Searching inside the container.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindSpan {
    /// The text to find, matched literally.
    ///
    /// Not empty; no wildcards, no regular expressions.
    pub text: String,
    /// Which match, 1 = first (default 1).
    ///
    /// Counted in reading order inside the container, the same way `document.read` `find`
    /// numbers its hits. Ignored with `all`.
    #[serde(default = "one")]
    #[schemars(range(min = 1))]
    pub occurrence: u32,
    /// Every match instead of one (at most 500).
    ///
    /// Cannot be combined with `chars`.
    #[serde(default)]
    pub all: bool,
    /// Case must match (default false).
    #[serde(default)]
    pub match_case: bool,
    /// Whole words only (default false).
    ///
    /// A CJK character is a word of its own.
    #[serde(default)]
    pub whole_word: bool,
}

const fn one() -> u32 {
    1
}

/// A run of characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CharSpan {
    /// First character, 0-based, in Unicode characters.
    ///
    /// Counted in the text the previous refinement selected (as the last read showed it).
    pub start: u32,
    /// How many characters (at least 1).
    #[schemars(range(min = 1))]
    pub len: u32,
}

/// The refinements of a text target, in the order they apply (the fields of
/// [`crate::Target::Text`] besides its container; see [`crate::Target::text_span`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextSpan {
    /// Table cell `[row, column]`, both 1-based (PowerPoint and Word tables).
    pub cell: Option<[u32; 2]>,
    /// Paragraph, 1-based inside the container (or the cell).
    pub paragraph: Option<u32>,
    /// Sentence, 1-based inside what the steps before selected.
    pub sentence: Option<u32>,
    /// Word, 1-based inside what the steps before selected.
    pub word: Option<u32>,
    /// A search inside what the steps before selected.
    pub find: Option<FindSpan>,
    /// Characters inside what the steps before selected.
    pub chars: Option<CharSpan>,
}

impl TextSpan {
    /// Whether no refinement is given (the span is the whole container).
    pub fn is_empty(&self) -> bool {
        self.cell.is_none()
            && self.paragraph.is_none()
            && self.sentence.is_none()
            && self.word.is_none()
            && self.find.is_none()
            && self.chars.is_none()
    }

    /// Check what can be checked without the document: 1-based numbers are at least 1, a
    /// character run is at least one long, a search has text, `all` stands alone.
    pub fn validate(&self) -> Result<(), String> {
        if let Some([row, column]) = self.cell
            && (row == 0 || column == 0)
        {
            return Err(format!("cell [{row}, {column}]: rows and columns count from 1"));
        }
        for (name, value) in [
            ("paragraph", self.paragraph),
            ("sentence", self.sentence),
            ("word", self.word),
        ] {
            if value == Some(0) {
                return Err(format!("{name} 0: {name}s count from 1"));
            }
        }
        if let Some(find) = &self.find {
            if find.text.is_empty() {
                return Err("find.text is empty; give the text to find".into());
            }
            if find.occurrence == 0 {
                return Err("find.occurrence 0: occurrences count from 1".into());
            }
            if find.all && find.occurrence != 1 {
                return Err(format!(
                    "find.all and find.occurrence {} contradict each other; give one of them",
                    find.occurrence
                ));
            }
            if find.all && self.chars.is_some() {
                return Err(
                    "find.all cannot be combined with chars: chars would apply to every match at once".into(),
                );
            }
        }
        if let Some(chars) = self.chars
            && chars.len == 0
        {
            return Err(format!(
                "chars {{start: {}, len: 0}} selects nothing; len is at least 1",
                chars.start
            ));
        }
        Ok(())
    }
}

/// The UTF-16 offset of character `char_index` of `text` (`char_index == chars` gives the end);
/// `None` past the end.
pub fn char_to_utf16(text: &str, char_index: usize) -> Option<usize> {
    let mut units = 0usize;
    let mut chars = text.chars();
    for _ in 0..char_index {
        units += chars.next()?.len_utf16();
    }
    Some(units)
}

/// The character index at UTF-16 offset `utf16_index` of `text`; `None` past the end or inside a
/// surrogate pair.
pub fn utf16_to_char(text: &str, utf16_index: usize) -> Option<usize> {
    let mut units = 0usize;
    for (i, c) in text.chars().enumerate() {
        if units == utf16_index {
            return Some(i);
        }
        units += c.len_utf16();
        if units > utf16_index {
            return None;
        }
    }
    (units == utf16_index).then(|| text.chars().count())
}

/// Characters `[start, start + len)` of `text` as a UTF-16 `(start, len)`, refusing a run that
/// does not fit, with the text's real length in the message.
pub fn chars_to_utf16(text: &str, span: CharSpan) -> Result<(usize, usize), String> {
    let total = text.chars().count();
    let start = usize::try_from(span.start).unwrap_or(usize::MAX);
    let len = usize::try_from(span.len).unwrap_or(usize::MAX);
    let end = start.checked_add(len).filter(|e| *e <= total).ok_or_else(|| {
        format!(
            "chars {}..{}: the text has {total} characters",
            span.start,
            u64::from(span.start) + u64::from(span.len)
        )
    })?;
    let a = char_to_utf16(text, start).unwrap_or(0);
    let b = char_to_utf16(text, end).unwrap_or(a);
    Ok((a, b - a))
}

/// A CJK ideograph or kana/hangul syllable: each one is a word of its own for `whole_word`.
fn is_cjk(c: char) -> bool {
    matches!(u32::from(c),
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF | 0x20000..=0x3134F)
}

fn is_word_char(c: char) -> bool {
    (c.is_alphanumeric() || c == '_') && !is_cjk(c)
}

/// One character folded for a case-insensitive comparison; characters whose lower case is longer
/// than one character (`İ`) compare as they are, so character offsets never shift.
fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

/// Every match of `needle` in `haystack`, as `(start, len)` in characters, in reading order and
/// without overlaps (the search resumes after each match). This numbering is what
/// `ReadQuery::Find` reports and what `find.occurrence` counts.
pub fn find_all(haystack: &str, needle: &str, match_case: bool, whole_word: bool) -> Vec<(usize, usize)> {
    let key = |c: char| if match_case { c } else { fold(c) };
    let hay: Vec<char> = haystack.chars().collect();
    let pin: Vec<char> = needle.chars().collect();
    let mut out = Vec::new();
    if pin.is_empty() || pin.len() > hay.len() {
        return out;
    }
    let mut i = 0usize;
    while i + pin.len() <= hay.len() {
        let hit = hay[i..i + pin.len()]
            .iter()
            .zip(&pin)
            .all(|(a, b)| key(*a) == key(*b));
        let bounded = !whole_word || {
            let first = pin[0];
            let last = pin[pin.len() - 1];
            let before = i.checked_sub(1).map(|j| hay[j]);
            let after = hay.get(i + pin.len()).copied();
            before.is_none_or(|b| !(is_word_char(b) && is_word_char(first)))
                && after.is_none_or(|a| !(is_word_char(a) && is_word_char(last)))
        };
        if hit && bounded {
            out.push((i, pin.len()));
            i += pin.len();
        } else {
            i += 1;
        }
    }
    out
}

/// The matches a [`FindSpan`] selects in `haystack`: one (its occurrence) or all of them. Refuses
/// with the real count when the text is not there, has fewer matches than asked, or more than
/// [`MAX_HITS`] for `all`.
pub fn plan_find(haystack: &str, find: &FindSpan) -> Result<Vec<(usize, usize)>, String> {
    let hits = find_all(haystack, &find.text, find.match_case, find.whole_word);
    let picked = select_hits(hits.len(), find)?;
    Ok(picked.into_iter().filter_map(|i| hits.get(i).copied()).collect())
}

/// Which of `count` matches (found in reading order, by Word's own search or by [`find_all`]) a
/// [`FindSpan`] selects, as 0-based indices: its occurrence, or all of them. Refuses with the
/// real count when there is no match, fewer than the occurrence asked, or more than
/// [`MAX_HITS`] for `all` (a caller that stops searching at `MAX_HITS + 1` still gets this).
pub fn select_hits(count: usize, find: &FindSpan) -> Result<Vec<usize>, String> {
    if count == 0 {
        return Err(format!("“{}” is not in the text", find.text));
    }
    if find.all {
        if count > MAX_HITS {
            return Err(format!(
                "“{}” occurs more than {MAX_HITS} times; at most {MAX_HITS} can be changed at once — narrow the container",
                find.text
            ));
        }
        return Ok((0..count).collect());
    }
    let n = usize::try_from(find.occurrence).unwrap_or(usize::MAX);
    if n == 0 || n > count {
        return Err(format!(
            "“{}” occurs {count} time{}, occurrence {} asked",
            find.text,
            if count == 1 { "" } else { "s" },
            find.occurrence
        ));
    }
    Ok(vec![n - 1])
}

/// The error a driver returns for a text target it does not handle yet.
pub fn not_yet(program: &str) -> OfficeError {
    OfficeError::Unsupported(format!(
        "{program}: text targets ({{\"target\":\"text\", …}}: part of a paragraph, a word, single characters) arrive in a later version; for now format a whole paragraph, range or shape"
    ))
}

/// The error a driver returns for `ReadQuery::Format` before its program supports it.
pub fn format_read_not_yet(program: &str) -> OfficeError {
    OfficeError::Unsupported(format!(
        "{program}: reading formatting (query \"format\") arrives in a later version"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(text: &str, occurrence: u32) -> FindSpan {
        FindSpan {
            text: text.into(),
            occurrence,
            all: false,
            match_case: false,
            whole_word: false,
        }
    }

    #[test]
    fn utf16_offsets_skip_surrogate_pairs() {
        let text = "😀中文𠀀a";
        assert_eq!(char_to_utf16(text, 0), Some(0));
        assert_eq!(char_to_utf16(text, 1), Some(2), "the emoji is two units");
        assert_eq!(char_to_utf16(text, 3), Some(4));
        assert_eq!(
            char_to_utf16(text, 4),
            Some(6),
            "CJK Extension B is two units too"
        );
        assert_eq!(char_to_utf16(text, 5), Some(7), "the end");
        assert_eq!(char_to_utf16(text, 6), None);
        assert_eq!(utf16_to_char(text, 2), Some(1));
        assert_eq!(utf16_to_char(text, 1), None, "inside a surrogate pair");
        assert_eq!(utf16_to_char(text, 7), Some(5));
        assert_eq!(utf16_to_char(text, 8), None);
        assert_eq!(
            chars_to_utf16(text, CharSpan { start: 1, len: 3 }),
            Ok((2, 4)),
            "中文𠀀"
        );
        let e = chars_to_utf16("abc", CharSpan { start: 2, len: 5 }).unwrap_err();
        assert_eq!(e, "chars 2..7: the text has 3 characters");
    }

    #[test]
    fn occurrences_are_numbered_in_reading_order_without_overlaps() {
        assert_eq!(
            find_all("重要的事很重要", "重要", false, false),
            vec![(0, 2), (5, 2)]
        );
        assert_eq!(find_all("aaaa", "aa", false, false), vec![(0, 2), (2, 2)]);
        assert_eq!(find_all("Apple apple", "apple", false, false).len(), 2);
        assert_eq!(find_all("Apple apple", "apple", true, false), vec![(6, 5)]);
        assert_eq!(
            find_all("😀重要", "重要", false, false),
            vec![(1, 2)],
            "char offsets"
        );
        assert!(find_all("abc", "", false, false).is_empty());
    }

    #[test]
    fn whole_words_respect_latin_boundaries_and_cjk_characters() {
        assert_eq!(
            find_all("cat concat cat.", "cat", false, true),
            vec![(0, 3), (11, 3)]
        );
        assert_eq!(
            find_all("重要的事很重要", "重要", false, true).len(),
            2,
            "CJK characters are words of their own"
        );
    }

    #[test]
    fn planning_picks_the_occurrence_or_refuses_with_the_count() {
        assert_eq!(plan_find("重要的事很重要", &find("重要", 2)), Ok(vec![(5, 2)]));
        let e = plan_find("只重要一次", &find("重要", 2)).unwrap_err();
        assert_eq!(e, "“重要” occurs 1 time, occurrence 2 asked");
        let e = plan_find("nothing", &find("重要", 1)).unwrap_err();
        assert!(e.contains("not in the text"), "{e}");
        let mut all = find("a", 1);
        all.all = true;
        assert_eq!(plan_find("a b a", &all).unwrap().len(), 2);
        let many = "a".repeat(MAX_HITS + 1);
        let e = plan_find(&many, &all).unwrap_err();
        assert!(e.contains("at most 500"), "{e}");
        assert_eq!(select_hits(3, &find("x", 2)), Ok(vec![1]));
        assert_eq!(select_hits(3, &all), Ok(vec![0, 1, 2]));
        assert!(
            select_hits(0, &find("x", 1))
                .unwrap_err()
                .contains("not in the text")
        );
        assert!(
            select_hits(1, &find("x", 3))
                .unwrap_err()
                .contains("occurs 1 time")
        );
    }

    #[test]
    fn spans_refuse_zero_numbers_empty_searches_and_all_with_chars() {
        let ok = TextSpan {
            paragraph: Some(2),
            find: Some(find("重要", 2)),
            ..TextSpan::default()
        };
        assert_eq!(ok.validate(), Ok(()));
        assert!(TextSpan::default().is_empty());
        let zero = TextSpan {
            paragraph: Some(0),
            ..TextSpan::default()
        };
        assert!(zero.validate().unwrap_err().contains("count from 1"));
        let cell = TextSpan {
            cell: Some([0, 2]),
            ..TextSpan::default()
        };
        assert!(cell.validate().is_err());
        let empty_find = TextSpan {
            find: Some(find("", 1)),
            ..TextSpan::default()
        };
        assert!(empty_find.validate().unwrap_err().contains("empty"));
        let zero_occurrence = TextSpan {
            find: Some(find("x", 0)),
            ..TextSpan::default()
        };
        assert!(zero_occurrence.validate().is_err());
        let mut all = find("x", 1);
        all.all = true;
        let all_with_chars = TextSpan {
            find: Some(all),
            chars: Some(CharSpan { start: 0, len: 1 }),
            ..TextSpan::default()
        };
        assert!(all_with_chars.validate().unwrap_err().contains("chars"));
        let no_len = TextSpan {
            chars: Some(CharSpan { start: 3, len: 0 }),
            ..TextSpan::default()
        };
        assert!(no_len.validate().unwrap_err().contains("at least 1"));
    }

    #[test]
    fn find_spans_default_to_the_first_case_insensitive_match() {
        let f: FindSpan = serde_json::from_value(serde_json::json!({ "text": "重要" })).unwrap();
        assert_eq!(f, find("重要", 1));
        assert!(serde_json::from_value::<FindSpan>(serde_json::json!({ "text": "x", "nth": 2 })).is_err());
        assert!(
            serde_json::from_value::<CharSpan>(serde_json::json!({ "start": 0 })).is_err(),
            "len is required"
        );
    }

    #[test]
    fn drivers_without_text_targets_say_so_cleanly() {
        let e = not_yet("Excel");
        assert!(matches!(e, OfficeError::Unsupported(_)));
        assert!(e.to_string().contains("later version"), "{e}");
        assert!(format_read_not_yet("Word").to_string().contains("format"));
    }
}
