//! The ≡ menu (§6.3): theme switching, transparency, and the pages that are not on the rail.

use oa_core::settings::Settings;
use oa_ui::MenuEntry;

/// Menu id of the transparency slider.
pub const TRANSPARENCY_ID: &str = "theme:transparency";

fn entry(id: &str, label: String, kind: &str) -> MenuEntry {
    MenuEntry {
        id: id.into(),
        label: label.into(),
        kind: kind.into(),
        enabled: true,
        ..Default::default()
    }
}

fn header(label: String) -> MenuEntry {
    MenuEntry {
        label: label.into(),
        kind: "header".into(),
        enabled: false,
        ..Default::default()
    }
}

fn separator() -> MenuEntry {
    MenuEntry {
        kind: "separator".into(),
        enabled: true,
        ..Default::default()
    }
}

/// A radio-style row: the active theme carries the check mark.
fn theme_row(id: &str, label: String, active: bool) -> MenuEntry {
    MenuEntry {
        id: format!("theme:{id}").into(),
        label: label.into(),
        kind: "check".into(),
        checked: active,
        enabled: true,
        ..Default::default()
    }
}

/// Build the ≡ menu for the current settings.
///
/// `themes` is `(id, display name)` for every installed theme, built-ins first.
pub fn main_menu(
    settings: &Settings,
    themes: &[(String, String)],
    tr: &dyn oa_ui::i18n::Translator,
) -> Vec<MenuEntry> {
    let active = settings.theme.id.as_str();
    let mut out = vec![header(tr.tr("Theme"))];
    for (id, name) in themes {
        out.push(theme_row(id, name.clone(), id == active));
    }
    out.push(theme_row("system", tr.tr("Follow system"), active == "system"));
    out.push(separator());
    // 0 % is opaque and 100 % is the clearest the backdrop allows, matching `theme.glass_opacity`
    // and the settings page — one meaning for the number, wherever the user changes it.
    out.push(MenuEntry {
        id: TRANSPARENCY_ID.into(),
        label: tr.tr("Transparency").into(),
        kind: "slider".into(),
        // Greyed out (but still shown) while the theme supplies its own transparency.
        enabled: !settings.theme.glass_opacity_follow_theme,
        value: i32::from(settings.theme.glass_opacity),
        ..Default::default()
    });
    out.push(separator());
    // The same top-level places as the bottom bar and rail, in the order they are used.
    out.push(entry("page:manage", tr.tr("Manage"), "item"));
    out.push(entry("page:history", tr.tr("History"), "item"));
    out.push(entry("page:settings", tr.tr("Settings"), "item"));
    out.push(entry("page:about", tr.tr("About OctoAgent"), "item"));
    out.push(separator());
    out.push(entry("app:quit", tr.tr("Quit"), "item"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Id;
    impl oa_ui::i18n::Translator for Id {
        fn tr(&self, m: &str) -> String {
            m.to_owned()
        }
        fn trc(&self, _: &str, m: &str) -> String {
            m.to_owned()
        }
        fn trn(&self, s: &str, p: &str, n: u64) -> String {
            if n == 1 { s.to_owned() } else { p.to_owned() }
        }
        fn locale(&self) -> String {
            "en-US".into()
        }
        fn revision(&self) -> u32 {
            0
        }
    }

    fn themes() -> Vec<(String, String)> {
        vec![
            ("glass-dark".into(), "Glass · Dark".into()),
            ("solid-light".into(), "Solid · Light".into()),
        ]
    }

    #[test]
    fn the_active_theme_is_the_checked_one() {
        let mut s = Settings::default();
        s.theme.id = "solid-light".into();
        let menu = main_menu(&s, &themes(), &Id);
        let checked: Vec<&str> = menu.iter().filter(|e| e.checked).map(|e| e.id.as_str()).collect();
        assert_eq!(checked, ["theme:solid-light"]);
    }

    #[test]
    fn the_slider_carries_the_stored_transparency() {
        let mut s = Settings::default();
        s.theme.glass_opacity = 42;
        let menu = main_menu(&s, &themes(), &Id);
        let slider = menu.iter().find(|e| e.id == TRANSPARENCY_ID).expect("slider row");
        assert_eq!((slider.kind.as_str(), slider.value), ("slider", 42));
        assert!(slider.enabled);
    }

    #[test]
    fn the_slider_is_disabled_when_the_theme_owns_transparency() {
        let mut s = Settings::default();
        s.theme.glass_opacity_follow_theme = true;
        let menu = main_menu(&s, &themes(), &Id);
        let slider = menu.iter().find(|e| e.id == TRANSPARENCY_ID).expect("slider row");
        assert!(
            !slider.enabled,
            "the theme supplies the value, so the slider cannot change it"
        );
    }
}
