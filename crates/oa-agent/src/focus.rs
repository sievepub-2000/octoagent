//! Keeping a task on what the user asked for (2026-10-18: "write a 100-character article" in a
//! docked Notepad searched the knowledge base and OneNote, and after a restart read files of an
//! unrelated project in the user's Documents).
//!
//! - [`keep_tool`]: with a plain editor docked, a small set of tools (the editor, files, the
//!   goal, skills) instead of the hundred or so of every program; the tools of other sources
//!   (knowledge base, memory, Office, other programs, the web) only when the request names them,
//!   so a small model goes straight to `editor.edit`.
//! - [`unasked`]: the files and folders a call would look at that lie outside the agent's own
//!   folder and that the conversation never mentioned; the gate asks the user before such a look.

/// Tool-name prefixes always offered with a plain editor docked.
const PLAIN_EDITOR_TOOLS: &[&str] = &["editor.", "file.", "text.edit", "task.", "skill."];

/// Tool-name prefixes always offered with Paint docked: drawing on its canvas, pictures, and a
/// look at the window (0.1.25: "画一只猫" with Paint docked drew with PowerPoint's shapes).
const PAINT_TOOLS: &[&str] = &[
    "paint.", "image.", "diagram.", "desktop.", "file.", "task.", "skill.",
];

/// The tools always offered with `app` docked, when that program gets a focused set.
fn focused(app: Option<oa_core::AppKind>) -> Option<&'static [&'static str]> {
    match app? {
        oa_core::AppKind::TextEditor => Some(PLAIN_EDITOR_TOOLS),
        oa_core::AppKind::ImageEditor => Some(PAINT_TOOLS),
        _ => None,
    }
}

/// Tool-name prefixes offered with a plain editor docked only when the request names their
/// source, with the words that do.
const ON_REQUEST: &[(&str, &[&str])] = &[
    (
        "document.",
        &[
            "word",
            "excel",
            "ppt",
            "powerpoint",
            "wps",
            "docx",
            "xlsx",
            "文档",
            "表格",
            "幻灯片",
            "演示",
        ],
    ),
    ("pdf.", &["pdf"]),
    ("image.", &["图片", "图像", "配图", "image", "picture"]),
    ("diagram.", &["图表", "流程图", "示意图", "diagram", "chart"]),
    ("desktop.", &["截图", "屏幕", "screenshot", "screen"]),
    ("kb.", &["知识库", "资料库", "knowledge", "kb", "weknora"]),
    (
        "mcp.",
        &["知识库", "weknora", "mcp", "扩展", "插件", "extension", "plugin"],
    ),
    (
        "memory.",
        &[
            "记忆", "记住", "忘记", "上次", "之前", "memory", "remember", "forget",
        ],
    ),
    ("onenote.", &["onenote", "笔记本"]),
    (
        "outlook.",
        &["outlook", "邮件", "邮箱", "日历", "mail", "calendar"],
    ),
    ("planner.", &["planner", "任务计划", "计划板"]),
    ("sharepoint.", &["sharepoint", "共享站点", "团队网站"]),
    ("access.", &["access", "数据库", "database"]),
    ("publisher.", &["publisher"]),
    ("project.", &["project", "项目计划", "甘特"]),
    ("visio.", &["visio", "流程图", "diagram"]),
    (
        "research.",
        &[
            "搜索", "查找", "调研", "资料", "网上", "联网", "search", "research", "web",
        ],
    ),
    (
        "browser.",
        &[
            "网页",
            "网站",
            "浏览器",
            "打开网址",
            "http",
            "www",
            "browser",
            "web",
        ],
    ),
    ("workflow.", &["批量", "后台", "batch", "background"]),
    ("prime.", &["代码", "编程", "code"]),
    ("cli.", &["命令", "命令行", "command", "cli"]),
];

/// Whether to offer the tool `name` in a task with `app` docked, for the request `request`: a
/// plain editor or Paint gets its own tools, the others only when the request names them.
#[must_use]
pub fn keep_tool(app: Option<oa_core::AppKind>, name: &str, request: &str) -> bool {
    // Drawing on Paint's canvas means nothing anywhere else.
    if name.starts_with("paint.") && app != Some(oa_core::AppKind::ImageEditor) {
        return false;
    }
    let Some(always) = focused(app) else {
        return true;
    };
    if always.iter().any(|p| name.starts_with(p)) {
        return true;
    }
    let request = request.to_lowercase();
    ON_REQUEST
        .iter()
        .filter(|(prefix, _)| name.starts_with(prefix))
        .any(|(_, words)| words.iter().any(|w| request.contains(w)))
}

/// The paths of `paths` that lie outside the agent's own folders and that `asked` (what the user
/// wrote in this conversation) does not mention.
///
/// A relative path or an empty one is the agent's default folder (the Desktop in front of the
/// user, the output folder in the background) and is never "unasked". An absolute one counts as
/// mentioned when the conversation names it, a folder above it, or its file name.
#[must_use]
pub fn unasked(paths: &[String], asked: &str) -> Vec<String> {
    let asked = norm(asked);
    paths
        .iter()
        .filter(|p| absolute(p) && !mentioned(&asked, &norm(p)))
        .cloned()
        .collect()
}

/// The folder of `path` (`path` itself when it names no file): what "allow for this
/// conversation" of a look covers.
#[must_use]
pub fn folder_of(path: &str) -> String {
    let p = norm(path);
    let p = p.trim_end_matches('\\');
    match p.rsplit_once('\\') {
        Some((dir, last)) if last.contains('.') => dir.to_owned(),
        _ => p.to_owned(),
    }
}

fn norm(s: &str) -> String {
    s.trim().trim_matches('"').to_lowercase().replace('/', "\\")
}

fn absolute(p: &str) -> bool {
    let p = p.trim().trim_matches('"');
    let b = p.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        || p.starts_with("\\\\")
        || p.starts_with('\\')
        || p.starts_with('/')
        || p.starts_with('%')
        || p.starts_with('~')
}

fn mentioned(asked: &str, path: &str) -> bool {
    let path = path.trim_end_matches('\\');
    if path.is_empty() {
        return false;
    }
    // The path or a folder above it; a drive, `C:\Users` or one user's home alone says nothing.
    let parts: Vec<&str> = path.split('\\').filter(|s| !s.is_empty()).collect();
    for n in (2..=parts.len()).rev() {
        if parts[1] == "users" && n <= 3 {
            break;
        }
        let prefix = parts[..n].join("\\");
        if asked.contains(&prefix) {
            return true;
        }
    }
    // Its file name ("notes.md"), when it is specific enough to mean that file.
    parts
        .last()
        .is_some_and(|name| name.contains('.') && name.chars().count() >= 5 && asked.contains(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oa_core::AppKind;

    #[test]
    fn a_docked_editor_gets_other_sources_only_when_the_request_names_them() {
        let write = "用记事本写一篇100字的文章";
        let editor = Some(AppKind::TextEditor);
        for name in [
            "kb.search",
            "memory.search",
            "onenote.list",
            "mcp.call",
            "research.search",
            "document.create",
            "desktop.screenshot",
            "weknora_search",
        ] {
            assert!(!keep_tool(editor, name, write), "{name}");
        }
        for name in [
            "editor.read",
            "editor.edit",
            "file.read",
            "text.edit",
            "task.set_goal",
        ] {
            assert!(keep_tool(editor, name, write), "{name}");
        }
        assert!(keep_tool(editor, "document.create", "把这篇文章另存成 Word 文档"));
        assert!(keep_tool(editor, "kb.search", "根据知识库里的资料写一段介绍"));
        assert!(keep_tool(
            editor,
            "onenote.list",
            "把 OneNote 里的笔记整理到记事本"
        ));
        // Other programs keep every tool.
        assert!(keep_tool(
            editor,
            "sharepoint.search",
            "在 SharePoint 上找那份合同"
        ));
        assert!(!keep_tool(editor, "planner.list", write));
        assert!(keep_tool(Some(AppKind::Word), "kb.search", write));
        assert!(keep_tool(None, "memory.search", write));
    }

    #[test]
    fn docked_paint_gets_drawing_tools_and_office_only_when_named() {
        let paint = Some(AppKind::ImageEditor);
        let cat = "画一只猫";
        for name in ["paint.draw", "image.generate", "desktop.snapshot", "file.show"] {
            assert!(keep_tool(paint, name, cat), "{name}");
        }
        for name in [
            "document.capabilities",
            "document.edit",
            "document.open",
            "document.create",
            "memory.search",
            "kb.search",
            "editor.edit",
            "visio.new",
            "visio.draw_diagram",
            "publisher.new",
        ] {
            assert!(!keep_tool(paint, name, cat), "{name}");
        }
        assert!(keep_tool(paint, "document.create", "把这只猫放进 PPT 里"));
        assert!(!keep_tool(Some(AppKind::Word), "paint.draw", cat));
        assert!(!keep_tool(None, "paint.draw", cat));
    }

    #[test]
    fn looking_outside_the_agent_folder_needs_a_mention() {
        let asked = "写一篇100字的文章";
        let p = |s: &str| vec![s.to_owned()];
        assert_eq!(
            unasked(&p(r"C:\Users\FPP\Documents\Codex\CONTINUE-1.md"), asked),
            p(r"C:\Users\FPP\Documents\Codex\CONTINUE-1.md")
        );
        assert_eq!(unasked(&p("%USERPROFILE%\\Documents"), asked).len(), 1);
        // The agent's own folder: relative names and the default.
        assert!(unasked(&p("notes.md"), asked).is_empty());
        assert!(unasked(&p(""), asked).is_empty());
        // Named by the user: the path, a folder above it, or the file name.
        let asked = r"把 D:\work\报告 里的内容总结一下，再看看 plan-2026.md";
        assert!(unasked(&p(r"D:\work\报告\第一章.txt"), asked).is_empty());
        assert!(unasked(&p("d:/work/报告"), asked).is_empty());
        assert!(unasked(&p(r"C:\Users\FPP\Desktop\plan-2026.md"), asked).is_empty());
        // "C:\Users" alone does not make every user folder mentioned.
        assert_eq!(unasked(&p(r"C:\Users\FPP\Documents"), r"C:\Users 下面").len(), 1);
    }
}
