//! Theme file format: `[meta]` / `[color]` / `[effect]` / `[shape]` / `[type]` / `[motion]`.
//!
//! A theme file may be partial (a third-party pack overriding a builtin base);
//! missing keys are inherited via [`ThemeFile::overlay_onto`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::ThemeError;
use crate::spec::{BackdropKind, ResolvedTheme, Rgba, ThemeMeta};

/// Parsed `theme.toml`. Every section is optional; within a section every key
/// is optional and uses the dotted semantic name from §6.12.2
/// (e.g. `"surface.glass" = "#0F1522B3"`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ThemeFile {
    pub meta: Option<MetaSection>,
    #[serde(default)]
    pub color: BTreeMap<String, String>,
    pub effect: Option<EffectSection>,
    pub shape: Option<ShapeSection>,
    #[serde(rename = "type")]
    pub type_section: Option<TypeSection>,
    pub motion: Option<MotionSection>,
}

/// `[meta]` section.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MetaSection {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub version: String,
    /// Builtin theme this pack inherits from (empty/absent = self-contained).
    #[serde(default)]
    pub base: String,
    /// Compatible app versions (a `semver::VersionReq`).
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub license: String,
    /// Whether this is a dark theme (builtin files set this explicitly).
    #[serde(default)]
    pub dark: bool,
    /// Whether this is a glass theme (builtin files set this explicitly).
    #[serde(default)]
    pub is_glass: bool,
}

/// `[effect]` section.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EffectSection {
    #[serde(default)]
    pub backdrop: Option<BackdropKind>,
    #[serde(default)]
    pub glass_opacity: Option<f32>,
    #[serde(default)]
    pub noise_opacity: Option<f32>,
    #[serde(default)]
    pub highlight: Option<String>,
}

/// `[shape]` section.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ShapeSection {
    #[serde(rename = "radius.window", default)]
    pub radius_window: Option<f32>,
    #[serde(rename = "radius.card", default)]
    pub radius_card: Option<f32>,
    #[serde(rename = "radius.control", default)]
    pub radius_control: Option<f32>,
}

/// `[type]` section.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TypeSection {
    #[serde(rename = "family.ui", default)]
    pub family_ui: Option<String>,
    #[serde(rename = "family.mono", default)]
    pub family_mono: Option<String>,
    #[serde(rename = "size.caption", default)]
    pub size_caption: Option<f32>,
    #[serde(rename = "size.small", default)]
    pub size_small: Option<f32>,
    #[serde(rename = "size.body", default)]
    pub size_body: Option<f32>,
    #[serde(rename = "size.title", default)]
    pub size_title: Option<f32>,
    #[serde(rename = "size.heading", default)]
    pub size_heading: Option<f32>,
}

/// `[motion]` section.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MotionSection {
    #[serde(default)]
    pub fast: Option<u32>,
    #[serde(default)]
    pub normal: Option<u32>,
    #[serde(default)]
    pub slow: Option<u32>,
}

/// Map a `[color]` key to the matching [`ResolvedTheme`] field.
fn color_field(key: &str) -> Option<fn(&mut ResolvedTheme, Rgba)> {
    let f: fn(&mut ResolvedTheme, Rgba) = match key {
        "surface.glass" => |t: &mut ResolvedTheme, c| t.surface_glass = c,
        "surface.card" => |t: &mut ResolvedTheme, c| t.surface_card = c,
        "surface.card_hover" => |t: &mut ResolvedTheme, c| t.surface_card_hover = c,
        "surface.overlay" => |t: &mut ResolvedTheme, c| t.surface_overlay = c,
        "surface.sidebar" => |t: &mut ResolvedTheme, c| t.surface_sidebar = c,
        "border.subtle" => |t: &mut ResolvedTheme, c| t.border_subtle = c,
        "border.strong" => |t: &mut ResolvedTheme, c| t.border_strong = c,
        "text.primary" => |t: &mut ResolvedTheme, c| t.text_primary = c,
        "text.secondary" => |t: &mut ResolvedTheme, c| t.text_secondary = c,
        "text.muted" => |t: &mut ResolvedTheme, c| t.text_muted = c,
        "text.on_accent" => |t: &mut ResolvedTheme, c| t.text_on_accent = c,
        "accent.default" => |t: &mut ResolvedTheme, c| t.accent = c,
        "accent.hover" => |t: &mut ResolvedTheme, c| t.accent_hover = c,
        "accent.pressed" => |t: &mut ResolvedTheme, c| t.accent_pressed = c,
        "accent.focus" => |t: &mut ResolvedTheme, c| t.accent_focus = c,
        "status.success" => |t: &mut ResolvedTheme, c| t.status_success = c,
        "status.warning" => |t: &mut ResolvedTheme, c| t.status_warning = c,
        "status.danger" => |t: &mut ResolvedTheme, c| t.status_danger = c,
        "status.info" => |t: &mut ResolvedTheme, c| t.status_info = c,
        "chat.bubble_user" => |t: &mut ResolvedTheme, c| t.chat_bubble_user = c,
        "chat.bubble_agent" => |t: &mut ResolvedTheme, c| t.chat_bubble_agent = c,
        "input.bg" => |t: &mut ResolvedTheme, c| t.input_bg = c,
        "input.border" => |t: &mut ResolvedTheme, c| t.input_border = c,
        "rail.icon" => |t: &mut ResolvedTheme, c| t.rail_icon = c,
        "rail.icon_active" => |t: &mut ResolvedTheme, c| t.rail_icon_active = c,
        "rail.active_bg" => |t: &mut ResolvedTheme, c| t.rail_active_bg = c,
        "tile.word" => |t: &mut ResolvedTheme, c| t.tile_word = c,
        "tile.excel" => |t: &mut ResolvedTheme, c| t.tile_excel = c,
        "tile.ppt" => |t: &mut ResolvedTheme, c| t.tile_ppt = c,
        "tile.pdf" => |t: &mut ResolvedTheme, c| t.tile_pdf = c,
        "tile.ocr" => |t: &mut ResolvedTheme, c| t.tile_ocr = c,
        _ => return None,
    };
    Some(f)
}

/// Non-color defaults shared by every theme (§6.12.2 `[shape]`/`[type]`/`[motion]`).
fn base_defaults(id: &str, name: &str, dark: bool, is_glass: bool) -> ResolvedTheme {
    ResolvedTheme {
        id: id.to_string(),
        name: name.to_string(),
        dark,
        is_glass,
        surface_glass: Rgba {
            r: 0x0f,
            g: 0x15,
            b: 0x22,
            a: 0xb3,
        },
        surface_card: Rgba {
            r: 0xff,
            g: 0xff,
            b: 0xff,
            a: 0x0f,
        },
        surface_card_hover: Rgba {
            r: 0xff,
            g: 0xff,
            b: 0xff,
            a: 0x1a,
        },
        surface_overlay: Rgba {
            r: 0x0b,
            g: 0x0f,
            b: 0x18,
            a: 0xe6,
        },
        surface_sidebar: Rgba {
            r: 0x11,
            g: 0x17,
            b: 0x24,
            a: 0xff,
        },
        border_subtle: Rgba {
            r: 0xff,
            g: 0xff,
            b: 0xff,
            a: 0x24,
        },
        border_strong: Rgba {
            r: 0xff,
            g: 0xff,
            b: 0xff,
            a: 0x40,
        },
        text_primary: Rgba {
            r: 0xf2,
            g: 0xf4,
            b: 0xf8,
            a: 0xff,
        },
        text_secondary: Rgba {
            r: 0xa7,
            g: 0xb0,
            b: 0xc2,
            a: 0xff,
        },
        text_muted: Rgba {
            r: 0x6e,
            g: 0x78,
            b: 0x90,
            a: 0xff,
        },
        text_on_accent: Rgba {
            r: 0x1a,
            g: 0x12,
            b: 0x04,
            a: 0xff,
        },
        accent: Rgba {
            r: 0xf5,
            g: 0xa6,
            b: 0x23,
            a: 0xff,
        },
        accent_hover: Rgba {
            r: 0xff,
            g: 0xb8,
            b: 0x40,
            a: 0xff,
        },
        accent_pressed: Rgba {
            r: 0xd9,
            g: 0x8e,
            b: 0x12,
            a: 0xff,
        },
        accent_focus: Rgba {
            r: 0xff,
            g: 0xc8,
            b: 0x61,
            a: 0xff,
        },
        status_success: Rgba {
            r: 0x3d,
            g: 0xd6,
            b: 0x8c,
            a: 0xff,
        },
        status_warning: Rgba {
            r: 0xf5,
            g: 0xc0,
            b: 0x4a,
            a: 0xff,
        },
        status_danger: Rgba {
            r: 0xff,
            g: 0x6b,
            b: 0x6b,
            a: 0xff,
        },
        status_info: Rgba {
            r: 0x5a,
            g: 0xb0,
            b: 0xff,
            a: 0xff,
        },
        chat_bubble_user: Rgba {
            r: 0xf5,
            g: 0xa6,
            b: 0x23,
            a: 0x2e,
        },
        chat_bubble_agent: Rgba {
            r: 0xff,
            g: 0xff,
            b: 0xff,
            a: 0x12,
        },
        input_bg: Rgba {
            r: 0x00,
            g: 0x00,
            b: 0x00,
            a: 0x4d,
        },
        input_border: Rgba {
            r: 0xff,
            g: 0xff,
            b: 0xff,
            a: 0x24,
        },
        rail_icon: Rgba {
            r: 0x8f,
            g: 0x9a,
            b: 0xb0,
            a: 0xff,
        },
        rail_icon_active: Rgba {
            r: 0xff,
            g: 0xff,
            b: 0xff,
            a: 0xff,
        },
        rail_active_bg: Rgba {
            r: 0xf5,
            g: 0xa6,
            b: 0x23,
            a: 0x29,
        },
        tile_word: Rgba {
            r: 0x3b,
            g: 0x82,
            b: 0xf6,
            a: 0xff,
        },
        tile_excel: Rgba {
            r: 0x22,
            g: 0xa0,
            b: 0x6b,
            a: 0xff,
        },
        tile_ppt: Rgba {
            r: 0xf0,
            g: 0x66,
            b: 0x2e,
            a: 0xff,
        },
        tile_pdf: Rgba {
            r: 0xe5,
            g: 0x48,
            b: 0x4d,
            a: 0xff,
        },
        tile_ocr: Rgba {
            r: 0x8b,
            g: 0x5c,
            b: 0xf6,
            a: 0xff,
        },
        backdrop: BackdropKind::Auto,
        glass_opacity: 0.7,
        noise_opacity: 0.025,
        highlight: Rgba {
            r: 0xff,
            g: 0xff,
            b: 0xff,
            a: 0x14,
        },
        radius_window: 14.0,
        radius_card: 12.0,
        radius_control: 10.0,
        font_family_ui: "HarmonyOS Sans SC".to_string(),
        font_family_mono: "JetBrains Mono".to_string(),
        size_caption: 11.0,
        size_small: 12.0,
        size_body: 14.0,
        size_title: 16.0,
        size_heading: 18.0,
        motion_fast_ms: 120,
        motion_normal_ms: 200,
        motion_slow_ms: 320,
    }
}

impl ThemeFile {
    /// Parse a `theme.toml` document.
    pub fn from_toml(text: &str) -> Result<ThemeFile, ThemeError> {
        toml::from_str(text).map_err(|e| ThemeError::Parse(e.to_string()))
    }

    /// Serialize back to `theme.toml` text (used by `export`).
    pub fn to_toml(&self) -> Result<String, ThemeError> {
        toml::to_string_pretty(self).map_err(|e| ThemeError::Parse(e.to_string()))
    }

    /// Parse a complete theme file into a [`ResolvedTheme`].
    pub fn resolve(&self) -> Result<ResolvedTheme, ThemeError> {
        let meta = self
            .meta
            .as_ref()
            .ok_or_else(|| ThemeError::Parse("missing [meta] section".to_string()))?;
        let id = meta.id.clone();
        let name = if meta.name.is_empty() {
            id.clone()
        } else {
            meta.name.clone()
        };
        let mut theme = base_defaults(&id, &name, meta.dark, meta.is_glass);
        self.apply_colors_into(&mut theme)?;
        if let Some(e) = &self.effect {
            if let Some(b) = e.backdrop {
                theme.backdrop = b;
            }
            if let Some(o) = e.glass_opacity {
                theme.glass_opacity = o;
            }
            if let Some(n) = e.noise_opacity {
                theme.noise_opacity = n;
            }
            if let Some(h) = &e.highlight {
                theme.highlight = Rgba::parse(h)?;
            }
        }
        if let Some(s) = &self.shape {
            theme.radius_window = s.radius_window.unwrap_or(theme.radius_window);
            theme.radius_card = s.radius_card.unwrap_or(theme.radius_card);
            theme.radius_control = s.radius_control.unwrap_or(theme.radius_control);
        }
        if let Some(t) = &self.type_section {
            if let Some(f) = &t.family_ui {
                theme.font_family_ui = f.clone();
            }
            if let Some(f) = &t.family_mono {
                theme.font_family_mono = f.clone();
            }
            theme.size_caption = t.size_caption.unwrap_or(theme.size_caption);
            theme.size_small = t.size_small.unwrap_or(theme.size_small);
            theme.size_body = t.size_body.unwrap_or(theme.size_body);
            theme.size_title = t.size_title.unwrap_or(theme.size_title);
            theme.size_heading = t.size_heading.unwrap_or(theme.size_heading);
        }
        if let Some(m) = &self.motion {
            theme.motion_fast_ms = m.fast.unwrap_or(theme.motion_fast_ms);
            theme.motion_normal_ms = m.normal.unwrap_or(theme.motion_normal_ms);
            theme.motion_slow_ms = m.slow.unwrap_or(theme.motion_slow_ms);
        }
        Ok(theme)
    }

    /// Apply only the `[color]` overrides of this file onto a resolved theme.
    pub fn apply_colors_into(&self, theme: &mut ResolvedTheme) -> Result<(), ThemeError> {
        for (key, hex) in &self.color {
            let setter =
                color_field(key).ok_or_else(|| ThemeError::Parse(format!("unknown color token '{key}'")))?;
            let value = Rgba::parse(hex)?;
            setter(theme, value);
        }
        Ok(())
    }

    /// Overlay this (partial) file's sections onto a base file (third-party inheritance).
    pub fn overlay_onto(&mut self, base: &ThemeFile) {
        for (k, v) in &base.color {
            self.color.entry(k.clone()).or_insert_with(|| v.clone());
        }
        let base_effect = base.effect.clone();
        match (&mut self.effect, base_effect) {
            (slot, Some(b)) if slot.is_none() => *slot = Some(b),
            (Some(mine), Some(b)) => {
                if mine.backdrop.is_none() {
                    mine.backdrop = b.backdrop;
                }
                if mine.glass_opacity.is_none() {
                    mine.glass_opacity = b.glass_opacity;
                }
                if mine.noise_opacity.is_none() {
                    mine.noise_opacity = b.noise_opacity;
                }
                if mine.highlight.is_none() {
                    mine.highlight = b.highlight.clone();
                }
            }
            _ => {}
        }
        let base_shape = base.shape.clone();
        if let Some(b) = base_shape {
            let mine = self.shape.get_or_insert_default();
            mine.radius_window = mine.radius_window.or(b.radius_window);
            mine.radius_card = mine.radius_card.or(b.radius_card);
            mine.radius_control = mine.radius_control.or(b.radius_control);
        }
        let base_type = base.type_section.clone();
        if let Some(b) = base_type {
            let mine = self.type_section.get_or_insert_default();
            mine.family_ui = mine.family_ui.clone().or(b.family_ui);
            mine.family_mono = mine.family_mono.clone().or(b.family_mono);
            mine.size_caption = mine.size_caption.or(b.size_caption);
            mine.size_small = mine.size_small.or(b.size_small);
            mine.size_body = mine.size_body.or(b.size_body);
            mine.size_title = mine.size_title.or(b.size_title);
            mine.size_heading = mine.size_heading.or(b.size_heading);
        }
        let base_motion = base.motion.clone();
        if let Some(b) = base_motion {
            let mine = self.motion.get_or_insert_default();
            mine.fast = mine.fast.or(b.fast);
            mine.normal = mine.normal.or(b.normal);
            mine.slow = mine.slow.or(b.slow);
        }
    }

    /// Metadata entry for listings.
    pub fn meta_of(&self) -> ThemeMeta {
        match self.meta.as_ref() {
            Some(m) => ThemeMeta {
                id: m.id.clone(),
                name: if m.name.is_empty() {
                    m.id.clone()
                } else {
                    m.name.clone()
                },
                author: m.author.clone(),
                version: m.version.clone(),
                builtin: false,
                dark: m.dark,
                is_glass: m.is_glass,
                preview_png: None,
            },
            None => ThemeMeta {
                id: String::new(),
                name: String::new(),
                author: String::new(),
                version: String::new(),
                builtin: false,
                dark: false,
                is_glass: false,
                preview_png: None,
            },
        }
    }
}
