#![windows_subsystem = "windows"]
//! OctoAgent M0 spike: main assembly.
//!
//! Wires the Slint glass panel (`ui/app.slint`), the system backdrop blur
//! (`backdrop`), runtime theming (`theme`), the system tray, the magnetic
//! docking engine (`oa-spike-dock`) and periodic metrics (`metrics`).

mod backdrop;
mod metrics;
mod theme;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use anyhow::Result;
use oa_spike_dock::{DockConfig, DockStatus, Docker};
use slint::winit_030::WinitWindowAccessor;
use slint::{
    ComponentHandle, ModelRc, RenderingState, SetRenderingNotifierError, SharedString, Timer,
    TimerMode, VecModel, Weak,
};
use tracing::info;

use backdrop::Backdrop;
use theme::ThemeId;

slint::include_modules!();

/// Immutable configuration parsed from the command line.
struct Config {
    theme: ThemeId,
    backdrop_requested: Backdrop,
    opacity: u8,
    start_hidden: bool,
}

thread_local! {
    /// Current user opacity (0-100), read by `backdrop::apply`.
    static USER_OPACITY: Cell<u8> = const { Cell::new(30) };
}

fn user_opacity() -> u8 {
    USER_OPACITY.with(|o| o.get())
}

fn set_user_opacity(v: u8) {
    USER_OPACITY.with(|o| o.set(v));
}

/// Shared mutable state accessed from many callbacks.
struct AppState {
    metrics: Rc<metrics::Metrics>,
    theme: Cell<ThemeId>,
    /// Backdrop the user asked for (kept even after a Mica->Acrylic fallback).
    backdrop_requested: Cell<Backdrop>,
    /// Backdrop that is actually in effect right now.
    backdrop_actual: Cell<Backdrop>,
    docker: RefCell<Option<Docker>>,
    /// HWND currently used to build the Docker (detects window recreation).
    docker_hwnd: Cell<Option<isize>>,
    /// Docking countdown: 0 = inactive, otherwise seconds left.
    countdown: Cell<u32>,
    /// Keeps the running countdown timer alive.
    countdown_timer: RefCell<Option<Timer>>,
    /// Polls until the panel HWND exists, then applies backdrop + docker.
    hwnd_timer: RefCell<Option<Timer>>,
    /// Keeps the periodic metrics timer alive.
    metrics_timer: RefCell<Option<Timer>>,
    /// Keeps pending 400 ms echo timers alive until they fire.
    echo_timers: RefCell<Vec<Timer>>,
    /// Tracks window visibility (Slint has no portable is_visible getter).
    visible: Cell<bool>,
}

fn main() -> Result<()> {
    // Metrics start at the very first line of main.
    let metrics = Rc::new(metrics::Metrics::new());
    let config = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            eprintln!("{}", usage());
            std::process::exit(2);
        }
    };

    init_tracing();
    set_user_opacity(config.opacity);
    info!(
        theme = config.theme.as_str(),
        backdrop = config.backdrop_requested.as_str(),
        opacity = config.opacity,
        start_hidden = config.start_hidden,
        "starting oa-spike-glass"
    );

    run(config, metrics)
}

fn usage() -> &'static str {
    "usage: oa-spike-glass [--theme glass-dark|glass-light|solid-dark|solid-light]\n\
    \x20                     [--backdrop acrylic|blur|mica|none] [--opacity 0-100]\n\
    \x20                     [--start-hidden]"
}

fn parse_args() -> Result<Config> {
    let mut cfg = Config {
        theme: ThemeId::GlassDark,
        backdrop_requested: Backdrop::Acrylic,
        opacity: 30,
        start_hidden: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut value = |name: &str| -> Result<String> {
            it.next().ok_or_else(|| anyhow::anyhow!("--{name} needs a value"))
        };
        match a.as_str() {
            "--theme" => {
                let v = value("theme")?;
                cfg.theme =
                    ThemeId::parse(&v).ok_or_else(|| anyhow::anyhow!("invalid --theme: {v}"))?;
            }
            "--backdrop" => {
                let v = value("backdrop")?;
                cfg.backdrop_requested = Backdrop::parse(&v)
                    .ok_or_else(|| anyhow::anyhow!("invalid --backdrop: {v}"))?;
            }
            "--opacity" => {
                let v = value("opacity")?;
                let n: u32 = v.parse().map_err(|_| anyhow::anyhow!("invalid --opacity: {v}"))?;
                if n > 100 {
                    anyhow::bail!("--opacity must be 0-100, got {n}");
                }
                cfg.opacity = n as u8;
            }
            "--start-hidden" => cfg.start_hidden = true,
            "-h" | "--help" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            other => anyhow::bail!("unknown argument: {other}"),
        }
    }
    Ok(cfg)
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

// ── Application wiring ─────────────────────────────────────────────────────

fn run(config: Config, metrics: Rc<metrics::Metrics>) -> Result<()> {
    let app = AppWindow::new()?;
    metrics.mark("window_created");

    let state = Rc::new(AppState {
        metrics: metrics.clone(),
        theme: Cell::new(config.theme),
        backdrop_requested: Cell::new(config.backdrop_requested),
        backdrop_actual: Cell::new(Backdrop::None),
        docker: RefCell::new(None),
        docker_hwnd: Cell::new(None),
        countdown: Cell::new(0),
        countdown_timer: RefCell::new(None),
        metrics_timer: RefCell::new(None),
        hwnd_timer: RefCell::new(None),
        echo_timers: RefCell::new(Vec::new()),
        visible: Cell::new(!config.start_hidden),
    });

    // Initial messages (mirrors the user's first-draft screenshot).
    let model = Rc::new(VecModel::from(vec![
        ChatMessage { role: "agent".into(), text: "How can I help you today?".into() },
        ChatMessage { role: "user".into(), text: "Organize my files.".into() },
    ]));
    app.set_messages(ModelRc::from(model.clone()));
    MESSAGES.with(|m| *m.borrow_mut() = Some(model.clone()));

    // First-frame milestone (fires once).
    // The winit window (and its HWND) only exists once the event loop has rendered the first
    // frame, so the backdrop and the docker are set up right after it.
    let first_frame = Rc::new(Cell::new(false));
    let m2 = metrics.clone();
    let notifier_result = app.window().set_rendering_notifier(move |s, _| {
        if let RenderingState::AfterRendering = s {
            if !first_frame.get() {
                first_frame.set(true);
                m2.mark("first_frame");

            }
        }
    });
    if let Err(e) = notifier_result {
        match e {
            SetRenderingNotifierError::AlreadySet => {
                tracing::error!("rendering notifier already set: {e}")
            }
            other => tracing::warn!("rendering notifier unsupported: {other}"),
        }
    }

    apply_theme_and_backdrop(&app, &state);

    // ── Window behavior callbacks ──────────────────────────────────────
    app.on_titlebar_pressed({
        let weak = app.as_weak();
        move || {
            if let Some(a) = weak.upgrade() {
                let r: Option<Option<String>> =
                    a.window().with_winit_window(|w| w.drag_window().err().map(|e| e.to_string()));
                if let Some(Some(e)) = r {
                    tracing::warn!("drag_window failed: {e}");
                }
            }
        }
    });
    app.on_minimize_clicked({
        let weak = app.as_weak();
        move || {
            if let Some(a) = weak.upgrade() {
                let _: Option<()> = a.window().with_winit_window(|w| w.set_minimized(true));
            }
        }
    });
    app.on_close_clicked({
        let weak = app.as_weak();
        let s = state.clone();
        move || {
            if let Some(a) = weak.upgrade() {
                if let Err(e) = a.hide() {
                    tracing::warn!("hide failed: {e}");
                } else {
                    s.visible.set(false);
                }
            }
        }
    });

    // ── Docking callbacks ──────────────────────────────────────────────
    app.on_dock_clicked({
        let weak = app.as_weak();
        let state = state.clone();
        move || start_dock_countdown(&weak, &state)
    });
    app.on_undock_clicked({
        let state = state.clone();
        move || {
            if let Some(d) = state.docker.borrow().as_ref() {
                d.undock();
            }
        }
    });

    // ── Chat / misc callbacks ──────────────────────────────────────────
    app.on_send({
        let weak = app.as_weak();
        let state = state.clone();
        let model = model.clone();
        move |text| handle_send(&weak, &state, &model, text.to_string())
    });
    app.on_theme_selected({
        let weak = app.as_weak();
        let state = state.clone();
        move |id| {
            if let Some(a) = weak.upgrade() {
                if let Some(t) = ThemeId::parse(&id) {
                    set_theme(&a, &state, t);
                } else {
                    push_message(&model_of(&a), "system", format!("未知主题：{id}"));
                }
            }
        }
    });
    app.on_app_tile_clicked({
        let weak = app.as_weak();
        move |id| placeholder(&weak, "应用快捷方式", &id)
    });
    app.on_rail_clicked({
        let weak = app.as_weak();
        move |id| placeholder(&weak, "右侧栏功能", &id)
    });
    app.on_settings_clicked({
        let weak = app.as_weak();
        move || placeholder(&weak, "设置", "settings")
    });
    app.on_search_clicked({
        let weak = app.as_weak();
        move || placeholder(&weak, "搜索", "search")
    });

    // ── Tray ───────────────────────────────────────────────────────────
    let tray = AppTray::new()?;
    tray.on_show_toggle({
        let weak = app.as_weak();
        let state = state.clone();
        move || {
            if let Some(a) = weak.upgrade() {
                if state.visible.get() {
                    if let Err(e) = a.hide() {
                        tracing::warn!("hide failed: {e}");
                    } else {
                        state.visible.set(false);
                    }
                } else {
                    if let Err(e) = a.show() {
                        tracing::warn!("show failed: {e}");
                    } else {
                        state.visible.set(true);
                    }
                    // The HWND may change across hide/show; re-create the
                    // docker and re-apply the backdrop in that case.
                    ensure_docker(&a, &state);
                    apply_theme_and_backdrop(&a, &state);
                }
            }
        }
    });
    tray.on_theme_selected({
        let weak = app.as_weak();
        let state = state.clone();
        move |id| {
            if let Some(a) = weak.upgrade() {
                if let Some(t) = ThemeId::parse(&id) {
                    set_theme(&a, &state, t);
                }
            }
        }
    });
    tray.on_quit({
        let metrics = metrics.clone();
        let state = state.clone();
        move || {
            let mem = metrics::memory();
            metrics.log_line(&final_extra(&state, &mem));
            info!("quitting event loop");
            if let Err(e) = slint::quit_event_loop() {
                tracing::warn!("quit_event_loop: {e}");
            }
        }
    });
    tray.show()?;
    metrics.mark("tray_ready");

    // ── Show / start hidden ────────────────────────────────────────────
    if config.start_hidden {
        info!("--start-hidden: only the tray icon is shown");
    } else {
        app.show()?;
    }

    // ── Deferred init once the event loop runs (HWND becomes available) ─
    // The winit window (HWND) is created lazily once the event loop runs; poll every 30 ms
    // (renderers without a rendering notifier, e.g. software, give no first-frame callback).
    {
        let weak = app.as_weak();
        let s = state.clone();
        let tries = Cell::new(0u32);
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_millis(30), move || {
            let Some(a) = weak.upgrade() else { return };
            tries.set(tries.get() + 1);
            if panel_hwnd(&a).is_some() || tries.get() > 200 {
                // Experiment for the femtovg vertical offset: nudge the size so the GL surface resyncs.
                if std::env::var_os("OA_SPIKE_NOCAPTION").is_some() {
                    if let Some(h) = panel_hwnd(&a) {
                        strip_caption(h);
                    }
                }
                if let Some(h) = panel_hwnd(&a) {
                    round_region(h);
                }
                if std::env::var_os("OA_SPIKE_NUDGE").is_some() {
                    let sz = a.window().size();
                    a.window().set_size(slint::PhysicalSize::new(sz.width, sz.height + 1));
                    a.window().set_size(sz);
                }
                ensure_docker(&a, &s);
                apply_theme_and_backdrop(&a, &s);
                s.metrics.mark("hwnd_ready");
                s.hwnd_timer.borrow_mut().take();
            }
        });
        *state.hwnd_timer.borrow_mut() = Some(timer);
    }

    // ── Periodic metrics line every 10 s ───────────────────────────────
    {
        let m = metrics.clone();
        let st = state.clone();
        let app_weak = app.as_weak();
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_secs(10), move || {
            if app_weak.upgrade().is_none() {
                return;
            }
            let mem = metrics::memory();
            let extra = build_extra(&st, &mem, st.visible.get());
            m.log_line(&extra);
        });
        *state.metrics_timer.borrow_mut() = Some(timer);
    }

    info!("entering event loop");
    slint::run_event_loop_until_quit()?;
    info!("event loop exited");
    Ok(())
}

/// Build the JSON key/value payload shared by the periodic and final lines.
fn build_extra(
    state: &AppState,
    mem: &metrics::MemoryInfo,
    visible: bool,
) -> Vec<(&'static str, String)> {
    let (p50, p95, max, samples) = state
        .docker
        .borrow()
        .as_ref()
        .map(|d| {
            let l = d.latency();
            (l.p50_us, l.p95_us, l.max_us, l.samples)
        })
        .unwrap_or((0, 0, 0, 0));
    vec![
        ("t_ms", state.metrics.elapsed_ms().to_string()),
        ("visible", visible.to_string()),
        ("working_set_mb", format!("{:.1}", mem.working_set_mb)),
        ("private_mb", format!("{:.1}", mem.private_mb)),
        ("peak_mb", format!("{:.1}", mem.peak_working_set_mb)),
        ("dock_p50_us", p50.to_string()),
        ("dock_p95_us", p95.to_string()),
        ("dock_max_us", max.to_string()),
        ("dock_samples", samples.to_string()),
        ("theme", format!("\"{}\"", state.theme.get().as_str())),
        ("backdrop", format!("\"{}\"", state.backdrop_actual.get().as_str())),
    ]
}

fn final_extra(state: &AppState, mem: &metrics::MemoryInfo) -> Vec<(&'static str, String)> {
    let mut v = build_extra(state, mem, false);
    v.push(("final", "true".into()));
    v
}

// ── Theme / backdrop helpers ───────────────────────────────────────────────

fn apply_theme_and_backdrop(app: &AppWindow, state: &AppState) {
    let t = state.theme.get();
    theme::apply(app, t, user_opacity());
    let requested = state.backdrop_requested.get();
    match backdrop::apply(app.window(), requested, t) {
        Ok(actual) => {
            state.backdrop_actual.set(actual);
        }
        Err(e) => {
            tracing::warn!("backdrop apply failed: {e}");
            state.backdrop_actual.set(Backdrop::None);
        }
    }
    state.metrics.mark("backdrop_applied");
}

fn set_theme(app: &AppWindow, state: &AppState, id: ThemeId) {
    if state.theme.get() == id {
        return;
    }
    info!(theme = id.as_str(), "switching theme");
    state.theme.set(id);
    apply_theme_and_backdrop(app, state);
}

// ── Docking ────────────────────────────────────────────────────────────────

fn panel_hwnd(app: &AppWindow) -> Option<isize> {
    use raw_window_handle::HasWindowHandle;
    let r: Option<Option<isize>> = app.window().with_winit_window(|w| {
        match w.window_handle().ok().map(|h| h.as_raw()) {
            Some(raw_window_handle::RawWindowHandle::Win32(h)) => Some(h.hwnd.get()),
            _ => None,
        }
    });
    r.flatten()
}

/// (Re)create the Docker if the panel HWND changed or none exists yet.
fn ensure_docker(app: &AppWindow, state: &AppState) {
    let Some(hwnd) = panel_hwnd(app) else { return };
    if state.docker_hwnd.get() == Some(hwnd) && state.docker.borrow().is_some() {
        return;
    }
    // Drop the old docker first (the HWND is stale / window recreated).
    *state.docker.borrow_mut() = None;
    let weak: Weak<AppWindow> = app.as_weak();
    match Docker::new(hwnd, DockConfig::default(), move |status| {
        if let Some(a) = weak.upgrade() {
            apply_dock_status(&a, status);
        }
    }) {
        Ok(d) => {
            info!(hwnd, "docker created");
            *state.docker.borrow_mut() = Some(d);
            state.docker_hwnd.set(Some(hwnd));
        }
        Err(e) => {
            tracing::warn!("docker unavailable: {e}");
            state.docker_hwnd.set(Some(hwnd));
        }
    }
}

fn apply_dock_status(app: &AppWindow, status: DockStatus) {
    let (text, docked) = match status {
        DockStatus::Docked { target_title, process, .. } => {
            (format!("已吸附：{} · {}", process, truncate(&target_title, 24)), true)
        }
        DockStatus::TargetMinimized => ("目标已最小化".into(), true),
        DockStatus::Lost { reason } => (reason, false),
        DockStatus::Idle => ("未吸附".into(), false),
    };
    app.set_dock_status(SharedString::from(text));
    app.set_docked(docked);
}

fn start_dock_countdown(weak: &Weak<AppWindow>, state: &Rc<AppState>) {
    if state.docker.borrow().as_ref().is_some_and(|d| d.is_docked()) {
        return; // already docked
    }
    if state.countdown.get() > 0 {
        return; // countdown already running
    }
    let Some(a) = weak.upgrade() else { return };
    state.countdown.set(3);
    a.set_dock_status(SharedString::from("3 秒内点击要吸附的窗口…"));

    let weak2 = weak.clone();
    let s = state.clone();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        let Some(a) = weak2.upgrade() else { return };
        let left = s.countdown.get();
        if left == 0 {
            return;
        }
        let next = left - 1;
        s.countdown.set(next);
        if next > 0 {
            a.set_dock_status(SharedString::from(format!("{next} 秒内点击要吸附的窗口…")));
            return;
        }
        // Countdown finished: dock to the foreground window.
        s.countdown_timer.borrow_mut().take(); // stop the repeated timer
        let result = s
            .docker
            .borrow()
            .as_ref()
            .map(|d| d.dock_to_foreground())
            .unwrap_or_else(|| Err(anyhow::anyhow!("吸附引擎不可用")));
        if let Err(e) = result {
            a.set_dock_status(SharedString::from(format!("吸附失败：{e}")));
            a.set_docked(false);
        }
        // On success the on_status callback updates the label.
    });
    *state.countdown_timer.borrow_mut() = Some(timer);
}

// ── Chat handling ──────────────────────────────────────────────────────────

fn push_message(model: &Rc<VecModel<ChatMessage>>, role: &str, text: String) {
    model.push(ChatMessage { role: role.into(), text: text.into() });
}

fn placeholder(weak: &Weak<AppWindow>, feature: &str, id: &str) {
    if let Some(a) = weak.upgrade() {
        let model = model_of(&a);
        push_message(&model, "system", format!("「{feature}」将在正式版提供（id: {id}）"));
    }
}

/// Clone out the `Rc<VecModel<_>>` we installed via `set_messages`.
fn model_of(_app: &AppWindow) -> Rc<VecModel<ChatMessage>> {
    MESSAGES.with(|m| m.borrow().clone()).unwrap_or_default()
}

thread_local! {
    /// The chat model installed at start-up (UI thread only).
    static MESSAGES: RefCell<Option<Rc<VecModel<ChatMessage>>>> = const { RefCell::new(None) };
}

fn handle_send(
    weak: &Weak<AppWindow>,
    state: &Rc<AppState>,
    model: &Rc<VecModel<ChatMessage>>,
    text: String,
) {
    let Some(a) = weak.upgrade() else { return };
    if text.trim().is_empty() {
        return;
    }
    push_message(model, "user", text.clone());

    if let Some(rest) = text.strip_prefix('/') {
        let mut parts = rest.splitn(2, ' ');
        let cmd = parts.next().unwrap_or("");
        let arg = parts.next().unwrap_or("").trim().to_string();
        match cmd {
            "stats" => {
                let mem = metrics::memory();
                let (p50, p95, max, samples) = state
                    .docker
                    .borrow()
                    .as_ref()
                    .map(|d| {
                        let l = d.latency();
                        (l.p50_us, l.p95_us, l.max_us, l.samples)
                    })
                    .unwrap_or((0, 0, 0, 0));
                push_message(
                    model,
                    "agent",
                    format!(
                        "内存：工作集 {ws:.1} MB · 私有 {pv:.1} MB · 峰值 {peak:.1} MB；吸附延迟 p50={p50}us p95={p95}us max={max}us（样本 {samples}）",
                        ws = mem.working_set_mb,
                        pv = mem.private_mb,
                        peak = mem.peak_working_set_mb
                    ),
                );
            }
            "theme" => {
                if let Some(t) = ThemeId::parse(&arg) {
                    set_theme(&a, state, t);
                    push_message(model, "agent", format!("已切换主题：{}", t.as_str()));
                } else {
                    push_message(model, "agent", format!("未知主题：{arg}"));
                }
            }
            "opacity" => match arg.parse::<u32>() {
                Ok(n) if n <= 100 => {
                    set_user_opacity(n as u8);
                    apply_theme_and_backdrop(&a, state);
                    push_message(model, "agent", format!("透明度已设为 {n}"));
                }
                _ => push_message(model, "agent", "用法：/opacity <0-100>".into()),
            },
            "candidates" => {
                let list = state
                    .docker
                    .borrow()
                    .as_ref()
                    .map(|d| d.candidates())
                    .unwrap_or_default();
                if list.is_empty() {
                    push_message(model, "agent", "没有可吸附的窗口。".into());
                } else {
                    let lines: Vec<String> = list
                        .iter()
                        .take(8)
                        .map(|w| format!("· {} · {}", w.process, truncate(&w.title, 24)))
                        .collect();
                    push_message(model, "agent", lines.join("\n"));
                }
            }
            other => push_message(model, "agent", format!("未知命令：/{other}")),
        }
        return;
    }

    // Plain text: echo after 400 ms through a one-shot Slint timer.
    let weak2 = weak.clone();
    let m2 = model.clone();
    let s2 = state.clone();
    let timer = Timer::default();
    timer.start(TimerMode::SingleShot, Duration::from_millis(400), move || {
        // Drop the fired timer (single-shot fires exactly once).
        s2.echo_timers.borrow_mut().clear();
        if let Some(a) = weak2.upgrade() {
            let _ = a;
            push_message(&m2, "agent", format!("收到：{text}（技术验证版，尚未接入模型）"));
        }
    });
    state.echo_timers.borrow_mut().push(timer);
}

fn truncate(s: &str, n: usize) -> String {
    let count = s.chars().count();
    if count <= n {
        return s.to_string();
    }
    s.chars().take(n).collect::<String>() + "…"
}

/// Experiment: drop WS_CAPTION / WS_THICKFRAME from the undecorated panel and ask Windows to
/// recompute the frame (checks whether the femtovg vertical offset equals the caption height).
#[cfg(windows)]
fn strip_caption(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_NOACTIVATE,
        SetWindowLongPtrW, SetWindowPos, WS_CAPTION, WS_THICKFRAME,
    };
    let h = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: h is the live panel HWND owned by this thread; style change + SWP_FRAMECHANGED is
    // the documented way to update the frame of an existing window.
    unsafe {
        let style = GetWindowLongPtrW(h, GWL_STYLE);
        let new = style & !((WS_CAPTION.0 | WS_THICKFRAME.0) as isize);
        SetWindowLongPtrW(h, GWL_STYLE, new);
        let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    }
    tracing::info!("strip_caption applied");
}

/// Rounded window region so the system backdrop (Windows 10 acrylic/blur fills the whole rectangle) follows the corners.
#[cfg(windows)]
fn round_region(hwnd: isize) {
    let h = windows::Win32::Foundation::HWND(hwnd as *mut core::ffi::c_void);
    // Rounded window region so the system backdrop (which fills the whole window rectangle on
    // Windows 10) follows the panel's 14 px corners.
    {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, SetWindowRgn};
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
        let mut r = RECT::default();
        // SAFETY: valid HWND and out-pointer; SetWindowRgn takes ownership of the region handle.
        unsafe {
            if GetWindowRect(h, &mut r).is_ok() {
                let rgn = CreateRoundRectRgn(0, 0, r.right - r.left + 1, r.bottom - r.top + 1, 28, 28);
                SetWindowRgn(h, Some(rgn), true);
            }
        }
    }
}