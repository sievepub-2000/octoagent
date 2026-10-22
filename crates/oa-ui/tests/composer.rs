//! The composer's send / stop button (2026-10-18): the model chip pushed "Send" out of a narrow
//! panel, and a running task refused new messages. One button, in the input box's bottom-right
//! corner, is Send, and Stop while a task runs; it must always be inside the panel:
//! at the narrowest width, with every chip shown and the longest names, idle and running, in every
//! built-in language, at normal and compact density and the largest font. Headless, on Slint's
//! testing backend.
#![allow(clippy::expect_used)] // the helpers set up a test window; a failure is the test's

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use i_slint_backend_testing::ElementHandle;
use oa_ui::theme::ApplyOptions;
use slint::ComponentHandle;

struct Tr(Arc<oa_i18n::I18n>);
impl oa_ui::i18n::Translator for Tr {
    fn tr(&self, m: &str) -> String {
        self.0.tr(m)
    }
    fn trc(&self, c: &str, m: &str) -> String {
        self.0.trc(c, m)
    }
    fn trn(&self, s: &str, p: &str, n: u64) -> String {
        self.0.trn(s, p, n)
    }
    fn locale(&self) -> String {
        self.0.locale()
    }
    fn revision(&self) -> u32 {
        self.0.revision()
    }
}

/// (conversations rail hidden, icon rail hidden, panel width in px)
type Layout = (bool, bool, f32);

struct Case {
    app: oa_ui::AppWindow,
    i18n: Arc<oa_i18n::I18n>,
    what: String,
}

impl Case {
    fn new(layout: Layout, locale: &str, opts: &ApplyOptions) -> Self {
        let (history_hidden, rail_hidden, width) = layout;
        let app = oa_ui::AppWindow::new().expect("panel window");
        app.global::<oa_ui::ShellVM>().set_history_hidden(history_hidden);
        app.global::<oa_ui::ShellVM>().set_rail_hidden(rail_hidden);
        let i18n = Arc::new(oa_i18n::I18n::new(
            std::env::temp_dir().join("oa-ui-composer-test"),
        ));
        i18n.set_locale(locale).expect("built-in language");
        oa_ui::i18n::bind_global(&app.global::<oa_ui::I18n>(), Rc::new(Tr(Arc::clone(&i18n))));
        let themes = oa_theme::ThemeRegistry::new(std::env::temp_dir().join("oa-ui-composer-themes"));
        oa_ui::theme::apply(
            &app,
            &themes.resolve("glass-dark", 0, false).expect("theme"),
            opts,
        );
        app.window().set_size(slint::LogicalSize::new(width, 760.0));
        // Everything that widens the tool row at once: the longest names, background mode with
        // its output folder, a skill, the Goal chip.
        let composer = app.global::<oa_ui::ComposerVM>();
        composer.set_model_short("本地 · qwen38-flash-next-very-long-profile-name-from-the-provider".into());
        composer.set_work_mode("background".into());
        composer.set_output_dir(r"OctoAgent 输出\2026-10-18\一个很长很长的输出文件夹名字".into());
        composer.set_skill("long-skill-name-for-the-quarterly-report-writer".into());
        app.show().expect("show");
        let what = format!(
            "{width}px (history hidden {history_hidden}, rail hidden {rail_hidden}), {locale}, compact={}, font×{}",
            opts.compact, opts.font_scale
        );
        Self { app, i18n, what }
    }

    /// The one element named `msgid` (translated), which must lie inside the panel.
    fn inside(&self, msgid: &str) -> ElementHandle {
        let label = self.i18n.tr(msgid);
        let mut found: Vec<_> = ElementHandle::find_by_accessible_label(&self.app, &label).collect();
        assert_eq!(found.len(), 1, "exactly one {label:?} ({})", self.what);
        let e = found.remove(0);
        let (pos, size) = (e.absolute_position(), e.size());
        let win = self
            .app
            .window()
            .size()
            .to_logical(self.app.window().scale_factor());
        assert!(
            size.width > 0.0 && pos.x >= 0.0 && pos.x + size.width <= win.width + 0.5,
            "{label:?} at x={} w={} lies inside the {}px panel ({})",
            pos.x,
            size.width,
            win.width,
            self.what
        );
        e
    }

    /// The button sits inside the input box, at its bottom-right corner (2026-10-18: "at the
    /// far right of the composer", one button that turns into Stop), and is square.
    fn in_the_box(&self, e: &ElementHandle) {
        let input = self.inside("Instruction");
        let (b, bs) = (e.absolute_position(), e.size());
        let (i, is) = (input.absolute_position(), input.size());
        let gap_right = (i.x + is.width) - (b.x + bs.width);
        let gap_bottom = (i.y + is.height) - (b.y + bs.height);
        assert!(
            b.x >= i.x && b.y >= i.y && (0.0..=8.0).contains(&gap_right) && (0.0..=8.0).contains(&gap_bottom),
            "{:?} at ({}, {}) {}x{} sits in the input's bottom-right corner ({}, {}) {}x{} ({})",
            e.accessible_label(),
            b.x,
            b.y,
            bs.width,
            bs.height,
            i.x,
            i.y,
            is.width,
            is.height,
            self.what
        );
        assert!(
            (bs.width - bs.height).abs() <= 0.5,
            "a square button ({})",
            self.what
        );
    }

    /// Inside the input box's rectangle.
    fn within_the_box(&self, e: &ElementHandle) {
        let input = self.inside("Instruction");
        let (b, bs) = (e.absolute_position(), e.size());
        let (i, is) = (input.absolute_position(), input.size());
        assert!(
            b.x >= i.x
                && b.y >= i.y
                && b.x + bs.width <= i.x + is.width
                && b.y + bs.height <= i.y + is.height,
            "{:?} lies inside the input box ({})",
            e.accessible_label(),
            self.what
        );
    }

    fn count(&self, msgid: &str) -> usize {
        ElementHandle::find_by_accessible_label(&self.app, &self.i18n.tr(msgid)).count()
    }
}

#[test]
fn one_send_stop_button_sits_in_the_input_box_and_a_running_task_takes_more_messages() {
    i_slint_backend_testing::init_no_event_loop();
    let normal = ApplyOptions::default();
    let tight = ApplyOptions {
        font_scale: 1.25,
        compact: true,
        reduce_motion: true,
    };
    // The panel's minimum width is the 320 px glass area plus the rails that are shown
    // (conversations 208 px, icons 57 px): each minimum, and one wider panel.
    let layouts: [Layout; 4] = [
        (false, false, 585.0),
        (true, false, 377.0),
        (true, true, 320.0),
        (false, false, 900.0),
    ];
    for layout in layouts {
        for locale in ["en-US", "zh-CN", "ja-JP", "ko-KR"] {
            for opts in [&normal, &tight] {
                let case = Case::new(layout, locale, opts);
                let composer = case.app.global::<oa_ui::ComposerVM>();
                let chat = case.app.global::<oa_ui::ChatVM>();

                // Idle: Send, with and without text, in the box's corner.
                case.in_the_box(&case.inside("Send"));
                composer.set_text("write a short note".into());
                case.in_the_box(&case.inside("Send"));
                composer.set_text("".into());

                // Running: the same button is Stop; with text typed, a small arrow beside it adds
                // the text to the task, and Stop stays.
                let sent = Rc::new(RefCell::new(Vec::<String>::new()));
                let log = Rc::clone(&sent);
                composer.on_send(move |t| log.borrow_mut().push(t.to_string()));
                chat.set_running(true);
                case.in_the_box(&case.inside("Stop"));
                assert_eq!(case.count("Send"), 0, "Send became Stop ({})", case.what);
                assert_eq!(case.count("Add to the running task"), 0, "nothing to add yet");
                composer.set_text("also add a date".into());
                case.in_the_box(&case.inside("Stop"));
                let add = case.inside("Add to the running task");
                case.within_the_box(&add);
                add.invoke_accessible_default_action();
                assert_eq!(
                    *sent.borrow(),
                    ["also add a date"],
                    "sent while running ({})",
                    case.what
                );
                assert_eq!(composer.get_text(), "", "the input is cleared");
                case.in_the_box(&case.inside("Stop"));
                chat.set_running(false);
                case.app.hide().expect("hide");
            }
        }
    }
}

/// 0.1.26 device test: with the panel inactive and the text set through UI Automation
/// (ValuePattern), the first real click on Send did not send; the second did. The panel itself
/// must not eat that first click: an inactive panel gets activated by it and the same press and
/// release reach the button.
#[test]
fn the_first_click_on_send_in_an_inactive_panel_sends() {
    use slint::platform::{PointerEventButton, WindowEvent};

    i_slint_backend_testing::init_no_event_loop();
    let case = Case::new((true, true, 320.0), "en-US", &ApplyOptions::default());
    let composer = case.app.global::<oa_ui::ComposerVM>();
    let sent = Rc::new(RefCell::new(Vec::<String>::new()));
    let log = Rc::clone(&sent);
    composer.on_send(move |t| log.borrow_mut().push(t.to_string()));

    let window = case.app.window();
    window.dispatch_event(WindowEvent::WindowActiveChanged(false));
    let input = case.inside("Instruction");
    input.set_accessible_value("write a short note");
    assert_eq!(composer.get_text(), "write a short note", "UIA set the text");

    let send = case.inside("Send");
    let (pos, size) = (send.absolute_position(), send.size());
    let at = slint::LogicalPosition::new(pos.x + size.width / 2.0, pos.y + size.height / 2.0);
    // What Windows delivers for a click on an inactive window: activation, the move that put the
    // pointer there, then the press and the release.
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    window.dispatch_event(WindowEvent::PointerMoved { position: at });
    window.dispatch_event(WindowEvent::PointerPressed {
        position: at,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: at,
        button: PointerEventButton::Left,
    });
    assert_eq!(*sent.borrow(), ["write a short note"], "the first click sent");
    assert_eq!(composer.get_text(), "", "and cleared the input");

    // Activation arriving between the press and the release (focus moves in the middle of the
    // click) does not lose it either.
    composer.set_text("second note".into());
    window.dispatch_event(WindowEvent::WindowActiveChanged(false));
    window.dispatch_event(WindowEvent::PointerPressed {
        position: at,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    window.dispatch_event(WindowEvent::PointerReleased {
        position: at,
        button: PointerEventButton::Left,
    });
    assert_eq!(
        *sent.borrow(),
        ["write a short note", "second note"],
        "a click that activates the panel mid-way still sends"
    );
}
