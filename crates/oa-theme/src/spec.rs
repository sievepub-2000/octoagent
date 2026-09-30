//! Color value, backdrop kinds, the fully resolved theme and theme metadata.

use serde::{Deserialize, Serialize};

use crate::error::ThemeError;

/// An 8-bit-per-channel ARGB color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgba {
    /// Red channel.
    pub r: u8,
    /// Green channel.
    pub g: u8,
    /// Blue channel.
    pub b: u8,
    /// Alpha channel (255 = opaque).
    pub a: u8,
}

impl Rgba {
    /// Parse `#RGB`, `#RRGGBB` or `#RRGGBBAA` (case-insensitive, `#` optional).
    pub fn parse(hex: &str) -> Result<Rgba, ThemeError> {
        let s = hex.trim().trim_start_matches('#');
        // The length checks below count bytes: only ASCII makes the slices land on characters
        // ("中中" is six bytes and would otherwise be cut mid-character).
        if !s.is_ascii() {
            return Err(ThemeError::Parse(format!("invalid hex color '{hex}'")));
        }
        let byte = |i: usize| -> Result<u8, ThemeError> {
            u8::from_str_radix(&s[i..i + 2], 16)
                .map_err(|_| ThemeError::Parse(format!("invalid hex color '{hex}'")))
        };
        match s.len() {
            3 => {
                let nib = |i: usize| -> Result<u8, ThemeError> {
                    u8::from_str_radix(&s[i..i + 1], 16)
                        .map_err(|_| ThemeError::Parse(format!("invalid hex color '{hex}'")))
                };
                let (r, g, b) = (nib(0)?, nib(1)?, nib(2)?);
                Ok(Rgba {
                    r: r * 17,
                    g: g * 17,
                    b: b * 17,
                    a: 255,
                })
            }
            6 => Ok(Rgba {
                r: byte(0)?,
                g: byte(2)?,
                b: byte(4)?,
                a: 255,
            }),
            8 => Ok(Rgba {
                r: byte(0)?,
                g: byte(2)?,
                b: byte(4)?,
                a: byte(6)?,
            }),
            _ => Err(ThemeError::Parse(format!(
                "invalid hex color '{hex}': expected #RGB, #RRGGBB or #RRGGBBAA"
            ))),
        }
    }

    /// Render as `#RRGGBBAA` (lowercase).
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
    }

    /// Same color with a different alpha.
    pub fn with_alpha(self, a: u8) -> Rgba {
        Rgba { a, ..self }
    }
}

/// System backdrop behind the glass tint (§6.12.2 `[effect] backdrop`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackdropKind {
    /// Pick the best available per platform.
    #[default]
    Auto,
    /// Windows acrylic.
    Acrylic,
    /// Plain blur.
    Blur,
    /// Windows 11 mica.
    Mica,
    /// macOS vibrancy.
    Vibrancy,
    /// No system effect.
    #[serde(rename = "none")]
    NoneKind,
}

impl BackdropKind {
    /// The theme.toml spelling of this kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Acrylic => "acrylic",
            Self::Blur => "blur",
            Self::Mica => "mica",
            Self::Vibrancy => "vibrancy",
            Self::NoneKind => "none",
        }
    }
}

/// Fully resolved theme: every token has a value. Field names map 1:1 to the Slint `Theme` global.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedTheme {
    pub id: String,
    pub name: String,
    pub dark: bool,
    pub is_glass: bool,
    // colors (semantic layer, §6.12.2)
    pub surface_glass: Rgba,
    pub surface_card: Rgba,
    pub surface_card_hover: Rgba,
    pub surface_overlay: Rgba,
    pub surface_sidebar: Rgba,
    pub border_subtle: Rgba,
    pub border_strong: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub text_on_accent: Rgba,
    pub accent: Rgba,
    pub accent_hover: Rgba,
    pub accent_pressed: Rgba,
    pub accent_focus: Rgba,
    pub status_success: Rgba,
    pub status_warning: Rgba,
    pub status_danger: Rgba,
    pub status_info: Rgba,
    pub chat_bubble_user: Rgba,
    pub chat_bubble_agent: Rgba,
    pub input_bg: Rgba,
    pub input_border: Rgba,
    pub rail_icon: Rgba,
    pub rail_icon_active: Rgba,
    pub rail_active_bg: Rgba,
    pub tile_word: Rgba,
    pub tile_excel: Rgba,
    pub tile_ppt: Rgba,
    pub tile_pdf: Rgba,
    pub tile_ocr: Rgba,
    // effect
    pub backdrop: BackdropKind,
    /// Tint-layer opacity, 0..1.
    pub glass_opacity: f32,
    pub noise_opacity: f32,
    pub highlight: Rgba,
    // shape / type / motion
    pub radius_window: f32,
    pub radius_card: f32,
    pub radius_control: f32,
    pub font_family_ui: String,
    pub font_family_mono: String,
    pub size_caption: f32,
    pub size_small: f32,
    pub size_body: f32,
    pub size_title: f32,
    pub size_heading: f32,
    pub motion_fast_ms: u32,
    pub motion_normal_ms: u32,
    pub motion_slow_ms: u32,
}

/// Theme listing entry for the settings UI / tray menu.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeMeta {
    pub id: String,
    pub name: String,
    pub author: String,
    pub version: String,
    pub builtin: bool,
    pub dark: bool,
    pub is_glass: bool,
    pub preview_png: Option<std::path::PathBuf>,
}
