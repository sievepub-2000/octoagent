//! Theme palettes and runtime application of the `Theme` global in `ui/theme.slint`.
//!
//! The four palettes mirror `ui/theme.slint`; glass-dark is the default baked
//! into the .slint file. The user transparency (0-100, "how transparent")
//! overrides the alpha of `glass-tint` for glass themes only.

use slint::{ComponentHandle, SharedString};

use crate::{AppWindow, Theme};

/// Identifier of one of the four built-in palettes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeId {
    GlassDark,
    GlassLight,
    SolidDark,
    SolidLight,
}

impl ThemeId {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "glass-dark" => Some(Self::GlassDark),
            "glass-light" => Some(Self::GlassLight),
            "solid-dark" => Some(Self::SolidDark),
            "solid-light" => Some(Self::SolidLight),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::GlassDark => "glass-dark",
            Self::GlassLight => "glass-light",
            Self::SolidDark => "solid-dark",
            Self::SolidLight => "solid-light",
        }
    }

    pub fn is_glass(self) -> bool {
        matches!(self, Self::GlassDark | Self::GlassLight)
    }

    pub fn is_dark(self) -> bool {
        matches!(self, Self::GlassDark | Self::SolidDark)
    }
}

/// All tokens of the `Theme` global in `ui/theme.slint`.
/// Colors are stored as `#rrggbbaa` strings (Slint literal syntax) so this
/// module does not depend on the exact `slint::Color` constructor API.
#[derive(Clone, Copy, Debug)]
pub struct ThemeSpec {
    pub glass_tint: &'static str,
    pub glass_card: &'static str,
    pub glass_card_hover: &'static str,
    pub glass_border: &'static str,
    pub sidebar: &'static str,
    pub sidebar_border: &'static str,
    pub sidebar_icon: &'static str,
    pub sidebar_icon_active: &'static str,
    pub sidebar_active_bg: &'static str,
    pub text_primary: &'static str,
    pub text_secondary: &'static str,
    pub text_muted: &'static str,
    pub accent: &'static str,
    pub accent_text: &'static str,
    pub bubble_agent: &'static str,
    pub bubble_user: &'static str,
    pub input_bg: &'static str,
    pub input_border: &'static str,
    pub tile_word: &'static str,
    pub tile_excel: &'static str,
    pub tile_ppt: &'static str,
    pub tile_pdf: &'static str,
    pub tile_ocr: &'static str,
    pub radius_window: f32,
    pub radius_card: f32,
    pub radius_control: f32,
    pub font_small: f32,
    pub font_body: f32,
    pub font_title: f32,
    pub dark: bool,
}

pub fn spec(id: ThemeId) -> ThemeSpec {
    // Common accent / tiles / shapes shared by all four palettes.
    let mut s = ThemeSpec {
        glass_tint: "#000000ff",
        glass_card: "#000000ff",
        glass_card_hover: "#000000ff",
        glass_border: "#000000ff",
        sidebar: "#000000ff",
        sidebar_border: "#000000ff",
        sidebar_icon: "#000000ff",
        sidebar_icon_active: "#000000ff",
        sidebar_active_bg: "#000000ff",
        text_primary: "#000000ff",
        text_secondary: "#000000ff",
        text_muted: "#000000ff",
        accent: "#f5a623",
        accent_text: "#1a1204",
        bubble_agent: "#000000ff",
        bubble_user: "#000000ff",
        input_bg: "#000000ff",
        input_border: "#000000ff",
        tile_word: "#3b82f6",
        tile_excel: "#22a06b",
        tile_ppt: "#f0662e",
        tile_pdf: "#e5484d",
        tile_ocr: "#8b5cf6",
        radius_window: 14.0,
        radius_card: 12.0,
        radius_control: 10.0,
        font_small: 12.0,
        font_body: 14.0,
        font_title: 16.0,
        dark: true,
    };
    match id {
        ThemeId::GlassDark => {
            s.glass_tint = "#0f1522b3";
            s.glass_card = "#ffffff0f";
            s.glass_card_hover = "#ffffff1a";
            s.glass_border = "#ffffff24";
            s.sidebar = "#111724";
            s.sidebar_border = "#ffffff14";
            s.sidebar_icon = "#8f9ab0";
            s.sidebar_icon_active = "#ffffff";
            s.sidebar_active_bg = "#f5a62329";
            s.text_primary = "#f2f4f8";
            s.text_secondary = "#a7b0c2";
            s.text_muted = "#6e7890";
            s.bubble_agent = "#ffffff12";
            s.bubble_user = "#f5a6232e";
            s.input_bg = "#0000004d";
            s.input_border = "#ffffff24";
            s.dark = true;
        }
        ThemeId::GlassLight => {
            s.glass_tint = "#f6f8fca8";
            s.glass_card = "#ffffff99";
            s.glass_card_hover = "#ffffffcc";
            s.glass_border = "#0f172a1f";
            s.sidebar = "#ffffff";
            s.sidebar_border = "#0f172a14";
            s.sidebar_icon = "#64748b";
            s.sidebar_icon_active = "#0f172a";
            s.sidebar_active_bg = "#f5a62333";
            s.text_primary = "#0f172a";
            s.text_secondary = "#475569";
            s.text_muted = "#94a3b8";
            s.bubble_agent = "#ffffffb3";
            s.bubble_user = "#f5a62340";
            s.input_bg = "#ffffffcc";
            s.input_border = "#0f172a26";
            s.dark = false;
        }
        ThemeId::SolidDark => {
            s.glass_tint = "#151b28";
            s.glass_card = "#1e2636";
            s.glass_card_hover = "#263045";
            s.glass_border = "#ffffff24";
            s.sidebar = "#111724";
            s.sidebar_border = "#ffffff14";
            s.sidebar_icon = "#8f9ab0";
            s.sidebar_icon_active = "#ffffff";
            s.sidebar_active_bg = "#f5a62329";
            s.text_primary = "#f2f4f8";
            s.text_secondary = "#a7b0c2";
            s.text_muted = "#6e7890";
            s.bubble_agent = "#ffffff12";
            s.bubble_user = "#f5a6232e";
            s.input_bg = "#0000004d";
            s.input_border = "#ffffff24";
            s.dark = true;
        }
        ThemeId::SolidLight => {
            s.glass_tint = "#f5f7fa";
            s.glass_card = "#ffffff";
            s.glass_card_hover = "#eef2f7";
            s.glass_border = "#0f172a1f";
            s.sidebar = "#ffffff";
            s.sidebar_border = "#0f172a14";
            s.sidebar_icon = "#64748b";
            s.sidebar_icon_active = "#0f172a";
            s.sidebar_active_bg = "#f5a62333";
            s.text_primary = "#0f172a";
            s.text_secondary = "#475569";
            s.text_muted = "#94a3b8";
            s.bubble_agent = "#ffffffb3";
            s.bubble_user = "#f5a62340";
            s.input_bg = "#ffffffcc";
            s.input_border = "#0f172a26";
            s.dark = false;
        }
    }
    s
}

/// Alpha (0-255) for the glass tint from the user transparency (0-100).
/// Higher opacity means more transparent; clamped so text stays readable.
pub fn tint_alpha(opacity: u8) -> u8 {
    let raw = (255.0 * (1.0 - f64::from(opacity) / 100.0)).round();
    (raw as i32).clamp(0x40, 0xF2) as u8
}

/// Replace the trailing alpha byte of a `#rrggbbaa` / `#rrggbb` literal.
fn with_alpha(hex: &str, alpha: u8) -> SharedString {
    let rgb = &hex[1..7];
    SharedString::from(format!("#{rgb}{alpha:02x}"))
}

/// Write the palette into the `Theme` global and set `theme-name`.
///
/// For glass themes the alpha of `glass-tint` is overridden by `opacity`
/// (see [`tint_alpha`]); solid themes keep their opaque tint.
pub fn apply(app: &AppWindow, id: ThemeId, opacity: u8) {
    let s = spec(id);
    let tint = if id.is_glass() {
        with_alpha(s.glass_tint, tint_alpha(opacity))
    } else {
        SharedString::from(s.glass_tint)
    };
    let theme = app.global::<Theme>();
    theme.set_glass_tint(c(tint.as_str()));
    theme.set_glass_card(c(s.glass_card));
    theme.set_glass_card_hover(c(s.glass_card_hover));
    theme.set_glass_border(c(s.glass_border));
    theme.set_sidebar(c(s.sidebar));
    theme.set_sidebar_border(c(s.sidebar_border));
    theme.set_sidebar_icon(c(s.sidebar_icon));
    theme.set_sidebar_icon_active(c(s.sidebar_icon_active));
    theme.set_sidebar_active_bg(c(s.sidebar_active_bg));
    theme.set_text_primary(c(s.text_primary));
    theme.set_text_secondary(c(s.text_secondary));
    theme.set_text_muted(c(s.text_muted));
    theme.set_accent(c(s.accent));
    theme.set_accent_text(c(s.accent_text));
    theme.set_bubble_agent(c(s.bubble_agent));
    theme.set_bubble_user(c(s.bubble_user));
    theme.set_input_bg(c(s.input_bg));
    theme.set_input_border(c(s.input_border));
    theme.set_tile_word(c(s.tile_word));
    theme.set_tile_excel(c(s.tile_excel));
    theme.set_tile_ppt(c(s.tile_ppt));
    theme.set_tile_pdf(c(s.tile_pdf));
    theme.set_tile_ocr(c(s.tile_ocr));
    theme.set_radius_window(s.radius_window);
    theme.set_radius_card(s.radius_card);
    theme.set_radius_control(s.radius_control);
    theme.set_font_small(s.font_small);
    theme.set_font_body(s.font_body);
    theme.set_font_title(s.font_title);
    theme.set_dark(s.dark);
    app.set_theme_name(SharedString::from(id.as_str()));
}

/// #rrggbb / #rrggbbaa literal → Slint color (bad input → transparent).
fn c(hex: &str) -> slint::Color {
    let p = hex.trim_start_matches('#');
    let byte = |i: usize| p.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok());
    match (byte(0), byte(2), byte(4)) {
        (Some(r), Some(g), Some(b)) => slint::Color::from_argb_u8(byte(6).unwrap_or(255), r, g, b),
        _ => slint::Color::from_argb_u8(0, 0, 0, 0),
    }
}

/// Parse the RGB of a `#rrggbb[aa]` literal.
fn rgb(hex: &str) -> (u8, u8, u8) {
    let p = &hex[1..];
    (
        u8::from_str_radix(&p[0..2], 16).unwrap_or(0),
        u8::from_str_radix(&p[2..4], 16).unwrap_or(0),
        u8::from_str_radix(&p[4..6], 16).unwrap_or(0),
    )
}

/// Tint color for the system backdrop layer (acrylic / blur).
/// Same alpha formula as the glass tint, then halved; solid themes use an
/// opaque tint of their own background color.
pub fn acrylic_tint(id: ThemeId, opacity: u8) -> (u8, u8, u8, u8) {
    let (r, g, b) = rgb(spec(id).glass_tint);
    let alpha = if id.is_glass() { tint_alpha(opacity) / 2 } else { 255 };
    (r, g, b, alpha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_as_str_roundtrip() {
        for s in ["glass-dark", "glass-light", "solid-dark", "solid-light"] {
            let id = ThemeId::parse(s).expect("known theme");
            assert_eq!(id.as_str(), s);
        }
        assert_eq!(ThemeId::parse("nope"), None);
    }

    #[test]
    fn glass_and_dark_flags() {
        assert!(ThemeId::GlassDark.is_glass() && ThemeId::GlassDark.is_dark());
        assert!(ThemeId::GlassLight.is_glass() && !ThemeId::GlassLight.is_dark());
        assert!(!ThemeId::SolidDark.is_glass() && ThemeId::SolidDark.is_dark());
        assert!(!ThemeId::SolidLight.is_glass() && !ThemeId::SolidLight.is_dark());
    }

    #[test]
    fn tint_alpha_clamped() {
        assert_eq!(tint_alpha(0), 0xF2); // fully opaque requested
        assert_eq!(tint_alpha(100), 0x40); // fully transparent requested
        assert_eq!(tint_alpha(30), 179); // 70% opaque ~ 179
    }

    #[test]
    fn rgb_parses_literals() {
        assert_eq!(rgb("#0f1522b3"), (0x0f, 0x15, 0x22));
        assert_eq!(rgb("#ffffff"), (255, 255, 255));
    }
}
