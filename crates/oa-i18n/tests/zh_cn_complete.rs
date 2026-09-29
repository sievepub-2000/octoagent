//! Every English text the interface translates with a literal `tr("…")` — in the Slint views and
//! in Rust — has a Chinese translation in `locales/zh-CN.po` (G3). The settings rows, whose texts
//! live in a table, are checked by the app's own test (`bridge::settings`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use oa_i18n::Catalog;
use oa_i18n::po::parse_po;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if p.is_dir() {
            if name != "target" && !name.starts_with('.') && name != "tests" {
                files(&p, ext, out);
            }
        } else if p.extension().and_then(|x| x.to_str()) == Some(ext) {
            out.push(p);
        }
    }
}

/// The string literal starting right after the opening quote at `text[start..]`, unescaped as
/// Rust and Slint do (including Rust's `\` line continuation); `None` when it is not closed.
fn literal(text: &str, start: usize) -> Option<String> {
    let mut out = String::new();
    let mut chars = text[start..].chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '\n' => {
                    while chars.peek().is_some_and(|c| c.is_whitespace()) {
                        chars.next();
                    }
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

/// Literal first arguments of `tr(` calls (`I18n.tr("…"`, `.tr("…"`, `tr("…"`) and of the global
/// translator (`oa_i18n::t("…"`, `oa_i18n::tf("…"`).
fn tr_literals(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let calls = text
        .match_indices("tr(")
        .filter(|(i, _)| {
            // `tr(` as its own word: not `str(`, `attr(`, `ptr(`.
            let before = text[..*i].chars().next_back();
            !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
        .map(|(i, m)| i + m.len())
        .chain(text.match_indices("oa_i18n::t(").map(|(i, m)| i + m.len()))
        .chain(text.match_indices("oa_i18n::tf(").map(|(i, m)| i + m.len()));
    for start in calls {
        let rest = &text[start..];
        let skipped = rest.len() - rest.trim_start().len();
        if rest.trim_start().starts_with('"') {
            if let Some(s) = literal(text, start + skipped + 1) {
                // Texts without any Latin letter (already Chinese, or symbols) need no
                // translation; mixed ones like "Empty = Desktop\\OctoAgent 输出" do.
                if s.chars().any(|c| c.is_ascii_alphabetic()) {
                    found.push(s);
                }
            }
        }
    }
    found
}

#[test]
fn every_literal_tr_text_has_a_chinese_translation() {
    // Every built-in language: Chinese, Japanese and Korean.
    for locale in ["zh-CN", "ja-JP", "ko-KR"] {
        every_literal_tr_text_is_translated_into(locale);
    }
}

fn every_literal_tr_text_is_translated_into(locale: &str) {
    let po = std::fs::read_to_string(repo().join(format!("crates/oa-i18n/locales/{locale}.po"))).unwrap();
    let catalog = Catalog::from_po(&parse_po(&po).unwrap());
    let mut sources = Vec::new();
    for dir in ["apps", "crates"] {
        files(&repo().join(dir), "slint", &mut sources);
        files(&repo().join(dir), "rs", &mut sources);
    }
    assert!(sources.len() > 50, "found only {} sources", sources.len());
    let mut missing = BTreeSet::new();
    let mut checked = 0;
    for path in &sources {
        // This test's own examples, and the i18n crate's own tests of `tr`.
        if path.starts_with(repo().join("crates/oa-i18n")) {
            continue;
        }
        let text = std::fs::read_to_string(path).unwrap();
        // Unit tests at the bottom of a file call `tr` on made-up texts.
        let text = text.split("#[cfg(test)]").next().unwrap_or("");
        for s in tr_literals(text) {
            checked += 1;
            if catalog.get(None, &s).is_none_or(str::is_empty) {
                let rel = path.strip_prefix(repo()).unwrap_or(path).display().to_string();
                missing.insert(format!("{s:?}  ({rel})"));
            }
        }
    }
    assert!(
        checked > 100,
        "found only {checked} texts; is the scanner broken?"
    );
    assert!(
        missing.is_empty(),
        "{} texts have no zh-CN translation:\n{}",
        missing.len(),
        missing.into_iter().collect::<Vec<_>>().join("\n")
    );
}

#[test]
fn the_scanner_reads_literals_like_the_compilers() {
    let src = "I18n.tr(\"Copy\", I18n.rev); x.tr(\"A \\\"b\\\"\"); str(\"no\"); tr(\"line \\\n   two\"); tr(\"中文\")";
    assert_eq!(tr_literals(src), vec!["Copy", "A \"b\"", "line two"]);
}
