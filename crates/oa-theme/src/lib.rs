//! OctoAgent theme engine: design tokens, built-in themes, opacity override,
//! .octheme packs, contrast validation (§6.12).
//!
//! The registry owns the five built-in themes (compiled in from `themes/*.toml`)
//! plus installed packs under `themes_dir`. [`ThemeRegistry::resolve`] applies
//! the user transparency preference and produces a [`ResolvedTheme`] that
//! `oa-ui` writes into the Slint `Theme` global.

pub mod contrast;
mod error;
pub mod pack;
mod spec;
mod tomlfmt;

pub use error::ThemeError;
pub use spec::{BackdropKind, ResolvedTheme, Rgba, ThemeMeta};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use oa_core::error::HasErrorCode;
use tracing::warn;

use crate::tomlfmt::ThemeFile;

/// Built-in theme ids, in listing order (§6.12.1).
pub const BUILTIN_IDS: [&str; 5] = [
    "glass-dark",
    "glass-light",
    "solid-dark",
    "solid-light",
    "high-contrast",
];

const GLASS_DARK_TOML: &str = include_str!("../themes/glass-dark.toml");
const GLASS_LIGHT_TOML: &str = include_str!("../themes/glass-light.toml");
const SOLID_DARK_TOML: &str = include_str!("../themes/solid-dark.toml");
const SOLID_LIGHT_TOML: &str = include_str!("../themes/solid-light.toml");
const HIGH_CONTRAST_TOML: &str = include_str!("../themes/high-contrast.toml");

/// Parsed built-in theme files (compiled into the binary).
fn builtin_files() -> Vec<ThemeFile> {
    let raws = [
        GLASS_DARK_TOML,
        GLASS_LIGHT_TOML,
        SOLID_DARK_TOML,
        SOLID_LIGHT_TOML,
        HIGH_CONTRAST_TOML,
    ];
    raws.iter()
        .filter_map(|t| toml::from_str::<ThemeFile>(t).ok())
        .collect()
}

/// The built-in themes as files for the themes folder (`builtin/<id>.toml`), to be written with
/// `oa_core::defaults::sync` so the user can edit them.
#[must_use]
pub fn builtin_sources() -> Vec<(String, String)> {
    let raws = [
        GLASS_DARK_TOML,
        GLASS_LIGHT_TOML,
        SOLID_DARK_TOML,
        SOLID_LIGHT_TOML,
        HIGH_CONTRAST_TOML,
    ];
    BUILTIN_IDS
        .iter()
        .zip(raws)
        .map(|(id, text)| (format!("builtin/{id}.toml"), text.to_owned()))
        .collect()
}

/// An installed third-party theme directory.
struct Installed {
    file: ThemeFile,
    dir: PathBuf,
}

/// Registry of built-in and installed themes.
pub struct ThemeRegistry {
    themes_dir: PathBuf,
    builtins: Vec<ThemeFile>,
    installed: Vec<Installed>,
}

impl ThemeRegistry {
    /// Load built-ins and scan `themes_dir` for installed packs. Broken packs
    /// are logged with `warn` and skipped (never fatal).
    pub fn new(themes_dir: std::path::PathBuf) -> ThemeRegistry {
        let mut builtins = builtin_files();
        // The editable copies in themes\builtin (layout decision 2026-10-01): a copy that parses,
        // keeps its id and passes the same checks replaces the compiled one.
        for b in &mut builtins {
            let Some(id) = b.meta.as_ref().map(|m| m.id.clone()) else { continue };
            let path = themes_dir.join("builtin").join(format!("{id}.toml"));
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            match toml::from_str::<ThemeFile>(text.trim_start_matches('\u{feff}')) {
                Ok(edited) if edited.meta.as_ref().is_some_and(|m| m.id == id) && edited.clone().resolve().is_ok() => {
                    *b = edited;
                }
                Ok(_) => tracing::warn!(file = %path.display(), "ignoring an edited built-in theme: wrong id or invalid values"),
                Err(e) => tracing::warn!(file = %path.display(), error = %e, "ignoring a broken edited built-in theme"),
            }
        }
        let mut reg = ThemeRegistry {
            themes_dir,
            builtins,
            installed: Vec::new(),
        };
        reg.scan_installed();
        reg
    }

    /// List all themes: built-ins first (glass-dark, glass-light, solid-dark,
    /// solid-light, high-contrast), then installed packs.
    pub fn list(&self) -> Vec<ThemeMeta> {
        let mut out = Vec::with_capacity(self.builtins.len() + self.installed.len());
        for b in &self.builtins {
            let mut m = b.meta_of();
            m.builtin = true;
            out.push(m);
        }
        for inst in &self.installed {
            let mut m = inst.file.meta_of();
            m.builtin = false;
            let preview = inst.dir.join("preview.png");
            m.preview_png = preview.is_file().then_some(preview);
            out.push(m);
        }
        out
    }

    /// Resolve a theme and apply the user transparency preference.
    ///
    /// `user_transparency_percent` (0 = opaque, 100 = most transparent) maps to
    /// `glass_opacity = 1 - p/100`, and `surface_glass.alpha` is set to
    /// `round(glass_opacity * 255)`. With `follow_theme = true` the theme's own
    /// declared values are kept instead. This applies to **every** theme,
    /// including third-party and solid ones (raising transparency on a solid
    /// theme makes it glass: `is_glass` becomes true).
    pub fn resolve(
        &self,
        id: &str,
        user_transparency_percent: u8,
        follow_theme: bool,
    ) -> Result<ResolvedTheme, ThemeError> {
        let file = self
            .find_file(id)
            .ok_or_else(|| ThemeError::UnknownTheme(id.to_string()))?;
        let mut merged = file.clone();
        if let Some(base_id) = merged
            .meta
            .as_ref()
            .map(|m| m.base.clone())
            .filter(|b| !b.is_empty())
        {
            let base = self
                .builtins
                .iter()
                .find(|b| b.meta.as_ref().is_some_and(|m| m.id == base_id))
                .ok_or_else(|| ThemeError::InvalidPack(format!("unknown base theme '{base_id}'")))?;
            merged.overlay_onto(base);
            // Keep the pack's own identity, not the base's.
            if let (Some(pack_meta), Some(base_meta)) = (file.meta.as_ref(), base.meta.as_ref()) {
                merged.meta = Some(tomlfmt::MetaSection {
                    id: pack_meta.id.clone(),
                    name: pack_meta.name.clone(),
                    author: pack_meta.author.clone(),
                    version: pack_meta.version.clone(),
                    base: base_meta.id.clone(),
                    app_version: pack_meta.app_version.clone(),
                    license: pack_meta.license.clone(),
                    dark: base_meta.dark,
                    is_glass: base_meta.is_glass,
                });
            }
        }
        let mut theme = merged.resolve()?;
        if follow_theme {
            // Theme-declared values win; keep alpha in sync with declared opacity.
            let a = (f64::from(theme.glass_opacity.clamp(0.0, 1.0)) * 255.0).round() as u8;
            theme.surface_glass = theme.surface_glass.with_alpha(a);
        } else {
            let p = f64::from(user_transparency_percent.min(100));
            let opacity = (1.0 - p / 100.0) as f32;
            theme.glass_opacity = opacity;
            let a = (f64::from(opacity) * 255.0).round() as u8;
            theme.surface_glass = theme.surface_glass.with_alpha(a);
            if a < 255 {
                theme.is_glass = true;
            }
        }
        Ok(theme)
    }

    /// Validate and install a `.octheme` pack into `themes_dir/<id>/`.
    ///
    /// Rejects: bad structure, incompatible app version, zip-slip, oversized
    /// archives, unknown `base`, and themes whose `text.primary` fails the
    /// contrast gate. A same-id pack is only overwritten by a higher version.
    pub fn install(&mut self, pack: &std::path::Path) -> Result<ThemeMeta, ThemeError> {
        let file = pack::read_pack(pack)?;
        pack::validate_structure(&file)?;
        let meta = file
            .meta
            .as_ref()
            .ok_or_else(|| ThemeError::InvalidPack("missing [meta] section".to_string()))?;
        let id = meta.id.clone();

        // Resolve against the base and run the contrast gate before touching disk.
        let mut merged = file.clone();
        if !meta.base.is_empty() {
            let base = self
                .builtins
                .iter()
                .find(|b| b.meta.as_ref().is_some_and(|m| m.id == meta.base))
                .ok_or_else(|| ThemeError::InvalidPack(format!("unknown base theme '{}'", meta.base)))?;
            merged.overlay_onto(base);
        }
        let resolved = merged.resolve()?;
        let issues = contrast::validate(&resolved);
        if let Some(bad) = issues.iter().find(|i| i.token == "text.primary") {
            return Err(ThemeError::ContrastFailed {
                token: bad.token.clone(),
                ratio: bad.ratio,
            });
        }

        if self
            .builtins
            .iter()
            .any(|b| b.meta.as_ref().is_some_and(|m| m.id == id))
        {
            return Err(ThemeError::BuiltinLocked(id));
        }
        let dest = self.themes_dir.join(&id);
        if let Some(existing) = self.installed.iter().find(|i| i.file.meta_of().id == id) {
            let old = semver::Version::parse(&existing.file.meta_of().version)
                .unwrap_or_else(|_| semver::Version::new(0, 0, 0));
            let new = semver::Version::parse(&meta.version)
                .map_err(|e| ThemeError::InvalidPack(format!("version is not SemVer: {e}")))?;
            if new <= old {
                return Err(ThemeError::AlreadyInstalled(id));
            }
        }
        pack::unpack_pack(pack, &dest)?;
        self.installed.retain(|i| i.file.meta_of().id != id);
        let mut m = file.meta_of();
        m.builtin = false;
        self.installed.push(Installed { file, dir: dest });
        Ok(m)
    }

    /// Remove an installed theme. Built-in themes cannot be uninstalled.
    pub fn uninstall(&mut self, id: &str) -> Result<(), ThemeError> {
        if self
            .builtins
            .iter()
            .any(|b| b.meta.as_ref().is_some_and(|m| m.id == id))
        {
            return Err(ThemeError::BuiltinLocked(id.to_string()));
        }
        let pos = self
            .installed
            .iter()
            .position(|i| i.file.meta_of().id == id)
            .ok_or_else(|| ThemeError::UnknownTheme(id.to_string()))?;
        let inst = self.installed.remove(pos);
        if inst.dir.exists() {
            std::fs::remove_dir_all(&inst.dir)?;
        }
        Ok(())
    }

    /// Write a theme out as a `.octheme` archive containing the full theme.toml.
    pub fn export(&self, id: &str, to: &std::path::Path) -> Result<(), ThemeError> {
        let file = self
            .find_file(id)
            .ok_or_else(|| ThemeError::UnknownTheme(id.to_string()))?;
        // Built-ins are exported verbatim (self-contained); installed packs are
        // exported as their stored theme.toml.
        let mut out = file.clone();
        if let Some(m) = out.meta.as_mut() {
            if m.app_version.is_empty() {
                m.app_version = ">=0.1".to_string();
            }
        }
        let bytes = pack::build_pack_bytes(&out)?;
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(to, bytes)?;
        Ok(())
    }

    /// Find a theme file by id (built-ins first).
    fn find_file(&self, id: &str) -> Option<&ThemeFile> {
        self.builtins
            .iter()
            .chain(self.installed.iter().map(|i| &i.file))
            .find(|f| f.meta.as_ref().is_some_and(|m| m.id == id))
    }

    /// Scan `themes_dir/<id>/theme.toml` directories; broken packs warn+skip.
    fn scan_installed(&mut self) {
        let entries = match std::fs::read_dir(&self.themes_dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let toml_path = dir.join("theme.toml");
            if !toml_path.is_file() {
                debug_skip(&dir);
                continue;
            }
            match load_installed(&toml_path) {
                Ok(file) => {
                    let id = file.meta_of().id;
                    if id.is_empty() {
                        warn!(dir = %dir.display(), "ignoring theme pack without id");
                        continue;
                    }
                    if self
                        .builtins
                        .iter()
                        .any(|b| b.meta.as_ref().is_some_and(|m| m.id == id))
                    {
                        warn!(theme = %id, "ignoring pack that shadows a builtin theme");
                        continue;
                    }
                    self.installed.push(Installed { file, dir });
                }
                Err(e) => {
                    warn!(dir = %dir.display(), error = %e, code = %e.code(), "ignoring broken theme pack");
                }
            }
        }
    }
}

fn debug_skip(dir: &Path) {
    tracing::debug!(dir = %dir.display(), "skipping non-theme directory");
}

fn load_installed(toml_path: &Path) -> Result<ThemeFile, ThemeError> {
    let bytes = std::fs::read(toml_path)?;
    pack::parse_theme_toml(&bytes)
}

/// The `system` theme: dark → `glass-dark`, otherwise `glass-light`.
pub fn system_theme_id(os_dark: bool) -> &'static str {
    if os_dark { "glass-dark" } else { "glass-light" }
}

/// Re-export of the file format types for the settings UI / theme editor.
pub use tomlfmt::ThemeFile as ThemeToml;

/// Map a resolved theme's color tokens back to a dotted-key map (used by the
/// theme editor and export previews).
pub fn color_map(theme: &ResolvedTheme) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    let pairs = [
        ("surface.glass", theme.surface_glass),
        ("surface.card", theme.surface_card),
        ("surface.card_hover", theme.surface_card_hover),
        ("surface.overlay", theme.surface_overlay),
        ("surface.sidebar", theme.surface_sidebar),
        ("border.subtle", theme.border_subtle),
        ("border.strong", theme.border_strong),
        ("text.primary", theme.text_primary),
        ("text.secondary", theme.text_secondary),
        ("text.muted", theme.text_muted),
        ("text.on_accent", theme.text_on_accent),
        ("accent.default", theme.accent),
        ("accent.hover", theme.accent_hover),
        ("accent.pressed", theme.accent_pressed),
        ("accent.focus", theme.accent_focus),
        ("status.success", theme.status_success),
        ("status.warning", theme.status_warning),
        ("status.danger", theme.status_danger),
        ("status.info", theme.status_info),
        ("chat.bubble_user", theme.chat_bubble_user),
        ("chat.bubble_agent", theme.chat_bubble_agent),
        ("input.bg", theme.input_bg),
        ("input.border", theme.input_border),
        ("rail.icon", theme.rail_icon),
        ("rail.icon_active", theme.rail_icon_active),
        ("rail.active_bg", theme.rail_active_bg),
        ("tile.word", theme.tile_word),
        ("tile.excel", theme.tile_excel),
        ("tile.ppt", theme.tile_ppt),
        ("tile.pdf", theme.tile_pdf),
        ("tile.ocr", theme.tile_ocr),
    ];
    for (k, v) in pairs {
        m.insert(k.to_string(), v.to_hex());
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_parse_formats() {
        assert_eq!(
            Rgba::parse("#F5A623").expect("6-digit"),
            Rgba {
                r: 0xF5,
                g: 0xA6,
                b: 0x23,
                a: 255
            }
        );
        assert_eq!(
            Rgba::parse("#0F1522B3").expect("8-digit"),
            Rgba {
                r: 0x0F,
                g: 0x15,
                b: 0x22,
                a: 0xB3
            }
        );
        assert_eq!(
            Rgba::parse("#abc").expect("3-digit"),
            Rgba {
                r: 0xAA,
                g: 0xBB,
                b: 0xCC,
                a: 255
            }
        );
        assert!(Rgba::parse("zzz").is_err());
        assert!(Rgba::parse("#abcd").is_err());
        assert!(Rgba::parse("").is_err());
    }

    #[test]
    fn rgba_hex_and_alpha() {
        let c = Rgba {
            r: 0x0F,
            g: 0x15,
            b: 0x22,
            a: 0xB3,
        };
        assert_eq!(c.to_hex(), "#0f1522b3");
        assert_eq!(Rgba::parse(&c.to_hex()).expect("roundtrip"), c);
        assert_eq!(c.with_alpha(255).a, 255);
    }

    #[test]
    fn system_theme_id_picks() {
        assert_eq!(system_theme_id(true), "glass-dark");
        assert_eq!(system_theme_id(false), "glass-light");
    }

    #[test]
    fn builtin_ids_match_files() {
        let files = builtin_files();
        assert_eq!(files.len(), BUILTIN_IDS.len(), "all builtin toml files parse");
        let ids: Vec<String> = files.iter().map(|f| f.meta_of().id).collect();
        assert_eq!(ids, BUILTIN_IDS.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    }
}
