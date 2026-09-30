//! Docking bridge (§6.4, §7): keeps `DockVM` / `ShellVM` in sync with the docking engine.

use oa_core::WindowRef;
use oa_core::bus::{DockSide, DockState};
use oa_ui::{DockInfo, MenuEntry};

/// Menu id prefix for "dock to this window" entries.
pub const PICK_PREFIX: &str = "dock:";

/// View state of the dock strip for one engine state.
pub fn info_of(state: &DockState, countdown: u32) -> DockInfo {
    let mut info = DockInfo {
        state: "idle".into(),
        side: "right".into(),
        ..Default::default()
    };
    match state {
        DockState::Floating => {}
        DockState::Picking { secs_left } => {
            info.state = "picking".into();
            info.countdown = i32::try_from(*secs_left).unwrap_or(0);
        }
        DockState::Docked { target, side } => {
            info.state = "docked".into();
            fill_target(&mut info, target);
            info.side = side_str(*side).into();
        }
        DockState::TargetHidden { target } => {
            info.state = "minimized".into();
            fill_target(&mut info, target);
        }
        DockState::Lost { reason } => {
            info.state = "idle".into();
            info.reason = reason.as_str().into();
        }
    }
    if info.countdown == 0 && countdown > 0 {
        info.countdown = i32::try_from(countdown).unwrap_or(0);
    }
    info
}

fn fill_target(info: &mut DockInfo, target: &WindowRef) {
    info.process = target.process.as_str().into();
    info.doc_name = document_name(target).into();
    info.app = app_id(target).into();
}

/// `"right"` / `"left"`.
pub fn side_str(side: DockSide) -> &'static str {
    match side {
        DockSide::Left => "left",
        DockSide::Right => "right",
    }
}

/// Tile id of a window's application (used for the step-card icon colors).
pub fn app_id(target: &WindowRef) -> &'static str {
    use oa_core::AppKind as A;
    match target.app {
        A::Word | A::WpsWriter => "word",
        A::Excel | A::WpsSheets => "excel",
        A::PowerPoint | A::WpsPresentation => "ppt",
        A::PdfViewer => "pdf",
        _ => "",
    }
}

/// Document name from a window title: Office and most editors use
/// "<document> - <application>"; the application suffix is dropped.
pub fn document_name(target: &WindowRef) -> String {
    let title = target.title.trim();
    if title.is_empty() {
        return target.process.clone();
    }
    // Word: "报告.docx - Word"; Notepad: "无标题 - 记事本"; VS Code: "file - folder - Visual Studio Code".
    let cut = title.rsplit_once(" - ").map_or(title, |(head, _tail)| head);
    let cut = cut.trim_start_matches('*').trim();
    if cut.is_empty() {
        title.to_owned()
    } else {
        cut.to_owned()
    }
}

/// Menu shown by the "Dock" button (§6.4): pick by click, then the candidate list.
pub fn dock_menu(candidates: &[WindowRef], tr: &dyn oa_ui::i18n::Translator) -> Vec<MenuEntry> {
    let mut out = vec![
        MenuEntry {
            id: "dock:pick".into(),
            label: tr.tr("Click the window to dock to…").into(),
            kind: "item".into(),
            enabled: true,
            ..Default::default()
        },
        MenuEntry {
            kind: "separator".into(),
            enabled: true,
            ..Default::default()
        },
        MenuEntry {
            id: String::new().into(),
            label: tr.tr("Open windows").into(),
            kind: "header".into(),
            enabled: false,
            ..Default::default()
        },
    ];
    for w in candidates.iter().take(12) {
        out.push(MenuEntry {
            id: format!("{PICK_PREFIX}{}", w.id.0).into(),
            label: format!("{} · {}", short(&document_name(w), 28), w.process).into(),
            kind: "item".into(),
            enabled: true,
            ..Default::default()
        });
    }
    if candidates.is_empty() {
        out.push(MenuEntry {
            id: String::new().into(),
            label: tr.tr("No dockable window found").into(),
            kind: "item".into(),
            enabled: false,
            ..Default::default()
        });
    }
    out
}

/// Middle-ellipsis for long document names.
pub fn short(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max {
        return s.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    // `max` characters in all: the head gets the larger half of what the ellipsis leaves.
    let keep = max - 1;
    let head_len = keep.div_ceil(2);
    let head: String = chars.iter().take(head_len).collect();
    let tail: String = chars.iter().skip(chars.len() - (keep - head_len)).collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use oa_core::{AppKind, WindowId};

    fn wref(title: &str, process: &str, app: AppKind) -> WindowRef {
        WindowRef {
            id: WindowId(7),
            pid: 1,
            app,
            title: title.into(),
            process: process.into(),
            class: String::new(),
        }
    }

    #[test]
    fn document_names_drop_the_application_suffix() {
        assert_eq!(
            document_name(&wref("报告.docx - Word", "WINWORD.EXE", AppKind::Word)),
            "报告.docx"
        );
        assert_eq!(
            document_name(&wref("*无标题 - 记事本", "notepad.exe", AppKind::TextEditor)),
            "无标题"
        );
        assert_eq!(
            document_name(&wref("", "notepad.exe", AppKind::TextEditor)),
            "notepad.exe"
        );
        assert_eq!(document_name(&wref("single", "x.exe", AppKind::Other)), "single");
    }

    #[test]
    fn states_map_to_the_strip() {
        let docked = DockState::Docked {
            target: wref("a.docx - Word", "WINWORD.EXE", AppKind::Word),
            side: DockSide::Left,
        };
        let info = info_of(&docked, 0);
        assert_eq!(
            (info.state.as_str(), info.side.as_str(), info.app.as_str()),
            ("docked", "left", "word")
        );
        assert_eq!(info.doc_name, "a.docx");
        assert_eq!(info_of(&DockState::Picking { secs_left: 3 }, 0).countdown, 3);
        assert_eq!(
            info_of(
                &DockState::Lost {
                    reason: "closed".into()
                },
                0
            )
            .reason,
            "closed"
        );
        assert_eq!(info_of(&DockState::Floating, 0).state, "idle");
    }

    #[test]
    fn menu_lists_candidates_and_handles_empty() {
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
        let cands = vec![wref("a.docx - Word", "WINWORD.EXE", AppKind::Word)];
        let menu = dock_menu(&cands, &Id);
        assert_eq!(menu[0].id, "dock:pick");
        assert!(
            menu.iter()
                .any(|e| e.id.starts_with(PICK_PREFIX) && e.label.contains("a.docx"))
        );
        let empty = dock_menu(&[], &Id);
        assert!(empty.last().is_some_and(|e| !e.enabled));
    }

    #[test]
    fn long_names_are_shortened_in_the_middle() {
        let s = short("这是一个非常长的文档名称需要被截断处理测试用例", 12);
        assert!(s.chars().count() <= 12, "{s}");
        assert!(s.contains('…'));
        assert_eq!(short("short", 12), "short");
        // Tiny budgets used to underflow (and panic in debug builds).
        assert_eq!(short("abcdef", 0), "");
        assert_eq!(short("abcdef", 1), "…");
        assert_eq!(short("abcdef", 2), "a…");
        assert_eq!(short("abcdef", 3), "a…f");
        assert_eq!(short("abcdef", 4), "ab…f");
    }
}
