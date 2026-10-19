//! The ≡ menu (§6.3): theme switching, transparency, and the pages that are not on the rail.

use oa_core::settings::{ApprovalPolicy, Settings};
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

/// Menu ids of the model menu's rows start with this, followed by the profile id.
pub const MODEL_PREFIX: &str = "model:";

/// The model menu (title-bar chip and composer chip): every configured profile, the one tasks
/// use checked, then the model settings.
pub fn model_menu(settings: &Settings, tr: &dyn oa_ui::i18n::Translator) -> Vec<MenuEntry> {
    let active = crate::agent_host::chat_profile(&settings.llm).map(|p| p.id.as_str());
    let mut out = vec![header(tr.tr("Model"))];
    for p in &settings.llm.profiles {
        let label = if p.name.is_empty() {
            p.model.clone()
        } else {
            p.name.clone()
        };
        out.push(MenuEntry {
            id: format!("{MODEL_PREFIX}{}", p.id).into(),
            label: label.into(),
            kind: "check".into(),
            checked: Some(p.id.as_str()) == active,
            enabled: true,
            ..Default::default()
        });
    }
    out.push(separator());
    out.push(entry("page:settings", tr.tr("Settings"), "item"));
    out
}

/// Menu ids of the permission menu's rows start with this, followed by the settings value.
pub const APPROVAL_PREFIX: &str = "approval:";

/// Name of a permission mode, as the chat bar and the settings page show it.
pub fn approval_label(p: ApprovalPolicy) -> &'static str {
    match p {
        ApprovalPolicy::EveryStep => "Ask every step",
        ApprovalPolicy::DangerousOnly => "Smart approval",
        ApprovalPolicy::FullAccess => "Full autonomy",
    }
}

/// What a permission mode means, for the chat-bar chip's tooltip.
pub fn approval_hint(p: ApprovalPolicy) -> &'static str {
    match p {
        ApprovalPolicy::EveryStep => {
            "Permissions: ask every step. The agent asks before every step that changes anything; only reading runs on its own."
        }
        ApprovalPolicy::DangerousOnly => {
            "Permissions: smart approval. Edits and saves in your documents run on their own; moving or deleting files, the network, commands, other programs and windows ask first."
        }
        ApprovalPolicy::FullAccess => {
            "Permissions: full autonomy. Nothing is asked; every step is written to the operation log."
        }
    }
}

/// Icon of a permission mode's chip.
pub fn approval_icon(p: ApprovalPolicy) -> &'static str {
    match p {
        ApprovalPolicy::EveryStep => "shield",
        ApprovalPolicy::DangerousOnly => "shield-check",
        ApprovalPolicy::FullAccess => "shield-off",
    }
}

/// The permission menu (composer chip): the three modes, the one in force checked.
pub fn approval_menu(settings: &Settings, tr: &dyn oa_ui::i18n::Translator) -> Vec<MenuEntry> {
    let active = settings.agent.approval_policy;
    let mut out = vec![header(tr.tr("Permissions"))];
    for p in ApprovalPolicy::ALL {
        out.push(MenuEntry {
            id: format!("{APPROVAL_PREFIX}{}", p.key()).into(),
            label: tr.tr(approval_label(p)).into(),
            kind: "check".into(),
            checked: p == active,
            enabled: true,
            ..Default::default()
        });
    }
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

    #[test]
    fn the_model_menu_checks_the_profile_tasks_use() {
        let mut s = Settings::default();
        let first = s.llm.profiles.first().cloned().expect("a default profile");
        let mut other = first.clone();
        other.id = "other".into();
        other.name = String::new();
        other.model = "other-model".into();
        s.llm.profiles.push(other);
        s.llm.default_profile = "other".into();
        s.llm.role_mapping.chat = None;
        let menu = model_menu(&s, &Id);
        let checked: Vec<&str> = menu.iter().filter(|e| e.checked).map(|e| e.id.as_str()).collect();
        assert_eq!(checked, ["model:other"]);
        // A profile without a name is shown by its model.
        assert!(
            menu.iter()
                .any(|e| e.id == "model:other" && e.label == "other-model")
        );
    }

    #[test]
    fn the_permission_menu_lists_three_modes_and_checks_the_one_in_force() {
        let mut s = Settings::default();
        let menu = approval_menu(&s, &Id);
        let rows: Vec<(&str, &str, bool)> = menu
            .iter()
            .filter(|e| e.kind == "check")
            .map(|e| (e.id.as_str(), e.label.as_str(), e.checked))
            .collect();
        assert_eq!(
            rows,
            [
                ("approval:every_step", "Ask every step", false),
                ("approval:dangerous_only", "Smart approval", true),
                ("approval:full_access", "Full autonomy", false),
            ],
            "smart approval is the default"
        );
        s.agent.approval_policy = ApprovalPolicy::FullAccess;
        let menu = approval_menu(&s, &Id);
        let checked: Vec<&str> = menu.iter().filter(|e| e.checked).map(|e| e.id.as_str()).collect();
        assert_eq!(checked, ["approval:full_access"]);
    }

    #[test]
    fn every_permission_mode_has_its_own_icon_and_hint() {
        let icons: std::collections::HashSet<_> =
            ApprovalPolicy::ALL.iter().map(|p| approval_icon(*p)).collect();
        assert_eq!(icons.len(), 3);
        for p in ApprovalPolicy::ALL {
            assert!(approval_hint(p).starts_with("Permissions: "), "{p:?}");
        }
    }
}
