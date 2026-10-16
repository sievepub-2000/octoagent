//! Live edits in the real Notepad: `cargo test -p oa-desktop --test editor_live -- --ignored --nocapture`.
//! Opens a Notepad window with a scratch file, types into it through `editor.edit`'s code path while
//! "the user" types elsewhere through the same control, checks the text, then closes Notepad
//! without saving.
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use std::sync::Arc;
use std::time::Duration;

use oa_agent::TextWindow;
use oa_desktop::editor::EditorWindow;
use oa_tools::files::live::edit_live;
use oa_tools::files::text::TextOp;

fn notepad_window(pid: u32) -> Option<oa_core::WindowRef> {
    use oa_platform::WindowSystem;
    oa_platform_windows::WinWindows
        .enumerate(&oa_platform::WindowFilter::default())
        .ok()?
        .into_iter()
        .find(|w| w.pid == pid || w.process.eq_ignore_ascii_case("notepad.exe"))
}

#[test]
#[ignore = "opens Notepad on the desktop"]
fn notepad_is_edited_live_while_the_user_types() {
    let dir = std::env::temp_dir().join(format!("oa-editor-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let file = dir.join("live.txt");
    std::fs::write(&file, "计划\r\n预算：\r\n旧的\r\n人员：\r\nAnn\r\n").expect("file");
    let mut child = std::process::Command::new("notepad.exe")
        .arg(&file)
        .spawn()
        .expect("notepad");
    let mut window = None;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(200));
        window = notepad_window(child.id()).filter(|w| w.title.contains("live"));
        if window.is_some() {
            break;
        }
    }
    let window = window.expect("the Notepad window");
    println!("window: {:?} {}", window.process, window.title);
    let _close = CloseOnDrop(window.pid);
    let editor = EditorWindow::of_id(window.id, &window.title).expect("its text control");
    let before = editor.text().expect("text");
    assert!(before.contains("预算："), "{before:?}");

    // "The user" puts the caret in the title and types there while the agent writes below.
    let user = EditorWindow::of_id(window.id, &window.title).expect("ctl");
    user.select(1, 1).expect("caret");
    let typing = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        user.select(1, 1).unwrap();
        user.replace_selection("【用户】").unwrap();
    });
    let progress: oa_office::ProgressSink = Arc::new(|_| {});
    let mode = oa_office::WriteMode::Typed(oa_typing::profile_of(
        &oa_core::settings::TypingSettings::default(),
    ));
    let report = edit_live(
        &editor,
        &[
            TextOp::ReplaceLines {
                from: 3,
                to: 3,
                text: "总计：120 万元，按季度拨付".into(),
            },
            TextOp::Append { text: "Bob".into() },
        ],
        false,
        &mode,
        &oa_office::RunControl::default(),
        &progress,
        &|ms| std::thread::sleep(Duration::from_millis(ms)),
    )
    .expect("live edit");
    typing.join().unwrap();
    let after = editor.text().expect("text");
    println!("after: {after:?}\nreport: {report:?}");
    assert!(after.contains("总计：120 万元，按季度拨付"), "{after:?}");
    assert!(!after.contains("旧的"), "{after:?}");
    assert!(after.contains("【用户】"), "the user's typing is kept: {after:?}");
    assert!(after.trim_end().ends_with("Bob"), "{after:?}");
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "opens Notepad on the desktop"]
fn a_markdown_section_is_rewritten_live_in_notepad() {
    let dir = std::env::temp_dir().join(format!("oa-editor-md-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let file = dir.join("plan-live.md");
    std::fs::write(&file, "# 计划\r\n\r\n## 预算\r\n旧的\r\n\r\n## 人员\r\nAnn\r\n").expect("file");
    let mut child = std::process::Command::new("notepad.exe")
        .arg(&file)
        .spawn()
        .expect("notepad");
    let mut window = None;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(200));
        window = notepad_window(child.id()).filter(|w| w.title.contains("plan-live"));
        if window.is_some() {
            break;
        }
    }
    let window = window.expect("the Notepad window");
    let _close = CloseOnDrop(window.pid);
    let editor = EditorWindow::of_id(window.id, &window.title).expect("its text control");
    let before = editor.text().expect("text");
    println!("before: {before:?}");
    assert!(
        before.contains("## 预算"),
        "the Markdown view, with its marks: {before:?}"
    );
    let progress: oa_office::ProgressSink = Arc::new(|_| {});
    let mode = oa_office::WriteMode::Typed(oa_typing::profile_of(
        &oa_core::settings::TypingSettings::default(),
    ));
    edit_live(
        &editor,
        &[TextOp::ReplaceSection {
            heading: "预算".into(),
            text: "- 总计 120 万元\n- 按季度拨付".into(),
            with_heading: false,
        }],
        true,
        &mode,
        &oa_office::RunControl::default(),
        &progress,
        &|ms| std::thread::sleep(Duration::from_millis(ms)),
    )
    .expect("live edit");
    let after = editor.text().expect("text");
    println!("after: {after:?}");
    assert_eq!(
        after,
        "# 计划\n\n## 预算\n- 总计 120 万元\n- 按季度拨付\n\n## 人员\nAnn\n"
    );
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
/// Closes the Notepad window without saving, also when the test fails (Windows 11 starts Notepad
/// through an alias, so the window belongs to another process than the one spawned).
struct CloseOnDrop(u32);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &self.0.to_string(), "/F"])
            .output();
    }
}
