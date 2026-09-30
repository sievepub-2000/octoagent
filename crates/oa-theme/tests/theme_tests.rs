//! Integration tests for the theme engine: builtins, opacity, packs, contrast.

use std::io::Write;
use std::path::{Path, PathBuf};

use oa_core::error::HasErrorCode;
use oa_theme::contrast::{composite, contrast_ratio, relative_luminance, validate};
use oa_theme::{BUILTIN_IDS, ResolvedTheme, Rgba, ThemeError, ThemeRegistry, system_theme_id};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn build_theme_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    for (name, data) in entries {
        let _ = zip.start_file(*name, options);
        let _ = zip.write_all(data);
    }
    zip.finish().map(|z| z.into_inner()).unwrap_or_default()
}

fn write_pack(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    let _ = std::fs::write(&p, bytes);
    p
}

const OCEAN_TOML: &str = concat!(
    "[meta]\n",
    "id = \"com.example.ocean\"\n",
    "name = \"Ocean\"\n",
    "author = \"tester\"\n",
    "version = \"1.0.0\"\n",
    "base = \"glass-dark\"\n",
    "app_version = \">=0.1\"\n",
    "license = \"MIT\"\n",
    "\n",
    "[color]\n",
    "\"accent.default\" = \"#4CC2FF\"\n",
);

fn ocean_pack() -> Vec<u8> {
    build_theme_zip(&[("theme.toml", OCEAN_TOML.as_bytes())])
}

fn registry_in(tmp: &Path) -> ThemeRegistry {
    ThemeRegistry::new(tmp.join("themes"))
}

// ── Rgba ────────────────────────────────────────────────────────────────

#[test]
fn rgba_parse_three_formats() {
    assert_eq!(
        Rgba::parse("#ABC").expect("short"),
        Rgba {
            r: 0xAA,
            g: 0xBB,
            b: 0xCC,
            a: 255
        }
    );
    assert_eq!(
        Rgba::parse("#f5a623").expect("rgb"),
        Rgba {
            r: 0xF5,
            g: 0xA6,
            b: 0x23,
            a: 255
        }
    );
    assert_eq!(
        Rgba::parse("#0F1522B3").expect("rgba"),
        Rgba {
            r: 0x0F,
            g: 0x15,
            b: 0x22,
            a: 0xB3
        }
    );
}

#[test]
fn rgba_parse_errors() {
    // "中中" is six bytes: it used to be sliced mid-character (panic) instead of rejected.
    for bad in ["", "#", "#12345", "#GGGGGG", "#1234567", "hello", "#中中", "中ab"] {
        assert!(Rgba::parse(bad).is_err(), "should reject '{bad}'");
    }
}

#[test]
fn rgba_to_hex_and_with_alpha() {
    let c = Rgba {
        r: 0x0F,
        g: 0x15,
        b: 0x22,
        a: 0xB3,
    };
    assert_eq!(c.to_hex(), "#0f1522b3");
    assert_eq!(
        c.with_alpha(0xFF),
        Rgba {
            r: 0x0F,
            g: 0x15,
            b: 0x22,
            a: 0xFF
        }
    );
}

// ── Builtins / resolve ──────────────────────────────────────────────────

#[test]
fn all_builtin_themes_resolve() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let reg = registry_in(tmp.path());
    for id in BUILTIN_IDS {
        let t = reg.resolve(id, 30, false).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!(t.id, id);
        assert!(!t.name.is_empty());
    }
}

#[test]
fn builtin_themes_pass_contrast_at_30_percent() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let reg = registry_in(tmp.path());
    for id in BUILTIN_IDS {
        let t = reg.resolve(id, 30, false).expect("resolve");
        let issues = validate(&t);
        let bad: Vec<_> = issues.iter().filter(|i| i.token == "text.primary").collect();
        assert!(bad.is_empty(), "{id} text.primary failed: {bad:?}");
    }
}

#[test]
fn list_order_builtins_first() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let reg = registry_in(tmp.path());
    let metas = reg.list();
    assert_eq!(metas.len(), BUILTIN_IDS.len());
    let ids: Vec<&str> = metas.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, BUILTIN_IDS);
    assert!(metas.iter().all(|m| m.builtin));
}

#[test]
fn unknown_theme_errors() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let reg = registry_in(tmp.path());
    let e = reg.resolve("nope", 0, false).expect_err("should fail");
    assert!(matches!(e, ThemeError::UnknownTheme(_)));
    assert_eq!(e.code().number, 8);
}

// ── Opacity ─────────────────────────────────────────────────────────────

#[test]
fn opacity_zero_is_opaque_hundred_is_clear() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let reg = registry_in(tmp.path());
    let t0 = reg.resolve("glass-dark", 0, false).expect("resolve 0");
    assert_eq!(t0.surface_glass.a, 255);
    assert!((t0.glass_opacity - 1.0).abs() < 1e-6);
    let t100 = reg.resolve("glass-dark", 100, false).expect("resolve 100");
    assert_eq!(t100.surface_glass.a, 0);
    assert!(t100.glass_opacity.abs() < 1e-6);
    let t30 = reg.resolve("glass-dark", 30, false).expect("resolve 30");
    assert_eq!(t30.surface_glass.a, 178); // round(0.7 * 255) = 178
}

#[test]
fn follow_theme_uses_declared_values() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let reg = registry_in(tmp.path());
    let t = reg.resolve("glass-light", 90, true).expect("resolve");
    // glass-light declares glass_opacity = 0.66
    assert!((t.glass_opacity - 0.66).abs() < 1e-6, "got {}", t.glass_opacity);
    assert_eq!(t.surface_glass.a, (0.66f64 * 255.0).round() as u8);
}

#[test]
fn solid_theme_becomes_glass_when_transparent() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let reg = registry_in(tmp.path());
    let solid = reg.resolve("solid-dark", 0, false).expect("resolve");
    assert!(!solid.is_glass);
    assert_eq!(solid.surface_glass.a, 255);
    let glassy = reg.resolve("solid-dark", 50, false).expect("resolve");
    assert!(glassy.is_glass, "raising transparency must flip is_glass");
    assert_eq!(glassy.surface_glass.a, 128);
}

// ── Third-party packs ───────────────────────────────────────────────────

#[test]
fn third_party_inherits_base_and_overrides() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let mut reg = registry_in(tmp.path());
    let pack = write_pack(tmp.path(), "ocean.octheme", &ocean_pack());
    let meta = reg.install(&pack).expect("install");
    assert_eq!(meta.id, "com.example.ocean");
    assert!(!meta.builtin);
    let base = reg.resolve("glass-dark", 30, false).expect("base");
    let ocean = reg.resolve("com.example.ocean", 30, false).expect("resolve pack");
    assert_eq!(ocean.accent, Rgba::parse("#4CC2FF").expect("hex"));
    assert_eq!(ocean.text_primary, base.text_primary); // inherited
    assert_eq!(ocean.tile_word, base.tile_word); // inherited
    let metas = reg.list();
    assert_eq!(metas.len(), BUILTIN_IDS.len() + 1);
    assert_eq!(metas.last().expect("last").id, "com.example.ocean");
}

#[test]
fn zipslip_pack_is_rejected() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let mut reg = registry_in(tmp.path());
    let bytes = build_theme_zip(&[
        ("theme.toml", OCEAN_TOML.as_bytes()),
        ("../evil.txt", b"pwned".as_slice()),
    ]);
    let pack = write_pack(tmp.path(), "evil.octheme", &bytes);
    let e = reg.install(&pack).expect_err("must reject zip-slip");
    assert!(matches!(e, ThemeError::InvalidPack(_)), "got {e:?}");
    assert!(!tmp.path().join("evil.txt").exists());
}

#[test]
fn low_contrast_pack_is_rejected() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let mut reg = registry_in(tmp.path());
    let toml = OCEAN_TOML.replace(
        "\"accent.default\" = \"#4CC2FF\"",
        "\"text.primary\" = \"#303640\"",
    );
    let bytes = build_theme_zip(&[("theme.toml", toml.as_bytes())]);
    let pack = write_pack(tmp.path(), "muddy.octheme", &bytes);
    let e = reg.install(&pack).expect_err("must reject low contrast");
    match e {
        ThemeError::ContrastFailed { token, ratio } => {
            assert_eq!(token, "text.primary");
            assert!(ratio < 4.5, "ratio {ratio} should be below 4.5");
        }
        other => panic!("expected ContrastFailed, got {other:?}"),
    }
}

#[test]
fn uninstall_builtin_is_refused() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let mut reg = registry_in(tmp.path());
    let e = reg.uninstall("glass-dark").expect_err("builtin must be locked");
    assert!(matches!(e, ThemeError::BuiltinLocked(_)));
}

#[test]
fn uninstall_installed_removes_it() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let mut reg = registry_in(tmp.path());
    let pack = write_pack(tmp.path(), "ocean.octheme", &ocean_pack());
    reg.install(&pack).expect("install");
    assert!(tmp.path().join("themes").join("com.example.ocean").is_dir());
    reg.uninstall("com.example.ocean").expect("uninstall");
    assert!(!tmp.path().join("themes").join("com.example.ocean").exists());
    assert!(reg.resolve("com.example.ocean", 30, false).is_err());
}

#[test]
fn export_builtin_is_locked_but_pack_is_valid() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let mut reg = registry_in(tmp.path());
    let out = tmp.path().join("exported.octheme");
    reg.export("glass-dark", &out).expect("export");
    // The exported archive is a valid theme.toml that resolves standalone.
    let bytes = std::fs::read(&out).expect("read exported archive");
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("open zip");
    let raw = oa_theme::pack::read_zip_entry(&mut archive, "theme.toml")
        .expect("read entry")
        .expect("theme.toml present");
    let text = String::from_utf8(raw).expect("utf-8 toml");
    let file = oa_theme::ThemeToml::from_toml(&text).expect("parse exported toml");
    let resolved = file.resolve().expect("resolve exported theme");
    assert_eq!(resolved.id, "glass-dark");
    // Installing a pack whose id shadows a builtin is refused.
    let e = reg.install(&out).expect_err("builtin id must be locked");
    assert!(
        matches!(e, ThemeError::BuiltinLocked(_) | ThemeError::InvalidPack(_)),
        "got {e:?}"
    );
}

#[test]
fn export_pack_roundtrips_through_registry() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let mut reg = registry_in(tmp.path());
    let pack = write_pack(tmp.path(), "ocean.octheme", &ocean_pack());
    reg.install(&pack).expect("install");
    let out = tmp.path().join("ocean-export.octheme");
    reg.export("com.example.ocean", &out).expect("export");

    let tmp2 = tempfile::tempdir().expect("tmpdir2");
    let mut reg2 = registry_in(tmp2.path());
    let meta = reg2.install(&out).expect("install exported pack");
    assert_eq!(meta.id, "com.example.ocean");
    let t = reg2.resolve("com.example.ocean", 30, false).expect("resolve");
    assert_eq!(t.accent, Rgba::parse("#4CC2FF").expect("hex"));
}

#[test]
fn same_version_reinstall_is_already_installed() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let mut reg = registry_in(tmp.path());
    let pack = write_pack(tmp.path(), "ocean.octheme", &ocean_pack());
    reg.install(&pack).expect("first install");
    let e = reg.install(&pack).expect_err("same version must not overwrite");
    assert!(matches!(e, ThemeError::AlreadyInstalled(_)), "got {e:?}");
    let newer = OCEAN_TOML.replace("version = \"1.0.0\"", "version = \"1.1.0\"");
    let bytes = build_theme_zip(&[("theme.toml", newer.as_bytes())]);
    let pack2 = write_pack(tmp.path(), "ocean2.octheme", &bytes);
    let meta = reg.install(&pack2).expect("higher version overwrites");
    assert_eq!(meta.version, "1.1.0");
}

#[test]
fn broken_installed_pack_is_skipped_with_warn() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let dir = tmp.path().join("themes").join("com.broken.theme");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("theme.toml"), "this is not = valid toml").expect("write");
    let reg = registry_in(tmp.path());
    // broken pack skipped: only the five builtins remain listed
    assert_eq!(reg.list().len(), BUILTIN_IDS.len());
}

#[test]
fn incompatible_app_version_is_rejected() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let mut reg = registry_in(tmp.path());
    let toml = OCEAN_TOML.replace("app_version = \">=0.1\"", "app_version = \"<0.1\"");
    let bytes = build_theme_zip(&[("theme.toml", toml.as_bytes())]);
    let pack = write_pack(tmp.path(), "old.octheme", &bytes);
    let e = reg.install(&pack).expect_err("must reject incompatible");
    assert!(matches!(e, ThemeError::Incompatible { .. }), "got {e:?}");
}

// ── Contrast math ───────────────────────────────────────────────────────

#[test]
fn contrast_math_matches_wcag() {
    let black = Rgba::parse("#000000").expect("black");
    let white = Rgba::parse("#FFFFFF").expect("white");
    assert!(relative_luminance(black) < 1e-9);
    assert!((relative_luminance(white) - 1.0).abs() < 1e-9);
    let r = contrast_ratio(white, black);
    assert!((r - 21.0).abs() < 0.01, "white/black ratio {r}");
    assert!((contrast_ratio(black, white) - r).abs() < 1e-9, "symmetric");
}

#[test]
fn composite_blends_by_alpha() {
    let half = Rgba {
        r: 255,
        g: 0,
        b: 0,
        a: 128,
    };
    let bottom = Rgba::parse("#000000").expect("black");
    let c = composite(half, bottom);
    assert_eq!(c.a, 255, "opaque bottom keeps full alpha");
    assert!((i32::from(c.r) - 128).abs() <= 1, "r = {}", c.r);
    let transparent = Rgba {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    let c2 = composite(half, transparent);
    assert_eq!(c2.a, 128, "empty bottom keeps source alpha");
    let opaque = Rgba {
        r: 10,
        g: 20,
        b: 30,
        a: 255,
    };
    assert_eq!(composite(opaque, bottom), opaque);
}

#[test]
fn validate_flags_low_contrast_text() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let reg = registry_in(tmp.path());
    let mut t: ResolvedTheme = reg.resolve("glass-dark", 95, false).expect("resolve");
    t.text_primary = Rgba::parse("#404040").expect("grey");
    let issues = validate(&t);
    assert!(issues.iter().any(|i| i.token == "text.primary" && i.ratio < 4.5));
}

#[test]
fn system_theme_id_maps_to_glass() {
    assert_eq!(system_theme_id(true), "glass-dark");
    assert_eq!(system_theme_id(false), "glass-light");
}

/// A pack entry named `\evil.txt` joins to the root of the drive on Windows: it must be refused,
/// and nothing may be written outside the themes folder.
#[test]
fn a_pack_cannot_write_outside_its_folder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut reg = registry_in(tmp.path());
    for evil in [r"\evil.txt", "/evil.txt", "C:evil.txt", r"a\..\..\evil.txt"] {
        let bytes = build_theme_zip(&[("theme.toml", OCEAN_TOML.as_bytes()), (evil, b"x")]);
        let pack = write_pack(tmp.path(), "evil.octheme", &bytes);
        assert!(reg.install(&pack).is_err(), "{evil} must be refused");
    }
}
