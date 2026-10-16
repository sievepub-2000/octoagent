//! A plain editor window (Notepad, WordPad…) as an [`oa_agent::TextWindow`]: the live editor tools
//! (`editor.read`, `editor.edit`) read and change it through its own text control
//! ([`oa_platform_windows::editctl`]), in front of the user.

use oa_agent::TextWindow;
use oa_core::{AppKind, WindowRef};
use oa_platform_windows::editctl::EditCtl;

/// The editor the panel is docked to.
pub struct EditorWindow {
    id: u64,
    title: String,
    ctl: EditCtl,
}

impl EditorWindow {
    /// `window` as a live editor, when it is a plain editor with a text control.
    pub fn of(window: &WindowRef) -> Option<EditorWindow> {
        if window.app != AppKind::TextEditor {
            return None;
        }
        Self::of_id(window.id, &window.title)
    }

    /// The editor in the top-level window `id`, whatever it was classified as. A Markdown file in
    /// the Windows 11 Notepad is switched to its Markdown view first (the formatted view hides the
    /// marks from the text).
    pub fn of_id(id: oa_core::WindowId, title: &str) -> Option<EditorWindow> {
        let t = title.to_lowercase();
        if t.contains(".md") || t.contains(".markdown") {
            oa_platform_windows::editctl::notepad_show_markdown(id);
        }
        EditCtl::find(id).map(|ctl| EditorWindow {
            id: id.0,
            title: title.to_owned(),
            ctl,
        })
    }
}

impl TextWindow for EditorWindow {
    fn window_id(&self) -> u64 {
        self.id
    }
    fn title(&self) -> String {
        self.title.clone()
    }
    fn text(&self) -> Result<String, String> {
        self.ctl.text()
    }
    fn selection(&self) -> Option<(usize, usize)> {
        let text = self.ctl.text().ok()?;
        self.ctl.selection(&text)
    }
    fn select(&self, start: usize, end: usize) -> Result<(), String> {
        let text = self.ctl.text()?;
        self.ctl.select(&text, start, end)
    }
    fn replace_selection(&self, text: &str) -> Result<(), String> {
        self.ctl.replace_selection(text)
    }
    fn scroll_to_caret(&self) {
        self.ctl.scroll_to_caret();
    }
}
