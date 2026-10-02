//! Language pack (.oalang) tests: install, validation, uninstall.

#![allow(clippy::expect_used, dead_code, unreachable_pub)]

mod common;

use oa_core::error::HasErrorCode;
use oa_i18n::{I18n, I18nError, pack::read_pack};

fn current_version_req() -> String {
    // Matches the running crate version (workspace version 0.1.x).
    "^0.1".to_string()
}

fn setup() -> (tempfile::TempDir, I18n, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let packs = dir.path().join("packs");
    let i18n = I18n::new(dir.path().join("languages"));
    (dir, i18n, packs)
}

#[test]
fn install_valid_pack_and_switch() {
    let (_d, i18n, packs) = setup();
    let po = common::sample_po("de-DE", "Senden", "Einstellungen");
    let pack = common::write_pack(
        &packs,
        "de-DE.oalang",
        &common::build_pack("de-DE", "1.0.0", &current_version_req(), &po),
    );
    let info = i18n.install_pack(&pack).expect("install");
    assert_eq!(info.locale, "de-DE");
    assert!(!info.builtin);
    assert_eq!(info.version.as_deref(), Some("1.0.0"));
    i18n.set_locale("de-DE").expect("switch to installed pack");
    assert_eq!(i18n.tr("Send"), "Senden");
    // Falls back to en-US (identity) for entries the pack lacks.
    assert_eq!(i18n.tr("Quit"), "Quit");
    // The installed language shows up in the list after the built-ins.
    let langs = i18n.available();
    assert_eq!(langs.last().map(|l| l.locale.as_str()), Some("de-DE"));
    // Uninstall removes it and resets the locale.
    i18n.uninstall("de-DE").expect("uninstall");
    assert_eq!(i18n.locale(), "en-US");
    assert!(i18n.set_locale("de-DE").is_err());
}

#[test]
fn zipslip_pack_is_rejected() {
    let (_d, i18n, packs) = setup();
    let pack = common::write_pack(&packs, "evil.oalang", &common::build_zipslip_pack("xx-XX"));
    let err = i18n.install_pack(&pack).expect_err("must reject");
    assert!(matches!(err, I18nError::InvalidPack(_)), "got {err:?}");
    // Nothing was written outside/inside the languages dir.
    assert!(!packs.join("..").join("evil.txt").exists());
}

#[test]
fn incompatible_app_version_is_rejected() {
    let (_d, i18n, packs) = setup();
    let po = common::sample_po("fr-FR", "Envoyer", "Paramètres");
    let pack = common::write_pack(
        &packs,
        "fr.oalang",
        &common::build_pack("fr-FR", "1.0.0", ">=99.0", &po),
    );
    let err = i18n.install_pack(&pack).expect_err("must reject");
    match &err {
        I18nError::Incompatible { required, .. } => assert_eq!(required, ">=99.0"),
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(
        err.code(),
        oa_core::error::ErrorCode::new(oa_core::error::ErrorDomain::I18n, 5)
    );
}

#[test]
fn reinstall_with_lower_or_equal_version_is_rejected() {
    let (_d, i18n, packs) = setup();
    let po = common::sample_po("it-IT", "Invia", "Impostazioni");
    let v2 = common::build_pack("it-IT", "2.0.0", &current_version_req(), &po);
    let v1 = common::build_pack("it-IT", "1.0.0", &current_version_req(), &po);
    common::write_pack(&packs, "new.oalang", &v2);
    let old_pack = common::write_pack(&packs, "old.oalang", &v1);
    i18n.install_pack(&packs.join("new.oalang")).expect("install v2");
    let err = i18n.install_pack(&old_pack).expect_err("must reject downgrade");
    assert!(matches!(err, I18nError::AlreadyInstalled(_)), "got {err:?}");
    // A newer version still installs.
    let v3 = common::write_pack(
        &packs,
        "newer.oalang",
        &common::build_pack("it-IT", "3.0.0", &current_version_req(), &po),
    );
    i18n.install_pack(&v3).expect("upgrade to v3");
}

#[test]
fn uninstall_builtin_is_rejected() {
    let (_d, i18n, _packs) = setup();
    let err = i18n.uninstall("zh-CN").expect_err("builtin is locked");
    assert!(matches!(err, I18nError::BuiltinLocked(_)), "got {err:?}");
    assert_eq!(
        err.code(),
        oa_core::error::ErrorCode::new(oa_core::error::ErrorDomain::I18n, 8)
    );
    assert!(i18n.uninstall("en-US").is_err());
}

#[test]
fn read_pack_validates_structure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = common::write_pack(
        dir.path(),
        "missing.oalang",
        &common::build_missing_po_pack("nl-NL"),
    );
    let err = read_pack(&missing).expect_err("must reject");
    assert!(matches!(err, I18nError::InvalidPack(_)), "got {err:?}");

    let po = common::sample_po("nl-NL", "Verstuur", "Instellingen");
    let good = common::write_pack(
        dir.path(),
        "good.oalang",
        &common::build_pack("nl-NL", "0.1.0", &current_version_req(), &po),
    );
    let (manifest, file) = read_pack(&good).expect("read");
    assert_eq!(manifest.locale, "nl-NL");
    assert_eq!(manifest.authors, vec!["tester".to_string()]);
    assert_eq!(file.entries.len(), 3); // header + 2 entries
}

#[test]
fn installed_pack_survives_restart() {
    let (dir, i18n, packs) = setup();
    let po = common::sample_po("es-ES", "Enviar", "Ajustes");
    let pack = common::write_pack(
        &packs,
        "es.oalang",
        &common::build_pack("es-ES", "1.0.0", &current_version_req(), &po),
    );
    i18n.install_pack(&pack).expect("install");
    // Simulate an app restart: a fresh I18n over the same languages dir.
    let reopened = I18n::new(dir.path().join("languages"));
    reopened.set_locale("es-ES").expect("switch after restart");
    assert_eq!(reopened.tr("Send"), "Enviar");
}

#[test]
fn a_locale_that_is_not_a_folder_name_is_rejected() {
    let (_d, i18n, packs) = setup();
    let po = common::sample_po("de-DE", "Senden", "Einstellungen");
    for (i, locale) in ["de/../../evil", r"C:\Windows", "de DE"].into_iter().enumerate() {
        let pack = common::write_pack(
            &packs,
            &format!("bad{i}.oalang"),
            &common::build_pack(locale, "1.0.0", &current_version_req(), &po),
        );
        let err = i18n.install_pack(&pack).expect_err(locale);
        assert!(matches!(err, I18nError::InvalidPack(_)), "{locale}: {err:?}");
    }
}

/// `\evil.txt` joins to the root of the drive on Windows; a drive-qualified name is no better.
#[test]
fn rooted_and_drive_qualified_entries_are_rejected() {
    for evil in [r"\evil.txt", "C:evil.txt", r"messages\..\..\evil.txt"] {
        let (_d, i18n, packs) = setup();
        let pack = common::write_pack(
            &packs,
            "evil.oalang",
            &common::build_zipslip_pack_named("xx-XX", evil),
        );
        let err = i18n.install_pack(&pack).expect_err("must reject");
        assert!(matches!(err, I18nError::InvalidPack(_)), "{evil}: got {err:?}");
    }
}
