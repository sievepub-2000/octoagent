//! WCAG 2.x contrast math and the theme contrast gate (§6.12.3).

use crate::spec::Rgba;

/// A contrast problem found by [`validate`].
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeIssue {
    /// Design-token name (e.g. `text.primary`).
    pub token: String,
    /// Measured contrast ratio.
    pub ratio: f64,
    /// Minimum required ratio.
    pub required: f64,
    /// Simulated backdrop the problem was found on.
    pub backdrop: String,
}

/// WCAG 2.x relative luminance of a color (alpha is ignored).
pub fn relative_luminance(c: Rgba) -> f64 {
    fn lin(v: u8) -> f64 {
        let s = f64::from(v) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

/// WCAG 2.x contrast ratio between two opaque colors (1..21).
pub fn contrast_ratio(fg: Rgba, bg: Rgba) -> f64 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Source-over alpha compositing of `top` onto `bottom`.
pub fn composite(top: Rgba, bottom: Rgba) -> Rgba {
    let sa = f64::from(top.a) / 255.0;
    let ba = f64::from(bottom.a) / 255.0;
    let out_a = sa + ba * (1.0 - sa);
    let channel = |t: u8, b: u8| -> u8 {
        if out_a == 0.0 {
            return 0;
        }
        let v = (f64::from(t) * sa + f64::from(b) * ba * (1.0 - sa)) / out_a;
        (v.round().clamp(0.0, 255.0)) as u8
    };
    Rgba {
        r: channel(top.r, bottom.r),
        g: channel(top.g, bottom.g),
        b: channel(top.b, bottom.b),
        a: (out_a * 255.0).round() as u8,
    }
}

/// Minimum contrast ratios for text tokens over the glass tint (§6.12.3).
const REQUIRED_PRIMARY: f64 = 4.5;
const REQUIRED_SECONDARY: f64 = 4.5;
const REQUIRED_MUTED: f64 = 3.0;

/// Check text contrast on the worst-case desktops (pure black and pure white).
///
/// The glass tint is composited over each backdrop; text tokens are then
/// measured against the composited result. Solid (opaque) themes are checked
/// against their own tint directly.
pub fn validate(theme: &crate::ResolvedTheme) -> Vec<ThemeIssue> {
    let mut issues = Vec::new();
    let backdrops = [
        (
            "#000000",
            Rgba {
                r: 0,
                g: 0,
                b: 0,
                a: 255,
            },
        ),
        (
            "#ffffff",
            Rgba {
                r: 255,
                g: 255,
                b: 255,
                a: 255,
            },
        ),
    ];
    let checks = [
        ("text.primary", theme.text_primary, REQUIRED_PRIMARY),
        ("text.secondary", theme.text_secondary, REQUIRED_SECONDARY),
        ("text.muted", theme.text_muted, REQUIRED_MUTED),
    ];
    for (name, backdrop) in backdrops {
        let base = composite(theme.surface_glass, backdrop);
        for (token, color, required) in checks {
            // Text may itself carry alpha (rare); composite it too.
            let over = composite(color, base);
            let ratio = contrast_ratio(over, base);
            if ratio < required {
                issues.push(ThemeIssue {
                    token: token.to_string(),
                    ratio,
                    required,
                    backdrop: name.to_string(),
                });
            }
        }
    }
    issues
}
