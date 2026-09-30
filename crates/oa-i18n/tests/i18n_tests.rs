//! I18n runtime tests: fallback chain, locale handling, revision counter.

#![allow(clippy::expect_used, dead_code, unreachable_pub)]

mod common;

use oa_i18n::{Catalog, I18n, normalize_locale, po::parse_po};

fn temp_i18n() -> (tempfile::TempDir, I18n) {
    let dir = tempfile::tempdir().expect("tempdir");
    let i18n = I18n::new(dir.path().join("languages"));
    (dir, i18n)
}

#[test]
fn fallback_chain_builtin_then_msgid() {
    let (_d, i18n) = temp_i18n();
    // Default locale is en-US: identity fallback.
    assert_eq!(i18n.tr("Send"), "Send");
    i18n.set_locale("zh-CN").expect("zh-CN exists");
    assert_eq!(i18n.tr("Send"), "发送");
    assert_eq!(i18n.tr("Settings"), "设置");
    // Unknown msgid falls back to the source text.
    assert_eq!(i18n.tr("No such key"), "No such key");
    // trc with a context that has no entry also falls back.
    assert_eq!(i18n.trc("menu", "Send"), "发送");
}

#[test]
fn builtin_catalog_is_usable_via_i18n() {
    let (_d, i18n) = temp_i18n();
    i18n.set_locale("zh-CN").expect("switch");
    assert_eq!(i18n.tr("Send"), "发送");
}

#[test]
fn available_lists_builtins_first() {
    let (_d, i18n) = temp_i18n();
    let langs = i18n.available();
    assert!(langs.len() >= 2);
    assert_eq!(langs[0].locale, "zh-CN");
    assert!(langs[0].builtin);
    assert_eq!(langs[1].locale, "en-US");
    assert!(langs[1].builtin);
}

#[test]
fn set_locale_system_and_unknown() {
    let (_d, i18n) = temp_i18n();
    i18n.set_locale("system").expect("system always resolves");
    assert!(!i18n.locale().is_empty());
    let err = i18n.set_locale("xx-YY").expect_err("unknown locale");
    assert!(matches!(err, oa_i18n::I18nError::UnknownLocale(_)));
}

#[test]
fn revision_increments_on_switch() {
    let (_d, i18n) = temp_i18n();
    let r0 = i18n.revision();
    i18n.set_locale("zh-CN").expect("switch");
    let r1 = i18n.revision();
    assert_eq!(r1, r0 + 1);
    // Setting the same locale again does not bump the revision.
    i18n.set_locale("zh-CN").expect("same locale");
    assert_eq!(i18n.revision(), r1);
}

#[test]
fn normalize_locale_variants() {
    assert_eq!(normalize_locale("zh_CN.UTF-8"), "zh-CN");
    assert_eq!(normalize_locale("en"), "en-US");
    assert_eq!(normalize_locale("zh-hans"), "zh-CN");
    assert_eq!(normalize_locale("zh-Hans-CN"), "zh-CN");
    assert_eq!(normalize_locale("zh_TW"), "zh-TW");
    assert_eq!(normalize_locale("en-US"), "en-US");
    assert_eq!(normalize_locale("ja_JP"), "ja-JP");
    assert_eq!(normalize_locale("C"), "en-US");
    assert_eq!(normalize_locale(""), "");
    // Non-ASCII subtags from a pack's manifest must not panic (4 bytes, 2 characters).
    assert_eq!(normalize_locale("éé"), "éé-XX");
    assert_eq!(normalize_locale("xx-éé"), "xx-éé");
}

#[test]
fn plural_fallback_uses_source_forms() {
    let (_d, i18n) = temp_i18n();
    assert_eq!(i18n.trn("file", "files", 1), "file");
    assert_eq!(i18n.trn("file", "files", 3), "files");
}

#[test]
fn catalog_from_po_skips_fuzzy_and_empty() {
    let po = parse_po(
        "#, fuzzy\nmsgid \"A\"\nmsgstr \"a\"\n\nmsgid \"B\"\nmsgstr \"\"\n\nmsgid \"C\"\nmsgstr \"c\"\n",
    )
    .expect("parses");
    let cat = Catalog::from_po(&po);
    assert_eq!(cat.len(), 1);
    assert!(!cat.is_empty());
    assert_eq!(cat.get(None, "C"), Some("c"));
}

#[test]
fn japanese_and_korean_are_built_in_and_complete() {
    let (_dir, i18n) = temp_i18n();
    let langs: Vec<String> = i18n.available().into_iter().map(|l| l.locale).collect();
    assert_eq!(&langs[..4], ["zh-CN", "en-US", "ja-JP", "ko-KR"]);
    for (locale, saved, settings) in [
        ("ja-JP", "保存しました", "設定"),
        ("ko-KR", "저장했습니다", "설정"),
        ("zh-CN", "已保存", "设置"),
    ] {
        i18n.set_locale(locale).unwrap();
        assert_eq!(i18n.tr("Saved"), saved, "{locale}");
        assert_eq!(i18n.tr("Settings"), settings, "{locale}");
        let info = i18n.available().into_iter().find(|l| l.locale == locale).unwrap();
        assert!(info.completeness > 0.99, "{locale} is {}", info.completeness);
    }
    assert_eq!(normalize_locale("ja"), "ja-JP");
    assert_eq!(normalize_locale("ko_KR.UTF-8"), "ko-KR");
}
