//! The operation log (D5, 2026-10-01): one record per tool step - what ran, on which document,
//! with which arguments (shortened, secrets masked), and how it ended - in every approval mode,
//! so that full access stays accountable. Records are `tracing` events of target `oa_ops`; the
//! program's log set-up writes them to `logs\operations.YYYY-MM-DD.jsonl`.

use crate::Risk;

/// Characters of the arguments kept.
const ARGS_CHARS: usize = 400;

/// Mask what looks like a key or token: `sk-…`, `Bearer …`, and values of fields named like
/// keys, passwords or tokens.
#[must_use]
pub(crate) fn mask_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let rest: String = chars[i..chars.len().min(i + 7)].iter().collect();
        let lower = rest.to_lowercase();
        let token_start = if lower.starts_with("sk-") {
            Some(3)
        } else if lower.starts_with("bearer ") {
            Some(7)
        } else {
            None
        };
        if let Some(skip) = token_start {
            let mut j = i + skip;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '-' | '_' | '.'))
            {
                j += 1;
            }
            if j - (i + skip) >= 12 {
                out.extend(&chars[i..i + skip]);
                out.push_str("****");
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    mask_secret_fields(&out)
}

/// `"api_key": "…"` (and password / token / secret fields) with the value masked.
fn mask_secret_fields(text: &str) -> String {
    const NAMES: [&str; 5] = ["key\"", "password\"", "token\"", "secret\"", "authorization\""];
    // ASCII lowercase keeps every byte offset of `text` (full Unicode lowercase does not: `İ`
    // grows a byte, and slicing `text` at its offsets would panic).
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some((pos, name)) = NAMES
        .iter()
        .filter_map(|n| lower[at..].find(n).map(|p| (at + p, *n)))
        .min_by_key(|(p, _)| *p)
    {
        let after_name = pos + name.len();
        // `"…key": "value"`: skip the colon and spaces, then mask the string value.
        let tail = &text[after_name..];
        let trimmed = tail.trim_start_matches([' ', ':']);
        let value_start = after_name + (tail.len() - trimmed.len());
        if trimmed.starts_with('"') && tail.trim_start().starts_with(':') {
            if let Some(end) = trimmed[1..].find('"') {
                out.push_str(&text[at..value_start]);
                out.push_str("\"****\"");
                at = value_start + 1 + end + 1;
                continue;
            }
        }
        out.push_str(&text[at..after_name]);
        at = after_name;
    }
    out.push_str(&text[at..]);
    out
}

/// Write one record. `outcome` is "done", "failed" or "denied".
pub(crate) fn record(
    tool: &str,
    title: &str,
    risk: Risk,
    args: &str,
    outcome: &str,
    summary: &str,
    doc: &str,
) {
    let args: String = mask_secrets(args).chars().take(ARGS_CHARS).collect();
    let summary: String = summary.chars().take(300).collect();
    tracing::info!(
        target: "oa_ops",
        tool,
        title,
        risk = ?risk,
        outcome,
        doc,
        args = %args,
        summary = %summary,
        "step"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_tokens_are_masked_and_the_rest_stays() {
        let masked = mask_secrets(
            r#"{"api_key": "abcdef123456", "text": "use sk-ABCDEFGHIJKLMNOPQRSTUV now", "h": "Bearer eyJhbGciOiJIUzI1NiJ9"}"#,
        );
        assert!(!masked.contains("abcdef123456"), "{masked}");
        assert!(!masked.contains("ABCDEFGHIJKLMNOP"), "{masked}");
        assert!(!masked.contains("eyJhbGciOiJIUzI1NiJ9"), "{masked}");
        assert!(
            masked.contains("use sk-**** now") && masked.contains("\"text\""),
            "{masked}"
        );
        // Short or ordinary words are left alone.
        assert_eq!(mask_secrets("ask-me sk-short"), "ask-me sk-short");
        assert_eq!(mask_secrets("{\"title\": \"周报\"}"), "{\"title\": \"周报\"}");
    }

    #[test]
    fn text_whose_lowercase_is_longer_does_not_shift_the_mask() {
        let masked = mask_secrets(r#"{"text": "İİİİ İstanbul", "token": "abcdef123456"}"#);
        assert!(
            masked.contains("İstanbul") && !masked.contains("abcdef123456"),
            "{masked}"
        );
    }
}
