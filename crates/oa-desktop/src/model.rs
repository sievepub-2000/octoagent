//! What the agent sees of a window and how it names an element: pure, tested everywhere.
//!
//! After Cua Driver's design (docs/实测-CuaDriver-Windows-2026-09-25.md): every snapshot has a
//! generation, every element a token `s<generation>e<index>`, and a token from an older snapshot
//! is refused — the window may have changed since, and acting on a guess could hit the wrong
//! control.

use serde::Serialize;

/// One element the agent can act on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Element {
    pub index: u32,
    pub role: String,
    pub name: String,
    /// Current text of an input (never of a password field), at most 80 characters.
    pub value: Option<String>,
    /// What can be done in the background: invoke, toggle, expand, collapse, select, set_value.
    pub actions: Vec<String>,
    /// Screen rectangle: x, y, width, height.
    pub rect: [i32; 4],
}

/// A window as the agent reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    pub generation: u64,
    pub window: u64,
    pub title: String,
    pub elements: Vec<Element>,
}

impl Snapshot {
    #[must_use]
    pub fn token(&self, index: u32) -> String {
        token(self.generation, index)
    }

    /// The snapshot as text for the model.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = format!("Window {} \"{}\"\n", self.window, self.title);
        if self.elements.is_empty() {
            out.push_str("No elements that can be used were found.\n");
            return out;
        }
        out.push_str("Elements (pass the token to desktop.act / desktop.type):\n");
        for e in &self.elements {
            out.push_str(&format!("[{}] {} \"{}\"", self.token(e.index), e.role, e.name));
            if let Some(v) = &e.value {
                out.push_str(&format!(" = \"{v}\""));
            }
            if !e.actions.is_empty() {
                out.push_str(&format!(" ({})", e.actions.join(", ")));
            }
            let [x, y, w, h] = e.rect;
            out.push_str(&format!(" @{x},{y} {w}x{h}\n"));
        }
        out
    }
}

#[must_use]
pub fn token(generation: u64, index: u32) -> String {
    format!("s{generation}e{index}")
}

/// (generation, index) of a token.
#[must_use]
pub fn parse_token(token: &str) -> Option<(u64, u32)> {
    let (generation, index) = token.trim().strip_prefix('s')?.split_once('e')?;
    Some((generation.parse().ok()?, index.parse().ok()?))
}

/// Why a token cannot be used with the current snapshot, if it cannot.
#[must_use]
pub fn stale(token: &str, current: Option<(u64, usize)>) -> Option<String> {
    let Some((generation, index)) = parse_token(token) else {
        return Some(format!(
            "“{token}” is not an element token; take a snapshot with desktop.snapshot"
        ));
    };
    match current {
        None => Some("no snapshot yet; take one with desktop.snapshot".into()),
        Some((g, _)) if g != generation => Some(format!(
            "stale_element_token: {token} is from an older snapshot; take a new one with desktop.snapshot"
        )),
        Some((_, count)) if index == 0 || index as usize > count => {
            Some(format!("there is no element {token} in the snapshot"))
        }
        _ => None,
    }
}

/// Things `desktop.act` can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Invoke,
    Toggle,
    Expand,
    Collapse,
    Select,
    /// A real mouse click: the window comes to the front. Needs approval every time.
    Click,
}

impl Action {
    #[must_use]
    pub fn parse(s: &str) -> Option<Action> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "invoke" | "press" => Action::Invoke,
            "toggle" | "check" | "uncheck" => Action::Toggle,
            "expand" | "open" => Action::Expand,
            "collapse" | "close" => Action::Collapse,
            "select" => Action::Select,
            "click" => Action::Click,
            _ => return None,
        })
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Action::Invoke => "invoke",
            Action::Toggle => "toggle",
            Action::Expand => "expand",
            Action::Collapse => "collapse",
            Action::Select => "select",
            Action::Click => "click",
        }
    }

    /// Whether it takes the foreground (the user's mouse and keyboard focus).
    #[must_use]
    pub fn foreground(self) -> bool {
        self == Action::Click
    }
}

/// Role name of a UI Automation control type, for the elements worth listing.
#[must_use]
pub fn role(control_type: i32) -> Option<&'static str> {
    Some(match control_type {
        50000 => "button",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "edit",
        50005 => "link",
        50007 => "listitem",
        50011 => "menuitem",
        50013 => "radio",
        50015 => "slider",
        50016 => "spinner",
        50019 => "tab",
        50024 => "treeitem",
        50029 => "dataitem",
        50030 => "document",
        50031 => "splitbutton",
        50035 => "headeritem",
        _ => return None,
    })
}

/// Programs whose windows are read only with the user's approval every time (G2b): password
/// managers, banking, payment and trading software, matched on the process name.
const SENSITIVE_PROCESSES: &[&str] = &[
    "keepass",
    "keepassxc",
    "1password",
    "bitwarden",
    "lastpass",
    "dashlane",
    "enpass",
    "roboform",
    "nordpass",
    "keeper",
    "alipay",
    "wechatpay",
    "unionpay",
    "tdxw",
    "hexin",
    "thsmain",
    "futu",
    "tigerbrokers",
    "huatai",
];

/// Window-title words with the same meaning (browser tabs of online banking, a wallet …).
const SENSITIVE_TITLES: &[&str] = &[
    "password",
    "密码",
    "银行",
    "网银",
    "bank",
    "支付宝",
    "alipay",
    "财付通",
    "wallet",
    "钱包",
    "证券",
    "券商",
    "交易",
    "brokerage",
    "keepass",
    "1password",
    "bitwarden",
    "lastpass",
];

/// Whether reading this window needs the user's approval every time rather than once.
#[must_use]
pub fn is_sensitive_window(title: &str, process: &str) -> bool {
    let process = process.to_lowercase();
    let process = process.trim_end_matches(".exe");
    let title = title.to_lowercase();
    SENSITIVE_PROCESSES.iter().any(|p| process.contains(p))
        || SENSITIVE_TITLES.iter().any(|t| title.contains(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Snapshot {
        Snapshot {
            generation: 3,
            window: 0x1234,
            title: "无标题 - 记事本".into(),
            elements: vec![
                Element {
                    index: 1,
                    role: "menuitem".into(),
                    name: "文件(F)".into(),
                    value: None,
                    actions: vec!["expand".into()],
                    rect: [10, 30, 50, 20],
                },
                Element {
                    index: 2,
                    role: "document".into(),
                    name: "文本编辑器".into(),
                    value: Some("你好".into()),
                    actions: vec!["set_value".into()],
                    rect: [0, 60, 800, 500],
                },
            ],
        }
    }

    #[test]
    fn tokens_round_trip_and_older_ones_are_refused() {
        let s = snapshot();
        assert_eq!(s.token(2), "s3e2");
        assert_eq!(parse_token("s3e2"), Some((3, 2)));
        assert_eq!(parse_token("e2"), None);
        let current = Some((3, s.elements.len()));
        assert!(stale("s3e2", current).is_none());
        assert!(stale("s2e2", current).unwrap().starts_with("stale_element_token"));
        assert!(stale("s3e9", current).is_some());
        assert!(stale("s3e0", current).is_some());
        assert!(stale("s3e1", None).is_some());
        assert!(stale("button", current).is_some());
    }

    #[test]
    fn snapshots_render_with_tokens_values_and_actions() {
        let text = snapshot().render();
        assert!(
            text.contains("[s3e1] menuitem \"文件(F)\" (expand) @10,30 50x20"),
            "{text}"
        );
        assert!(
            text.contains("[s3e2] document \"文本编辑器\" = \"你好\" (set_value)"),
            "{text}"
        );
    }

    #[test]
    fn actions_and_roles() {
        assert_eq!(Action::parse("Invoke"), Some(Action::Invoke));
        assert_eq!(Action::parse("check"), Some(Action::Toggle));
        assert!(Action::parse("click").unwrap().foreground());
        assert!(!Action::Invoke.foreground());
        assert_eq!(Action::parse("drag"), None);
        assert_eq!(role(50000), Some("button"));
        assert_eq!(role(50033), None, "panes are containers, not listed");
    }

    #[test]
    fn sensitive_windows_are_recognised() {
        assert!(super::is_sensitive_window("数据库.kdbx - KeePass", "KeePass.exe"));
        assert!(super::is_sensitive_window(
            "招商银行 - Google Chrome",
            "chrome.exe"
        ));
        assert!(super::is_sensitive_window("Vault", "Bitwarden.exe"));
        assert!(super::is_sensitive_window("同花顺", "hexin.exe"));
        assert!(!super::is_sensitive_window("无标题 - 记事本", "notepad.exe"));
        assert!(!super::is_sensitive_window("设置", "SystemSettings.exe"));
    }
}
