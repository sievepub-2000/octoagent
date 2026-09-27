//! Writes a resolved theme into the Slint `Theme` global (§6.12.4 `ThemeSink`).
//!
//! Globals belong to a root component instance, so [`apply`] must be called once per panel
//! window (and once per tray component) after every theme, font-scale or density change.

use oa_theme::{ResolvedTheme, Rgba, contrast};
use slint::{ComponentHandle, Global};

use crate::Theme;

/// Rendering options that come from settings rather than from the theme (§6.11.2).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ApplyOptions {
    /// `ui.font_scale`: 0.9 / 1.0 / 1.1 / 1.25.
    pub font_scale: f32,
    /// `ui.density` = compact.
    pub compact: bool,
    /// `ui.reduce_motion` in effect (durations become 0).
    pub reduce_motion: bool,
}

impl Default for ApplyOptions {
    fn default() -> Self {
        Self {
            font_scale: 1.0,
            compact: false,
            reduce_motion: false,
        }
    }
}

/// Theme color to Slint color.
pub fn color(c: Rgba) -> slint::Color {
    slint::Color::from_argb_u8(c.a, c.r, c.g, c.b)
}

/// Font size after the user's scale, rounded to a whole pixel (sub-pixel sizes blur text).
pub fn scaled(px: f32, scale: f32) -> f32 {
    (px * scale).round().max(1.0)
}

/// Local scrim behind text when the transparency slider pushes contrast below WCAG AA (§6.11.2).
///
/// Returns a color of the same hue as `surface_glass` whose alpha restores 4.5:1 for
/// `text_primary` / `text_secondary` and 3:1 for `text_muted` over the worst-case desktop
/// (pure black and pure white), or fully transparent when the tint is already dense enough.
pub fn text_scrim(t: &ResolvedTheme) -> slint::Color {
    let readable = |alpha: u8| -> bool {
        let tint = t.surface_glass.with_alpha(alpha);
        [
            Rgba {
                r: 0,
                g: 0,
                b: 0,
                a: 255,
            },
            Rgba {
                r: 255,
                g: 255,
                b: 255,
                a: 255,
            },
        ]
        .into_iter()
        .all(|desktop| {
            let bg = contrast::composite(tint, desktop);
            contrast::contrast_ratio(t.text_primary, bg) >= 4.5
                && contrast::contrast_ratio(t.text_secondary, bg) >= 4.5
                && contrast::contrast_ratio(t.text_muted, bg) >= 3.0
        })
    };
    if readable(t.surface_glass.a) {
        return slint::Color::from_argb_u8(0, 0, 0, 0);
    }
    // Smallest extra alpha that makes the text readable; 255 (opaque tint) is the last resort.
    let (mut lo, mut hi) = (t.surface_glass.a, 255u8);
    for _ in 0..8 {
        let mid = lo.saturating_add((hi - lo) / 2);
        if readable(mid) {
            hi = mid;
        } else {
            lo = mid.saturating_add(1);
        }
    }
    color(t.surface_glass.with_alpha(hi))
}

/// Write every token of `t` into the component's `Theme` global.
pub fn apply<C>(component: &C, t: &ResolvedTheme, opts: &ApplyOptions)
where
    C: ComponentHandle,
    for<'a> Theme<'a>: Global<'a, C>,
{
    let g = component.global::<Theme>();
    g.set_id(t.id.as_str().into());
    g.set_dark(t.dark);
    g.set_is_glass(t.is_glass);

    g.set_surface_glass(color(t.surface_glass));
    g.set_surface_card(color(t.surface_card));
    g.set_surface_card_hover(color(t.surface_card_hover));
    g.set_surface_overlay(color(t.surface_overlay));
    g.set_surface_sidebar(color(t.surface_sidebar));
    g.set_text_scrim(text_scrim(t));

    g.set_border_subtle(color(t.border_subtle));
    g.set_border_strong(color(t.border_strong));
    g.set_text_primary(color(t.text_primary));
    g.set_text_secondary(color(t.text_secondary));
    g.set_text_muted(color(t.text_muted));
    g.set_text_on_accent(color(t.text_on_accent));

    g.set_accent(color(t.accent));
    g.set_accent_hover(color(t.accent_hover));
    g.set_accent_pressed(color(t.accent_pressed));
    g.set_accent_focus(color(t.accent_focus));
    g.set_status_success(color(t.status_success));
    g.set_status_warning(color(t.status_warning));
    g.set_status_danger(color(t.status_danger));
    g.set_status_info(color(t.status_info));

    g.set_chat_bubble_user(color(t.chat_bubble_user));
    g.set_chat_bubble_agent(color(t.chat_bubble_agent));
    g.set_input_bg(color(t.input_bg));
    g.set_input_border(color(t.input_border));
    g.set_rail_icon(color(t.rail_icon));
    g.set_rail_icon_active(color(t.rail_icon_active));
    g.set_rail_active_bg(color(t.rail_active_bg));
    g.set_tile_word(color(t.tile_word));
    g.set_tile_excel(color(t.tile_excel));
    g.set_tile_ppt(color(t.tile_ppt));
    g.set_tile_pdf(color(t.tile_pdf));
    g.set_tile_ocr(color(t.tile_ocr));

    g.set_highlight(color(t.highlight));
    g.set_noise_opacity(t.noise_opacity);

    g.set_radius_window(t.radius_window);
    g.set_radius_card(t.radius_card);
    g.set_radius_control(t.radius_control);

    g.set_font_family_ui(t.font_family_ui.as_str().into());
    g.set_font_family_mono(t.font_family_mono.as_str().into());
    let s = opts.font_scale;
    g.set_size_caption(scaled(t.size_caption, s));
    g.set_size_small(scaled(t.size_small, s));
    g.set_size_body(scaled(t.size_body, s));
    g.set_size_title(scaled(t.size_title, s));
    g.set_size_heading(scaled(t.size_heading, s));

    g.set_compact(opts.compact);
    let ms = |v: u32| -> i64 { if opts.reduce_motion { 0 } else { i64::from(v) } };
    g.set_motion_fast(ms(t.motion_fast_ms));
    g.set_motion_normal(ms(t.motion_normal_ms));
    g.set_motion_slow(ms(t.motion_slow_ms));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(alpha: u8) -> ResolvedTheme {
        let mut t = oa_theme::ThemeRegistry::new(std::path::PathBuf::from("themes"))
            .resolve("glass-dark", 30, false)
            .expect("built-in theme resolves");
        t.surface_glass = t.surface_glass.with_alpha(alpha);
        t
    }

    #[test]
    fn colors_keep_their_channels() {
        let c = color(Rgba {
            r: 1,
            g: 2,
            b: 3,
            a: 4,
        });
        assert_eq!((c.red(), c.green(), c.blue(), c.alpha()), (1, 2, 3, 4));
    }

    #[test]
    fn font_scale_rounds_to_whole_pixels() {
        assert!((scaled(14.0, 1.25) - 18.0).abs() < f32::EPSILON);
        assert!((scaled(11.0, 0.9) - 10.0).abs() < f32::EPSILON);
        assert!(
            (scaled(1.0, 0.1) - 1.0).abs() < f32::EPSILON,
            "never smaller than 1px"
        );
    }

    #[test]
    fn scrim_appears_only_when_the_tint_is_too_transparent() {
        assert_eq!(text_scrim(&theme(255)).alpha(), 0, "opaque tint needs no scrim");
        let scrim = text_scrim(&theme(20));
        assert!(
            scrim.alpha() > 20,
            "a nearly clear tint gets a scrim: {}",
            scrim.alpha()
        );
    }
}
