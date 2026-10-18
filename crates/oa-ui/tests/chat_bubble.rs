//! An agent reply that is still streaming keeps its bubble's full width (0.1.25 device report:
//! with the held-task card above it, the streaming bubble was one character wide and its text a
//! tall column of single characters; after Stop it was fine). Headless, on Slint's testing
//! backend.
#![allow(clippy::expect_used)] // the helpers set up a test window; a failure is the test's

use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, ModelRc, VecModel};

const REPLY: &str = "文档还是空的，我先打开 Excel 再写入表头和三行数据，然后检查每一列的格式是否正确。";

fn items(streaming: bool) -> ModelRc<oa_ui::ChatItem> {
    let held = oa_ui::ChatItem {
        id: "held-1".into(),
        kind: "held".into(),
        title: "The Excel window was closed".into(),
        subtitle: "How should the task go on?".into(),
        ..Default::default()
    };
    let reply = oa_ui::ChatItem {
        id: "agent-1".into(),
        kind: "agent".into(),
        text: REPLY.into(),
        blocks: ModelRc::new(VecModel::from(oa_ui::markdown::to_blocks(REPLY))),
        streaming,
        ..Default::default()
    };
    ModelRc::new(VecModel::from(vec![held, reply]))
}

#[test]
fn a_streaming_reply_below_a_held_card_keeps_its_width() {
    i_slint_backend_testing::init_no_event_loop();
    for width in [320.0_f32, 585.0, 900.0] {
        for streaming in [true, false] {
            let app = oa_ui::AppWindow::new().expect("panel window");
            app.global::<oa_ui::ShellVM>().set_history_hidden(true);
            app.global::<oa_ui::ShellVM>().set_rail_hidden(true);
            app.window().set_size(slint::LogicalSize::new(width, 760.0));
            let chat = app.global::<oa_ui::ChatVM>();
            chat.set_running(streaming);
            chat.set_items(items(streaming));
            app.show().expect("show");

            let found: Vec<_> = ElementHandle::find_by_accessible_label(&app, REPLY).collect();
            assert_eq!(
                found.len(),
                1,
                "one reply bubble ({width}px, streaming {streaming})"
            );
            let bubble = found[0].size();
            // The text is longer than one line at every width, so the bubble takes (nearly)
            // the whole 90 % it may use; a collapsed one is a few pixels wide.
            assert!(
                bubble.width >= width * 0.6,
                "the reply bubble is {}px wide in a {width}px panel (streaming {streaming})",
                bubble.width
            );
        }
    }
}
