//! Cross-links between wiki pages (W3): the first plain mention of another page's title or
//! alias becomes `[[page|mention]]`.
//!
//! Ported from WeKnora v0.8.2 `internal/application/service/wiki_linkify.go` (MIT, Copyright (C)
//! 2025 Tencent). Mentions inside fenced or inline code, existing wiki links, Markdown and
//! reference-style links, images, autolinks and reference definitions are never touched; ASCII
//! names need word boundaries; a single Han character is never linked; longer names win over
//! their substrings; a page already linked (under any wording) is not linked again, so running
//! it twice changes nothing.

use std::collections::HashSet;

/// A page that may be linked, and one wording that refers to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkRef {
    /// Link target as written inside `[[…]]` (page id or unique file stem).
    pub target: String,
    /// Text that refers to it (title, alias or file stem).
    pub text: String,
}

impl LinkRef {
    pub fn new(target: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            text: text.into(),
        }
    }
}

/// Half-open byte range that must not be linkified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    start: usize,
    end: usize,
}

/// Adds `[[target|text]]` for the first safe mention of each ref, except refs to `self_target`.
/// Returns the new content and whether anything changed.
#[must_use]
pub fn linkify(content: &str, refs: &[LinkRef], self_target: &str) -> (String, bool) {
    if content.is_empty() || refs.is_empty() {
        return (content.to_owned(), false);
    }
    let mut sorted: Vec<&LinkRef> = refs
        .iter()
        .filter(|r| !r.target.is_empty() && !r.text.is_empty())
        .filter(|r| r.target != self_target && !is_single_han(&r.text))
        .collect();
    sorted.sort_by_key(|r| std::cmp::Reverse(r.text.chars().count()));
    let mut content = content.to_owned();
    let (mut forbidden, mut used) = forbidden_spans(&content);
    let mut changed = false;
    for r in sorted {
        if used.contains(&r.target) {
            continue;
        }
        let Some(pos) = first_safe_match(&content, &r.text, &forbidden) else {
            continue;
        };
        let replacement = format!("[[{}|{}]]", r.target, r.text);
        content.replace_range(pos..pos + r.text.len(), &replacement);
        let delta = replacement.len() as isize - r.text.len() as isize;
        for sp in &mut forbidden {
            if sp.start >= pos {
                sp.start = sp.start.saturating_add_signed(delta);
                sp.end = sp.end.saturating_add_signed(delta);
            }
        }
        forbidden.push(Span {
            start: pos,
            end: pos + replacement.len(),
        });
        forbidden.sort_by_key(|s| (s.start, s.end));
        used.insert(r.target.clone());
        changed = true;
    }
    (content, changed)
}

fn is_single_han(s: &str) -> bool {
    let mut chars = s.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if is_han(c))
}

fn is_han(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF | 0x2A700..=0x2EBEF | 0x30000..=0x3134F)
}

fn is_ascii_word(c: char) -> bool {
    c == '_' || c.is_ascii_alphanumeric()
}

fn has_ascii_letter_edge(s: &str) -> bool {
    s.chars().next().is_some_and(is_ascii_word) || s.chars().next_back().is_some_and(is_ascii_word)
}

fn has_word_boundary(s: &str, pos: usize, end: usize) -> bool {
    !s[..pos].chars().next_back().is_some_and(is_ascii_word)
        && !s[end..].chars().next().is_some_and(is_ascii_word)
}

fn overlaps(spans: &[Span], pos: usize, end: usize) -> bool {
    spans.iter().any(|sp| pos < sp.end && end > sp.start)
}

fn first_safe_match(haystack: &str, needle: &str, forbidden: &[Span]) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let needs_boundary = has_ascii_letter_edge(needle);
    let mut start = 0;
    while start + needle.len() <= haystack.len() {
        let pos = start + haystack[start..].find(needle)?;
        let end = pos + needle.len();
        if overlaps(forbidden, pos, end) || (needs_boundary && !has_word_boundary(haystack, pos, end)) {
            // Resume after the first character of this occurrence (a char boundary).
            start = pos + haystack[pos..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        return Some(pos);
    }
    None
}

/// Everything that must stay as it is, and the targets already linked.
fn forbidden_spans(s: &str) -> (Vec<Span>, HashSet<String>) {
    let b = s.as_bytes();
    let n = b.len();
    let mut spans = reference_definitions(s);
    let mut used = HashSet::new();
    let mut i = 0;
    while i < n {
        if is_fence_start(b, i) {
            let (len, ch) = fence_run(b, i);
            let end = fence_end(b, i + len, ch, len);
            spans.push(Span { start: i, end });
            i = end;
            continue;
        }
        match b[i] {
            b'`' => {
                let mut run = 1;
                while i + run < n && b[i + run] == b'`' {
                    run += 1;
                }
                match inline_code_close(b, i + run, run) {
                    Some(close) => {
                        spans.push(Span {
                            start: i,
                            end: close + run,
                        });
                        i = close + run;
                    }
                    None => i += run,
                }
            }
            b'[' => {
                if i + 1 < n
                    && b[i + 1] == b'['
                    && let Some(close) = s[i + 2..].find("]]")
                {
                    let end = i + 2 + close + 2;
                    let inner = &s[i + 2..i + 2 + close];
                    let target = inner.split('|').next().unwrap_or("").trim();
                    if !target.is_empty() {
                        used.insert(target.to_owned());
                    }
                    spans.push(Span { start: i, end });
                    i = end;
                    continue;
                }
                if let Some(end) = markdown_link(b, i).or_else(|| reference_link(b, i)) {
                    spans.push(Span { start: i, end });
                    i = end;
                    continue;
                }
                i += 1;
            }
            b'!' => {
                if i + 1 < n
                    && b[i + 1] == b'['
                    && let Some(end) = markdown_link(b, i + 1).or_else(|| reference_link(b, i + 1))
                {
                    spans.push(Span { start: i, end });
                    i = end;
                    continue;
                }
                i += 1;
            }
            b'<' => match autolink(s, i) {
                Some(end) => {
                    spans.push(Span { start: i, end });
                    i = end;
                }
                None => i += 1,
            },
            _ => i += 1,
        }
    }
    spans.sort_by_key(|s| (s.start, s.end));
    (spans, used)
}

fn closing_bracket(b: &[u8], i: usize) -> Option<usize> {
    if b.get(i) != Some(&b'[') {
        return None;
    }
    let (mut depth, mut j) = (1, i + 1);
    while j < b.len() {
        match b[j] {
            b'\\' if j + 1 < b.len() => {
                j += 2;
                continue;
            }
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(j);
                }
            }
            b'\n' => return None,
            _ => {}
        }
        j += 1;
    }
    None
}

/// `[text][label]`
fn reference_link(b: &[u8], i: usize) -> Option<usize> {
    let text_end = closing_bracket(b, i)?;
    if b.get(text_end + 1) != Some(&b'[') {
        return None;
    }
    closing_bracket(b, text_end + 1).map(|e| e + 1)
}

/// Lines like `[label]: https://…` (up to three spaces of indent), including the newline.
fn reference_definitions(s: &str) -> Vec<Span> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut line_start = 0;
    while line_start < b.len() {
        let line_end = s[line_start..]
            .find('\n')
            .map_or(b.len(), |nl| line_start + nl + 1);
        let mut indent = 0;
        while indent < 3 && line_start + indent < line_end && b[line_start + indent] == b' ' {
            indent += 1;
        }
        let start = line_start + indent;
        if start < line_end
            && b[start] == b'['
            && let Some(label_end) = closing_bracket(b, start)
            && label_end + 1 < line_end
            && b[label_end + 1] == b':'
        {
            out.push(Span {
                start: line_start,
                end: line_end,
            });
        }
        line_start = line_end;
    }
    out
}

fn is_fence_start(b: &[u8], i: usize) -> bool {
    if (i > 0 && b[i - 1] != b'\n') || i + 2 >= b.len() {
        return false;
    }
    let c = b[i];
    (c == b'`' || c == b'~') && b[i + 1] == c && b[i + 2] == c
}

fn fence_run(b: &[u8], i: usize) -> (usize, u8) {
    let c = b[i];
    let mut j = i;
    while j < b.len() && b[j] == c {
        j += 1;
    }
    (j - i, c)
}

fn next_line(b: &[u8], from: usize) -> Option<usize> {
    b[from..].iter().position(|&c| c == b'\n').map(|nl| from + nl + 1)
}

fn fence_end(b: &[u8], start: usize, ch: u8, min_len: usize) -> usize {
    let Some(mut pos) = next_line(b, start) else {
        return b.len();
    };
    while pos < b.len() {
        if b[pos] == ch && fence_run(b, pos).0 >= min_len {
            return next_line(b, pos).unwrap_or(b.len());
        }
        match next_line(b, pos) {
            Some(next) => pos = next,
            None => return b.len(),
        }
    }
    b.len()
}

fn inline_code_close(b: &[u8], start: usize, run: usize) -> Option<usize> {
    let mut i = start;
    while i < b.len() {
        if i + 1 < b.len() && b[i] == b'\n' && b[i + 1] == b'\n' {
            return None;
        }
        if b[i] == b'`' {
            let mut j = i;
            while j < b.len() && b[j] == b'`' {
                j += 1;
            }
            if j - i == run {
                return Some(i);
            }
            i = j;
            continue;
        }
        i += 1;
    }
    None
}

/// `[text](url)`
fn markdown_link(b: &[u8], i: usize) -> Option<usize> {
    let close = closing_bracket(b, i)?;
    if b.get(close + 1) != Some(&b'(') {
        return None;
    }
    let (mut depth, mut k) = (1, close + 2);
    while k < b.len() {
        match b[k] {
            b'\\' if k + 1 < b.len() => {
                k += 2;
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(k + 1);
                }
            }
            b'\n' => return None,
            _ => {}
        }
        k += 1;
    }
    None
}

/// `<https://…>` or `<mailto:…>`
fn autolink(s: &str, i: usize) -> Option<usize> {
    let close = s[i + 1..].find('>')?;
    let inner = &s[i + 1..i + 1 + close];
    if inner.is_empty() || inner.contains([' ', '\t', '\n']) {
        return None;
    }
    (inner.contains("://") || inner.starts_with("mailto:")).then_some(i + 1 + close + 1)
}

#[cfg(test)]
mod tests {
    //! Ported from WeKnora `wiki_linkify_test.go`.
    use super::*;

    fn r(target: &str, text: &str) -> LinkRef {
        LinkRef::new(target, text)
    }

    #[test]
    fn basic_cjk() {
        assert_eq!(
            linkify("我住在北京市", &[r("beijing", "北京")], ""),
            ("我住在[[beijing|北京]]市".to_owned(), true)
        );
    }

    #[test]
    fn longer_name_wins_over_substring() {
        let (got, changed) = linkify(
            "我就读于北京邮电大学",
            &[r("beijing", "北京"), r("bupt", "北京邮电大学")],
            "",
        );
        assert!(
            changed && got.contains("[[bupt|北京邮电大学]]") && !got.contains("[[beijing|"),
            "{got}"
        );
    }

    #[test]
    fn single_han_characters_are_never_auto_linked_but_explicit_links_stay() {
        let refs = [r("entity/feng", "风")];
        let plain = "穿越河西走廊体验大漠风沙。";
        assert_eq!(linkify(plain, &refs, ""), (plain.to_owned(), false));
        let linked = "寓言中，[[entity/feng|风]]羡慕目。";
        assert_eq!(linkify(linked, &refs, ""), (linked.to_owned(), false));
    }

    #[test]
    fn ascii_names_need_word_boundaries() {
        let refs = [r("ai", "AI")];
        assert!(!linkify("TRAINING and PAINT are words.", &refs, "").1);
        let (got, changed) = linkify("AI is cool.", &refs, "");
        assert!(changed && got.starts_with("[[ai|AI]] "), "{got}");
    }

    #[test]
    fn existing_links_code_and_markdown_links_are_left_alone() {
        let bj = [r("beijing", "北京")];
        assert!(!linkify("我住在[[beijing|北京]]市", &bj, "").1);
        assert!(!linkify("参见 [北京](https://example.com/beijing)", &bj, "").1);
        assert!(
            !linkify(
                "See [北京][capital] for details.\n\n[capital]: https://example.com/beijing",
                &bj,
                ""
            )
            .1
        );
        assert!(!linkify("[cap]: https://example.com/x", &[r("example", "example")], "").1);
        assert!(!linkify("![北京](北京.png) and <https://北京.example>", &bj, "").1);

        let go = [r("go", "Go")];
        let (got, _) = linkify(
            "Prose mentions Go.\n\n```go\nfunc Go() {}\n```\nAfter code.",
            &go,
            "",
        );
        assert!(
            got.contains("Prose mentions [[go|Go]].") && !got.contains("func [[go|Go]]"),
            "{got}"
        );

        let foo = [r("foo", "Foo")];
        assert!(!linkify("Use the `Foo` type.", &foo, "").1);
        let (got, changed) = linkify("Foo is a type. Use `Foo` here.", &foo, "");
        assert!(
            changed && got.starts_with("[[foo|Foo]] is") && !got.contains("`[[foo|Foo]]`"),
            "{got}"
        );
    }

    #[test]
    fn only_the_first_occurrence_self_and_already_linked_targets() {
        let bj = [r("beijing", "北京")];
        let (got, _) = linkify("北京很大。北京有很多人。北京是首都。", &bj, "");
        assert_eq!(got.matches("[[beijing|北京]]").count(), 1);
        assert_eq!(got.matches("北京").count(), 3);
        assert!(!linkify("北京是首都", &bj, "beijing").1, "no self links");
        let both = [r("beijing", "北京"), r("beijing", "京师")];
        assert!(!linkify("我在[[beijing|京师]]出差，后来去了北京。", &both, "").1);
    }

    #[test]
    fn several_refs_and_idempotence() {
        let refs = [r("beijing", "北京"), r("shanghai", "上海")];
        let (once, changed) = linkify("我今天去北京，明天去上海。", &refs, "");
        assert!(changed && once.contains("[[beijing|北京]]") && once.contains("[[shanghai|上海]]"));
        assert_eq!(linkify(&once, &refs, ""), (once.clone(), false));
        assert!(!linkify("", &[r("x", "y")], "").1);
        assert!(!linkify("hello", &[], "").1);
        assert!(!linkify("hello world", &[r("x", "zzz")], "").1);
    }

    #[test]
    fn forbidden_spans_cover_code_and_collect_linked_targets() {
        let s = "See `AI` in docs. AI rocks.";
        let (spans, _) = forbidden_spans(s);
        assert_eq!(first_safe_match(s, "AI", &spans), s.find("AI rocks"));
        let s = "before\n```\nhidden\n```\nafter";
        let (spans, _) = forbidden_spans(s);
        let at = |w: &str| s.find(w).unwrap_or(0);
        assert!(overlaps(&spans, at("hidden"), at("hidden") + 6));
        assert!(!overlaps(&spans, at("before"), at("before") + 6));
        assert!(!overlaps(&spans, at("after"), at("after") + 5));
        let (_, used) = forbidden_spans("Refer to [[beijing|北京]] and [[shanghai]] and [[nope|x]].");
        for t in ["beijing", "shanghai", "nope"] {
            assert!(used.contains(t), "{t}");
        }
    }

    #[test]
    fn multibyte_text_after_a_rejected_match_is_safe() {
        // The rejected "AI" inside "AIR" is followed by multibyte text; scanning must not split it.
        let (got, changed) = linkify("AIR空气，然后是 AI。", &[r("ai", "AI")], "");
        assert!(changed && got.ends_with("[[ai|AI]]。"), "{got}");
    }
}
