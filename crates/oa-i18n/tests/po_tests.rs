//! PO parser tests (unit-level, via the public `parse_po` API).

#![allow(clippy::expect_used, dead_code, unreachable_pub)]

mod common;

use oa_core::error::HasErrorCode;
use oa_i18n::po::parse_po;
use oa_i18n::{Catalog, I18nError};

#[test]
fn parses_basic_entries() {
    let po =
        parse_po("msgid \"Send\"\nmsgstr \"发送\"\n\nmsgid \"Stop\"\nmsgstr \"停止\"\n").expect("parses");
    assert_eq!(po.entries.len(), 2);
    assert_eq!(po.entries[0].msgid, "Send");
    assert_eq!(po.entries[0].msgstr, vec!["发送"]);
    assert_eq!(po.entries[1].msgid, "Stop");
}

#[test]
fn parses_msgctxt() {
    let po = parse_po("msgctxt \"menu\"\nmsgid \"Close\"\nmsgstr \"关闭\"\n").expect("parses");
    assert_eq!(po.entries[0].msgctxt.as_deref(), Some("menu"));
    assert_eq!(po.entries[0].msgstr, vec!["关闭"]);
}

#[test]
fn parses_plural_forms() {
    let src = "msgid \"file\"\nmsgid_plural \"files\"\nmsgstr[0] \"文件\"\nmsgstr[1] \"个文件\"\n";
    let po = parse_po(src).expect("parses");
    assert_eq!(po.entries[0].msgid_plural.as_deref(), Some("files"));
    assert_eq!(po.entries[0].msgstr, vec!["文件", "个文件"]);
    let cat = Catalog::from_po(&po);
    assert_eq!(cat.get_plural(None, "file", 1), Some("文件"));
    assert_eq!(cat.get_plural(None, "file", 5), Some("个文件"));
}

#[test]
fn parses_multiline_continuations() {
    let src = "msgid \"multi\"\nmsgstr \"\"\n\"line1\\n\"\n\"line2\"\n";
    let po = parse_po(src).expect("parses");
    assert_eq!(po.entries[0].msgstr, vec!["line1\nline2"]);
}

#[test]
fn parses_c_escapes() {
    let src = "msgid \"a\"\nmsgstr \"tab:\\tquote:\\\"nl:\\nslash:\\\\\"\n";
    let po = parse_po(src).expect("parses");
    assert_eq!(po.entries[0].msgstr, vec!["tab:\tquote:\"nl:\nslash:\\"]);
}

#[test]
fn fuzzy_entries_are_ignored_by_catalog() {
    let src = "#, fuzzy\nmsgid \"Undo\"\nmsgstr \"撤销\"\n\nmsgid \"Close\"\nmsgstr \"关闭\"\n";
    let po = parse_po(src).expect("parses");
    assert!(po.entries[0].fuzzy);
    assert!(!po.entries[1].fuzzy);
    let cat = Catalog::from_po(&po);
    assert_eq!(cat.get(None, "Undo"), None);
    assert_eq!(cat.get(None, "Close"), Some("关闭"));
}

#[test]
fn parses_header_entry() {
    let src = common::sample_po("de-DE", "Senden", "Einstellungen");
    let po = parse_po(&src).expect("parses");
    assert_eq!(po.header.get("Language").map(String::as_str), Some("de-DE"));
    assert_eq!(
        po.header.get("Content-Type").map(String::as_str),
        Some("text/plain; charset=UTF-8")
    );
    assert_eq!(
        po.header.get("Plural-Forms").map(String::as_str),
        Some("nplurals=1; plural=0;")
    );
    // Header entry is not a translation.
    let cat = Catalog::from_po(&po);
    assert_eq!(cat.len(), 2);
}

#[test]
fn empty_msgstr_is_untranslated() {
    let src = "msgid \"Send\"\nmsgstr \"\"\n";
    let po = parse_po(src).expect("parses");
    let cat = Catalog::from_po(&po);
    assert_eq!(cat.get(None, "Send"), None);
}

#[test]
fn syntax_error_carries_line_number() {
    let err = parse_po("msgid \"a\"\nmsgstr \"b\"\ngarbage line\n").expect_err("must fail");
    match &err {
        I18nError::Parse { line, .. } => assert_eq!(*line, 3),
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(
        err.code(),
        oa_core::error::ErrorCode::new(oa_core::error::ErrorDomain::I18n, 1)
    );
}

#[test]
fn unterminated_string_reports_line() {
    let err = parse_po("msgid \"ok\"\n\nmsgid \"oops\n").expect_err("must fail");
    match err {
        I18nError::Parse { line, .. } => assert_eq!(line, 3),
        other => panic!("unexpected error: {other:?}"),
    }
}
