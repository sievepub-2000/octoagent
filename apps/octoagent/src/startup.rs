//! Start-up sequence and the panel controller (§4.4).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context, Result};
use oa_config::{Paths, SettingsStore};
use oa_core::settings::Settings;
use oa_i18n::I18n;
use oa_ui::{AppWindow, ChatVM, ComposerVM, ManageVM, Nav, SettingsVM, ShellVM};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::bridge::chat::ChatModel;
use crate::bridge::settings as settings_ui;
use crate::cli::{self, Args, Print};
use crate::i18n::{Tr, apply_language};

/// Program entry (called by `main`).
///
/// `--help` / `--version` / argument errors are the only places that write to the console:
/// everything else goes through `tracing` (§1.10).
#[allow(clippy::print_stdout, clippy::print_stderr)]
pub fn run() -> Result<()> {
    let args = match cli::parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("octoagent: {e}\n\n{}", cli::USAGE);
            std::process::exit(2);
        }
    };
    match args.print {
        Some(Print::Help) => {
            println!("{}", cli::USAGE);
            return Ok(());
        }
        Some(Print::Version) => {
            println!("OctoAgent {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        None => {}
    }
    if let Some(profile) = &args.set_key {
        let mut key = String::new();
        std::io::stdin()
            .read_line(&mut key)
            .context("reading the key from stdin")?;
        // Windows PowerShell pipes text to native programs with a UTF-8 BOM in front.
        let key = key.trim().trim_start_matches('\u{feff}').trim();
        anyhow::ensure!(!key.is_empty(), "no key on stdin");
        oa_config::Secrets::set(&oa_config::Secrets::llm_account(profile), key)
            .with_context(|| format!("storing the key for profile {profile}"))?;
        return Ok(());
    }
    start(args)
}

/// Requests this launch passes to an already running instance (none: just bring it forward).
fn ipc_requests(args: &Args) -> Vec<oa_ipc::IpcRequest> {
    use oa_ipc::IpcRequest;
    let mut out = Vec::new();
    if args.quit {
        out.push(IpcRequest::Quit);
        return out;
    }
    if args.new_panel {
        out.push(IpcRequest::NewPanel);
    }
    if args.dock_foreground {
        out.push(IpcRequest::DockForeground);
    }
    if let Some(path) = &args.install_theme {
        out.push(IpcRequest::InstallTheme { path: path.clone() });
    }
    if let Some(path) = &args.install_language {
        out.push(IpcRequest::InstallLanguage { path: path.clone() });
    }
    out.extend(
        args.files
            .iter()
            .map(|path| IpcRequest::Open { path: path.clone() }),
    );
    out
}

/// One instance per user and data folder: a run with its own `--data-dir` (portable mode, tests)
/// never talks to the installed one.
fn ipc_app_id(args: &Args) -> String {
    match &args.data_dir {
        None => "OctoAgent".to_owned(),
        Some(dir) => {
            use std::hash::{Hash as _, Hasher as _};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            dir.to_string_lossy().to_lowercase().hash(&mut h);
            format!("OctoAgent-{:016x}", h.finish())
        }
    }
}

fn start(args: Args) -> Result<()> {
    // The upkeep worker the resident guard starts: no window, no single-instance lock.
    if let Some(jobs) = &args.maintain {
        return crate::maintain::run(&args, jobs);
    }
    crate::guard_link::set_disabled(args.no_guard);
    // A second launch hands its request to the running one and exits (§4.3).
    let ipc = match oa_ipc::acquire(&ipc_app_id(&args), &ipc_requests(&args)) {
        Ok(oa_ipc::Instance::Secondary) => return Ok(()),
        Ok(oa_ipc::Instance::Primary(p)) => Some(p),
        Err(e) => {
            // Better a second panel than none: the program still works without the lock.
            tracing::warn!("single-instance lock unavailable: {e}");
            None
        }
    };
    if args.quit {
        return Ok(()); // nothing was running
    }
    let paths = match &args.data_dir {
        Some(dir) => Paths::under(dir), // portable mode / tests (same layout as OA_DATA_DIR)
        None => Paths::resolve().context("resolving the data directories")?,
    };
    paths.ensure().context("creating the data directories")?;
    // Versions before 0.1.8 kept everything in the per-user folders: copy it in once. Never into
    // a folder given with `--data-dir` (portable copies and tests start from their own data).
    let migrated = match (&args.data_dir, Paths::per_user()) {
        (None, Ok(old)) => paths.migrate_from(&old),
        _ => Vec::new(),
    };

    // Prompts are files the user may edit; the built-in text fills in whatever is missing.
    oa_core::prompts::set_dir(paths.prompts_dir.clone());
    let prompt_files = {
        let mut all = oa_agent::context::prompts();
        all.extend(oa_memory::editable_prompts());
        all.push(&oa_browser::VISION);
        all.push(&oa_desktop::VISION);
        all.push(&crate::templates::EXTRACT_TEMPLATE);
        oa_core::prompts::write_defaults(&paths.prompts_dir, &all)
    };

    // Built-in catalogs and themes as editable files (unedited ones follow new versions).
    let builtin_files = [
        (&paths.languages_dir, oa_i18n::builtin_sources()),
        (&paths.themes_dir, oa_theme::builtin_sources()),
        // prime-agent's plugin folder, off until the user names the program in it.
        (&paths.plugins_dir, oa_tools::prime::template()),
    ]
    .into_iter()
    .map(|(dir, files)| oa_core::defaults::sync(dir, &files).map_err(|e| format!("{}: {e}", dir.display())))
    .collect::<Vec<_>>();

    // settings.toml, providers.toml (models) and plugins.toml (modules), all editable by hand.
    let store = SettingsStore::split(&paths.config_dir);
    let (settings, warnings) = store.load().context("loading the settings")?;

    let _log = oa_telemetry::init(&oa_telemetry::LogConfig {
        logs_dir: paths.logs_dir.clone(),
        level: if settings.advanced.diagnostic_mode {
            "debug".into()
        } else {
            "info".into()
        },
        diagnostic: settings.advanced.diagnostic_mode,
        also_stderr: cfg!(debug_assertions),
        retain_days: 7,
        file_prefix: "octoagent".into(),
        operations: true,
    })
    .context("starting the log subscriber")?;
    // Declared right after the log, so it drops after everything else in here and its line is
    // still written: with "event loop finished" it brackets the teardown in the log.
    let _teardown = TeardownMark;
    // One settings.toml of an older version (or just migrated), or none at all: the three files
    // are written now, so providers.toml and plugins.toml are there to edit by hand from the
    // first start rather than after the first change on the settings page.
    if store.files().iter().any(|f| !f.exists()) {
        match store.save(&settings) {
            Ok(()) => tracing::info!("settings written as settings.toml, providers.toml and plugins.toml"),
            Err(e) => tracing::warn!("settings could not be written: {e}"),
        }
    }
    // Old logs are removed beside the start, not before the window.
    let today = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    let logs_dir = paths.logs_dir.clone();
    std::thread::spawn(move || {
        let _ = oa_telemetry::prune_logs(
            &logs_dir,
            7,
            (today.year(), today.month() as u32, u32::from(today.day())),
        );
    });
    for w in &warnings {
        tracing::warn!("settings: {w}");
    }
    match &prompt_files {
        Ok(written) if !written.is_empty() => {
            tracing::info!(count = written.len(), "built-in prompts written for editing")
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("prompts folder: {e}"),
    }
    for r in &builtin_files {
        match r {
            Ok(rep) if !rep.written.is_empty() => tracing::info!(
                count = rep.written.len(),
                "built-in catalogs / themes written for editing"
            ),
            Ok(_) => {}
            Err(e) => tracing::warn!("built-in files: {e}"),
        }
    }
    for note in &migrated {
        tracing::info!("migrated from the per-user folders: {note}");
    }
    // `pid=` lets the guard's crash record quote this process's lines only.
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        data = %paths.data_dir.display(),
        pid = std::process::id(),
        "{}",
        oa_telemetry::STARTING
    );
    #[cfg(windows)]
    if oa_platform_windows::windows_sys::process_is_elevated() {
        tracing::warn!(
            "running as administrator: UI Automation clients that are not elevated (inspect.exe, \
             test scripts, screen readers) cannot see the panel's controls"
        );
    }

    let i18n = Arc::new(I18n::new(paths.languages_dir.clone()));
    // Tool step titles and library messages translate through the global translator.
    oa_i18n::set_global(Arc::clone(&i18n));
    let locale = apply_language(&i18n, &settings.general.language);
    tracing::info!(%locale, "language selected");

    select_renderer(args.renderer.as_deref(), &settings);

    let app = AppWindow::new().context("creating the panel window")?;
    let ctl = Controller::new(app.as_weak(), store, settings, Arc::clone(&i18n), paths);
    ctl.install(&app);

    // The resident guard (2026-10-01): it watches the program and owns the tray icon while it
    // runs; the program shows its own icon only without it (`guard_tick`). Started with
    // `--resume` (by the guard, after a crash), the interrupted task continues; otherwise a
    // journal left behind is stale.
    if args.no_guard || !ctl.settings().guard.enabled {
        ctl.set_own_tray(true);
    }
    if !args.no_guard {
        *ctl.guard_args.borrow_mut() = Some((ipc_app_id(&args), args.data_dir.clone()));
        if ctl.settings().guard.enabled {
            ctl.start_guard_link(&ipc_app_id(&args), args.data_dir.clone());
        }
    }
    crate::model_watch::start(&ctl.settings().llm);
    // The title-bar chip shows whether the chat model answers: refresh it when that changes.
    {
        let weak = app.as_weak();
        crate::model_watch::on_change(move |up| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = weak.upgrade() {
                    let vm = app.global::<ShellVM>();
                    let mut badge = vm.get_model();
                    if !badge.name.is_empty() {
                        badge.health = health_word(up).into();
                        vm.set_model(badge);
                    }
                }
            });
        });
    }
    // Installs set up before the embedding gateway get its cloud profile and settings file.
    if ctl.add_cloud_embed_profile() {
        ctl.save_settings_now();
    }
    ctl.write_embed_gateway();
    if args.resume {
        let ctl2 = Rc::clone(&ctl);
        slint::Timer::single_shot(std::time::Duration::from_millis(1500), move || ctl2.resume_task());
    } else {
        crate::journal::clear(&ctl.journal_path());
    }

    let start_hidden = args.starts_hidden(ctl.settings().general.start_hidden);
    if start_hidden {
        tracing::info!(
            from_args = ?args.start_hidden,
            autostart = args.autostart,
            "starting hidden (tray only)"
        );
    } else {
        app.show().context("showing the panel")?;
    }

    // The window (and its HWND) only exists once the event loop runs: re-apply theme-dependent
    // window effects there (M0 finding).
    {
        let weak = app.as_weak();
        let ctl2 = Rc::clone(&ctl);
        slint::Timer::single_shot(std::time::Duration::from_millis(60), move || {
            if let Some(app) = weak.upgrade() {
                ctl2.apply_theme(&app);
                ctl2.install_dock(&app);
                ctl2.refresh_dock();
                ctl2.check_panel_soon(std::time::Duration::from_millis(400));
                ctl2.check_panel_soon(std::time::Duration::from_millis(2000));
                // Ask the title bar to report its draggable strip: its own `init` ran before the
                // controller connected the callback, so the first report was lost.
                let vm = app.global::<ShellVM>();
                vm.set_caption_tick(vm.get_caption_tick() + 1);
            }
        });
    }

    // The subclass survives style changes, but the window may be recreated (hide/show): re-install
    // the custom frame periodically; it is a cheap no-op when it is already in place.
    // The dock banner follows the docked window's title: a browser names the PDF's tab only once
    // it has loaded, an editor's title changes on Save As.
    let title_watch = {
        let ctl = Rc::clone(&ctl);
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(1),
            move || ctl.refresh_dock_title(),
        );
        timer
    };

    #[cfg(windows)]
    let caption_watch = {
        let weak = app.as_weak();
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(400),
            move || {
                if let Some(app) = weak.upgrade()
                    // A hidden window needs no frame; it is checked again once shown.
                    && app.window().is_visible()
                {
                    if let Some(id) = panel_window_id(&app) {
                        let _ = oa_platform_windows::install_frameless(id);
                        oa_platform_windows::windows_sys::strip_caption(id);
                        sync_min_size(&app);
                        update_compact(&app);
                    }
                }
            },
        );
        timer
    };

    // Requests from later launches (open a file, install a pack, bring the panel forward). The
    // listener thread cannot touch the UI: it wakes the event loop for each request
    // (`IPC_DRAIN`), and a slow timer is only a safety net (a 250 ms poll used to run always).
    let ipc_poll = ipc.map(|primary| {
        let primary = Rc::new(primary);
        let drain: Rc<dyn Fn()> = {
            let (primary, ctl) = (Rc::clone(&primary), Rc::clone(&ctl));
            Rc::new(move || {
                while let Ok(req) = primary.requests().try_recv() {
                    ctl.on_ipc(req);
                }
            })
        };
        IPC_DRAIN.with(|d| *d.borrow_mut() = Some(Rc::clone(&drain)));
        primary.set_waker(Box::new(|| {
            let _ = slint::invoke_from_event_loop(|| {
                let drain = IPC_DRAIN.with(|d| d.borrow().clone());
                if let Some(drain) = drain {
                    drain();
                }
            });
        }));
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(2),
            move || drain(),
        );
        timer
    });

    slint::run_event_loop_until_quit().context("running the event loop")?;
    // Past this point nothing may keep the process alive: an installer waiting on the exe would
    // hang (measured 2026-10-17). `main` ends the process itself once `run` returns; this is for
    // a teardown that never gets that far.
    #[cfg(windows)]
    std::thread::spawn(|| {
        std::thread::sleep(TEARDOWN_LIMIT);
        tracing::warn!("teardown still running after {TEARDOWN_LIMIT:?}; ending the process");
        std::thread::sleep(std::time::Duration::from_millis(300)); // let the log writer catch up
        oa_platform_windows::windows_sys::end_process(0);
    });
    tracing::info!("event loop finished; tearing down");
    // Give back a document window narrowed beside the panel (maximized again if it was): the UI
    // callbacks keep the controller alive, so the engine's own drop would never run otherwise.
    #[cfg(windows)]
    drop(ctl.dock.borrow_mut().take());
    tracing::debug!("teardown: dock released");
    drop(ipc_poll);
    IPC_DRAIN.with(|d| d.borrow_mut().take());
    if ctl.state.borrow().dirty {
        ctl.save();
    }
    drop(title_watch);
    #[cfg(windows)]
    drop(caption_watch);
    tracing::debug!("teardown: ipc and caption watch stopped");
    Ok(())
}

/// How long the teardown after the event loop may take before the process is ended anyway.
#[cfg(windows)]
const TEARDOWN_LIMIT: std::time::Duration = std::time::Duration::from_secs(8);

/// Logs when the last of `start`'s state (agent, kernel, Office threads, stores) has been dropped.
struct TeardownMark;

impl Drop for TeardownMark {
    fn drop(&mut self) {
        tracing::info!("teardown finished");
    }
}

/// Start the agent side (§10). The panel still works without it — docking, reading and typing do
/// not need the agent — so a failure is logged rather than fatal.
///
/// The agent is assembled from `oa-kernel` plugins (K2); switching the work mode reloads its
/// Office and workflow plugins (§11.0, [`AgentHost::switch_mode`](crate::agent_host::AgentHost::switch_mode)).
fn new_agent_host(
    settings: &Settings,
    paths: &Paths,
    extra_dirs: &[std::path::PathBuf],
    ext: &crate::extensions::Extensions,
    kb: Option<Arc<oa_kb::KnowledgeBase>>,
) -> Option<crate::agent_host::AgentHost> {
    let data_dir = paths.data_dir.as_path();
    use oa_core::settings::WorkModeSetting;
    let mode = match settings.agent.work_mode {
        WorkModeSetting::Foreground => oa_agent::WorkMode::Foreground,
        WorkModeSetting::Background => oa_agent::WorkMode::Background,
    };
    let timeout_ms = settings.office.com_timeout_s.saturating_mul(1000);
    #[cfg(windows)]
    let office: Option<crate::agent_host::OfficePlugins> = {
        // The chosen suite, unless only the other one is installed.
        let prefer_wps = crate::installed::use_wps(
            oa_core::DocKind::Word,
            matches!(
                settings.office.preferred_suite,
                oa_core::settings::PreferredSuite::Wps
            ),
            &crate::installed::installed(),
        );
        let cells = settings.office.excel_snapshot_limit;
        Some(Arc::new(move |mode| match mode {
            oa_agent::WorkMode::Foreground => {
                oa_office_com::plugin::foreground(timeout_ms, prefer_wps, cells)
            }
            oa_agent::WorkMode::Background => oa_office_com::plugin::background(timeout_ms, cells),
        }))
    };
    #[cfg(not(windows))]
    let office: Option<crate::agent_host::OfficePlugins> = {
        let _ = timeout_ms;
        None
    };
    // OneNote, Outlook, Access, Publisher, Project, Visio: tools for the ones installed here.
    #[cfg(windows)]
    let (mut app_tools, mut app_skills) =
        crate::installed::agent_tools(timeout_ms, &settings.extensions.disabled_apps);
    #[cfg(not(windows))]
    let (mut app_tools, mut app_skills): (Vec<Arc<dyn oa_agent::Tool>>, Vec<(String, String)>) =
        (Vec::new(), Vec::new());
    // SharePoint and Planner: cloud services through Microsoft Graph, not programs on this computer.
    if let Some(m365) = crate::agent_host::m365_client(settings, output_dir(settings)) {
        app_tools.extend(oa_m365::tools(&m365));
        app_skills.push((
            "m365".into(),
            "Microsoft 365 (work or school account) - m365.sign_in / m365.status first; sharepoint.search_sites, list_files, download, upload, list_lists, list_items; planner.list_plans, list_tasks, my_tasks, create_task, update_task".into(),
        ));
    }
    let secret = |profile: &str| {
        oa_config::Secrets::get(&oa_config::Secrets::llm_account(profile)).unwrap_or_else(|e| {
            tracing::warn!("reading the API key: {e}");
            None
        })
    };
    let model = crate::agent_host::chat_profile(&settings.llm)
        .map(|p| crate::agent_host::model_config(p, &settings.llm, secret(p.key_id())));
    let image_key = settings
        .image
        .key_profile
        .as_deref()
        .filter(|_| settings.image.enabled)
        .and_then(secret);
    let diagrams = crate::agent_host::diagram_service(settings, data_dir);
    let images = crate::agent_host::image_service(settings, data_dir, image_key);
    let hooks = crate::agent_host::hook_rules(settings, &paths.hooks_dir).unwrap_or_else(|e| {
        tracing::warn!("tool rules are off: {e}");
        None
    });
    // The knowledge base's embedding model: vector search there and vector recall in memory.
    let embedding = settings
        .kb
        .embedding_profile
        .as_deref()
        .and_then(|id| settings.llm.profiles.iter().find(|p| p.id == id))
        .map(|p| crate::agent_host::model_config(p, &settings.llm, secret(p.key_id())));
    let kb_search = kb
        .as_ref()
        .and_then(|kb| crate::knowledge::hybrid(kb, embedding.clone()));
    // With the resident guard, its upkeep worker keeps the vectors, memory and summaries up to
    // date while OctoAgent is idle (D1-D3); without it, this process does as before.
    let upkeep_elsewhere = crate::guard_link::upkeep_elsewhere(settings);
    if let (Some(kb), Some(search), false) = (&kb, &kb_search, upkeep_elsewhere) {
        crate::knowledge::sync_in_background(Arc::clone(kb), Arc::clone(search));
    }
    let browser = settings.browser.enabled.then(|| {
        let mut cfg = oa_browser::BrowserConfig::new(data_dir.join("browser"));
        cfg.executable = settings
            .browser
            .executable
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from);
        cfg.headless = !settings.browser.show_window;
        cfg.allowed_hosts = settings.security.network_allowlist.clone();
        // The browser goes through its own fencing proxy; allowed connections continue through
        // the model proxy, else the system's, as they did before.
        cfg.upstream_proxy = settings.llm.proxy.clone().filter(|p| !p.trim().is_empty());
        #[cfg(windows)]
        if cfg.upstream_proxy.is_none() {
            cfg.upstream_proxy = oa_platform_windows::sysproxy::system_proxy();
        }
        oa_browser::BrowserPlugin::new(cfg)
    });
    let memory = crate::memory::memory_config(settings).map(|config| {
        let transcript = crate::memory::StoreTranscript::open(&data_dir.join("octoagent.db"))
            .map_err(|e| tracing::warn!("memory cannot read conversations, distillation is off: {e}"))
            .ok()
            .map(|t| Arc::new(t) as Arc<dyn oa_memory::Transcript>);
        let plugin =
            oa_memory::MemoryPlugin::new(data_dir.join("memory.db"), config, transcript, embedding.clone());
        if upkeep_elsewhere {
            plugin.without_background()
        } else {
            plugin
        }
    });
    // Tools may insert the pictures they made into documents.
    let made_dirs = [
        diagrams.as_ref().map(|_| data_dir.join("diagrams")),
        images.as_ref().map(|_| data_dir.join("images")),
        Some(data_dir.join("pictures")),
    ];
    let opts = crate::agent_host::HostOptions {
        mode,
        office,
        output_dir: output_dir(settings),
        concurrency: usize::try_from(settings.agent.background_concurrency.clamp(1, 8)).unwrap_or(2),
        budget: oa_workflow::Budget::from_settings(
            settings.agent.batch_max_minutes,
            settings.agent.batch_max_steps,
            settings.agent.batch_max_tokens_k,
        ),
        allowed_dirs: settings
            .security
            .allowed_dirs
            .iter()
            .map(|d| std::path::PathBuf::from(oa_tools::file_ops::expand_env(d)))
            .filter(|d| d.is_absolute())
            // The template library: `document.create` may build documents from its files.
            .chain(extra_dirs.iter().cloned())
            .chain(made_dirs.into_iter().flatten())
            .collect(),
        skills: Arc::new(ext.enabled_skills(settings)),
        mcp: ext.enabled_servers(settings),
        cli: ext.enabled_cli_tools(settings),
        prime: ext.enabled_prime(settings),
        upkeep_elsewhere,
        kb,
        kb_search,
        research: crate::agent_host::research_client(settings),
        diagrams,
        images,
        pictures: data_dir.join("pictures"),
        hooks,
        model,
        memory,
        browser,
        desktop: settings.desktop.enabled,
        app_tools,
        app_skills,
    };
    match crate::agent_host::AgentHost::new(opts) {
        Ok(host) => {
            tracing::info!(?mode, "agent started");
            Some(host)
        }
        Err(e) => {
            tracing::error!("the agent could not start: {e}");
            None
        }
    }
}

thread_local! {
    /// Reads requests from later launches; the IPC listener thread runs it on the event loop.
    static IPC_DRAIN: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

/// Inbox ids of notes waiting for confirmation.
const MEMORY_INBOX_PREFIX: &str = "memory:";

/// The chat item asking whether to continue the task a restart interrupted (`resume_task`).
const RESUME_ITEM: &str = "resume:interrupted";
/// Id prefix of the "the window was closed, the task is paused, what next?" card.
const HELD_ITEM: &str = "held:";

/// English label of a memory kind (translated where shown).
fn memory_kind_label(kind: oa_memory::MemoryKind) -> &'static str {
    match kind {
        oa_memory::MemoryKind::Profile => "About you",
        oa_memory::MemoryKind::Preference => "Preference",
        oa_memory::MemoryKind::Fact => "Fact",
        oa_memory::MemoryKind::Task => "Ongoing task",
        oa_memory::MemoryKind::Interest => "Interest",
    }
}

/// Options of the settings rows whose choices are model profiles. The page and edits use the
/// same lists, so a choice index means the same profile in both.
fn setting_choices(settings: &Settings) -> settings_ui::Extras {
    let mut extras = settings_ui::Extras::default();
    let profiles: Vec<(String, String)> = settings
        .llm
        .profiles
        .iter()
        .map(|p| (p.id.clone(), p.name.clone()))
        .collect();
    let none = (String::new(), "—".to_owned());
    extras.choices.insert("llm.default_profile", profiles.clone());
    extras.choices.insert(
        "kb.embedding_profile",
        std::iter::once(none.clone())
            .chain(profiles.iter().cloned())
            .collect(),
    );
    extras.choices.insert(
        "kb.embedding_cloud_profile",
        std::iter::once(none.clone())
            .chain(profiles.iter().cloned())
            .collect(),
    );
    extras.choices.insert(
        "image.key_profile",
        std::iter::once(none.clone())
            .chain(profiles.iter().cloned())
            .collect(),
    );
    extras.choices.insert(
        "llm.fallback_profile",
        std::iter::once(none).chain(profiles).collect(),
    );
    extras
}

/// Background output folder: `agent.output_dir`, else `Desktop\OctoAgent 输出\<date>`.
fn output_dir(settings: &Settings) -> std::path::PathBuf {
    let configured = settings.agent.output_dir.trim();
    if !configured.is_empty() {
        return std::path::PathBuf::from(configured);
    }
    let today = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .unwrap_or_default();
    std::path::PathBuf::from(home)
        .join("Desktop")
        .join("OctoAgent 输出")
        .join(format!(
            "{:04}-{:02}-{:02}",
            today.year(),
            u8::from(today.month()),
            today.day()
        ))
}

/// Menu ids of a message's "Copy" row start with this, followed by the message id.
const ITEM_COPY_PREFIX: &str = "chat:copy:";

/// The chip's dot: green while the chat model's service answers, red when it does not.
fn health_word(up: bool) -> &'static str {
    if up { "ok" } else { "down" }
}

/// The model chips (title bar and composer): the profile tasks use and whether it answers.
fn fill_model_chips(app: &AppWindow, settings: &Settings) {
    let profile = crate::agent_host::chat_profile(&settings.llm);
    let name = profile.map_or_else(String::new, |p| {
        if p.name.is_empty() {
            p.model.clone()
        } else {
            p.name.clone()
        }
    });
    let shell = app.global::<ShellVM>();
    shell.set_show_model_badge(settings.ui.title_show_model_badge);
    shell.set_model(oa_ui::ModelBadge {
        health: if profile.is_some() {
            health_word(crate::model_watch::chat_up())
        } else {
            "unknown"
        }
        .into(),
        name: name.clone().into(),
        busy: false,
    });
    app.global::<ComposerVM>().set_model_short(name.into());
}

/// The composer's permission chip: the mode in force, its icon and what it means.
fn fill_approval_chip(app: &AppWindow, settings: &Settings, tr: &dyn oa_ui::i18n::Translator) {
    use crate::bridge::menu::{approval_hint, approval_icon, approval_label};
    let p = settings.agent.approval_policy;
    let vm = app.global::<ComposerVM>();
    vm.set_approval(p.key().into());
    vm.set_approval_label(tr.tr(approval_label(p)).into());
    vm.set_approval_icon(approval_icon(p).into());
    vm.set_approval_hint(tr.tr(approval_hint(p)).into());
}

/// The OCR shortcut's default before 0.1.22, however it was spelled.
fn is_old_ocr_default(text: &str) -> bool {
    let norm = |t: &str| {
        t.chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase()
    };
    norm(text) == "ctrl+shift+x"
}

/// What to tell the user when a dock request was refused.
fn dock_refusal(e: &oa_platform::PlatformError) -> &'static str {
    match e {
        oa_platform::PlatformError::Unsupported(_) => {
            "The panel docks to Office, WPS, PDF and text-editor windows. Other programs can be added under Settings → Docking → custom programs."
        }
        _ => "Could not dock to that window.",
    }
}

/// The renderer this run uses and why, shown on the About page.
static RENDERER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Pick the renderer (ADR-0003): `auto` and `software` draw with the software renderer, `opengl`
/// with femtovg. 0.1.22 measured femtovg at more than twice the idle CPU and twelve times the
/// private memory on a machine with a real graphics card, so `auto` stays software.
fn select_renderer(cli_choice: Option<&str>, settings: &Settings) {
    let from_settings = match settings.advanced.renderer {
        oa_core::settings::Renderer::OpenGL => "opengl",
        oa_core::settings::Renderer::Software => "software",
        oa_core::settings::Renderer::Auto => "auto",
    };
    let choice = cli_choice.unwrap_or(from_settings);
    let (renderer, why) = match choice {
        "opengl" => ("femtovg", "chosen in settings".to_owned()),
        "software" => ("software", "chosen in settings".to_owned()),
        _ => ("software", "automatic".to_owned()),
    };
    let picked = match slint::BackendSelector::new()
        .renderer_name(renderer.to_owned())
        .select()
    {
        Ok(()) => format!("{renderer} ({why})"),
        Err(e) if renderer != "software" => {
            tracing::warn!(
                renderer,
                "renderer selection failed ({e}); falling back to software"
            );
            let _ = slint::BackendSelector::new()
                .renderer_name("software".to_owned())
                .select();
            format!("software ({renderer} failed to start)")
        }
        Err(e) => {
            tracing::warn!(renderer, "renderer selection failed ({e}); using the default");
            "default".to_owned()
        }
    };
    tracing::info!(renderer = %picked, "renderer selected");
    let _ = RENDERER.set(picked);
}

/// A running task kept for a retry on the fallback model: instruction, images, profile, and
/// whether that was the fallback already.
type LastTask = (String, Vec<Vec<u8>>, String, bool);

/// Mutable application state shared by the UI callbacks (UI thread only).
struct State {
    settings: Settings,
    dirty: bool,
    themes: oa_theme::ThemeRegistry,
}

/// Owns the services and wires the view-model globals of one panel.
/// Translate a message with one `{0}` placeholder.
/// What the user did to the goal.
enum GoalChange {
    Set(String),
    Clear,
    Status(oa_agent::pinned::GoalStatus),
}

/// `/goal` typed in the composer.
#[derive(Debug, PartialEq, Eq)]
enum GoalCommand {
    /// `/goal`: open the editor.
    Edit,
    Clear,
    Done,
    Set(String),
}

fn parse_goal_command(text: &str) -> Option<GoalCommand> {
    let t = text.trim();
    let rest = t.strip_prefix("/goal")?;
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    let rest = rest.trim();
    Some(match rest {
        "" => GoalCommand::Edit,
        "clear" | "清除" | "取消" => GoalCommand::Clear,
        "done" | "完成" | "achieved" => GoalCommand::Done,
        goal => GoalCommand::Set(goal.to_owned()),
    })
}

fn tr1(i18n: &Arc<I18n>, msgid: &str, a0: &str) -> String {
    use oa_ui::i18n::Translator as _;
    oa_ui::i18n::format(&Tr(Arc::clone(i18n)).tr(msgid), &[("0", a0)])
}

/// Translate a message with `{0}` and `{1}` placeholders.
fn tr2(i18n: &Arc<I18n>, msgid: &str, a0: &str, a1: &str) -> String {
    use oa_ui::i18n::Translator as _;
    oa_ui::i18n::format(&Tr(Arc::clone(i18n)).tr(msgid), &[("0", a0), ("1", a1)])
}

/// A document read in flight.
struct ActiveRead {
    /// Window being read; a second dock to the same window must not restart it.
    target: oa_core::WindowId,
    /// Document name, for the progress label and the chat note.
    name: String,
    /// Dropping this cancels the worker.
    #[allow(dead_code)] // held for its Drop
    handle: crate::reading::Reading,
}

pub struct Controller {
    window: slint::Weak<AppWindow>,
    store: SettingsStore,
    state: RefCell<State>,
    i18n: Arc<I18n>,
    paths: Paths,
    chat: RefCell<ChatModel>,
    /// Docking engine; created once the panel window exists (Windows only).
    #[cfg(windows)]
    dock: RefCell<Option<oa_dock::Dock>>,
    #[cfg(not(windows))]
    dock: RefCell<Option<()>>,
    /// Seconds left of the "click the target window" countdown (0 = not picking).
    pick_countdown: std::cell::Cell<u32>,
    /// Keeps the countdown timer alive.
    pick_timer: RefCell<Option<slint::Timer>>,
    /// The writing session currently typing into the docked window, if any (§9.4).
    writer: RefCell<Option<Rc<crate::writer::Writer>>>,
    /// Keeps the "waiting for Office to create a document" poll alive.
    new_doc_timer: RefCell<Option<slint::Timer>>,
    /// The document read running right now, if any (FR-DOCK-08).
    reading: RefCell<Option<ActiveRead>>,
    /// Drains the reading worker's channel on the UI thread.
    read_timer: RefCell<Option<slint::Timer>>,
    /// Text of the attached document, as last read. Empty when nothing is attached.
    document_text: RefCell<String>,
    /// The agent loop and its tools (§10); `None` if its runtime could not start. Replaced as a
    /// whole when the work mode changes (§11.0).
    agent: RefCell<Option<crate::agent_host::AgentHost>>,
    /// The first agent is still being built on its own thread (0.1.22: the panel shows first).
    agent_starting: std::cell::Cell<bool>,
    /// Sent before the first agent was ready: it runs once the agent is there.
    queued_task: RefCell<Option<(String, Vec<Vec<u8>>)>>,
    /// Messages typed while a task ran and handed to it, by chat item: marked "added" until the
    /// model has read them.
    steered: RefCell<Vec<String>>,
    /// The interrupted task continues once the first agent is ready.
    resume_when_ready: std::cell::Cell<bool>,
    /// The task a restart interrupted, shown with "continue?" and run only when the user says so
    /// (2026-10-18: an auto-resumed task wandered through unrelated files).
    resume_offer: RefCell<Option<crate::journal::TaskJournal>>,
    /// Windows OctoAgent opened a PDF in, with that PDF: the agent and the read on docking use
    /// the file, not the window (a browser's says little about it).
    pdf_windows: RefCell<std::collections::HashMap<u64, PdfShown>>,
    /// Drains the agent's messages on the UI thread.
    agent_timer: RefCell<Option<slint::Timer>>,
    /// When agent messages last arrived or a task last ran (see `pace_agent`).
    agent_fast_at: std::cell::Cell<Option<std::time::Instant>>,
    /// Debounces the knowledge-base page search.
    kb_search_timer: slint::Timer,
    /// Writes the settings a moment after the last edit (a slider drag is many edits).
    settings_save_timer: slint::Timer,
    /// Page count of the knowledge base for the Manage home, and when it was counted.
    kb_pages_counted: std::cell::Cell<Option<(std::time::Instant, usize)>>,
    /// System-wide shortcuts (Windows): OCR capture (E2).
    #[cfg(windows)]
    hotkeys: RefCell<Option<oa_platform_windows::hotkey::Hotkeys>>,
    /// Undo handles of finished agent steps, by step-card id.
    undo_tokens: RefCell<std::collections::HashMap<String, oa_office::UndoToken>>,
    /// Titles of the jobs of the batch in flight, for its progress notes.
    workflow_titles: RefCell<std::collections::HashMap<oa_workflow::JobId, String>>,
    /// Program identity per process id, read once when the panel first docks to it (§11.7).
    identities: RefCell<std::collections::HashMap<u32, Option<oa_core::AppIdentity>>>,
    /// Watches the docked Office window for dialogs while the agent works.
    dialog_timer: RefCell<Option<slint::Timer>>,
    /// Dialogs already announced in the conversation (by window handle).
    seen_dialogs: RefCell<std::collections::HashSet<isize>>,
    /// How long the task's program has shown each dialog (a dialog open 5 s holds the task).
    dialog_watch: RefCell<oa_agent::interrupt::DialogWatch>,
    /// The card of the held task, and its number (a later card replaces an older one).
    held_card: RefCell<Option<String>>,
    held_seq: std::cell::Cell<u32>,
    /// The held task ended unanswered: its journal stays, to be continued only by choice.
    keep_journal: std::cell::Cell<bool>,
    /// The last "document read" note, so re-reading the same document does not repeat it.
    last_read_note: RefCell<String>,
    /// Saved conversations (left rail).
    log: RefCell<crate::history::ConversationLog>,
    /// Attachments of the current conversation (Manage → attachments, paperclip, Import).
    attachments: RefCell<Vec<crate::attachments::Attachment>>,
    next_attachment: std::cell::Cell<u32>,
    /// Template library and the template in use for the next tasks.
    templates: crate::templates::Library,
    active_template: RefCell<Option<String>>,
    /// Results of file work done off the UI thread (attachments read, templates extracted).
    bg_tx: std::sync::mpsc::Sender<Bg>,
    bg_rx: std::sync::mpsc::Receiver<Bg>,
    /// Tiles whose program is being installed right now (see `provide_program`).
    installing: RefCell<std::collections::HashSet<String>>,
    /// Skills, plugins, MCP servers (Manage).
    ext: crate::extensions::Extensions,
    /// Result of the last "Test" per MCP server id.
    mcp_status: RefCell<std::collections::HashMap<String, String>>,
    /// Extensions changed while a task ran: restart the agent when it ends.
    reload_pending: std::cell::Cell<bool>,
    /// The local knowledge base (Knowledge base page, `kb.*` tools).
    kb: Option<Arc<oa_kb::KnowledgeBase>>,
    /// Material added to the knowledge base in this session.
    kb_sources: RefCell<Vec<oa_ui::KbSourceRow>>,
    /// Inbox entries (finished / failed tasks, approvals).
    inbox: RefCell<Vec<oa_ui::InboxRow>>,
    next_inbox: std::cell::Cell<u32>,
    /// First line of the task running now, for its inbox entry.
    task_title: RefCell<String>,
    /// An instruction waiting for the agent to connect to the docked document: it is sent once
    /// the document is attached, never to whatever document was attached before.
    pending_send: RefCell<Option<(String, Vec<Vec<u8>>)>>,
    /// The task running now, to run it again on the fallback model when its model's service says
    /// it is unavailable: instruction, images, profile, and whether that was the fallback already.
    last_task: RefCell<Option<LastTask>>,
    /// The resident guard (heartbeats, notifications), when `guard.enabled`.
    guard: RefCell<Option<crate::guard_link::GuardLink>>,
    /// Keeps the guard bookkeeping timer alive.
    guard_timer: RefCell<Option<slint::Timer>>,
    /// This run's listener name and portable data folder (`None` until the panel is up, and for
    /// `--no-guard`): what a guard started later, from the settings page, is given.
    guard_args: RefCell<Option<(String, Option<std::path::PathBuf>)>>,
    /// The program's own tray icon, only while the guard does not show its own. It is dropped,
    /// not hidden: on Windows 11 Slint's hidden state (`NIS_HIDDEN`) left a second icon in the
    /// overflow area, and only dropping the item removes it (`NIM_DELETE`).
    tray: RefCell<Option<oa_ui::AppTray>>,
    /// Seconds the guard has not answered; the own icon returns after [`OWN_TRAY_AFTER_S`].
    guard_silent_s: std::cell::Cell<u32>,
    /// Background services as last read from `extensions\services`, and whether each answered
    /// when last checked (`None`: not checked yet).
    services: RefCell<Vec<crate::bridge::manage::Service>>,
    service_answers: RefCell<Option<Vec<Option<bool>>>>,
    /// Instructions of scheduled tasks waiting for the agent to be free.
    queued: RefCell<std::collections::VecDeque<String>>,
    /// The journal of the task being continued after a restart (`--resume`).
    resume_from: RefCell<Option<crate::journal::TaskJournal>>,
    /// The goal objective the goal bar shows (to tell when the agent set a new one).
    shown_goal: RefCell<Option<String>>,
    /// When the agent was last restarted for new extensions (the guard's report of the same
    /// change on disk is then not acted on again).
    last_reload: std::cell::Cell<Option<std::time::Instant>>,
}

/// Kinds of installed extensions handled by folder / file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExtKind {
    Mcp,
    Tool,
    Hook,
}

/// `dir\name`, or `dir\stem (2).ext` … when that is taken.
fn free_file_name(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = name.rsplit_once('.').map_or((name, ""), |(s, e)| (s, e));
    (2..1000)
        .map(|n| {
            if ext.is_empty() {
                dir.join(format!("{stem} ({n})"))
            } else {
                dir.join(format!("{stem} ({n}).{ext}"))
            }
        })
        .find(|p| !p.exists())
        .unwrap_or(first)
}

/// File work finished on a worker thread.
enum Bg {
    /// Setting up the local knowledge base finished (Manage → Background services).
    ServicesSetUp(Result<oa_services::weknora::Report, String>),
    Attached(Result<crate::attachments::Attachment, String>),
    Template(Result<String, String>),
    McpTested(String, Result<usize, String>),
    KbAdded(String, Result<String, String>),
    /// A knowledge-base health check finished, after an automatic fix when that ran.
    KbHealth(Result<(oa_kb::HealthReport, Option<oa_kb::FixStats>), String>),
    /// A system-wide shortcut was pressed (its id).
    Hotkey(i32),
    /// Text read from a screen region; `None` when the user cancelled the selection.
    OcrText(Result<Option<String>, String>),
    /// The background services were asked whether they answer (in their listed order).
    ServicesChecked(Vec<Option<bool>>),
    /// The models a vendor's server lists (Settings → Models editor).
    ProfileModels(Result<Vec<String>, String>),
    /// A "Test connection" of the Models editor ended (the line to show).
    ProfileTested(String),
    /// The first agent, built off the UI thread (`None` when it could not start).
    AgentReady(Box<Option<crate::agent_host::AgentHost>>),
    /// Installing the program behind a tile ended (see `provide_program`).
    #[cfg(windows)]
    Provisioned {
        tile: String,
        name: &'static str,
        page: Option<&'static str>,
        result: Result<(), String>,
    },
}

/// Seconds without an answer from the resident guard before the program shows its own tray icon.
const OWN_TRAY_AFTER_S: u32 = 5;
/// Id of the OCR-capture shortcut (`shortcuts.ocr_capture`).
const HOTKEY_OCR: i32 = 1;

impl Controller {
    fn new(
        window: slint::Weak<AppWindow>,
        store: SettingsStore,
        settings: Settings,
        i18n: Arc<I18n>,
        paths: Paths,
    ) -> Rc<Controller> {
        let themes = oa_theme::ThemeRegistry::new(paths.themes_dir.clone());
        let paths_db = paths.data_dir.join("octoagent.db");
        let (bg_tx, bg_rx) = crate::wake::channel("bg");
        let chat = RefCell::new(ChatModel::new(oa_ui::markdown::to_blocks));
        let templates_dir = paths.templates_dir.clone();
        let ext = crate::extensions::Extensions::new(
            paths.skills_dir.clone(),
            paths.plugins_dir.clone(),
            paths.mcp_dir.clone(),
            paths.tools_dir.clone(),
        );
        let kb = crate::knowledge::open_default(&paths.kb_dir);
        // The agent (Office plugins, installed programs, keys, tools) is built on its own thread
        // so the panel paints first; it arrives as `Bg::AgentReady`.
        let agent_starting = {
            let (settings, paths, templates_dir, kb, tx) = (
                settings.clone(),
                paths.clone(),
                templates_dir.clone(),
                kb.clone(),
                bg_tx.clone(),
            );
            std::thread::Builder::new()
                .name("oa-agent-start".into())
                .spawn(move || {
                    let started = std::time::Instant::now();
                    let ext = crate::extensions::Extensions::new(
                        paths.skills_dir.clone(),
                        paths.plugins_dir.clone(),
                        paths.mcp_dir.clone(),
                        paths.tools_dir.clone(),
                    );
                    let host =
                        new_agent_host(&settings, &paths, std::slice::from_ref(&templates_dir), &ext, kb);
                    tracing::info!(ms = started.elapsed().as_millis(), "agent built");
                    let _ = tx.send(Bg::AgentReady(Box::new(host)));
                })
                .is_ok()
        };
        Rc::new(Controller {
            window,
            store,
            state: RefCell::new(State {
                settings,
                dirty: false,
                themes,
            }),
            i18n,
            paths,
            chat,
            dock: RefCell::new(None),
            pick_countdown: std::cell::Cell::new(0),
            pick_timer: RefCell::new(None),
            writer: RefCell::new(None),
            new_doc_timer: RefCell::new(None),
            reading: RefCell::new(None),
            read_timer: RefCell::new(None),
            document_text: RefCell::new(String::new()),
            agent: RefCell::new(None),
            agent_starting: std::cell::Cell::new(agent_starting),
            queued_task: RefCell::new(None),
            steered: RefCell::new(Vec::new()),
            resume_when_ready: std::cell::Cell::new(false),
            resume_offer: RefCell::new(None),
            pdf_windows: RefCell::new(std::collections::HashMap::new()),
            agent_timer: RefCell::new(None),
            agent_fast_at: std::cell::Cell::new(None),
            kb_search_timer: slint::Timer::default(),
            settings_save_timer: slint::Timer::default(),
            kb_pages_counted: std::cell::Cell::new(None),
            #[cfg(windows)]
            hotkeys: RefCell::new(None),
            undo_tokens: RefCell::new(std::collections::HashMap::new()),
            workflow_titles: RefCell::new(std::collections::HashMap::new()),
            identities: RefCell::new(std::collections::HashMap::new()),
            dialog_timer: RefCell::new(None),
            seen_dialogs: RefCell::new(std::collections::HashSet::new()),
            dialog_watch: RefCell::new(oa_agent::interrupt::DialogWatch::default()),
            held_card: RefCell::new(None),
            held_seq: std::cell::Cell::new(0),
            keep_journal: std::cell::Cell::new(false),
            last_read_note: RefCell::new(String::new()),
            log: RefCell::new(crate::history::ConversationLog::open(&paths_db)),
            attachments: RefCell::new(Vec::new()),
            next_attachment: std::cell::Cell::new(1),
            templates: crate::templates::Library::new(templates_dir),
            active_template: RefCell::new(None),
            bg_tx,
            bg_rx,
            installing: RefCell::new(std::collections::HashSet::new()),
            ext,
            mcp_status: RefCell::new(std::collections::HashMap::new()),
            reload_pending: std::cell::Cell::new(false),
            kb,
            kb_sources: RefCell::new(Vec::new()),
            inbox: RefCell::new(Vec::new()),
            next_inbox: std::cell::Cell::new(1),
            task_title: RefCell::new(String::new()),
            pending_send: RefCell::new(None),
            last_task: RefCell::new(None),
            guard: RefCell::new(None),
            guard_timer: RefCell::new(None),
            guard_args: RefCell::new(None),
            tray: RefCell::new(None),
            guard_silent_s: std::cell::Cell::new(0),
            services: RefCell::new(Vec::new()),
            service_answers: RefCell::new(None),
            queued: RefCell::new(std::collections::VecDeque::new()),
            resume_from: RefCell::new(None),
            shown_goal: RefCell::new(None),
            last_reload: std::cell::Cell::new(None),
        })
    }

    fn settings(&self) -> std::cell::Ref<'_, Settings> {
        std::cell::Ref::map(self.state.borrow(), |s| &s.settings)
    }

    /// Connect every global this controller serves.
    fn install(self: &Rc<Self>, app: &AppWindow) {
        oa_ui::i18n::bind(app, Rc::new(Tr(Arc::clone(&self.i18n))));
        app.global::<ShellVM>()
            .set_version(SharedString::from(env!("CARGO_PKG_VERSION")));

        let this = Rc::clone(self);
        app.global::<Nav>().on_navigate(move |page| {
            tracing::debug!(%page, "navigate");
            this.refresh_page(&page);
        });

        self.install_shell(app);
        {
            let this = Rc::clone(self);
            app.global::<oa_ui::MenuVM>()
                .on_activated(move |id| this.on_menu(&id));
            let this = Rc::clone(self);
            app.global::<oa_ui::MenuVM>()
                .on_slider_changed(move |id, value| this.on_menu_slider(&id, value));
        }
        self.install_chat(app);
        self.install_tiles(app);
        self.install_settings_page(app);
        self.install_profiles(app);
        self.apply_theme(app);
        self.refresh_settings(app);
    }

    /// Title bar and window chrome (§6.3).
    fn install_shell(self: &Rc<Self>, app: &AppWindow) {
        let vm = app.global::<ShellVM>();
        let weak = self.window.clone();
        vm.on_caption_band(move |x, y, w, h| {
            if let Some(app) = weak.upgrade() {
                set_caption_band(&app, x, y, w, h);
            }
        });
        let weak = self.window.clone();
        vm.on_minimize(move || {
            if let Some(app) = weak.upgrade() {
                set_minimized(&app);
            }
        });
        let this = Rc::clone(self);
        vm.on_toggle_maximize(move || this.toggle_maximize(None));
        let this = Rc::clone(self);
        vm.on_close(move || this.close_panel());
        let this = Rc::clone(self);
        vm.on_main_menu(move |x, y| this.open_main_menu(x, y));
        // The model chips (title bar and composer) open the same menu.
        let this = Rc::clone(self);
        vm.on_model_menu(move |x, y| this.open_model_menu(x, y));
        let this = Rc::clone(self);
        app.global::<ComposerVM>()
            .on_model_menu(move |x, y| this.open_model_menu(x, y));
        let this = Rc::clone(self);
        vm.on_toggle_topmost(move || {
            let next = !this.state.borrow().settings.ui.floating_topmost;
            this.edit("ui.floating_topmost", settings_ui::Edit::Bool(next));
            if let Some(app) = this.window.upgrade() {
                app.global::<ShellVM>().set_topmost(next);
                set_topmost(&app, next);
            }
        });
        // Edge / corner hot zones start a native resize; the resulting size is remembered.
        let weak = self.window.clone();
        vm.on_resize_pressed(move |edge| {
            if let Some(app) = weak.upgrade() {
                start_resize(&app, &edge);
            }
        });
        let this = Rc::clone(self);
        vm.on_size_changed(move |w, h| this.remember_size(w, h));
        let this = Rc::clone(self);
        vm.on_toggle_collapse(move || this.toggle_collapse());
        vm.set_rail_hidden(self.state.borrow().settings.ui.rail_hidden);
        let this = Rc::clone(self);
        vm.on_toggle_rail(move || this.toggle_rail());
        vm.set_history_hidden(self.state.borrow().settings.ui.history_hidden);
        let this = Rc::clone(self);
        vm.on_toggle_history(move || this.toggle_history());
        let this = Rc::clone(self);
        vm.on_bar_action(move |action| this.bar_action(&action));
        let this = Rc::clone(self);
        vm.on_detach(move || this.detach());
        let this = Rc::clone(self);
        vm.on_about(move || {
            if let Some(app) = this.window.upgrade() {
                app.global::<Nav>().invoke_go(SharedString::from("about"));
            }
        });
    }

    /// Docking: engine + dock strip (§6.4, §7). Called once the panel window exists.
    #[cfg(windows)]
    fn install_dock(self: &Rc<Self>, app: &AppWindow) {
        let Some(panel) = panel_window_id(app) else { return };
        if self.dock.borrow().is_some() {
            return;
        }
        let platform = oa_platform_windows::platform();
        let windows: Rc<dyn oa_platform::WindowSystem> = Rc::new(oa_platform_windows::WinWindows);
        let tracker: Rc<dyn oa_platform::WindowTracker> =
            Rc::new(oa_dock::win::WinTracker::new(Arc::clone(&platform.windows)));
        let this = Rc::clone(self);
        let config = self.dock_config();
        match oa_dock::Dock::new(
            panel,
            windows,
            tracker,
            config,
            Box::new(move |ev| this.on_dock_event(&ev)),
        ) {
            Ok(dock) => {
                dock.set_memory(self.dock_memory());
                // Besides Office/WPS/PDF/text editors, only programs the user listed may be docked to.
                let extra: Vec<String> = self
                    .state
                    .borrow()
                    .settings
                    .dock
                    .custom_apps
                    .iter()
                    .filter(|a| a.dockable)
                    .map(|a| a.process.clone())
                    .collect();
                dock.set_extra_dockable(extra);
                // The engine places the panel at this width while docked; keep it in sync with the
                // window the user sized (§6.2).
                let width = {
                    let ui = &self.state.borrow().settings.ui;
                    i32::try_from(ui.panel_width.max(min_content_width(ui)) + COLLAPSE_GRIP).unwrap_or(470)
                };
                if let Err(e) = dock.set_panel_width(width) {
                    tracing::debug!("initial panel width: {e}");
                }
                *self.dock.borrow_mut() = Some(dock);
                // A title-bar double-click and Win+Up maximize the panel the same way the button
                // does. They arrive inside the window procedure: the work runs right after it.
                let weak = Rc::downgrade(self);
                oa_platform_windows::set_maximize_handler(panel, move |maximize| {
                    let weak = weak.clone();
                    slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                        if let Some(this) = weak.upgrade() {
                            this.toggle_maximize(maximize.then_some(true));
                        }
                    });
                });
                tracing::info!(width, "docking engine ready");
            }
            Err(e) => tracing::warn!("docking engine unavailable: {e}"),
        }

        let vm = app.global::<oa_ui::DockVM>();
        let this = Rc::clone(self);
        vm.on_dock_menu(move |x, y| this.open_dock_menu(x, y));
        let this = Rc::clone(self);
        vm.on_undock(move || {
            if let Some(d) = this.dock.borrow().as_ref() {
                d.undock();
            }
            this.refresh_dock();
        });
        let this = Rc::clone(self);
        vm.on_swap_side(move || {
            if let Some(d) = this.dock.borrow().as_ref() {
                if let Err(e) = d.swap_side() {
                    tracing::warn!("swap side: {e}");
                }
            }
            this.refresh_dock();
        });
        let this = Rc::clone(self);
        vm.on_cancel_pick(move || this.cancel_pick());
        vm.on_refresh(move || tracing::info!("re-read document: waiting for the Office layer (M3)"));
        let this = Rc::clone(self);
        vm.on_doc_info(move || this.show_doc_info());
        let _ = platform;
    }

    #[cfg(not(windows))]
    fn install_dock(self: &Rc<Self>, _app: &AppWindow) {}

    /// Engine configuration from settings (§6.11.3).
    fn dock_config(&self) -> oa_dock::DockConfig {
        use oa_core::settings::MaximizedBehavior as M;
        let s = self.state.borrow();
        oa_dock::DockConfig {
            snap_threshold_dip: i32::try_from(s.settings.dock.snap_threshold).unwrap_or(24),
            undock_threshold_dip: i32::try_from(s.settings.dock.undock_threshold).unwrap_or(48),
            // A docked panel and its document move as one unit; separating them is the detach
            // button's job, not a drag's (§7.4).
            undock_by_drag: false,
            gap_dip: 0,
            maximized: match s.settings.dock.maximized_behavior {
                M::Squeeze => oa_dock::geometry::MaximizedBehavior::Squeeze,
                M::Overlay => oa_dock::geometry::MaximizedBehavior::Overlay,
            },
            hide_in_fullscreen: s.settings.dock.hide_in_fullscreen,
            min_width_dip: 360,
            max_width_dip: 1200,
        }
    }

    /// Remembered dock side per application (`dock.side_by_app`).
    fn dock_memory(&self) -> oa_dock::Memory {
        use oa_core::settings::DockSideSetting as D;
        let s = self.state.borrow();
        let mut m = oa_dock::Memory::default();
        for (process, side) in &s.settings.dock.side_by_app {
            let side = match side {
                D::Left => oa_core::bus::DockSide::Left,
                D::Right | D::Auto => oa_core::bus::DockSide::Right,
            };
            m.side_by_app.insert(process.to_lowercase(), side);
        }
        m
    }

    /// Engine notifications (same thread): update the strip and the window shape.
    fn on_dock_event(self: &Rc<Self>, ev: &oa_dock::DockEvent) {
        match ev {
            oa_dock::DockEvent::State(state) => {
                tracing::info!(?state, "dock state");
                self.apply_dock_state(state);
            }
            oa_dock::DockEvent::Followed { us } => tracing::trace!(us, "followed"),
            oa_dock::DockEvent::Maximized(on) => {
                tracing::info!(maximized = on, "panel maximize state");
                if let Some(app) = self.window.upgrade() {
                    app.global::<ShellVM>().set_maximized(*on);
                    sync_resize_edges(&app);
                }
            }
        }
    }

    /// Maximize the panel or put it back (title-bar button, double-click, Win+Up). `want` is
    /// `Some(true)` for "maximize only" (Win+Up on a maximized panel changes nothing), `None` for a
    /// toggle. A docked panel is detached while maximized and docked again on restore (§6.3).
    #[cfg(windows)]
    fn toggle_maximize(self: &Rc<Self>, want: Option<bool>) {
        let result = {
            let dock = self.dock.borrow();
            let Some(dock) = dock.as_ref() else { return };
            if want.is_some_and(|w| w == dock.maximized()) {
                return;
            }
            if let Some(app) = self.window.upgrade() {
                app.global::<ShellVM>().set_collapsed(false);
            }
            dock.toggle_maximized()
        };
        match result {
            Ok(on) => tracing::info!(maximized = on, "panel maximize toggled"),
            Err(e) => tracing::warn!("maximize: {e}"),
        }
        self.refresh_dock();
    }

    #[cfg(not(windows))]
    fn toggle_maximize(self: &Rc<Self>, _want: Option<bool>) {}

    fn apply_dock_state(self: &Rc<Self>, state: &oa_core::bus::DockState) {
        let Some(app) = self.window.upgrade() else { return };
        let mut info = crate::bridge::dock::info_of(state, self.pick_countdown.get());
        // §11.7: say exactly which program and version the panel is docked to.
        if let oa_core::bus::DockState::Docked { target, .. }
        | oa_core::bus::DockState::TargetHidden { target } = state
        {
            if let Some(id) = self.identity_of(target) {
                info.process = id.short_label().into();
            }
            info.doc_name = self.dock_doc_name(target).into();
        }
        let docked = info.state == "docked" || info.state == "minimized" || info.state == "readonly";
        // Leaving a dock gives the panel its own floating size back: while docked it took the
        // document's height (full screen height next to a maximized Word).
        let was_docked = app.global::<ShellVM>().get_docked();
        if was_docked && !docked && info.state != "picking" {
            let (w, h) = {
                let st = self.state.borrow();
                (
                    st.settings.ui.panel_width.max(min_content_width(&st.settings.ui)),
                    st.settings.ui.panel_height,
                )
            };
            apply_panel_size(&app, w, h);
        }
        let side = info.side.to_string();
        app.global::<oa_ui::DockVM>().set_info(info);
        app.global::<ShellVM>().set_docked(docked);
        app.global::<ShellVM>().set_docked_side(SharedString::from(side));
        if !docked {
            app.global::<ShellVM>().set_collapsed(false);
        }
        sync_resize_edges(&app);
        // A running task whose window was taken away is held, and the card asks how to go on.
        let held = self.agent.borrow().as_ref().and_then(|a| a.dock_changed(state));
        if let Some(why) = held {
            self.show_held(&why);
        }
        // Remember the side per application so the next dock reuses it.
        if let oa_core::bus::DockState::Docked { target, side } = state {
            self.remember_dock_side(&target.process, *side);
            self.start_reading(target);
            if let Some(agent) = self.agent.borrow().as_ref() {
                agent.attach(target);
            }
        } else {
            // Undocking drops the document, and with it any read still in flight.
            self.stop_reading();
            if let Some(agent) = self.agent.borrow().as_ref() {
                agent.detach();
            }
        }
        self.reclip(&Some(app));
    }

    /// Read the newly attached document (FR-DOCK-08): the next instruction is about it, so the
    /// composer stays locked until the read finishes.
    fn start_reading(self: &Rc<Self>, target: &oa_core::WindowRef) {
        // Re-docking the same window mid-read must not start a second worker.
        if self
            .reading
            .borrow()
            .as_ref()
            .is_some_and(|r| r.target == target.id)
        {
            return;
        }
        self.stop_reading();
        let Some(app) = self.window.upgrade() else { return };
        let pdf = self.docked_pdf(target);
        let name = pdf.as_ref().and_then(|p| p.file_name()).map_or_else(
            || crate::bridge::dock::document_name(target),
            |n| n.to_string_lossy().into_owned(),
        );
        let vm = app.global::<oa_ui::ComposerVM>();
        vm.set_reading(true);
        vm.set_read_progress(0.0);
        vm.set_read_label(SharedString::from(tr1(&self.i18n, "Reading {0}…", &name)));

        let office = {
            let st = self.state.borrow();
            crate::reading::OfficeAccess {
                timeout_ms: st.settings.office.com_timeout_s.saturating_mul(1000),
                prefer_wps: matches!(
                    st.settings.office.preferred_suite,
                    oa_core::settings::PreferredSuite::Wps
                ),
            }
        };
        let (handle, rx) = crate::reading::start(
            Arc::clone(&oa_platform_windows::platform().reader),
            target.clone(),
            office,
            pdf,
        );
        // Drain the worker's channel on the UI thread. 50 ms keeps the bar smooth without
        // spinning; the timer stops itself once the read has finished or failed.
        let this = Rc::clone(self);
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(50),
            move || {
                while let Ok(event) = rx.try_recv() {
                    let finished = !matches!(event, crate::reading::ReadEvent::Progress(_));
                    this.on_read_event(&event);
                    if finished {
                        this.read_timer.borrow_mut().take();
                        return;
                    }
                }
            },
        );
        *self.read_timer.borrow_mut() = Some(timer);
        *self.reading.borrow_mut() = Some(ActiveRead {
            target: target.id,
            name,
            handle,
        });
    }

    /// Cancel a read in flight and unlock the composer.
    fn stop_reading(self: &Rc<Self>) {
        if self.reading.borrow_mut().take().is_some() {
            if let Some(app) = self.window.upgrade() {
                app.global::<oa_ui::ComposerVM>().set_reading(false);
            }
        }
    }

    fn on_read_event(self: &Rc<Self>, event: &crate::reading::ReadEvent) {
        let Some(app) = self.window.upgrade() else { return };
        let vm = app.global::<oa_ui::ComposerVM>();
        let name = self
            .reading
            .borrow()
            .as_ref()
            .map(|r| r.name.clone())
            .unwrap_or_default();
        match event {
            crate::reading::ReadEvent::Progress(p) => vm.set_read_progress(p.clamp(0.0, 1.0)),
            crate::reading::ReadEvent::Done { text, truncated } => {
                vm.set_read_progress(1.0);
                vm.set_reading(false);
                let chars = text.chars().count();
                self.document_text.replace(text.clone());
                // An empty Word document still holds its final paragraph mark.
                let note = if *truncated {
                    tr2(
                        &self.i18n,
                        "Read {0} — the first {1} characters are attached.",
                        &name,
                        &chars.to_string(),
                    )
                } else if text.trim().is_empty() {
                    tr1(
                        &self.i18n,
                        "{0} is empty — anything written goes in at the cursor.",
                        &name,
                    )
                } else {
                    tr2(
                        &self.i18n,
                        "Read {0} — {1} characters attached.",
                        &name,
                        &chars.to_string(),
                    )
                };
                // The panel re-reads on every re-dock; the same note over and over was noise
                // (13 identical lines in one session, 2026-09-25).
                if *self.last_read_note.borrow() != note {
                    self.chat.borrow_mut().push_system(&note, "", "");
                    self.last_read_note.replace(note);
                }
                tracing::info!(document = %name, chars, truncated, "document read");
            }
            crate::reading::ReadEvent::Failed(why) => {
                vm.set_reading(false);
                self.document_text.replace(String::new());
                let note = tr2(&self.i18n, "Could not read {0}: {1}", &name, why);
                self.chat.borrow_mut().push_system(&note, "", "");
                tracing::warn!(document = %name, why, "document read failed");
            }
        }
    }

    fn remember_dock_side(self: &Rc<Self>, process: &str, side: oa_core::bus::DockSide) {
        use oa_core::settings::DockSideSetting as D;
        let value = match side {
            oa_core::bus::DockSide::Left => D::Left,
            oa_core::bus::DockSide::Right => D::Right,
        };
        let mut st = self.state.borrow_mut();
        let key = process.to_lowercase();
        if st.settings.dock.side_by_app.get(&key) != Some(&value) {
            st.settings.dock.side_by_app.insert(key, value);
            st.dirty = true;
        }
    }

    /// Tiles: create a new document of that kind and dock to it (§6.5, requirement F5).
    fn install_tiles(self: &Rc<Self>, app: &AppWindow) {
        // What is installed decides which tiles work; the rest are greyed out.
        #[cfg(windows)]
        Self::show_tiles(app);
        let this = Rc::clone(self);
        app.global::<oa_ui::TilesVM>()
            .on_tile_clicked(move |id, _x, _y| this.tile_activated(&id));
    }

    /// The user clicked the tile of a program this computer does not have: say so in the
    /// conversation, then install it from its official source in the background (licensed
    /// Microsoft programs only get their official page).
    #[cfg(windows)]
    fn provide_program(self: &Rc<Self>, id: &str) {
        use crate::provision::{Plan, install_with, plan_for, run_hidden};
        let found = crate::installed::installed();
        let label = crate::installed::tiles(&found)
            .into_iter()
            .find(|t| t.id == id)
            .map_or_else(|| id.to_owned(), |t| t.label.to_string());
        let note = if id == "outlook" && found.has(oa_platform_windows::installed::Software::NewOutlook) {
            self.i18n.tr(
                "Only the new Outlook is installed, and it cannot be automated. Install classic Outlook to use it here.",
            )
        } else {
            match plan_for(id) {
                None => tr1(&self.i18n, "{0} is not installed on this computer.", &label),
                Some(Plan::Licensed { page, .. }) => tr2(
                    &self.i18n,
                    "{0} is not installed on this computer. It needs a Microsoft licence, so I cannot install it for you. Get it from the official page: {1}",
                    &label,
                    page,
                ),
                Some(Plan::Manual { page, .. }) => tr2(
                    &self.i18n,
                    "{0} is not installed on this computer, and there is no official package I can install it from. Install it from the official page: {1}",
                    &label,
                    page,
                ),
                Some(Plan::Install { .. }) if self.installing.borrow().contains(id) => tr1(
                    &self.i18n,
                    "{0} is being installed. Please wait a moment.",
                    &label,
                ),
                Some(Plan::Install { name, sources, page }) => {
                    self.installing.borrow_mut().insert(id.to_owned());
                    let (tx, tile) = (self.bg_tx.clone(), id.to_owned());
                    std::thread::spawn(move || {
                        let result = install_with(&sources, run_hidden, || {
                            !crate::installed::tile_missing(&tile, &crate::installed::redetect())
                        });
                        tracing::info!(%tile, name, ok = result.is_ok(), "program installed from its tile");
                        let _ = tx.send(Bg::Provisioned {
                            tile,
                            name,
                            page,
                            result,
                        });
                    });
                    tr2(
                        &self.i18n,
                        "{0} is not installed on this computer. I need to install {1} first, please wait a moment. If Windows asks for permission, choose Yes.",
                        &label,
                        name,
                    )
                }
            }
        };
        let mut chat = self.chat.borrow_mut();
        chat.push_system(&note, "", "");
        chat.flush();
    }

    /// Installing from a tile ended: show the tiles as they are now and open the program.
    #[cfg(windows)]
    fn provisioned(self: &Rc<Self>, tile: &str, name: &str, page: Option<&str>, result: Result<(), String>) {
        self.installing.borrow_mut().remove(tile);
        if let Some(app) = self.window.upgrade() {
            Self::show_tiles(&app);
        }
        let note = match &result {
            Ok(()) => tr1(&self.i18n, "{0} is installed. Opening it now.", name),
            Err(e) => {
                let failed = tr2(&self.i18n, "Installing {0} did not work ({1}).", name, e);
                match page {
                    Some(page) => format!(
                        "{failed} {}",
                        tr1(&self.i18n, "You can install it from the official page: {0}", page)
                    ),
                    None => failed,
                }
            }
        };
        {
            let mut chat = self.chat.borrow_mut();
            chat.push_system(&note, "", "");
            chat.flush();
        }
        if result.is_ok() {
            // The agent's tools follow what is installed (WPS for Office documents, the tools of
            // a program like OneNote): it starts again with them, after a task in flight.
            self.refresh_office_apps();
            self.reload_agent();
            self.tile_activated(tile);
        }
    }

    /// The tile row, greyed where the program is missing.
    #[cfg(windows)]
    fn show_tiles(app: &AppWindow) {
        let tiles = crate::installed::tiles(&crate::installed::installed());
        app.global::<oa_ui::TilesVM>()
            .set_tiles(slint::ModelRc::new(slint::VecModel::from(tiles)));
    }

    fn tile_activated(self: &Rc<Self>, id: &str) {
        use oa_core::DocKind;
        // The program is not there: say so in the conversation and install it (2026-10-18).
        #[cfg(windows)]
        if crate::installed::tile_missing(id, &crate::installed::installed()) {
            self.provide_program(id);
            return;
        }
        #[cfg(windows)]
        if let Some(app) = oa_office_com::apps::ExtApp::from_key(id) {
            self.new_app_document(app);
            return;
        }
        match id {
            "word" => self.new_document(DocKind::Word),
            "excel" => self.new_document(DocKind::Excel),
            "ppt" => self.new_document(DocKind::PowerPoint),
            // No object model, so no `Create` request: start the program and dock to the window
            // it opens. The effect the user sees is the same as for Office.
            "notepad" => self.new_editor_document("notepad.exe"),
            // `write.exe` is Windows' own alias for WordPad and is the only one on the PATH —
            // `wordpad.exe` lives under "Program Files\Windows NT\Accessories" and is gone
            // entirely on Windows 11 24H2 and later.
            "wordpad" => self.new_editor_document("write.exe"),
            "paint" => self.new_editor_document("mspaint.exe"),
            #[cfg(windows)]
            "markdown" => self.new_markdown_document(),
            #[cfg(windows)]
            "pdf" => {
                let title = self.i18n.tr("Open a PDF");
                let label = self.i18n.tr("PDF files");
                if let Some(path) = self.pick(&title, &[(&label, "*.pdf")], false).into_iter().next() {
                    self.show_file(&path);
                }
            }
            other => {
                tracing::info!(tile = other, "tile has no action yet");
                let note = self.i18n.tr("That tile is not connected yet.");
                self.chat.borrow_mut().push_system(&note, "", "");
            }
        }
    }

    /// Create a document through the application's own object model, then dock to its window.
    ///
    /// The driver answers on a worker thread, so the reply is polled from the UI thread rather
    /// than awaited — the panel must stay responsive while Office starts up (that can take
    /// seconds on a cold start).
    #[cfg(windows)]
    fn new_document(self: &Rc<Self>, kind: oa_core::DocKind) {
        use oa_office::{OfficeDriver, OfficeRequest};
        let timeout_s = self.state.borrow().settings.office.com_timeout_s;
        // The chosen suite, unless only the other one has this program.
        let prefer_wps = crate::installed::use_wps(
            kind,
            matches!(
                self.state.borrow().settings.office.preferred_suite,
                oa_core::settings::PreferredSuite::Wps
            ),
            &crate::installed::installed(),
        );
        let driver = oa_office_com::ComDriver::new(timeout_s.saturating_mul(1000), prefer_wps);
        // Windows that already exist: anything new belongs to the document we are creating.
        let before = self.dockable_ids();
        let mut reply = driver.submit(OfficeRequest::Create {
            kind,
            template: None,
            visible: true,
        });
        {
            let note = self.i18n.tr("Creating a document…");
            self.chat.borrow_mut().push_system(&note, "", "");
        }
        let this = Rc::clone(self);
        let timer = slint::Timer::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(150),
            move || {
                match reply.try_recv() {
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                        if std::time::Instant::now() > deadline {
                            this.new_doc_timer.borrow_mut().take();
                            let note = this.i18n.tr("The application did not answer in time.");
                            this.chat.borrow_mut().push_system(&note, "", "");
                        }
                    }
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                        this.new_doc_timer.borrow_mut().take();
                    }
                    Ok(result) => {
                        this.new_doc_timer.borrow_mut().take();
                        this.on_document_created(&result, &before);
                    }
                }
                // Keep the driver alive for as long as the session exists.
                let _ = &driver;
            },
        );
        *self.new_doc_timer.borrow_mut() = Some(timer);
    }

    #[cfg(not(windows))]
    fn new_document(self: &Rc<Self>, _kind: oa_core::DocKind) {}

    /// OneNote / Outlook / Access / Publisher / Project / Visio tile: a blank page, message,
    /// database, publication, plan or drawing through the program's object model, then dock to
    /// the window it opened (these programs are dockable, §11.7).
    #[cfg(windows)]
    fn new_app_document(self: &Rc<Self>, app: oa_office_com::apps::ExtApp) {
        let timeout_ms = self
            .state
            .borrow()
            .settings
            .office
            .com_timeout_s
            .saturating_mul(1000);
        let before = self.dockable_ids();
        let mut reply = crate::installed::app_host(timeout_ms).create_blank(app);
        {
            let note = self.i18n.tr("Creating a document…");
            self.chat.borrow_mut().push_system(&note, "", "");
        }
        let this = Rc::clone(self);
        let timer = slint::Timer::default();
        // Project and Visio start slowly the first time; Access has to create its file.
        let mut deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        let mut created = false;
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(200),
            move || {
                if !created {
                    match reply.try_recv() {
                        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
                        Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                            this.new_doc_timer.borrow_mut().take();
                            return;
                        }
                        Ok(Err(e)) => {
                            this.new_doc_timer.borrow_mut().take();
                            tracing::warn!(app = app.key(), "create in app: {e}");
                            let note = tr2(
                                &this.i18n,
                                "{0} could not create a document: {1}",
                                app.name(),
                                &e.to_string(),
                            );
                            this.chat.borrow_mut().push_system(&note, "", "");
                            return;
                        }
                        Ok(Ok(what)) => {
                            created = true;
                            // The window usually follows at once; OneNote may reuse the one it has.
                            deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
                            tracing::info!(app = app.key(), %what, "document created in app");
                            let note = tr2(&this.i18n, "Created in {0}: {1}", app.name(), &what);
                            this.chat.borrow_mut().push_system(&note, "", "");
                        }
                    }
                }
                // Once created, dock to the window that appeared (it can lag behind the answer).
                if created {
                    if let Some(id) = this.dockable_ids().into_iter().find(|id| !before.contains(id)) {
                        this.new_doc_timer.borrow_mut().take();
                        this.dock_to_id(id);
                        return;
                    }
                }
                if std::time::Instant::now() > deadline {
                    this.new_doc_timer.borrow_mut().take();
                    if !created {
                        let note = this.i18n.tr("The application did not answer in time.");
                        this.chat.borrow_mut().push_system(&note, "", "");
                    }
                }
            },
        );
        *self.new_doc_timer.borrow_mut() = Some(timer);
    }

    /// Start a plain text editor and dock to the window it opens.
    ///
    /// Notepad and WordPad have no object model, so there is nothing to ask for a document —
    /// launching them *is* "new blank document". The new window is found by diffing the dockable
    /// windows, exactly as the Office path does when `Window.Hwnd` is unavailable.
    #[cfg(windows)]
    fn new_editor_document(self: &Rc<Self>, exe: &str) {
        let note = self.i18n.tr("Creating a document…");
        self.launch_and_dock(std::process::Command::new(exe), exe, &note);
    }

    /// Open `path` in its own program in front of the user (`file.show`, the PDF / Markdown /
    /// Paint tiles) and dock to the window it opens: text and Markdown in Notepad, RTF in WordPad,
    /// pictures in Paint, anything else (PDF) in the program Windows has for it.
    #[cfg(windows)]
    fn show_file(self: &Rc<Self>, path: &std::path::Path) {
        use oa_platform_windows::installed::Software;
        use oa_tools::files::{FileKind, kind_of};
        let found = crate::installed::installed();
        let kind = kind_of(path);
        if kind == FileKind::Pdf {
            self.show_pdf(path);
            return;
        }
        let program = match kind {
            FileKind::Text | FileKind::Markdown if found.has(Software::Notepad) => Some("notepad.exe"),
            FileKind::Rtf if found.has(Software::WordPad) => Some("write.exe"),
            FileKind::Image if found.has(Software::Paint) => Some("mspaint.exe"),
            _ => None,
        };
        let mut cmd = match program {
            Some(exe) => std::process::Command::new(exe),
            // The file's own association, as a double-click in Explorer would open it.
            None => std::process::Command::new("explorer.exe"),
        };
        cmd.arg(path);
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let note = tr1(&self.i18n, "Opening {0}…", &name);
        tracing::info!(file = %path.display(), program = program.unwrap_or("explorer.exe"), "opening a file to dock to");
        self.launch_and_dock(cmd, program.unwrap_or("explorer.exe"), &note);
    }

    /// A PDF: in the program Windows has for it, in a window of its own (a browser would put it in
    /// a tab of a window already open), and the panel docks to that window like to any reader —
    /// a browser window only because OctoAgent opened it for this file (0.1.25: the PDF tile
    /// opened a Chrome tab, the panel never docked and nothing was logged).
    #[cfg(windows)]
    fn show_pdf(self: &Rc<Self>, path: &std::path::Path) {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let note = tr1(&self.i18n, "Opening {0}…", &name);
        let program = oa_platform_windows::windows_sys::associated_program(".pdf");
        let exe = program
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or_else(|| "explorer.exe".to_owned(), |n| n.to_string_lossy().into_owned());
        let switches = oa_platform_windows::pdf_open_switches(&exe);
        tracing::info!(file = %path.display(), program = ?program, ?switches, "opening a PDF to dock to");
        let mut cmd = match &program {
            Some(p) => std::process::Command::new(p),
            None => std::process::Command::new("explorer.exe"),
        };
        cmd.args(switches).arg(path);
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        self.launch_and_dock_with(
            cmd,
            &exe,
            &note,
            Some(PdfWindow {
                exe: exe.to_lowercase(),
                stem,
                path: path.to_path_buf(),
            }),
        );
    }

    #[cfg(not(windows))]
    fn show_file(self: &Rc<Self>, _path: &std::path::Path) {}

    /// The Markdown tile: a new, empty `.md` file on the Desktop, open in Notepad beside the panel
    /// (the agent then changes it with `text.edit`, section by section).
    #[cfg(windows)]
    fn new_markdown_document(self: &Rc<Self>) {
        let desktop = oa_office_com::save::desktop_dir();
        let base = self.i18n.tr("New Markdown");
        let path = (1..1000)
            .map(|n| {
                if n == 1 {
                    desktop.join(format!("{base}.md"))
                } else {
                    desktop.join(format!("{base} ({n}).md"))
                }
            })
            .find(|p| !p.exists())
            .unwrap_or_else(|| desktop.join(format!("{base}.md")));
        if let Err(e) = std::fs::write(&path, "# \r\n") {
            tracing::warn!(path = %path.display(), "could not create the Markdown file: {e}");
            self.chat.borrow_mut().push_system(&e.to_string(), "", "");
            return;
        }
        self.show_file(&path);
    }

    /// Start `cmd`, then dock to the first dockable window that appears.
    #[cfg(windows)]
    fn launch_and_dock(self: &Rc<Self>, cmd: std::process::Command, exe: &str, note: &str) {
        self.launch_and_dock_with(cmd, exe, note, None);
    }

    /// [`Self::launch_and_dock`]; for a PDF (`pdf`) also a window of the program it was opened in
    /// that is no dock target of its own (a browser): a new one of that program, or, when none
    /// appears (a reader that shows every file in one window), the one whose title names the file.
    #[cfg(windows)]
    fn launch_and_dock_with(
        self: &Rc<Self>,
        mut cmd: std::process::Command,
        exe: &str,
        note: &str,
        pdf: Option<PdfWindow>,
    ) {
        let before = self.dockable_ids();
        let before_all = if pdf.is_some() {
            all_window_ids()
        } else {
            Vec::new()
        };
        // WordPad ships as `wordpad.exe` on the PATH on every supported Windows; Notepad likewise.
        // A failure here is almost always "the program was removed from this edition of Windows".
        if let Err(e) = cmd.spawn() {
            tracing::warn!(exe, "could not start the editor: {e}");
            let note = tr1(&self.i18n, "Could not start {0}.", exe);
            self.chat.borrow_mut().push_system(&note, "", "");
            return;
        }
        self.chat.borrow_mut().push_system(note, "", "");
        // Poll for the window: a cold start takes a moment, and the process exists before its
        // window does.
        let this = Rc::clone(self);
        let timer = slint::Timer::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(150),
            move || {
                if let Some(id) = this.dockable_ids().into_iter().find(|id| !before.contains(id)) {
                    this.new_doc_timer.borrow_mut().take();
                    tracing::info!(window = id, "docking to the window the program opened");
                    if let Some(pdf) = &pdf {
                        let shown = PdfShown { path: pdf.path.clone(), in_tab: false };
                        this.pdf_windows.borrow_mut().insert(id, shown);
                    }
                    this.dock_to_id(id);
                    return;
                }
                if let Some(pdf) = &pdf {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if let Some((w, new)) = pdf.find(&before_all, remaining < std::time::Duration::from_secs(17)) {
                        this.new_doc_timer.borrow_mut().take();
                        tracing::info!(window = w.id.0, process = %w.process, title = %w.title, "docking to the PDF's window");
                        if let Some(d) = this.dock.borrow().as_ref() {
                            d.allow_window(w.id);
                        }
                        // A window that was already open (a browser's new tab): the PDF is
                        // its subject only while its title still names the file. A new one
                        // (`--new-window`) shows it, even while titled "无标题" (0.1.25).
                        let shown = PdfShown { path: pdf.path.clone(), in_tab: !new };
                        this.pdf_windows.borrow_mut().insert(w.id.0, shown);
                        this.dock_to_id(w.id.0);
                        return;
                    }
                }
                if std::time::Instant::now() > deadline {
                    this.new_doc_timer.borrow_mut().take();
                    tracing::warn!("no window to dock to appeared for the opened file");
                    let note = this.i18n.tr("The application did not answer in time.");
                    this.chat.borrow_mut().push_system(&note, "", "");
                }
            },
        );
        *self.new_doc_timer.borrow_mut() = Some(timer);
    }

    #[cfg(not(windows))]
    fn new_editor_document(self: &Rc<Self>, _exe: &str) {}

    /// Ids of the dockable windows that exist right now.
    #[cfg(windows)]
    fn dockable_ids(self: &Rc<Self>) -> Vec<u64> {
        self.dock
            .borrow()
            .as_ref()
            .map_or_else(Vec::new, |d| d.candidates().iter().map(|w| w.id.0).collect())
    }

    /// The driver answered: dock to the window it reported, or to whichever window appeared.
    #[cfg(windows)]
    fn on_document_created(
        self: &Rc<Self>,
        result: &Result<oa_office::OfficeResponse, oa_office::OfficeError>,
        before: &[u64],
    ) {
        use oa_office::OfficeResponse;
        match result {
            Ok(OfficeResponse::Created { info, window, .. }) => {
                tracing::info!(name = %info.name, "document created");
                // `Window.Hwnd` is missing before Office 2013, so fall back to the window that
                // appeared while we were waiting.
                let id = window
                    .as_ref()
                    .map(|w| w.id.0)
                    .or_else(|| self.dockable_ids().into_iter().find(|id| !before.contains(id)));
                match id {
                    Some(id) => self.dock_to_id(id),
                    None => {
                        let note = self
                            .i18n
                            .tr("The document was created, but its window could not be found.");
                        self.chat.borrow_mut().push_system(&note, "", "");
                    }
                }
            }
            Ok(other) => tracing::warn!(?other, "unexpected reply to Create"),
            Err(e) => {
                tracing::warn!("create document: {e}");
                self.chat.borrow_mut().push_system(&format!("{e}"), "", "");
            }
        }
    }

    /// Collapse grip: fold the panel away beside the document, or bring it back (§6.3).
    ///
    /// The panel stays docked either way — only its width changes, so the document keeps its size
    /// and position.
    #[cfg(windows)]
    fn toggle_collapse(self: &Rc<Self>) {
        let Some(app) = self.window.upgrade() else { return };
        let applied = {
            let dock = self.dock.borrow();
            let Some(dock) = dock.as_ref() else { return };
            let next = !dock.collapsed();
            // Slint must know first: the window's minimum width depends on it, and a 14 px window
            // is refused while the expanded minimum of 400 px is still in force.
            app.global::<ShellVM>().set_collapsed(next);
            // The OS-level minimum too, before the engine sizes the window to the 14 px grip.
            sync_min_size(&app);
            match dock.set_collapsed(next) {
                Ok(()) => next,
                Err(e) => {
                    tracing::warn!("collapse: {e}");
                    app.global::<ShellVM>().set_collapsed(!next);
                    return;
                }
            }
        };
        // Re-applies the locked edges for the new state (a collapsed panel locks both).
        self.refresh_dock();
        tracing::info!(collapsed = applied, "panel collapse toggled");
    }

    #[cfg(not(windows))]
    fn toggle_collapse(self: &Rc<Self>) {}

    /// Fold the right icon rail away (only the chat area remains, taking the rail's width) or bring
    /// it back. The window keeps its size, so nothing moves on screen — docked or not.
    fn toggle_rail(self: &Rc<Self>) {
        let Some(app) = self.window.upgrade() else { return };
        let hidden = {
            let mut st = self.state.borrow_mut();
            st.settings.ui.rail_hidden = !st.settings.ui.rail_hidden;
            st.dirty = true;
            st.settings.ui.rail_hidden
        };
        app.global::<ShellVM>().set_rail_hidden(hidden);
        sync_min_size(&app);
        self.ensure_min_width(&app);
        update_compact(&app);
        tracing::info!(hidden, "sidebar toggled");
    }

    /// Detach: give the document window back (§7.4). Stops following it, releases the z-order tie
    /// and abandons any writing session — the panel becomes an ordinary floating window again.
    fn detach(self: &Rc<Self>) {
        if let Some(writer) = self.writer.borrow_mut().take() {
            writer.stop();
        }
        if let Some(app) = self.window.upgrade() {
            app.global::<ShellVM>().set_collapsed(false);
        }
        #[cfg(windows)]
        if let Some(dock) = self.dock.borrow().as_ref() {
            let _ = dock.set_collapsed(false);
            dock.undock();
        }
        self.refresh_dock();
        let note = self.i18n.tr("Detached: the document window is yours again.");
        self.chat.borrow_mut().push_system(&note, "", "");
    }

    /// Refresh the strip from the engine's current state.
    /// The document name the dock banner shows for `target`: from its title now, not the one it
    /// had when the panel docked (0.1.26: "无标题" stayed after Chrome named the PDF's tab).
    fn dock_doc_name(&self, target: &oa_core::WindowRef) -> String {
        let mut live = target.clone();
        if let Some(title) = live_title(target.id) {
            live.title = title;
        }
        banner_name(self.docked_pdf(target).as_deref(), &live)
    }

    /// Bring the dock banner's document name up to date with the docked window's title.
    fn refresh_dock_title(self: &Rc<Self>) {
        let target = match self.dock.borrow().as_ref().map(oa_dock::Dock::state) {
            Some(
                oa_core::bus::DockState::Docked { target, .. }
                | oa_core::bus::DockState::TargetHidden { target },
            ) => target,
            _ => return,
        };
        let Some(app) = self.window.upgrade() else { return };
        let name = self.dock_doc_name(&target);
        let vm = app.global::<oa_ui::DockVM>();
        let mut info = vm.get_info();
        if info.doc_name.as_str() != name {
            info.doc_name = name.into();
            vm.set_info(info);
        }
    }

    fn refresh_dock(self: &Rc<Self>) {
        let state = self.dock.borrow().as_ref().map(oa_dock::Dock::state);
        if let Some(state) = state {
            self.apply_dock_state(&state);
        }
    }

    /// ≡ button: themes, transparency, and the pages that are not on the rail.
    fn open_main_menu(self: &Rc<Self>, x: f32, y: f32) {
        let Some(app) = self.window.upgrade() else { return };
        let entries = {
            let st = self.state.borrow();
            let themes: Vec<(String, String)> =
                st.themes.list().into_iter().map(|m| (m.id, m.name)).collect();
            crate::bridge::menu::main_menu(&st.settings, &themes, &Tr(Arc::clone(&self.i18n)))
        };
        let vm = app.global::<oa_ui::MenuVM>();
        vm.set_entries(ModelRc::from(Rc::new(VecModel::from(entries))));
        vm.set_x(x);
        vm.set_y(y);
        vm.set_open(true);
    }

    fn open_model_menu(self: &Rc<Self>, x: f32, y: f32) {
        let Some(app) = self.window.upgrade() else { return };
        let entries = crate::bridge::menu::model_menu(&self.settings(), &Tr(Arc::clone(&self.i18n)));
        let vm = app.global::<oa_ui::MenuVM>();
        vm.set_entries(ModelRc::from(Rc::new(VecModel::from(entries))));
        vm.set_x(x);
        vm.set_y(y);
        vm.set_open(true);
    }

    fn open_approval_menu(self: &Rc<Self>, x: f32, y: f32) {
        let Some(app) = self.window.upgrade() else { return };
        let entries = crate::bridge::menu::approval_menu(&self.settings(), &Tr(Arc::clone(&self.i18n)));
        let vm = app.global::<oa_ui::MenuVM>();
        vm.set_entries(ModelRc::from(Rc::new(VecModel::from(entries))));
        vm.set_x(x);
        vm.set_y(y);
        vm.set_open(true);
    }

    /// A permission mode was picked in the chat bar. Full autonomy is only switched on after the
    /// user confirmed what it means, as on the settings page.
    fn use_approval(self: &Rc<Self>, key: &str) {
        let Some(policy) = oa_core::settings::ApprovalPolicy::from_key(key) else {
            return;
        };
        let current = self.settings().agent.approval_policy;
        if policy == current {
            return;
        }
        if policy == oa_core::settings::ApprovalPolicy::FullAccess {
            self.ask_full_access();
            return;
        }
        let mut next = self.settings().clone();
        next.agent.approval_policy = policy;
        self.replace_settings(next);
        // A task that is running is told in the chat that its next step follows the new mode.
        if self
            .agent
            .borrow()
            .as_ref()
            .is_some_and(crate::agent_host::AgentHost::busy)
        {
            let note = tr1(
                &self.i18n,
                "Permissions: {0}. The running task follows it from its next step.",
                &self.i18n.tr(crate::bridge::menu::approval_label(policy)),
            );
            self.chat.borrow_mut().push_system(&note, "", "");
        }
    }

    /// The "more" menu of a message.
    fn open_item_menu(self: &Rc<Self>, id: &str, x: f32, y: f32) {
        let Some(app) = self.window.upgrade() else { return };
        let entries = vec![oa_ui::MenuEntry {
            id: format!("{ITEM_COPY_PREFIX}{id}").into(),
            label: self.i18n.tr("Copy").into(),
            kind: "item".into(),
            enabled: true,
            ..Default::default()
        }];
        let vm = app.global::<oa_ui::MenuVM>();
        vm.set_entries(ModelRc::from(Rc::new(VecModel::from(entries))));
        vm.set_x(x);
        vm.set_y(y);
        vm.set_open(true);
    }

    /// A link in an answer was clicked.
    fn chat_link(self: &Rc<Self>, item: &str, link: &str) {
        if let Some(code) = link.strip_prefix("copy:") {
            self.copy_to_clipboard(code);
        } else if link.starts_with("https://") || link.starts_with("http://") {
            open_path(std::path::Path::new(link));
        } else {
            tracing::info!(item, link, "chat link kind is not handled");
        }
    }

    /// Put `text` on the clipboard and say so briefly.
    fn copy_to_clipboard(self: &Rc<Self>, text: &str) {
        #[cfg(windows)]
        let done = oa_platform_windows::clipboard::set_text(text);
        #[cfg(not(windows))]
        let done: Result<(), String> = Err("no clipboard on this platform".into());
        match done {
            Ok(()) => self.toast("success", &self.i18n.tr("Copied")),
            Err(e) => {
                tracing::warn!("copy: {e}");
                self.toast("error", &self.i18n.tr("Could not copy to the clipboard."));
            }
        }
    }

    /// A theme was picked (≡ menu, tray, settings): saved, and the panel recoloured at once.
    /// `theme.id` has no row in the settings table, so `edit` would ignore it (0.1.24: the
    /// menu's theme rows did nothing).
    fn select_theme(self: &Rc<Self>, id: &str) {
        let known = id == "system" || self.state.borrow().themes.list().iter().any(|m| m.id == id);
        if !known {
            tracing::warn!(theme = id, "unknown theme picked; ignored");
            return;
        }
        tracing::info!(theme = id, "theme picked");
        let mut next = self.settings().clone();
        next.theme.id = id.to_owned();
        self.replace_settings(next);
    }

    /// A profile was picked in the model menu: tasks use it from now on.
    fn use_model(self: &Rc<Self>, id: &str) {
        let mut next = self.settings().clone();
        if !next.llm.profiles.iter().any(|p| p.id == id) {
            return;
        }
        next.llm.default_profile = id.to_owned();
        // A chat override would still win over the default: it follows the choice too.
        if next.llm.role_mapping.chat.is_some() {
            next.llm.role_mapping.chat = Some(id.to_owned());
        }
        self.replace_settings(next);
    }

    /// A slider inside the menu moved. The menu stays open so the change can be seen while
    /// dragging, and the value is persisted like any other setting.
    fn on_menu_slider(self: &Rc<Self>, id: &str, value: i32) {
        if id != crate::bridge::menu::TRANSPARENCY_ID {
            tracing::debug!(slider = id, "menu slider is not wired");
            return;
        }
        // The same path as the settings page: apply → persist → re-theme, so the two controls
        // can never drift apart.
        #[allow(clippy::cast_precision_loss)] // 0..=100 is exact in f32
        self.edit(
            "theme.glass_opacity",
            settings_ui::Edit::Num(value.clamp(0, 100) as f32),
        );
    }

    /// "Dock" button: pick by click, or choose from the list of open windows.
    fn open_dock_menu(self: &Rc<Self>, x: f32, y: f32) {
        let Some(app) = self.window.upgrade() else { return };
        let candidates = self
            .dock
            .borrow()
            .as_ref()
            .map(oa_dock::Dock::candidates)
            .unwrap_or_default();
        let tr = Tr(Arc::clone(&self.i18n));
        let entries = crate::bridge::dock::dock_menu(&candidates, &tr);
        let vm = app.global::<oa_ui::MenuVM>();
        vm.set_entries(ModelRc::from(Rc::new(VecModel::from(entries))));
        vm.set_x(x);
        vm.set_y(y);
        vm.set_open(true);
    }

    /// "Click the window to dock to…": counts down, then docks to whatever is in front (§6.4).
    fn start_pick(self: &Rc<Self>) {
        let secs = self.state.borrow().settings.dock.pick_countdown_s.max(1);
        self.pick_countdown.set(secs);
        self.show_picking();
        let this = Rc::clone(self);
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(1),
            move || {
                let left = this.pick_countdown.get().saturating_sub(1);
                this.pick_countdown.set(left);
                if left > 0 {
                    this.show_picking();
                    return;
                }
                this.pick_timer.borrow_mut().take();
                this.dock_to_foreground();
            },
        );
        *self.pick_timer.borrow_mut() = Some(timer);
    }

    fn show_picking(self: &Rc<Self>) {
        let state = oa_core::bus::DockState::Picking {
            secs_left: self.pick_countdown.get(),
        };
        self.apply_dock_state(&state);
    }

    fn cancel_pick(self: &Rc<Self>) {
        self.pick_timer.borrow_mut().take();
        self.pick_countdown.set(0);
        self.refresh_dock();
    }

    #[cfg(windows)]
    fn dock_to_foreground(self: &Rc<Self>) {
        let result = self.dock.borrow().as_ref().map(oa_dock::Dock::dock_to_foreground);
        match result {
            Some(Ok(())) => {}
            Some(Err(e)) => {
                tracing::warn!("dock to foreground: {e}");
                self.chat
                    .borrow_mut()
                    .push_system(&self.i18n.tr(dock_refusal(&e)), "", "");
            }
            None => {}
        }
        self.refresh_dock();
    }

    #[cfg(not(windows))]
    fn dock_to_foreground(self: &Rc<Self>) {}

    /// Dock to a window chosen from the menu.
    #[cfg(windows)]
    fn dock_to_id(self: &Rc<Self>, id: u64) {
        let result = self
            .dock
            .borrow()
            .as_ref()
            .map(|d| d.dock_to(oa_core::WindowId(id), None));
        if let Some(Err(e)) = result {
            tracing::warn!("dock to {id}: {e}");
            self.chat
                .borrow_mut()
                .push_system(&self.i18n.tr(dock_refusal(&e)), "", "");
        }
        self.refresh_dock();
    }

    #[cfg(not(windows))]
    fn dock_to_id(self: &Rc<Self>, _id: u64) {}

    /// One entry of the shared popup menu was chosen (ADR-0002 §2).
    fn on_menu(self: &Rc<Self>, id: &str) {
        if id == "dock:pick" {
            self.start_pick();
            return;
        }
        if let Some(rest) = id.strip_prefix(crate::bridge::dock::PICK_PREFIX) {
            if let Ok(window) = rest.parse::<u64>() {
                self.dock_to_id(window);
                return;
            }
        }
        if let Some(item) = id.strip_prefix(ITEM_COPY_PREFIX) {
            self.item_action(item, "copy");
            return;
        }
        if let Some(profile) = id.strip_prefix(crate::bridge::menu::MODEL_PREFIX) {
            self.use_model(profile);
            return;
        }
        if let Some(mode) = id.strip_prefix(crate::bridge::menu::APPROVAL_PREFIX) {
            self.use_approval(mode);
            return;
        }
        if let Some(theme) = id.strip_prefix("theme:") {
            if theme != "transparency" {
                self.select_theme(theme);
            }
            return;
        }
        if let Some(page) = id.strip_prefix("page:") {
            if let Some(app) = self.window.upgrade() {
                if page == "manage" {
                    // Manage opens on its home.
                    app.global::<ManageVM>().set_tab("".into());
                }
                app.global::<Nav>().invoke_go(SharedString::from(page));
            }
            return;
        }
        if id == "app:quit" {
            self.quit();
            return;
        }
        tracing::info!(menu = id, "menu action is not implemented yet");
    }

    /// Conversation and composer. The agent loop lands in M4; until then a message is echoed
    /// with a system note so the whole UI path (models, streaming, scrolling) is exercised.
    /// (Re-)registers the system-wide shortcuts from the settings. A shortcut another program
    /// holds is reported once in the conversation.
    #[cfg(windows)]
    fn register_hotkeys(&self) {
        self.hotkeys.borrow_mut().take();
        let text = self.state.borrow().settings.shortcuts.ocr_capture.clone();
        let Some(shortcut) = oa_platform_windows::shortcut::parse(&text) else {
            if !text.trim().is_empty() {
                tracing::warn!(%text, "the OCR shortcut is not a valid key combination");
            }
            return;
        };
        let tx = self.bg_tx.clone();
        match oa_platform_windows::hotkey::Hotkeys::start(vec![(HOTKEY_OCR, shortcut)], move |id| {
            let _ = tx.send(Bg::Hotkey(id));
        }) {
            Ok((hotkeys, taken)) => {
                // Upgraded installs keep the old default, which other programs often hold: move
                // it to the new default (0.1.22) instead of reporting it on every start.
                if !taken.is_empty() && is_old_ocr_default(&text) {
                    drop(hotkeys);
                    let new = oa_core::settings::ShortcutSettings::default().ocr_capture;
                    tracing::info!(old = %text, %new, "the OCR shortcut is taken; using the new default");
                    self.state.borrow_mut().settings.shortcuts.ocr_capture = new;
                    self.save_settings_now();
                    self.register_hotkeys();
                    return;
                }
                if !taken.is_empty() {
                    let note = format!(
                        "{} {text}. {}",
                        self.i18n.tr("Another program already uses the shortcut"),
                        self.i18n.tr("Choose another one in Settings → Shortcuts.")
                    );
                    self.chat.borrow_mut().push_system(&note, "", "");
                }
                *self.hotkeys.borrow_mut() = Some(hotkeys);
            }
            Err(e) => tracing::warn!(error = %e, "system-wide shortcuts unavailable"),
        }
    }

    #[cfg(not(windows))]
    fn register_hotkeys(&self) {}

    /// The OCR shortcut: the user selects a screen region with Windows' snipping, its text goes
    /// into the message box.
    fn ocr_capture(&self) {
        #[cfg(windows)]
        {
            let tx = self.bg_tx.clone();
            std::thread::spawn(move || {
                use oa_platform::Ocr as _;
                let result =
                    oa_platform_windows::screenclip::capture_region(std::time::Duration::from_secs(60))
                        .and_then(|shot| match shot {
                            None => Ok(None),
                            Some((w, h, rgba)) => oa_platform_windows::WinOcr
                                .recognize(w, h, &rgba, &[])
                                .map(|lines| {
                                    Some(lines.into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n"))
                                })
                                .map_err(|e| e.to_string()),
                        });
                let _ = tx.send(Bg::OcrText(result));
            });
        }
    }

    fn ocr_captured(&self, result: Result<Option<String>, String>) {
        let Some(app) = self.window.upgrade() else { return };
        match result {
            Ok(None) => {}
            Ok(Some(text)) if text.trim().is_empty() => {
                let note = self.i18n.tr("No text was found in the selected area.");
                self.chat.borrow_mut().push_system(&note, "", "");
            }
            Ok(Some(text)) => {
                let _ = app.show();
                let composer = app.global::<ComposerVM>();
                let current = composer.get_text().to_string();
                let joined = if current.trim().is_empty() {
                    text
                } else {
                    format!("{current}\n{text}")
                };
                composer.set_text(joined.into());
            }
            Err(e) => {
                let note = format!("{} {e}", self.i18n.tr("Reading text from the screen failed:"));
                self.chat.borrow_mut().push_system(&note, "", "");
            }
        }
    }

    fn install_chat(self: &Rc<Self>, app: &AppWindow) {
        self.register_hotkeys();
        let chat = app.global::<ChatVM>();
        chat.set_items(self.chat.borrow().model());
        chat.set_suggestions(ModelRc::from(Rc::new(VecModel::from(
            [
                "Summarize the open document",
                "Fix the formatting of this file",
                "Build a table from these notes",
            ]
            .into_iter()
            .map(|s| oa_ui::Suggestion {
                text: self.i18n.tr(s).into(),
            })
            .collect::<Vec<_>>(),
        ))));

        let this = Rc::clone(self);
        app.global::<ComposerVM>()
            .on_send(move |text| this.send_message(&text));
        let this = Rc::clone(self);
        app.global::<ComposerVM>().on_stop(move || {
            this.write_action("stop");
            if let Some(agent) = this.agent.borrow().as_ref() {
                agent.stop();
            }
        });
        // Work mode chip (§11.5): switching restarts the agent, so it is confirmed first.
        let this = Rc::clone(self);
        app.global::<ComposerVM>()
            .on_switch_mode(move || this.ask_switch_mode());
        let this = Rc::clone(self);
        app.global::<ComposerVM>()
            .on_open_output_dir(move || this.open_output_dir());
        // Permission chip: the three approval modes.
        let this = Rc::clone(self);
        app.global::<ComposerVM>()
            .on_approval_menu(move |x, y| this.open_approval_menu(x, y));
        let this = Rc::clone(self);
        app.global::<oa_ui::DialogVM>().on_answered(move |token, ok| {
            if let Some(app) = this.window.upgrade() {
                app.global::<oa_ui::DialogVM>()
                    .set_confirm(oa_ui::ConfirmDialog::default());
            }
            if ok && token == "switch-mode" {
                this.switch_mode();
            }
            if let (true, Some(id)) = (ok, token.strip_prefix("delete-session:")) {
                this.delete_session(id);
            }
            if ok && token == "clear-memory" {
                this.memory_action("", "clear");
            }
            if ok && token == "full-access" {
                let mut next = this.settings().clone();
                next.agent.approval_policy = oa_core::settings::ApprovalPolicy::FullAccess;
                this.replace_settings(next);
                let note = this.i18n.tr("Full access is on: the agent no longer asks before any step. Every step is written to the operation log (logs folder).");
                this.chat.borrow_mut().push_system(&note, "", "");
            } else if token == "full-access"
                && let Some(app) = this.window.upgrade()
            {
                // Declined: the settings page shows the policy that stays.
                this.refresh_settings(&app);
            }
            if let (true, Some(id)) = (ok, token.strip_prefix("delete-template:")) {
                this.delete_template(id);
            }
            if let (true, Some(id)) = (ok, token.strip_prefix("delete-skill:")) {
                this.delete_extension_dir(id, true);
            }
            for (prefix, kind) in [
                ("uninstall-mcp:", ExtKind::Mcp),
                ("uninstall-tool:", ExtKind::Tool),
                ("uninstall-hook:", ExtKind::Hook),
            ] {
                if let (true, Some(name)) = (ok, token.strip_prefix(prefix)) {
                    this.uninstall_extension(kind, name);
                }
            }
            if let (true, Some(id)) = (ok, token.strip_prefix("delete-plugin:")) {
                this.delete_extension_dir(id, false);
            }
        });
        // Conversations (left rail).
        let this = Rc::clone(self);
        app.global::<oa_ui::HistoryVM>()
            .on_new_chat(move || this.new_chat());
        let this = Rc::clone(self);
        app.global::<oa_ui::HistoryVM>()
            .on_open(move |id| this.open_session(&id));
        let this = Rc::clone(self);
        app.global::<oa_ui::HistoryVM>()
            .on_delete(move |id| this.ask_delete_session(&id));
        self.refresh_history();
        self.install_manage(app);
        self.show_work_mode();
        let this = Rc::clone(self);
        app.global::<ChatVM>().on_suggestion_clicked(move |text| {
            if let Some(app) = this.window.upgrade() {
                app.global::<ComposerVM>().set_text(text);
            }
        });
        // Step-card buttons: pause / continue / stop the writing session (§9.5).
        let this = Rc::clone(self);
        app.global::<ChatVM>()
            .on_item_action(move |id, action| this.item_action(&id, &action));
        // The "more" button under a message, and links in answers (a code block's copy button
        // sends "copy:<code>").
        let this = Rc::clone(self);
        app.global::<ChatVM>()
            .on_item_menu(move |id, x, y| this.open_item_menu(&id, x, y));
        let this = Rc::clone(self);
        app.global::<ChatVM>()
            .on_link_clicked(move |id, link| this.chat_link(&id, &link));
        let this = Rc::clone(self);
        app.global::<ChatVM>()
            .on_resume_paused(move || this.write_action("resume"));
        // The goal bar (S6).
        let this = Rc::clone(self);
        app.global::<ChatVM>()
            .on_goal_save(move |text| this.change_goal(GoalChange::Set(text.to_string())));
        let this = Rc::clone(self);
        app.global::<ChatVM>()
            .on_goal_clear(move || this.change_goal(GoalChange::Clear));
        let this = Rc::clone(self);
        app.global::<ChatVM>().on_goal_achieved(move || {
            this.change_goal(GoalChange::Status(oa_agent::pinned::GoalStatus::Achieved));
        });
        let this = Rc::clone(self);
        app.global::<ChatVM>().on_goal_reopen(move || {
            this.change_goal(GoalChange::Status(oa_agent::pinned::GoalStatus::Working));
        });

        // Agent messages arrive from worker threads and wake the UI thread (`crate::wake`).
        // While text streams, a 30 ms timer batches it into smooth updates; an idle panel only
        // keeps a 1 s safety net, which also tells the guard the window is alive (`pace_agent`).
        let weak = Rc::downgrade(self);
        crate::wake::set_drain(Rc::new(move || {
            if let Some(this) = weak.upgrade() {
                this.drain_agent();
            }
        }));
        let this = Rc::clone(self);
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(30),
            move || this.drain_agent(),
        );
        *self.agent_timer.borrow_mut() = Some(timer);

        // A dialog in the Office window blocks every call the agent makes until someone answers
        // it (2026-09-26: a macro's MsgBox held a task for 15 minutes with nothing in the panel).
        let this = Rc::clone(self);
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(1500),
            move || this.check_office_dialogs(),
        );
        *self.dialog_timer.borrow_mut() = Some(timer);
    }

    fn send_message(self: &Rc<Self>, text: &str) {
        let text = text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        // `/goal …`: the conversation goal (S6), before any plugin command of the same name.
        if let Some(cmd) = parse_goal_command(&text) {
            match cmd {
                GoalCommand::Edit => {
                    if let Some(app) = self.window.upgrade() {
                        app.global::<ChatVM>().set_goal_editing(true);
                    }
                }
                GoalCommand::Clear => self.change_goal(GoalChange::Clear),
                GoalCommand::Done => {
                    self.change_goal(GoalChange::Status(oa_agent::pinned::GoalStatus::Achieved))
                }
                GoalCommand::Set(goal) => self.change_goal(GoalChange::Set(goal)),
            }
            return;
        }
        // `/refine`: draft skills from what was learned (they wait in the memory page).
        if text.eq_ignore_ascii_case("/refine") {
            self.chat.borrow_mut().push_system(
                &self.i18n.tr("Drafting skills from what was learned…"),
                "",
                "",
            );
            if let Some(agent) = self.agent.borrow().as_ref() {
                agent.refine_skills();
            }
            return;
        }
        // Typed while a task runs: it joins that task, read by the model after its current step
        // (as in Claude). Attachments wait for the next task.
        if self
            .agent
            .borrow()
            .as_ref()
            .is_some_and(crate::agent_host::AgentHost::busy)
        {
            self.steer(&text);
            return;
        }
        // A new instruction instead of continuing the interrupted task: that one is dropped (the
        // journal now records this task).
        if self.resume_offer.borrow_mut().take().is_some() {
            self.chat.borrow_mut().set_status(RESUME_ITEM, "dropped");
        }
        *self.task_title.borrow_mut() = crate::history::title_of(&text);
        // A plugin's slash command ("/battlecard ACME") becomes its full instructions.
        let expanded = {
            let settings = self.settings();
            crate::extensions::expand_command(&text, |n| self.ext.command(&settings, n))
        };
        // Attachments not yet sent, and the template in use, go with this message.
        let (task_text, images, names) = self.outgoing(expanded.as_deref().unwrap_or(&text));
        {
            let mut chat = self.chat.borrow_mut();
            let id = format!("user-{}", chat.len());
            chat.push_user(&id, &text, &names);
        }
        {
            let doc = self
                .agent
                .borrow()
                .as_ref()
                .and_then(crate::agent_host::AgentHost::document);
            let label = doc.as_ref().map(|d| d.label.clone());
            let app = doc.as_ref().map(|d| format!("{:?}", d.app).to_lowercase());
            let fresh = self.log.borrow().current().is_none();
            self.log
                .borrow_mut()
                .user(&text, label.as_deref(), app.as_deref());
            if fresh {
                self.refresh_history();
            }
        }
        // Every message is an instruction for the agent, whatever the panel is docked to: Notepad
        // (it types its changes there itself), a PDF in a reader or a browser (it reads the file).
        // Only "/type …" types its text into the docked window as written (§9.2 keyboard
        // channel); a plain message once was, into the user's browser (0.1.25).
        let target = self.docked_target();
        match send_route(&text, target.as_ref()) {
            SendRoute::Type(typed) => self.write_into_target(typed),
            SendRoute::Agent => self.run_agent(&task_text, images, target.as_ref()),
        }
    }

    /// The PDF OctoAgent opened in `target`, while the window still shows it.
    fn docked_pdf(&self, target: &oa_core::WindowRef) -> Option<std::path::PathBuf> {
        let shown = self.pdf_windows.borrow().get(&target.id.0).cloned()?;
        let title = live_title(target.id).unwrap_or_else(|| target.title.clone());
        shown.still_shown(&title).then_some(shown.path)
    }

    /// `target`, titled after the PDF OctoAgent opened in it when its own title does not name it.
    fn named_after_pdf(&self, target: &oa_core::WindowRef) -> oa_core::WindowRef {
        let mut named = target.clone();
        if let Some(path) = self.docked_pdf(target) {
            named.title = pdf_window_title(&path, &target.title);
        }
        named
    }

    /// Add `text` to the running task: shown at once, marked until the model has read it.
    fn steer(self: &Rc<Self>, text: &str) {
        // A task held because its window was taken away: the message is the card's answer, and
        // the task goes on with it (ea4a61d; `send_message` comes here before `run_agent`).
        let held = self
            .agent
            .borrow()
            .as_ref()
            .is_some_and(|a| a.held().is_some() && !text.trim().is_empty());
        let steered = if held {
            if let Some(agent) = self.agent.borrow().as_ref() {
                agent.continue_held(oa_agent::interrupt::Choice::Steer(text.trim().to_owned()));
            }
            let card = self.held_card.borrow_mut().take();
            if let Some(card) = card {
                self.chat.borrow_mut().set_status(&card, "steered");
            }
            true
        } else {
            self.agent.borrow().as_ref().is_some_and(|a| a.steer(text))
        };
        let mut chat = self.chat.borrow_mut();
        let id = format!("user-{}", chat.len());
        chat.push_user(&id, text, &[]);
        if steered {
            chat.set_status(&id, "queued");
            self.steered.borrow_mut().push(id);
            drop(chat);
            self.log.borrow_mut().user(text, None, None);
        } else {
            let note = self
                .i18n
                .tr("The agent is still working — stop it first or wait for it to finish.");
            chat.push_system(&note, "", "");
        }
    }

    /// The task failed because its model's service cannot answer for now (e.g. ds-free-api with
    /// every DeepSeek account limited): say so plainly, pass that service over for a while, and run
    /// the task again on the fallback model when one is set and reachable.
    fn model_unavailable(self: &Rc<Self>, text: &str) {
        let Some((task, images, used, was_fallback)) = self.last_task.borrow_mut().take() else {
            self.chat.borrow_mut().push_system(text, "", "");
            return;
        };
        let reason = text
            .split_once("service unavailable: ")
            .map_or(text, |(_, why)| why)
            .trim()
            .to_owned();
        let (note, rerun) = {
            let s = self.settings();
            let profile = s.llm.profiles.iter().find(|p| p.id == used);
            if let Some(p) = profile {
                crate::model_watch::mark_unavailable(
                    &p.base_url,
                    std::time::Instant::now() + crate::model_watch::UNAVAILABLE_FOR,
                );
            }
            let name = profile.map_or(used.as_str(), |p| p.name.as_str());
            let note = if profile.is_some_and(|p| p.preset == "deepseek-web") {
                tr1(
                    &self.i18n,
                    "The DeepSeek account cannot be used for now ({0}): DeepSeek has limited or muted it. The ds-free-api admin page shows until when.",
                    &reason,
                )
            } else {
                tr2(&self.i18n, "{0} cannot answer for now ({1}).", name, &reason)
            };
            let rerun = !was_fallback
                && profile.is_some_and(|p| crate::model_watch::fallback_for(&s.llm, p).is_some());
            (note, rerun)
        };
        tracing::warn!(profile = %used, %reason, rerun, "the model service is unavailable for now");
        self.chat.borrow_mut().push_system(&note, "", "");
        self.log.borrow_mut().system(&note);
        if rerun {
            let this = Rc::clone(self);
            // After this drain: `run_agent` borrows the agent again.
            slint::Timer::single_shot(std::time::Duration::from_millis(0), move || {
                let target = this.docked_target();
                this.run_agent(&task, images, target.as_ref());
            });
        } else if !was_fallback {
            let hint = self
                .i18n
                .tr("Set a fallback model (Settings → Models) to have tasks use it meanwhile.");
            self.chat.borrow_mut().push_system(&hint, "", "");
        }
    }

    /// Hand the message to the agent loop.
    fn run_agent(self: &Rc<Self>, text: &str, images_png: Vec<Vec<u8>>, target: Option<&oa_core::WindowRef>) {
        // The first answer shows without waiting for the idle pace.
        self.pace_agent(true);
        if let Some(timer) = self.dialog_timer.borrow().as_ref()
            && !timer.running()
        {
            timer.restart();
        }
        if self.agent_starting.get() && self.agent.borrow().is_none() {
            *self.queued_task.borrow_mut() = Some((text.to_owned(), images_png));
            let note = self
                .i18n
                .tr("The agent is still starting; your message is sent as soon as it is ready.");
            self.chat.borrow_mut().push_system(&note, "", "");
            return;
        }
        let agent_ref = self.agent.borrow();
        let Some(agent) = agent_ref.as_ref() else {
            let note = self
                .i18n
                .tr("The agent could not start; see the log for details.");
            self.chat.borrow_mut().push_system(&note, "", "");
            return;
        };
        if agent.busy() && agent.held().is_some() && images_png.is_empty() {
            // Typed while the task is held: that is the answer; the task reads it and goes on.
            agent.continue_held(oa_agent::interrupt::Choice::Steer(text.to_owned()));
            let card = self.held_card.borrow_mut().take();
            if let Some(card) = card {
                self.chat.borrow_mut().set_status(&card, "steered");
            }
            return;
        }
        if agent.busy() {
            // Typed while the agent works: it joins the running task after the current step
            // instead of waiting (or being refused).
            let note = if images_png.is_empty() && agent.steer(text) {
                self.i18n
                    .tr("Added to the running task: the agent reads it after the current step.")
            } else {
                self.i18n
                    .tr("The agent is still working — stop it first or wait for it to finish.")
            };
            self.chat.borrow_mut().push_system(&note, "", "");
            return;
        }
        let built = {
            let st = self.state.borrow();
            let llm = &st.settings.llm;
            // The default model's service is down and a fallback is configured (D10): this task
            // uses the fallback, and says so.
            let mut on_fallback = false;
            let profile = crate::agent_host::chat_profile(llm).map(|profile| {
                match crate::model_watch::fallback_for(llm, profile) {
                    Some(fallback) => {
                        on_fallback = true;
                        let note = if crate::model_watch::unavailable(&profile.base_url) {
                            tr2(
                                &self.i18n,
                                "{0} cannot answer for now; this task uses {1}.",
                                &profile.name,
                                &fallback.name,
                            )
                        } else {
                            tr2(
                                &self.i18n,
                                "The model service of {0} cannot be reached; this task uses {1}.",
                                &profile.name,
                                &fallback.name,
                            )
                        };
                        self.chat.borrow_mut().push_system(&note, "", "");
                        tracing::warn!(from = %profile.id, to = %fallback.id, "model service unreachable; using the fallback");
                        fallback
                    }
                    None => profile,
                }
            });
            profile.map(|profile| {
                *self.last_task.borrow_mut() = Some((
                    text.to_owned(),
                    images_png.clone(),
                    profile.id.clone(),
                    on_fallback,
                ));
                let key = oa_config::Secrets::get(&oa_config::Secrets::llm_account(profile.key_id()))
                    .unwrap_or_else(|e| {
                        tracing::warn!("reading the API key: {e}");
                        None
                    });
                let config = crate::agent_host::model_config(profile, llm, key);
                // Batch workers use the same model as the chat.
                agent.set_job_model(config.clone());
                (
                    oa_llm::client(config),
                    crate::agent_host::agent_config(&st.settings.agent, &self.i18n.locale()),
                )
            })
        };
        let Some((model, mut cfg)) = built else {
            let note = self
                .i18n
                .tr("No model is configured. Add one in Settings → Models.");
            self.chat.borrow_mut().push_system(&note, "", "");
            return;
        };
        let model = match model {
            Ok(m) => m,
            Err(e) => {
                self.chat.borrow_mut().push_system(&e.to_string(), "", "");
                return;
            }
        };
        cfg.skills = agent.skill_index(target.map(|t| t.app));
        // A PDF window still titled "无标题 - Google Chrome" is named after its file, so the held
        // card says which document was closed (0.1.25).
        agent.set_docked(target.map(|t| self.named_after_pdf(t)));
        let doc = agent.document();
        // Every task works on the document the panel is docked to *now*. When the agent still
        // holds another one (the user switched documents, or the attach is still on its way),
        // connect first and send once connected — writing into the previous document was the
        // 2026-10-01 failure (an Excel request edited the Word document docked before it).
        let foreground = agent.mode() == oa_agent::WorkMode::Foreground;
        if let Some(t) = target.filter(|t| foreground && t.app.has_object_model()) {
            let attached_here = doc
                .as_ref()
                .is_some_and(|d| d.window.as_ref().is_some_and(|w| w.id == t.id));
            if !attached_here {
                tracing::info!(target = %t.title, "the agent holds another document; attaching the docked one first");
                *self.pending_send.borrow_mut() = Some((text.to_owned(), images_png));
                agent.attach(t);
                let note = tr1(
                    &self.i18n,
                    "Connecting to {0}; the instruction runs as soon as it is connected.",
                    &t.title,
                );
                self.chat.borrow_mut().push_system(&note, "", "");
                return;
            }
        }
        let today = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
        // The read on attach already has the text; its first part lets the model answer simple
        // questions without a tool call. `document.read` gets the rest.
        let summary = {
            let text = self.document_text.borrow();
            (!text.is_empty()).then(|| text.chars().take(8_000).collect::<String>())
        };
        let input = oa_agent::engine::TaskInput {
            text: text.to_owned(),
            images_png,
            app: doc.as_ref().map(|d| d.app).or(target.map(|t| t.app)),
            // A plain editor has no attached document: its window title names it. A PDF window
            // OctoAgent opened names its file, which the agent reads.
            doc_label: doc.as_ref().map(|d| d.label.clone()).or_else(|| {
                let pdf = target.and_then(|t| self.docked_pdf(t));
                match pdf {
                    Some(path) => Some(format!(
                        "{} ({})",
                        path.file_name()
                            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                        path.display()
                    )),
                    None => target
                        .filter(|t| t.app == oa_core::AppKind::TextEditor)
                        .map(|t| t.title.clone()),
                }
            }),
            doc_summary: doc.as_ref().and(summary),
            scope: doc
                .as_ref()
                .map_or_else(|| "no-document".to_owned(), |d| d.label.clone()),
            today: format!(
                "{:04}-{:02}-{:02}",
                today.year(),
                u8::from(today.month()),
                today.day()
            ),
            year: today.year(),
            // The program comes first: the request is about it (0.1.25: Paint docked, the agent
            // drew with PowerPoint).
            window: target.map(|t| self.named_after_pdf(t).title),
            desktop: if target.is_none() {
                desktop_windows()
            } else {
                Vec::new()
            },
            folders: user_folders(),
        };
        agent.set_conversation(self.log.borrow().current().map(|id| id.to_string()));
        let doc_label = doc.as_ref().map(|d| d.label.clone()).unwrap_or_default();
        let window = target
            .cloned()
            .or_else(|| doc.as_ref().and_then(|d| d.window.clone()));
        if let Some(task) = agent.send(model, cfg, input) {
            // The journal the guard's restart continues from (D4); a resumed task keeps its
            // original instruction, finished steps and count.
            let session = self.log.borrow().current().map(|id| id.to_string());
            let journal = match self.resume_from.borrow_mut().take() {
                Some(previous) => crate::journal::TaskJournal {
                    doc_label,
                    window,
                    session: session.or(previous.session.clone()),
                    ..previous
                },
                None => crate::journal::TaskJournal {
                    text: text.to_owned(),
                    doc_label,
                    window,
                    session,
                    ..crate::journal::TaskJournal::default()
                },
            };
            crate::journal::write(&self.journal_path(), &journal);
            self.chat.borrow_mut().task_started(task);
            if let Some(app) = self.window.upgrade() {
                app.global::<ChatVM>().set_running(true);
            }
        }
    }

    /// Apply everything the agent reported since the last frame.
    fn drain_agent(self: &Rc<Self>) {
        use crate::agent_host::UiMsg;
        use oa_core::bus::{Event, StepStatus};
        crate::wake::drained();
        if let Some(g) = self.guard.borrow().as_ref() {
            g.ui_alive();
        }
        self.drain_bg();
        let agent_ref = self.agent.borrow();
        let Some(agent) = agent_ref.as_ref() else { return };
        let tr = Tr(Arc::clone(&self.i18n));
        let mut changed = false;
        let mut history_changed = false;
        let mut memory_changed = false;
        while let Some(msg) = agent.try_recv() {
            changed = true;
            match msg {
                UiMsg::Agent { task, event } => {
                    let ev = match event {
                        oa_agent::AgentEvent::Text(text) => {
                            self.log.borrow_mut().agent_delta(&text);
                            Some(Event::AssistantDelta { task, text })
                        }
                        oa_agent::AgentEvent::ToolStarted {
                            step, tool, title, ..
                        } => {
                            self.log.borrow_mut().step_started(
                                &crate::bridge::chat::step_id(step),
                                &title,
                                &tool,
                            );
                            Some(Event::ToolStarted {
                                task,
                                step,
                                tool,
                                title,
                            })
                        }
                        oa_agent::AgentEvent::ToolFinished {
                            step,
                            ok,
                            summary,
                            undo,
                        } => {
                            self.log.borrow_mut().step_finished(
                                &crate::bridge::chat::step_id(step),
                                if ok { "done" } else { "failed" },
                                &summary,
                            );
                            if ok {
                                crate::journal::step(&self.journal_path(), &summary);
                            } else if oa_agent::interrupt::session_lost(&summary)
                                && let Some(from) = agent.task_window()
                            {
                                // The document went away under the task: not the task's failure.
                                let why = oa_agent::interrupt::Interruption::SessionLost {
                                    from,
                                    why: summary.clone(),
                                };
                                if agent.interrupt(why.clone()) {
                                    self.show_held(&why);
                                }
                            } else {
                                crate::journal::failed(&self.journal_path(), &summary);
                            }
                            let undoable =
                                ok && undo.as_ref().is_some_and(|u| *u != oa_office::UndoToken::None);
                            if let Some(token) = undo.filter(|_| undoable) {
                                self.undo_tokens
                                    .borrow_mut()
                                    .insert(crate::bridge::chat::step_id(step), token);
                            }
                            let status = if ok { StepStatus::Done } else { StepStatus::Failed };
                            Some(Event::StepFinished {
                                step,
                                status,
                                summary,
                                undoable,
                            })
                        }
                        oa_agent::AgentEvent::ApprovalNeeded {
                            request_id,
                            title,
                            detail,
                            risk,
                            ..
                        } => {
                            self.push_inbox(
                                "approval",
                                &title,
                                &self.i18n.tr("Waiting for your approval in the conversation"),
                            );
                            let risk = crate::agent_host::risk_name(risk).to_owned();
                            Some(Event::ApprovalRequested {
                                request_id,
                                task,
                                title,
                                detail,
                                risk,
                            })
                        }
                        oa_agent::AgentEvent::Plan(steps) => Some(Event::PlanProposed { task, steps }),
                        oa_agent::AgentEvent::Finished { ok, text, reason } => {
                            if !ok && oa_llm::says_unavailable(&text) {
                                self.model_unavailable(&text);
                            } else if !ok && !text.is_empty() {
                                self.chat.borrow_mut().push_system(&text, "", "");
                                self.log.borrow_mut().system(&text);
                            } else if reason == oa_agent::FinishReason::Cancelled {
                                let note = self.i18n.tr("Stopped.");
                                self.chat.borrow_mut().push_system(&note, "", "");
                                self.log.borrow_mut().system(&note);
                            }
                            self.log.borrow_mut().task_finished();
                            history_changed = true;
                            let failed = !ok && reason != oa_agent::FinishReason::Cancelled;
                            let detail = if text.trim().is_empty() {
                                if ok {
                                    self.i18n.tr("Done.")
                                } else {
                                    self.i18n.tr("Stopped.")
                                }
                            } else {
                                text.lines()
                                    .map(str::trim)
                                    .find(|l| !l.is_empty())
                                    .unwrap_or("")
                                    .chars()
                                    .take(120)
                                    .collect()
                            };
                            let title = self.task_title.borrow().clone();
                            self.push_inbox(if failed { "failed" } else { "done" }, &title, &detail);
                            // Nobody watching the panel: a Windows notification through the guard.
                            let hidden = !self.window.upgrade().is_some_and(|a| a.window().is_visible());
                            if hidden
                                && reason != oa_agent::FinishReason::Cancelled
                                && self.settings().guard.notifications
                                && let Some(g) = self.guard.borrow().as_ref()
                            {
                                let headline = if failed {
                                    self.i18n.tr("Task failed")
                                } else {
                                    self.i18n.tr("Task finished")
                                };
                                g.notify(&headline, &format!("{title}\n{detail}"));
                            }
                            Some(Event::TaskFinished { task, ok })
                        }
                        oa_agent::AgentEvent::PinnedChanged(state) => {
                            // A state of a conversation that was closed meanwhile is old news.
                            if state.generation == agent.pinned_generation() {
                                self.log.borrow_mut().save_pinned(&state);
                                if let Some(goal) = state.goal.as_ref().filter(|g| {
                                    g.source == oa_agent::pinned::GoalSource::Agent
                                        && self.shown_goal.borrow().as_deref() != Some(g.objective.as_str())
                                }) {
                                    let note =
                                        tr1(&self.i18n, "The agent set the goal: {0}", &goal.objective);
                                    self.chat.borrow_mut().push_system(&note, "", "");
                                    self.log.borrow_mut().system(&note);
                                }
                                self.show_goal(&state);
                            }
                            None
                        }
                        oa_agent::AgentEvent::Compacted { summary, .. } => {
                            self.chat.borrow_mut().push_compacted(&summary, &tr);
                            None
                        }
                        oa_agent::AgentEvent::Reasoning(text) => Some(Event::ReasoningDelta { task, text }),
                        oa_agent::AgentEvent::AnswerRestarted => Some(Event::AnswerRestarted { task }),
                        oa_agent::AgentEvent::Usage {
                            prompt_tokens,
                            completion_tokens,
                            ttft_ms,
                        } => {
                            tracing::debug!(prompt_tokens, completion_tokens, ?ttft_ms, "model usage");
                            None
                        }
                    };
                    if let Some(ev) = ev {
                        self.chat.borrow_mut().apply(&ev, &tr);
                    }
                }
                UiMsg::Ended { result, .. } => {
                    tracing::info!(ok = result.ok, reason = ?result.reason, steps = result.steps, "task finished");
                    history_changed = true;
                    if !self.keep_journal.replace(false) {
                        crate::journal::clear(&self.journal_path());
                    }
                    // A card still asking is answered by the end of the task.
                    let card = self.held_card.borrow_mut().take();
                    if let Some(card) = card {
                        self.chat.borrow_mut().set_status(&card, "ended");
                    }
                    if let Some(app) = self.window.upgrade() {
                        app.global::<ChatVM>().set_running(false);
                    }
                    // Messages typed during the task that it ended before reading become the next
                    // instruction (unless the user stopped the task: then they wait for "send").
                    let late = agent.take_late_messages();
                    let stopped = result.reason == oa_agent::FinishReason::Cancelled;
                    {
                        // Added messages the task did not read: they start the next task, or, when
                        // the user stopped this one, go back into the input box unsent.
                        let mut chat = self.chat.borrow_mut();
                        let unread = !late.is_empty();
                        for id in self.steered.borrow_mut().drain(..) {
                            chat.set_status(&id, if unread && stopped { "unsent" } else { "" });
                        }
                    }
                    if !late.is_empty() && stopped {
                        if let Some(app) = self.window.upgrade() {
                            let vm = app.global::<ComposerVM>();
                            if vm.get_text().is_empty() {
                                vm.set_text(late.join("\n").into());
                            }
                        }
                    }
                    if !late.is_empty() && !stopped {
                        let this = Rc::clone(self);
                        let text = late.join("\n");
                        // After this drain: `run_agent` borrows the agent again.
                        slint::Timer::single_shot(std::time::Duration::from_millis(0), move || {
                            let target = this.docked_target();
                            this.run_agent(&text, Vec::new(), target.as_ref());
                        });
                    } else if let Some(next) = self.queued.borrow_mut().pop_front() {
                        // A scheduled task that came in while this one ran.
                        let this = Rc::clone(self);
                        slint::Timer::single_shot(std::time::Duration::from_millis(0), move || {
                            this.send_message(&next);
                        });
                    }
                }
                UiMsg::DockTo(window) => {
                    // The agent's own new window: the task follows it (not an interruption).
                    agent.expect_dock(Some(window.id));
                    self.dock_to_id(window.id.0);
                }
                UiMsg::ShowFile(path) => {
                    agent.expect_dock(None);
                    self.show_file(&path);
                }
                UiMsg::Attached(Ok(label)) => {
                    tracing::info!(%label, "document attached for the agent");
                    if let Some((text, images)) = self.pending_send.borrow_mut().take() {
                        let this = Rc::clone(self);
                        // After this drain: `run_agent` borrows the agent again.
                        slint::Timer::single_shot(std::time::Duration::from_millis(0), move || {
                            let target = this.docked_target();
                            this.run_agent(&text, images, target.as_ref());
                        });
                    }
                }
                UiMsg::Attached(Err(why)) => {
                    tracing::warn!(%why, "attaching the document for the agent failed");
                    if self.pending_send.borrow_mut().take().is_some() {
                        let note = tr1(
                            &self.i18n,
                            "Could not connect to the docked document ({0}); the instruction was not run.",
                            &why,
                        );
                        self.chat.borrow_mut().push_system(&note, "", "");
                    }
                }
                UiMsg::Notice(text) => {
                    self.chat.borrow_mut().push_system(&text, "", "");
                    self.log.borrow_mut().system(&text);
                }
                UiMsg::Workflow(ev) => self.workflow_event(ev),
                UiMsg::MemoryChanged(result) => {
                    if let Err(why) = result {
                        tracing::warn!(%why, "memory edit failed");
                    }
                    memory_changed = true;
                }
            }
        }
        // The model took the messages added to the running task: they are no longer waiting.
        if agent.busy() && agent.steering_pending() == 0 && !self.steered.borrow().is_empty() {
            let mut chat = self.chat.borrow_mut();
            for id in self.steered.borrow_mut().drain(..) {
                chat.set_status(&id, "");
            }
        }
        self.chat.borrow_mut().tick(&tr);
        if changed {
            self.chat.borrow_mut().flush();
        }
        let fast = changed || agent.busy();
        drop(agent_ref);
        self.pace_agent(fast);
        if memory_changed || history_changed {
            // A finished task may have kept a note ("记住……") or queued learned ones.
            self.refresh_memory();
        }
        if history_changed {
            // The finished conversation moves to the top of the list.
            self.refresh_history();
            if self.reload_pending.get() {
                self.reload_agent();
            }
        }
    }

    /// The agent drain every 30 ms while a task runs or messages arrive, every 250 ms two
    /// seconds after (the guard's frozen-window check allows 2 s): an idle panel wakes 4 times a
    /// second instead of 33.
    fn pace_agent(&self, fast: bool) {
        let now = std::time::Instant::now();
        if fast {
            self.agent_fast_at.set(Some(now));
        }
        let recent = self
            .agent_fast_at
            .get()
            .is_some_and(|t| now.duration_since(t) < std::time::Duration::from_secs(2));
        let want = std::time::Duration::from_millis(if recent { 30 } else { 1000 });
        if let Some(timer) = self.agent_timer.borrow().as_ref()
            && timer.interval() != want
        {
            timer.set_interval(want);
        }
    }

    // ── conversations (left rail) ─────────────────────────────────────────────────────────

    /// Fill the conversation list.
    fn refresh_history(&self) {
        let Some(app) = self.window.upgrade() else { return };
        let log = self.log.borrow();
        let now = oa_store::now_unix();
        let rows: Vec<oa_ui::SessionRow> = log
            .sessions(200)
            .into_iter()
            .map(|s| oa_ui::SessionRow {
                id: s.id.to_string().into(),
                title: s.title.into(),
                doc: s.doc_key.unwrap_or_default().into(),
                app: s.app.unwrap_or_default().into(),
                time: crate::history::when(s.updated_at, now).into(),
                group: self.day_group(s.updated_at, now).into(),
                pinned: s.pinned,
            })
            .collect();
        let vm = app.global::<oa_ui::HistoryVM>();
        vm.set_sessions(ModelRc::from(Rc::new(VecModel::from(rows))));
        vm.set_current(log.current().map(|c| c.to_string()).unwrap_or_default().into());
    }

    /// Refuse to switch conversations under a running task.
    fn busy_note(&self) -> bool {
        let busy = self
            .agent
            .borrow()
            .as_ref()
            .is_some_and(crate::agent_host::AgentHost::busy);
        if busy {
            let note = self
                .i18n
                .tr("The agent is still working — stop it first or wait for it to finish.");
            self.chat.borrow_mut().push_system(&note, "", "");
        }
        busy
    }

    /// Empty chat, fresh agent context; saved once something is said.
    fn new_chat(self: &Rc<Self>) {
        if self.busy_note() {
            return;
        }
        if let Some(agent) = self.agent.borrow().as_ref() {
            agent.reset();
        }
        self.show_goal(&oa_agent::pinned::PinnedState::default());
        self.chat.borrow_mut().clear();
        self.undo_tokens.borrow_mut().clear();
        self.log.borrow_mut().start_new();
        self.attachments.borrow_mut().clear();
        self.refresh_attachments();
        if let Some(app) = self.window.upgrade() {
            app.global::<Nav>().invoke_go(SharedString::from("chat"));
        }
        self.refresh_history();
    }

    /// Reopen a saved conversation: the chat shows it and the agent continues from it.
    fn open_session(self: &Rc<Self>, id: &str) {
        let Ok(sid) = id.parse::<oa_core::SessionId>() else {
            return;
        };
        if self.log.borrow().current() == Some(sid) {
            if let Some(app) = self.window.upgrade() {
                app.global::<Nav>().invoke_go(SharedString::from("chat"));
            }
            return;
        }
        if self.busy_note() {
            return;
        }
        let Some(rows) = self.log.borrow_mut().load(sid) else {
            return;
        };
        let now = oa_store::now_unix();
        {
            let mut chat = self.chat.borrow_mut();
            chat.clear();
            for r in &rows {
                let time = crate::history::when(r.created_at, now);
                match r.role {
                    oa_store::Role::User => chat.restore_user(&r.content, &time),
                    oa_store::Role::Assistant => chat.restore_agent(&r.content, &time),
                    oa_store::Role::System => chat.restore_system(&r.content, &time),
                    oa_store::Role::Tool => {
                        let rec = r
                            .meta_json
                            .as_deref()
                            .and_then(|m| serde_json::from_str::<crate::history::StepRecord>(m).ok());
                        match rec {
                            Some(s) => chat.restore_step(&s.title, &s.tool, &s.status, &s.summary, &time),
                            None => chat.restore_step(&r.content, "", "done", "", &time),
                        }
                    }
                }
            }
        }
        self.undo_tokens.borrow_mut().clear();
        self.attachments.borrow_mut().clear();
        self.refresh_attachments();
        let state = self.log.borrow().pinned(sid);
        if let Some(agent) = self.agent.borrow().as_ref() {
            agent.load_conversation(self.log.borrow().agent_view(sid, &rows), state.clone());
        }
        self.show_goal(&state);
        if let Some(app) = self.window.upgrade() {
            app.global::<Nav>().invoke_go(SharedString::from("chat"));
        }
        self.refresh_history();
    }

    /// The goal bar shows `state` (no goal: the bar goes).
    fn show_goal(&self, state: &oa_agent::pinned::PinnedState) {
        *self.shown_goal.borrow_mut() = state.goal.as_ref().map(|g| g.objective.clone());
        if let Some(app) = self.window.upgrade() {
            let vm = app.global::<ChatVM>();
            vm.set_goal(crate::bridge::chat::goal_view(state));
            vm.set_goal_draft(
                state
                    .goal
                    .as_ref()
                    .map(oa_agent::pinned::TaskGoal::editor_text)
                    .unwrap_or_default()
                    .into(),
            );
        }
    }

    /// The user set, cleared or changed the status of the goal (goal bar, `/goal`).
    fn change_goal(self: &Rc<Self>, change: GoalChange) {
        let agent_ref = self.agent.borrow();
        let Some(agent) = agent_ref.as_ref() else { return };
        let state = match change {
            GoalChange::Set(text) => match oa_agent::pinned::TaskGoal::parse_user_text(&text) {
                Ok(goal) => {
                    let note = tr1(&self.i18n, "Goal set: {0}", &goal.objective);
                    let state = agent.set_goal(Some(goal));
                    self.chat.borrow_mut().push_system(&note, "", "");
                    self.log.borrow_mut().system(&note);
                    Some(state)
                }
                Err(e) => {
                    self.toast("error", &e);
                    None
                }
            },
            GoalChange::Clear => Some(agent.set_goal(None)),
            GoalChange::Status(s) => agent.set_goal_status(s),
        };
        drop(agent_ref);
        if let Some(app) = self.window.upgrade() {
            app.global::<ChatVM>().set_goal_editing(false);
        }
        if let Some(state) = state {
            self.log.borrow_mut().save_pinned(&state);
            self.show_goal(&state);
            self.refresh_history();
        }
    }

    /// Deleting is permanent (the rows leave the database), so it is confirmed first.
    fn ask_delete_session(self: &Rc<Self>, id: &str) {
        let Some(app) = self.window.upgrade() else { return };
        let title = self
            .log
            .borrow()
            .sessions(200)
            .into_iter()
            .find(|s| s.id.to_string() == id)
            .map(|s| s.title)
            .unwrap_or_default();
        app.global::<oa_ui::DialogVM>().set_confirm(oa_ui::ConfirmDialog {
            visible: true,
            title: self.i18n.tr("Delete this conversation?").into(),
            body: format!("「{title}」\n\n{}", self.i18n.tr("Its messages are removed from this computer. Documents the agent edited are not affected.")).into(),
            ok: self.i18n.tr("Delete").into(),
            cancel: SharedString::new(),
            danger: true,
            token: format!("delete-session:{id}").into(),
        });
    }

    fn delete_session(self: &Rc<Self>, id: &str) {
        let Ok(sid) = id.parse::<oa_core::SessionId>() else {
            return;
        };
        let was_current = self.log.borrow_mut().delete(sid);
        if was_current {
            // The conversation on screen is gone: continue in an empty one.
            if self
                .agent
                .borrow()
                .as_ref()
                .is_some_and(crate::agent_host::AgentHost::busy)
            {
                if let Some(agent) = self.agent.borrow().as_ref() {
                    agent.stop();
                }
            }
            if let Some(agent) = self.agent.borrow().as_ref() {
                agent.reset();
            }
            self.chat.borrow_mut().clear();
            self.undo_tokens.borrow_mut().clear();
        }
        self.refresh_history();
    }

    // ── attachments and templates (Manage, paperclip, Import) ─────────────────────────────────

    fn install_manage(self: &Rc<Self>, app: &AppWindow) {
        let vm = app.global::<ManageVM>();
        let this = Rc::clone(self);
        vm.on_add_attachments(move || this.pick_attachments());
        let this = Rc::clone(self);
        vm.on_remove_attachment(move |id| this.remove_attachment(&id));
        let this = Rc::clone(self);
        vm.on_attachment_to_template(move |id| {
            let path = this
                .attachments
                .borrow()
                .iter()
                .find(|a| a.id == id.as_str())
                .map(|a| a.path.clone());
            if let Some(path) = path {
                this.extract_template(path);
            }
        });
        let this = Rc::clone(self);
        vm.on_extract_template(move || this.pick_template_source());
        let this = Rc::clone(self);
        vm.on_use_template(move |id| this.use_template(&id));
        let this = Rc::clone(self);
        vm.on_open_template(move |id| {
            if let Some(t) = this.templates.get(&id) {
                open_path(&t.description_path());
            }
        });
        let this = Rc::clone(self);
        vm.on_delete_template(move |id| this.ask_delete_template(&id));
        // Skills / MCP / plugins.
        let this = Rc::clone(self);
        vm.on_import_skill(move || this.import_extension(true));
        let this = Rc::clone(self);
        vm.on_import_plugin(move || this.import_extension(false));
        let this = Rc::clone(self);
        vm.on_toggle_skill(move |id, on| this.set_disabled(&id, !on, true));
        let this = Rc::clone(self);
        vm.on_toggle_plugin(move |id, on| this.set_disabled(&id, !on, false));
        let this = Rc::clone(self);
        vm.on_open_skill(move |id| {
            if let Some(s) = this.ext.all_skills().into_iter().find(|s| s.name == id.as_str()) {
                open_path(&s.dir);
            }
        });
        let this = Rc::clone(self);
        vm.on_open_plugin(move |id| {
            if let Some(p) = this.ext.plugins().into_iter().find(|p| p.name == id.as_str()) {
                open_path(&p.dir);
            }
        });
        let this = Rc::clone(self);
        vm.on_delete_skill(move |id| this.ask_delete_extension(&id, true));
        let this = Rc::clone(self);
        vm.on_delete_plugin(move |id| this.ask_delete_extension(&id, false));
        let this = Rc::clone(self);
        vm.on_add_mcp(move || this.add_mcp());
        let this = Rc::clone(self);
        vm.on_toggle_mcp(move |id, on| this.toggle_mcp(&id, on));
        let this = Rc::clone(self);
        vm.on_test_mcp(move |id| this.test_mcp(&id));
        let this = Rc::clone(self);
        vm.on_delete_mcp(move |id| this.delete_mcp(&id));
        let this = Rc::clone(self);
        vm.on_import_mcp(move || this.import_folder_extension(ExtKind::Mcp));
        let this = Rc::clone(self);
        vm.on_import_tool(move || this.import_folder_extension(ExtKind::Tool));
        let this = Rc::clone(self);
        vm.on_import_hook(move || this.import_hook());
        let this = Rc::clone(self);
        vm.on_toggle_tool(move |id, on| this.set_extension_off(ExtKind::Tool, &id, !on));
        let this = Rc::clone(self);
        vm.on_toggle_hook(move |id, on| this.set_extension_off(ExtKind::Hook, &id, !on));
        let this = Rc::clone(self);
        vm.on_open_tool(move |id| open_path(&this.ext.tools_root.join(id.as_str())));
        let this = Rc::clone(self);
        vm.on_open_hook(move |id| open_path(&this.paths.hooks_dir.join(id.as_str())));
        let this = Rc::clone(self);
        vm.on_delete_tool(move |id| this.ask_uninstall(ExtKind::Tool, &id));
        let this = Rc::clone(self);
        vm.on_delete_hook(move |id| this.ask_uninstall(ExtKind::Hook, &id));
        let this = Rc::clone(self);
        vm.on_open_folder(move |kind| {
            let services = this.services_dir();
            let dir = match kind.as_str() {
                "skills" => &this.paths.skills_dir,
                "mcp" => &this.paths.mcp_dir,
                "plugins" => &this.paths.plugins_dir,
                "tools" => &this.paths.tools_dir,
                "services" => {
                    let _ = std::fs::create_dir_all(&services);
                    &services
                }
                _ => &this.paths.hooks_dir,
            };
            open_path(dir);
        });
        let this = Rc::clone(self);
        vm.on_toggle_app(move |id, on| this.set_app_off(&id, !on));
        let this = Rc::clone(self);
        vm.on_refresh_services(move || this.check_services());
        let this = Rc::clone(self);
        vm.on_repair_services(move || this.repair_services());
        self.show_services_status();
        let this = Rc::clone(self);
        vm.on_open_service_log(move |id| {
            let log = this
                .services
                .borrow()
                .iter()
                .find(|s| s.id == id.as_str())
                .map(|s| crate::bridge::manage::service_log(&this.paths.logs_dir, s));
            if let Some(log) = log {
                if log.is_file() {
                    open_path(&log);
                } else {
                    open_path(&this.paths.logs_dir);
                }
            }
        });
        self.refresh_extensions();
        let composer = app.global::<ComposerVM>();
        let this = Rc::clone(self);
        composer.on_attach_menu(move |_, _| this.pick_attachments());
        let this = Rc::clone(self);
        composer.on_remove_attachment(move |id| {
            if id.as_str() == "template" {
                *this.active_template.borrow_mut() = None;
                this.refresh_templates();
                this.refresh_attachments();
            } else {
                this.remove_attachment(&id);
            }
        });
        self.refresh_attachments();
        self.refresh_templates();
        self.install_pages(app);
    }

    /// Bottom-bar commands that are not pages.
    fn bar_action(self: &Rc<Self>, action: &str) {
        if action == "import" {
            self.pick_attachments();
        }
    }

    fn panel_id(&self) -> Option<oa_core::WindowId> {
        #[cfg(windows)]
        {
            self.window.upgrade().and_then(|app| panel_window_id(&app))
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    #[cfg(windows)]
    fn pick(&self, title: &str, filters: &[(&str, &str)], multiple: bool) -> Vec<std::path::PathBuf> {
        let rows: Vec<oa_platform_windows::dialogs::Filter<'_>> = filters
            .iter()
            .map(|(label, patterns)| oa_platform_windows::dialogs::Filter { label, patterns })
            .collect();
        // The picker runs on this thread until it closes: not a hang for the guard.
        let _modal = crate::guard_link::modal();
        oa_platform_windows::dialogs::pick_files(self.panel_id(), title, &rows, multiple)
    }

    #[cfg(not(windows))]
    fn pick(&self, _title: &str, _filters: &[(&str, &str)], _multiple: bool) -> Vec<std::path::PathBuf> {
        Vec::new()
    }

    /// Choose files and attach them to this conversation (read on worker threads).
    fn pick_attachments(self: &Rc<Self>) {
        let all = self.i18n.tr("Pictures and documents");
        let pics = self.i18n.tr("Pictures");
        let docs = self.i18n.tr("Documents");
        let paths = self.pick(
            &self.i18n.tr("Attach files"),
            &[
                (&all, "*.png;*.jpg;*.jpeg;*.gif;*.bmp;*.webp;*.docx;*.docm;*.dotx;*.pptx;*.pptm;*.potx;*.xlsx;*.xlsm;*.xltx;*.pdf;*.md;*.txt;*.csv;*.json;*.html;*.htm"),
                (&pics, "*.png;*.jpg;*.jpeg;*.gif;*.bmp;*.webp"),
                (&docs, "*.docx;*.docm;*.dotx;*.pptx;*.pptm;*.potx;*.xlsx;*.xlsm;*.xltx;*.pdf;*.md;*.txt;*.csv;*.json;*.html;*.htm"),
            ],
            true,
        );
        if paths.is_empty() {
            return;
        }
        if let Some(app) = self.window.upgrade() {
            app.global::<ManageVM>().set_tab("attachments".into());
            app.global::<Nav>().invoke_go(SharedString::from("manage"));
        }
        self.add_attachments(paths);
    }

    fn add_attachments(self: &Rc<Self>, paths: Vec<std::path::PathBuf>) {
        for path in paths {
            if !crate::attachments::supported(&path) {
                let note = format!(
                    "{}: {}",
                    path.display(),
                    self.i18n.tr("this kind of file cannot be attached")
                );
                self.chat.borrow_mut().push_system(&note, "", "");
                continue;
            }
            let n = self.next_attachment.get();
            self.next_attachment.set(n + 1);
            let tx = self.bg_tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Bg::Attached(crate::attachments::load(&path, format!("att-{n}"))));
            });
        }
    }

    fn remove_attachment(self: &Rc<Self>, id: &str) {
        self.attachments.borrow_mut().retain(|a| a.id != id || a.sent);
        self.refresh_attachments();
    }

    /// Results from the worker threads.
    fn drain_bg(self: &Rc<Self>) {
        let mut attachments_changed = false;
        while let Ok(msg) = self.bg_rx.try_recv() {
            match msg {
                Bg::Attached(Ok(a)) => {
                    self.attachments.borrow_mut().push(a);
                    attachments_changed = true;
                }
                Bg::Attached(Err(e)) | Bg::Template(Err(e)) => {
                    if let Some(app) = self.window.upgrade() {
                        app.global::<ManageVM>().set_extracting(SharedString::new());
                    }
                    self.chat.borrow_mut().push_system(&e, "", "");
                    self.chat.borrow_mut().flush();
                }
                Bg::ServicesChecked(answers) => {
                    *self.service_answers.borrow_mut() = Some(answers);
                    self.show_services();
                }
                Bg::ServicesSetUp(result) => {
                    if let Some(app) = self.window.upgrade() {
                        app.global::<ManageVM>().set_services_busy(false);
                    }
                    if let Err(e) = &result {
                        tracing::warn!("local knowledge base not set up: {e}");
                    }
                    self.services_set_up();
                    self.check_services();
                }
                Bg::McpTested(id, result) => {
                    let status = match result {
                        Ok(n) => format!("{} {n}", self.i18n.tr("tools:")),
                        Err(e) => format!("{} {e}", self.i18n.tr("failed:")),
                    };
                    self.mcp_status.borrow_mut().insert(id, status);
                    self.refresh_extensions();
                }
                Bg::KbAdded(id, result) => {
                    let mut sources = self.kb_sources.borrow_mut();
                    if let Some(row) = sources.iter_mut().find(|r| r.id.as_str() == id) {
                        match result {
                            Ok(rel) => {
                                row.status = self.i18n.tr("done").into();
                                row.rel_path = rel.into();
                            }
                            Err(e) => {
                                row.status = "failed".into();
                                row.error = e.into();
                            }
                        }
                    }
                    drop(sources);
                    self.kb_sync();
                    if let Some(app) = self.window.upgrade() {
                        let pending = self
                            .kb_sources
                            .borrow()
                            .iter()
                            .any(|r| r.status.as_str() == "queued");
                        app.global::<oa_ui::KbVM>().set_busy(pending);
                        self.refresh_kb(&app);
                    }
                }
                Bg::KbHealth(result) => self.show_kb_health(result),
                Bg::Hotkey(HOTKEY_OCR) => self.ocr_capture(),
                Bg::Hotkey(_) => {}
                Bg::OcrText(result) => self.ocr_captured(result),
                Bg::ProfileModels(result) => self.profile_models(result),
                Bg::AgentReady(host) => self.agent_ready(*host),
                Bg::ProfileTested(line) => {
                    if let Some(app) = self.window.upgrade() {
                        let vm = app.global::<oa_ui::ProfilesVM>();
                        vm.set_busy(false);
                        vm.set_status(line.into());
                    }
                }
                #[cfg(windows)]
                Bg::Provisioned {
                    tile,
                    name,
                    page,
                    result,
                } => self.provisioned(&tile, name, page, result),
                Bg::Template(Ok(name)) => {
                    if let Some(app) = self.window.upgrade() {
                        app.global::<ManageVM>().set_extracting(SharedString::new());
                        app.global::<ManageVM>().set_tab("templates".into());
                    }
                    tracing::info!(%name, "template saved");
                    self.refresh_templates();
                }
            }
        }
        if attachments_changed {
            self.refresh_attachments();
        }
    }

    /// The composer's chips and the Manage list.
    fn refresh_attachments(&self) {
        let Some(app) = self.window.upgrade() else { return };
        let atts = self.attachments.borrow();
        let mut chips: Vec<oa_ui::Attachment> = atts
            .iter()
            .filter(|a| !a.sent)
            .map(|a| oa_ui::Attachment {
                id: a.id.clone().into(),
                name: a.name.clone().into(),
                kind: if a.kind == crate::attachments::Kind::Image {
                    "image".into()
                } else {
                    "doc".into()
                },
            })
            .collect();
        if let Some(t) = self
            .active_template
            .borrow()
            .as_deref()
            .and_then(|id| self.templates.get(id))
        {
            chips.push(oa_ui::Attachment {
                id: "template".into(),
                name: format!("{} {}", self.i18n.tr("Template:"), t.meta.name).into(),
                kind: "template".into(),
            });
        }
        app.global::<ComposerVM>()
            .set_attachments(ModelRc::from(Rc::new(VecModel::from(chips))));
        let rows: Vec<oa_ui::AttachmentRow> = atts
            .iter()
            .map(|a| oa_ui::AttachmentRow {
                id: a.id.clone().into(),
                name: a.name.clone().into(),
                kind: if a.kind == crate::attachments::Kind::Image {
                    "image".into()
                } else {
                    "doc".into()
                },
                detail: a.detail.clone().into(),
                sent: a.sent,
            })
            .collect();
        app.global::<ManageVM>()
            .set_attachments(ModelRc::from(Rc::new(VecModel::from(rows))));
        self.refresh_manage_home();
    }

    fn refresh_templates(&self) {
        let Some(app) = self.window.upgrade() else { return };
        let active = self.active_template.borrow().clone();
        let now = oa_store::now_unix();
        let rows: Vec<oa_ui::TemplateRow> = self
            .templates
            .list()
            .into_iter()
            .map(|t| {
                let family = match t.meta.family.as_str() {
                    "word" => "Word",
                    "excel" => "Excel",
                    "powerpoint" => "PowerPoint",
                    _ => "Text",
                };
                oa_ui::TemplateRow {
                    active: active.as_deref() == Some(t.meta.id.as_str()),
                    id: t.meta.id.clone().into(),
                    name: t.meta.name.clone().into(),
                    family: t.meta.family.clone().into(),
                    detail: format!(
                        "{family} · {} · {}",
                        t.meta.source_name,
                        crate::history::when(t.meta.created, now)
                    )
                    .into(),
                }
            })
            .collect();
        app.global::<ManageVM>()
            .set_templates(ModelRc::from(Rc::new(VecModel::from(rows))));
        self.refresh_manage_home();
    }

    /// This message's text for the agent (template instructions + attachment contents), its
    /// pictures, and the names shown on the message. Marks the attachments sent.
    fn outgoing(&self, text: &str) -> (String, Vec<Vec<u8>>, Vec<String>) {
        let mut atts = self.attachments.borrow_mut();
        let pending: Vec<&crate::attachments::Attachment> = atts.iter().filter(|a| !a.sent).collect();
        let mut names: Vec<String> = pending.iter().map(|a| a.name.clone()).collect();
        let (mut body, images) = crate::attachments::compose(text, &pending);
        if let Some(t) = self
            .active_template
            .borrow()
            .as_deref()
            .and_then(|id| self.templates.get(id))
        {
            body = format!(
                "{}

{body}",
                t.instructions()
            );
            names.push(format!("{} {}", self.i18n.tr("Template:"), t.meta.name));
        }
        for a in atts.iter_mut() {
            a.sent = true;
        }
        drop(atts);
        self.refresh_attachments();
        (body, images, names)
    }

    fn pick_template_source(self: &Rc<Self>) {
        let office = self.i18n.tr("Office documents and templates");
        let other = self.i18n.tr("Markdown, text, PDF");
        let paths = self.pick(
            &self.i18n.tr("Extract a template from a document"),
            &[
                (
                    &office,
                    "*.docx;*.docm;*.dotx;*.dotm;*.pptx;*.pptm;*.potx;*.potm;*.xlsx;*.xlsm;*.xltx;*.xltm",
                ),
                (&other, "*.md;*.txt;*.pdf;*.html;*.htm"),
            ],
            false,
        );
        if let Some(path) = paths.into_iter().next() {
            self.extract_template(path);
        }
    }

    /// Work out a template from `path` on a worker thread: format facts from the file, content
    /// and style from the model (when one is configured), then save it in the library.
    fn extract_template(self: &Rc<Self>, path: std::path::PathBuf) {
        let Some(app) = self.window.upgrade() else { return };
        if !app.global::<ManageVM>().get_extracting().is_empty() {
            return;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        app.global::<ManageVM>().set_extracting(name.into());
        app.global::<ManageVM>().set_tab("templates".into());
        app.global::<Nav>().invoke_go(SharedString::from("manage"));
        let cfg = self.chat_model_config();
        let locale = self.i18n.locale();
        let root = self.templates.root().to_path_buf();
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<String, String> {
                let draft = crate::templates::extract(&path)?;
                let content = match cfg {
                    Some(cfg) => summarize_template(&draft, cfg, &locale).unwrap_or_else(|e| {
                        tracing::warn!(error = %e, "template summary failed; saving the format only");
                        String::new()
                    }),
                    None => String::new(),
                };
                crate::templates::Library::new(root)
                    .save(&draft, &content, oa_store::now_unix())
                    .map(|t| t.meta.name)
            })();
            let _ = tx.send(Bg::Template(result));
        });
    }

    /// The chat model's config (settings + stored key), if one is configured.
    fn chat_model_config(&self) -> Option<oa_llm::ModelConfig> {
        let st = self.state.borrow();
        let llm = &st.settings.llm;
        crate::agent_host::chat_profile(llm).map(|profile| {
            let key =
                oa_config::Secrets::get(&oa_config::Secrets::llm_account(profile.key_id())).unwrap_or(None);
            crate::agent_host::model_config(profile, llm, key)
        })
    }

    /// Use a template for the next tasks (again: stop using it).
    fn use_template(self: &Rc<Self>, id: &str) {
        {
            let mut active = self.active_template.borrow_mut();
            *active = if active.as_deref() == Some(id) {
                None
            } else {
                Some(id.to_owned())
            };
        }
        self.refresh_templates();
        self.refresh_attachments();
    }

    fn ask_delete_template(self: &Rc<Self>, id: &str) {
        let Some(app) = self.window.upgrade() else { return };
        let name = self.templates.get(id).map(|t| t.meta.name).unwrap_or_default();
        app.global::<oa_ui::DialogVM>().set_confirm(oa_ui::ConfirmDialog {
            visible: true,
            title: self.i18n.tr("Delete this template?").into(),
            body: format!(
                "「{name}」\n\n{}",
                self.i18n
                    .tr("It goes to the Recycle Bin, where it can be restored.")
            )
            .into(),
            ok: self.i18n.tr("Delete").into(),
            cancel: SharedString::new(),
            danger: true,
            token: format!("delete-template:{id}").into(),
        });
    }

    fn delete_template(self: &Rc<Self>, id: &str) {
        let Some(t) = self.templates.get(id) else { return };
        #[cfg(windows)]
        let gone = oa_platform_windows::windows_sys::recycle(&t.dir);
        #[cfg(not(windows))]
        let gone: Result<(), String> = std::fs::remove_dir_all(&t.dir).map_err(|e| e.to_string());
        if let Err(e) = gone {
            self.chat.borrow_mut().push_system(&e, "", "");
        }
        if self.active_template.borrow().as_deref() == Some(id) {
            *self.active_template.borrow_mut() = None;
        }
        self.refresh_templates();
        self.refresh_attachments();
    }

    // ── pages: history groups, search, files, inbox, about, quick settings, knowledge base ──

    /// "Today" / "Yesterday" / "Earlier" for a timestamp.
    fn day_group(&self, unix: i64, now: i64) -> String {
        let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
        let day = |t: i64| {
            time::OffsetDateTime::from_unix_timestamp(t)
                .map(|d| d.to_offset(offset).date())
                .ok()
        };
        match (day(unix), day(now)) {
            (Some(d), Some(n)) if d == n => self.i18n.tr("Today"),
            (Some(d), Some(n)) if d.next_day() == Some(n) => self.i18n.tr("Yesterday"),
            _ => self.i18n.tr("Earlier"),
        }
    }

    fn install_pages(self: &Rc<Self>, app: &AppWindow) {
        // Search
        let this = Rc::clone(self);
        app.global::<oa_ui::SearchVM>()
            .on_search(move |q, _| this.search(&q));
        let this = Rc::clone(self);
        app.global::<oa_ui::SearchVM>()
            .on_open(move |id| this.open_session(&id));
        // Files
        let this = Rc::clone(self);
        app.global::<oa_ui::FilesVM>()
            .on_open(move |path| open_path(std::path::Path::new(path.as_str())));
        let this2 = Rc::clone(&this);
        app.global::<oa_ui::FilesVM>().on_attach(move |path| {
            if let Some(app) = this2.window.upgrade() {
                app.global::<ManageVM>().set_tab("attachments".into());
                app.global::<Nav>().set_page("manage".into());
            }
            this2.add_attachments(vec![std::path::PathBuf::from(path.as_str())]);
        });
        let this = Rc::clone(self);
        app.global::<oa_ui::FilesVM>()
            .on_open_folder(move || this.open_output_dir());
        // Inbox
        let this = Rc::clone(self);
        app.global::<oa_ui::InboxVM>().on_open(move |id| {
            // A note waiting for confirmation opens the memory page on that list.
            if id.starts_with(MEMORY_INBOX_PREFIX) {
                if let Some(app) = this.window.upgrade() {
                    app.global::<oa_ui::MemoryVM>().set_tab("pending".into());
                    app.global::<Nav>().invoke_go("memory".into());
                }
                return;
            }
            if let Some(row) = this
                .inbox
                .borrow_mut()
                .iter_mut()
                .find(|r| r.id.as_str() == id.as_str())
            {
                row.unread = false;
            }
            this.refresh_inbox();
            if let Some(app) = this.window.upgrade() {
                app.global::<Nav>().invoke_go("chat".into());
            }
        });
        let this = Rc::clone(self);
        app.global::<oa_ui::InboxVM>().on_action(move |id, action| {
            if let (Some(memory_id), "dismiss") = (id.strip_prefix(MEMORY_INBOX_PREFIX), action.as_str()) {
                this.memory_action(memory_id, "reject");
                return;
            }
            if action.as_str() == "dismiss" {
                this.inbox.borrow_mut().retain(|r| r.id.as_str() != id.as_str());
                this.refresh_inbox();
            }
        });
        let this = Rc::clone(self);
        app.global::<oa_ui::InboxVM>().on_mark_all_read(move || {
            for r in this.inbox.borrow_mut().iter_mut() {
                r.unread = false;
            }
            this.refresh_inbox();
        });
        // Toasts: dismissing one clears it.
        let window = self.window.clone();
        app.global::<oa_ui::ToastVM>().on_dismiss(move |_| {
            if let Some(app) = window.upgrade() {
                app.global::<oa_ui::ToastVM>().set_toasts(ModelRc::default());
            }
        });
        // Long-term memory page
        let this = Rc::clone(self);
        app.global::<oa_ui::MemoryVM>().on_edit(move |id| {
            let Some(app) = this.window.upgrade() else { return };
            let vm = app.global::<oa_ui::MemoryVM>();
            use slint::Model as _;
            if let Some(row) = vm.get_active().iter().find(|r| r.id == id) {
                vm.set_edit_text(row.content);
                vm.set_editing(id);
            }
        });
        let this = Rc::clone(self);
        app.global::<oa_ui::MemoryVM>().on_save(move |id, text| {
            if let Some(agent) = this.agent.borrow().as_ref()
                && let Some(memory) = agent.memory()
            {
                let importance = memory
                    .list(Some(oa_memory::MemoryStatus::Active), 1000, 0)
                    .ok()
                    .and_then(|(items, _)| items.into_iter().find(|i| i.id == id.as_str()))
                    .map_or(4, |i| i.importance);
                agent.update_memory(id.to_string(), text.to_string(), importance);
            }
            if let Some(app) = this.window.upgrade() {
                app.global::<oa_ui::MemoryVM>().set_editing("".into());
            }
        });
        let this = Rc::clone(self);
        app.global::<oa_ui::MemoryVM>()
            .on_forget(move |id| this.memory_action(&id, "forget"));
        let this = Rc::clone(self);
        app.global::<oa_ui::MemoryVM>()
            .on_confirm(move |id| this.memory_action(&id, "confirm"));
        let this = Rc::clone(self);
        app.global::<oa_ui::MemoryVM>()
            .on_reject(move |id| this.memory_action(&id, "reject"));
        let this = Rc::clone(self);
        app.global::<oa_ui::MemoryVM>()
            .on_forget_learned(move |id| this.memory_action(&id, "forget-learned"));
        let this = Rc::clone(self);
        app.global::<oa_ui::MemoryVM>().on_open_proposal(move |id| {
            let memory = this
                .agent
                .borrow()
                .as_ref()
                .and_then(crate::agent_host::AgentHost::memory);
            let (Some(app), Some(memory)) = (this.window.upgrade(), memory) else {
                return;
            };
            if let Ok(p) = memory.skill_proposal(&id) {
                let vm = app.global::<oa_ui::MemoryVM>();
                vm.set_edit_text(p.body.into());
                vm.set_editing(id);
            }
        });
        let this = Rc::clone(self);
        app.global::<oa_ui::MemoryVM>()
            .on_accept_skill(move |id, body| this.accept_skill(&id, &body));
        let this = Rc::clone(self);
        app.global::<oa_ui::MemoryVM>()
            .on_dismiss_skill(move |id| this.memory_action(&id, "dismiss-skill"));
        let this = Rc::clone(self);
        app.global::<oa_ui::MemoryVM>().on_clear_all(move || {
            let Some(app) = this.window.upgrade() else { return };
            app.global::<oa_ui::DialogVM>().set_confirm(oa_ui::ConfirmDialog {
                visible: true,
                title: this.i18n.tr("Forget everything?").into(),
                body: this
                    .i18n
                    .tr("Every remembered note is deleted, and the same things will not be learned again on their own.")
                    .into(),
                ok: this.i18n.tr("Forget everything").into(),
                cancel: SharedString::new(),
                danger: true,
                token: "clear-memory".into(),
            });
        });
        // About
        let this = Rc::clone(self);
        app.global::<oa_ui::AboutVM>()
            .on_open_log_folder(move || open_path(&this.paths.logs_dir));
        let this = Rc::clone(self);
        app.global::<oa_ui::AboutVM>().on_open_notices(move || {
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(std::path::Path::to_path_buf));
            let notice = exe_dir
                .iter()
                .flat_map(|d| ["THIRD-PARTY-NOTICES.txt", "LICENSE.txt", "LICENSE"].map(|f| d.join(f)))
                .find(|p| p.is_file());
            match notice {
                Some(p) => open_path(&p),
                None => {
                    if let Some(app) = this.window.upgrade() {
                        app.global::<oa_ui::AboutVM>().set_update_status(
                            this.i18n.tr("The licence file ships with the installer.").into(),
                        );
                    }
                }
            }
        });
        let this = Rc::clone(self);
        app.global::<oa_ui::AboutVM>().on_check_update(move || {
            if let Some(app) = this.window.upgrade() {
                app.global::<oa_ui::AboutVM>().set_update_status(this.i18n.tr("Automatic updates are not set up in this build; new versions come with the installer.").into());
            }
        });
        // Knowledge base
        let kb = app.global::<oa_ui::KbVM>();
        let this = Rc::clone(self);
        kb.on_pick_files(move || this.kb_pick_files());
        let this = Rc::clone(self);
        kb.on_add_urls(move |text| this.kb_add_urls(&text));
        let this = Rc::clone(self);
        kb.on_add_current_doc(move || this.kb_add_current_doc());
        let this = Rc::clone(self);
        kb.on_open_page(move |path| this.kb_open_page(&path));
        let this = Rc::clone(self);
        // The list is read again 200 ms after the last keystroke, not on every one.
        kb.on_search(move |_| {
            let weak = Rc::downgrade(&this);
            this.kb_search_timer.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_millis(200),
                move || {
                    if let Some(this) = weak.upgrade()
                        && let Some(app) = this.window.upgrade()
                    {
                        this.refresh_kb(&app);
                    }
                },
            );
        });
        let this = Rc::clone(self);
        kb.on_run_lint(move || this.kb_health(false));
        let this = Rc::clone(self);
        kb.on_fix_lint(move || this.kb_health(true));
        let this = Rc::clone(self);
        kb.on_open_folder(move || {
            if let Some(kb) = &this.kb {
                open_path(kb.vault().root());
            }
        });
        kb.set_enabled(self.kb.is_some());
        self.fill_quick(app);
    }

    fn search(self: &Rc<Self>, q: &str) {
        let Some(app) = self.window.upgrade() else { return };
        let now = oa_store::now_unix();
        let rows: Vec<oa_ui::SearchRow> = if q.trim().is_empty() {
            Vec::new()
        } else {
            self.log
                .borrow()
                .search(q, 50)
                .into_iter()
                .map(|(id, title, snippet, t)| oa_ui::SearchRow {
                    session_id: id.to_string().into(),
                    title: title.into(),
                    snippet: snippet.replace('\n', " ").into(),
                    time: crate::history::when(t, now).into(),
                    app: SharedString::new(),
                })
                .collect()
        };
        app.global::<oa_ui::SearchVM>()
            .set_results(ModelRc::from(Rc::new(VecModel::from(rows))));
    }

    /// Recent documents (30 days) on the Desktop, in Documents and in the output folder.
    fn refresh_files(&self, app: &AppWindow) {
        const EXTS: &[&str] = &[
            "docx", "doc", "xlsx", "xls", "pptx", "ppt", "pdf", "md", "txt", "csv", "rtf", "png", "jpg",
            "jpeg",
        ];
        let home = std::env::var_os("USERPROFILE")
            .map(std::path::PathBuf::from)
            .unwrap_or_default();
        let roots = [
            (home.join("Desktop"), 1usize),
            (home.join("Documents"), 2),
            (output_dir(&self.settings()), 3),
        ];
        let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 24 * 3600);
        let mut found: Vec<(std::time::SystemTime, std::path::PathBuf)> = Vec::new();
        for (root, depth) in roots {
            let mut stack = vec![(root, 0usize)];
            while let Some((dir, d)) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&dir) else { continue };
                for e in rd.flatten().take(2000) {
                    let p = e.path();
                    let Ok(meta) = e.metadata() else { continue };
                    if meta.is_dir() {
                        if d + 1 < depth && !e.file_name().to_string_lossy().starts_with('.') {
                            stack.push((p, d + 1));
                        }
                        continue;
                    }
                    let ext = p
                        .extension()
                        .map(|x| x.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    let name = e.file_name().to_string_lossy().into_owned();
                    if !EXTS.contains(&ext.as_str()) || name.starts_with("~$") {
                        continue;
                    }
                    if let Ok(m) = meta.modified() {
                        if m >= cutoff {
                            found.push((m, p));
                        }
                    }
                }
            }
        }
        found.sort_by_key(|f| std::cmp::Reverse(f.0));
        found.dedup_by(|a, b| a.1 == b.1);
        found.truncate(200);
        let now = oa_store::now_unix();
        let rows: Vec<oa_ui::FileRow> = found
            .into_iter()
            .map(|(m, p)| {
                let t = m
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
                    .unwrap_or(0);
                let ext = p
                    .extension()
                    .map(|x| x.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                oa_ui::FileRow {
                    name: p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                        .into(),
                    kind: if ["png", "jpg", "jpeg"].contains(&ext.as_str()) {
                        "image".into()
                    } else {
                        "doc".into()
                    },
                    time: crate::history::when(t, now).into(),
                    group: self.day_group(t, now).into(),
                    path: p.display().to_string().into(),
                }
            })
            .collect();
        let vm = app.global::<oa_ui::FilesVM>();
        vm.set_folder(
            self.i18n
                .tr("Desktop, Documents and the output folder — last 30 days")
                .into(),
        );
        vm.set_files(ModelRc::from(Rc::new(VecModel::from(rows))));
    }

    fn push_inbox(&self, kind: &str, title: &str, detail: &str) {
        let n = self.next_inbox.get();
        self.next_inbox.set(n + 1);
        let now = oa_store::now_unix();
        let mut inbox = self.inbox.borrow_mut();
        inbox.insert(
            0,
            oa_ui::InboxRow {
                id: format!("in-{n}").into(),
                kind: kind.into(),
                title: title.into(),
                detail: detail.into(),
                time: crate::history::when(now, now).into(),
                unread: true,
            },
        );
        inbox.truncate(100);
        drop(inbox);
        self.refresh_inbox();
    }

    /// Notes waiting for confirmation, shown at the top of the inbox.
    fn memory_inbox_rows(&self) -> Vec<oa_ui::InboxRow> {
        let Some(memory) = self
            .agent
            .borrow()
            .as_ref()
            .and_then(crate::agent_host::AgentHost::memory)
        else {
            return Vec::new();
        };
        let now = oa_store::now_unix();
        memory
            .inbox()
            .unwrap_or_default()
            .into_iter()
            .map(|item| oa_ui::InboxRow {
                id: format!("{MEMORY_INBOX_PREFIX}{}", item.id).into(),
                kind: "memory".into(),
                title: item.content.into(),
                detail: self.i18n.tr("Learned from a conversation — keep it?").into(),
                time: crate::history::when(item.created_at / 1000, now).into(),
                unread: true,
            })
            .collect()
    }

    /// Fill the memory page from the agent's memory (off when memory is off).
    fn refresh_memory(&self) {
        let Some(app) = self.window.upgrade() else { return };
        let vm = app.global::<oa_ui::MemoryVM>();
        let memory = self
            .agent
            .borrow()
            .as_ref()
            .and_then(crate::agent_host::AgentHost::memory);
        vm.set_enabled(memory.is_some());
        let Some(memory) = memory else {
            vm.set_active(ModelRc::default());
            vm.set_pending(ModelRc::default());
            vm.set_learned(ModelRc::default());
            vm.set_proposals(ModelRc::default());
            return;
        };
        let now = oa_store::now_unix();
        let row = |item: oa_memory::MemoryItem| oa_ui::MemoryRow {
            id: item.id.into(),
            kind: item.kind.as_str().into(),
            kind_label: self.i18n.tr(memory_kind_label(item.kind)).into(),
            content: item.content.into(),
            topic: item.topic.into(),
            time: crate::history::when(item.updated_at / 1000, now).into(),
        };
        let active: Vec<oa_ui::MemoryRow> = memory
            .list(Some(oa_memory::MemoryStatus::Active), 1000, 0)
            .map(|(items, _)| items.into_iter().map(row).collect())
            .unwrap_or_default();
        let pending: Vec<oa_ui::MemoryRow> =
            memory.inbox().unwrap_or_default().into_iter().map(row).collect();
        vm.set_active(ModelRc::from(Rc::new(VecModel::from(active))));
        vm.set_pending(ModelRc::from(Rc::new(VecModel::from(pending))));
        // Habits and lessons from finished tasks, in use first; retired ones are not shown.
        let learned: Vec<oa_ui::MemoryRow> = memory
            .observations(None)
            .unwrap_or_default()
            .into_iter()
            .filter(|o| o.status != oa_memory::ObservationStatus::Retired)
            .map(|o| {
                let label = match o.scope {
                    oa_memory::Scope::Habit => "Habit",
                    oa_memory::Scope::Lesson => "Lesson",
                };
                let standing = if o.status == oa_memory::ObservationStatus::Active {
                    self.i18n.tr("in use")
                } else {
                    self.i18n.tr("still learning")
                };
                oa_ui::MemoryRow {
                    id: o.id.into(),
                    kind: o.scope.as_str().into(),
                    kind_label: self.i18n.tr(label).into(),
                    content: o.statement.into(),
                    topic: format!(
                        "{standing} · {}",
                        oa_i18n::tf("from {} tasks", &[&o.proof.to_string()])
                    )
                    .into(),
                    time: crate::history::when(o.updated_at / 1000, now).into(),
                }
            })
            .collect();
        vm.set_learned(ModelRc::from(Rc::new(VecModel::from(learned))));
        // Skills drafted from what was learned, waiting for the user.
        let proposals: Vec<oa_ui::MemoryRow> = memory
            .skill_proposals(Some(oa_memory::ProposalStatus::Pending))
            .unwrap_or_default()
            .into_iter()
            .map(|p| oa_ui::MemoryRow {
                id: p.id.into(),
                kind: "skill".into(),
                kind_label: self.i18n.tr("Proposed skill").into(),
                content: format!("{} · {}", p.name, p.description).into(),
                topic: if p.rationale.is_empty() {
                    oa_i18n::tf("from {} habits and lessons", &[&p.sources.len().to_string()])
                } else {
                    p.rationale
                }
                .into(),
                time: crate::history::when(p.created_at / 1000, now).into(),
            })
            .collect();
        vm.set_proposals(ModelRc::from(Rc::new(VecModel::from(proposals))));
        self.refresh_inbox();
        self.refresh_manage_home();
    }

    /// forget / confirm / reject one note, or clear them all; then refresh the page and inbox.
    fn memory_action(&self, id: &str, action: &str) {
        let memory = self
            .agent
            .borrow()
            .as_ref()
            .and_then(crate::agent_host::AgentHost::memory);
        let Some(memory) = memory else { return };
        let result = match action {
            "forget" => memory.forget(id),
            "confirm" => memory.confirm(id).map(|_| ()),
            "reject" => memory.reject(id),
            "forget-learned" => memory.forget_observation(id),
            "dismiss-skill" => memory.settle_skill_proposal(id, oa_memory::ProposalStatus::Dismissed),
            "clear" => memory.clear().map(|_| ()),
            _ => Ok(()),
        };
        if let Err(e) = result {
            tracing::warn!(error = %e, action, "memory action failed");
        }
        self.refresh_memory();
    }

    /// Add a drafted skill (with the user's edits) to `extensions\skills` and restart the agent so
    /// it is offered; the draft is marked accepted.
    fn accept_skill(self: &Rc<Self>, id: &str, body: &str) {
        let memory = self
            .agent
            .borrow()
            .as_ref()
            .and_then(crate::agent_host::AgentHost::memory);
        let Some(memory) = memory else { return };
        let Ok(mut proposal) = memory.skill_proposal(id) else {
            return;
        };
        // A folder of that name already there (a skill named differently inside): the next free one.
        let root = self.ext.skills_root.clone();
        let mut name = proposal.name.clone();
        let mut n = 2;
        while root.join(&name).exists() {
            name = format!("{}-{n}", proposal.name);
            n += 1;
        }
        proposal.name = name;
        let dir = root.join(&proposal.name);
        let written = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(dir.join("SKILL.md"), proposal.skill_md(body)));
        let note = match written {
            Ok(()) => {
                if let Err(e) = memory.settle_skill_proposal(id, oa_memory::ProposalStatus::Accepted) {
                    tracing::warn!(error = %e, "marking the skill draft accepted");
                }
                // The user accepted the draft: that is the approval.
                self.ext.trust.approve("skill", &dir);
                tracing::info!(dir = %dir.display(), "drafted skill added");
                tr1(
                    &self.i18n,
                    "Added the skill \"{0}\" to your skills. It is offered from the next instruction on.",
                    &proposal.name,
                )
            }
            Err(e) => tr1(&self.i18n, "Could not add the skill: {0}", &e.to_string()),
        };
        self.chat.borrow_mut().push_system(&note, "", "");
        if let Some(app) = self.window.upgrade() {
            app.global::<oa_ui::MemoryVM>().set_editing("".into());
        }
        self.refresh_memory();
        self.refresh_extensions();
        self.reload_agent();
    }

    fn refresh_inbox(&self) {
        let Some(app) = self.window.upgrade() else { return };
        let mut rows = self.memory_inbox_rows();
        rows.extend(self.inbox.borrow().iter().cloned());
        let unread = i32::try_from(rows.iter().filter(|r| r.unread).count()).unwrap_or(0);
        app.global::<oa_ui::InboxVM>()
            .set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
        // The rail's inbox icon shows how many are unread.
        use slint::Model as _;
        let vm = app.global::<ShellVM>();
        let items: Vec<oa_ui::RailItem> = vm
            .get_rail()
            .iter()
            .map(|mut it| {
                if it.id.as_str() == "inbox" {
                    it.badge = unread;
                }
                it
            })
            .collect();
        vm.set_rail(ModelRc::from(Rc::new(VecModel::from(items))));
    }

    fn fill_about(&self, app: &AppWindow) {
        let vm = app.global::<oa_ui::AboutVM>();
        vm.set_version(env!("CARGO_PKG_VERSION").into());
        vm.set_build(
            format!(
                "Windows x64 · Rust · Slint · {} · {} {}",
                if cfg!(debug_assertions) {
                    "debug"
                } else {
                    "release"
                },
                self.i18n.tr("Renderer:"),
                RENDERER.get().map_or("default", String::as_str)
            )
            .into(),
        );
        vm.set_license_text(
            "OctoAgent — Office agent panel.\n\nThird-party components (all permissive licences): Slint (royalty-free desktop licence), tokio, reqwest, rusqlite / SQLite, windows-rs, zip, roxmltree, image, serde, schemars, pdf-extract, dom_smoothie, htmd and others; the full list with licence texts ships in THIRD-PARTY-NOTICES.txt next to the program.\n\nNo AGPL or GPL code is bundled."
                .into(),
        );
    }

    fn fill_quick(&self, app: &AppWindow) {
        fill_model_chips(app, &self.settings());
        fill_approval_chip(app, &self.settings(), &Tr(Arc::clone(&self.i18n)));
        let st = self.state.borrow();
        let vm = app.global::<oa_ui::QuickVM>();
        vm.set_opacity(f32::from(st.settings.theme.glass_opacity));
        vm.set_opacity_follow_theme(st.settings.theme.glass_opacity_follow_theme);
        vm.set_model(
            crate::agent_host::chat_profile(&st.settings.llm)
                .map(|p| p.name.clone())
                .unwrap_or_default()
                .into(),
        );
    }

    fn refresh_kb(&self, app: &AppWindow) {
        // What the knowledge base holds may have changed: count it again next time.
        self.kb_pages_counted.set(None);
        let vm = app.global::<oa_ui::KbVM>();
        vm.set_sources(ModelRc::from(Rc::new(VecModel::from(
            self.kb_sources.borrow().clone(),
        ))));
        let Some(kb) = &self.kb else { return };
        let q = vm.get_query().trim().to_owned();
        let rows: Vec<oa_ui::KbPageRow> = if q.is_empty() {
            kb.list_pages(None)
                .unwrap_or_default()
                .into_iter()
                .take(500)
                .map(|p| oa_ui::KbPageRow {
                    title: std::path::Path::new(&p)
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.clone())
                        .into(),
                    path: p.into(),
                    depth: 0,
                    folder: false,
                })
                .collect()
        } else {
            kb.search(&q, 40)
                .unwrap_or_default()
                .into_iter()
                .map(|h| oa_ui::KbPageRow {
                    title: h.title.into(),
                    path: h.path.into(),
                    depth: 0,
                    folder: false,
                })
                .collect()
        };
        vm.set_pages(ModelRc::from(Rc::new(VecModel::from(rows))));
    }

    fn kb_queue(self: &Rc<Self>, title: &str, kind: &str, src: oa_kb::Source) {
        let Some(kb) = self.kb.clone() else { return };
        let n = self.next_inbox.get();
        self.next_inbox.set(n + 1);
        let id = format!("kb-{n}");
        let now = oa_store::now_unix();
        self.kb_sources.borrow_mut().insert(
            0,
            oa_ui::KbSourceRow {
                id: id.clone().into(),
                title: title.into(),
                kind: kind.into(),
                status: "queued".into(),
                error: SharedString::new(),
                time: crate::history::when(now, now).into(),
                rel_path: SharedString::new(),
            },
        );
        if let Some(app) = self.window.upgrade() {
            let vm = app.global::<oa_ui::KbVM>();
            vm.set_busy(true);
            vm.set_busy_text(format!("{} {title}", self.i18n.tr("Adding")).into());
            self.refresh_kb(&app);
        }
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let result = crate::rt::shared()
                .and_then(|rt| {
                    rt.block_on(kb.ingest_with(&crate::knowledge::converters(), src))
                        .map_err(|e| e.to_string())
                })
                .and_then(|status| match status {
                    oa_kb::IngestStatus::Stored { rel_path }
                    | oa_kb::IngestStatus::Duplicate { rel_path } => Ok(rel_path),
                    oa_kb::IngestStatus::Failed { error, .. } => Err(error),
                    other => Err(format!("{other:?}")),
                });
            let _ = tx.send(Bg::KbAdded(id, result));
        });
    }

    /// Embed new and changed knowledge-base pages in the background (when vectors are on).
    fn kb_sync(&self) {
        let search = self
            .agent
            .borrow()
            .as_ref()
            .and_then(crate::agent_host::AgentHost::kb_search);
        if let (Some(kb), Some(search)) = (self.kb.clone(), search) {
            crate::knowledge::sync_in_background(kb, search);
        }
    }

    /// Check the wiki (and first fix what can be fixed automatically) off the UI thread.
    fn kb_health(self: &Rc<Self>, fix: bool) {
        let Some(kb) = self.kb.clone() else { return };
        if let Some(app) = self.window.upgrade() {
            let vm = app.global::<oa_ui::KbVM>();
            vm.set_busy(true);
            vm.set_busy_text(self.i18n.tr(if fix { "Fixing…" } else { "Checking…" }).into());
        }
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let fixed = if fix { Some(oa_kb::autofix(&kb)?) } else { None };
                Ok((oa_kb::health(kb.vault())?, fixed))
            })()
            .map_err(|e: oa_kb::KbError| e.to_string());
            let _ = tx.send(Bg::KbHealth(result));
        });
    }

    fn show_kb_health(&self, result: Result<(oa_kb::HealthReport, Option<oa_kb::FixStats>), String>) {
        let Some(app) = self.window.upgrade() else { return };
        let vm = app.global::<oa_ui::KbVM>();
        vm.set_busy(false);
        let (report, fixed) = match result {
            Ok(r) => r,
            Err(e) => {
                vm.set_health_summary(e.into());
                return;
            }
        };
        if fixed.is_some_and(|f| f.pages > 0) {
            self.kb_sync();
        }
        let tr = |s: &str| self.i18n.tr(s);
        let md = |p: &str| {
            if p.ends_with(".md") {
                p.to_owned()
            } else {
                format!("{p}.md")
            }
        };
        let rows: Vec<oa_ui::KbLintRow> = report
            .issues
            .iter()
            .take(300)
            .map(|issue| {
                use oa_kb::{HealthIssue as H, LintIssue as L};
                let (page, detail) = match issue {
                    H::Lint { issue } => match issue {
                        L::BrokenLink { page, target } => (
                            page.clone(),
                            format!("{} {target}", tr("Links to a missing page:")),
                        ),
                        L::Orphan { page } => (page.clone(), tr("No other page links here")),
                        L::MissingSource { page } => (page.clone(), tr("No source is cited")),
                        L::NotInIndex { page } => (page.clone(), tr("Not listed in index.md")),
                        L::DuplicateTitle { title, pages } => (
                            pages.first().cloned().unwrap_or_default(),
                            format!("{} “{title}”: {}", tr("Same title"), pages.join(", ")),
                        ),
                    },
                    H::EmptyContent { page } => (page.clone(), tr("Almost empty")),
                    H::MissingCrossRef {
                        page,
                        target,
                        mention,
                    } => (
                        page.clone(),
                        format!(
                            "{} “{mention}” → {target}",
                            tr("Mentions another page without a link:")
                        ),
                    ),
                    H::LikelyDuplicate { first, second, .. } => (
                        md(first),
                        format!("{} {second}", tr("May cover the same subject as")),
                    ),
                };
                let kind = match issue.severity() {
                    oa_kb::Severity::Error => "error",
                    oa_kb::Severity::Warning => "warning",
                    oa_kb::Severity::Info => "info",
                };
                oa_ui::KbLintRow {
                    kind: kind.into(),
                    page: page.into(),
                    detail: detail.into(),
                }
            })
            .collect();
        let mut summary = format!(
            "{} {}/100 · {} {}",
            tr("Health score"),
            report.score,
            report.issues.len(),
            tr("findings")
        );
        if let Some(f) = fixed {
            summary = format!(
                "{} {} · {} {} · {summary}",
                tr("Links added:"),
                f.linked,
                tr("broken links removed:"),
                f.unlinked
            );
        }
        vm.set_health_score(i32::from(report.score));
        vm.set_health_summary(summary.into());
        vm.set_lint(ModelRc::from(Rc::new(VecModel::from(rows))));
        self.refresh_kb(&app);
    }

    fn kb_pick_files(self: &Rc<Self>) {
        let docs = self.i18n.tr("Documents");
        let paths = self.pick(
            &self.i18n.tr("Add to the knowledge base"),
            &[(
                &docs,
                "*.docx;*.docm;*.pptx;*.xlsx;*.pdf;*.md;*.txt;*.csv;*.html;*.htm;*.json",
            )],
            true,
        );
        for p in paths {
            let title = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.kb_queue(&title, "file", oa_kb::Source::File(p));
        }
    }

    fn kb_add_urls(self: &Rc<Self>, text: &str) {
        for url in text
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("http://") || l.starts_with("https://"))
        {
            self.kb_queue(url, "url", oa_kb::Source::Url(url.to_owned()));
        }
        if let Some(app) = self.window.upgrade() {
            app.global::<oa_ui::KbVM>().set_url_text(SharedString::new());
        }
    }

    fn kb_add_current_doc(self: &Rc<Self>) {
        let text = self.document_text.borrow().clone();
        let label = self
            .agent
            .borrow()
            .as_ref()
            .and_then(crate::agent_host::AgentHost::document)
            .map(|d| d.label)
            .unwrap_or_default();
        if text.trim().is_empty() {
            let note = self
                .i18n
                .tr("Dock the panel to a document first; its text is added once it has been read.");
            self.chat.borrow_mut().push_system(&note, "", "");
            return;
        }
        let title = if label.is_empty() {
            self.i18n.tr("Open document")
        } else {
            label.clone()
        };
        self.kb_queue(
            &title,
            "doc",
            oa_kb::Source::Text {
                title: title.clone(),
                markdown: text,
                origin: format!("document:{label}"),
            },
        );
    }

    fn kb_open_page(&self, path: &str) {
        let Some(app) = self.window.upgrade() else { return };
        let vm = app.global::<oa_ui::KbVM>();
        if path.is_empty() {
            vm.set_preview_title(SharedString::new());
            vm.set_preview(ModelRc::from(Rc::new(VecModel::from(
                Vec::<oa_ui::MdBlock>::new(),
            ))));
            return;
        }
        let Some(kb) = &self.kb else { return };
        let text = kb.read_page(path, 60_000).unwrap_or_default();
        let title = std::path::Path::new(path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        vm.set_preview_title(title.into());
        vm.set_preview(ModelRc::from(Rc::new(VecModel::from(
            oa_ui::markdown::to_blocks(&text),
        ))));
    }

    // ── skills / MCP / plugins ─────────────────────────────────────────────────────────────

    fn refresh_extensions(&self) {
        let Some(app) = self.window.upgrade() else { return };
        let settings = self.settings();
        let ext = &settings.extensions;
        let off = |list: &[String], n: &str| list.iter().any(|x| x.eq_ignore_ascii_case(n));
        let plugins = self.ext.plugins();
        let skills: Vec<oa_ui::SkillItem> = self
            .ext
            .all_skills()
            .into_iter()
            .map(|s| {
                let plugin_off = s
                    .source
                    .strip_prefix("plugin:")
                    .is_some_and(|p| off(&ext.disabled_plugins, p));
                let pending = s.source == "user" && !self.ext.allowed("skill", &s.dir);
                oa_ui::SkillItem {
                    id: s.name.clone().into(),
                    enabled: !off(&ext.disabled_skills, &s.name) && !plugin_off && !pending,
                    name: s.name.into(),
                    description: if pending {
                        format!(
                            "{} · {}",
                            self.i18n.tr("Waiting for your review: switch it on to allow it"),
                            s.description
                        )
                        .into()
                    } else {
                        s.description.into()
                    },
                    source: if s.source == "user" {
                        "user".into()
                    } else {
                        s.source.replace("plugin:", "").into()
                    },
                    license: s.license.unwrap_or_default().into(),
                }
            })
            .collect();
        let status = self.mcp_status.borrow();
        let servers: Vec<oa_ui::McpItem> = self
            .ext
            .servers(&settings)
            .into_iter()
            .map(|r| oa_ui::McpItem {
                status: if r.pending {
                    self.i18n
                        .tr("Waiting for your review: switch it on to allow it")
                        .into()
                } else {
                    status.get(&r.id).cloned().unwrap_or_default().into()
                },
                id: r.id.into(),
                name: r.name.into(),
                command: r.command.into(),
                origin: r.origin.into(),
                kind: r.kind.into(),
                enabled: r.enabled,
            })
            .collect();
        let plugin_rows: Vec<oa_ui::PluginItem> = plugins
            .into_iter()
            .map(|p| oa_ui::PluginItem {
                enabled: !off(&ext.disabled_plugins, &p.name) && self.ext.allowed("plugin", &p.dir),
                description: if self.ext.allowed("plugin", &p.dir) {
                    p.description.clone().into()
                } else {
                    format!(
                        "{} · {}",
                        self.i18n.tr("Waiting for your review: switch it on to allow it"),
                        p.description
                    )
                    .into()
                },
                detail: format!(
                    "{}{} · {} {} · {} {} · {} {}",
                    if p.version.is_empty() {
                        String::new()
                    } else {
                        format!("v{} · ", p.version)
                    },
                    self.i18n.tr("plugin"),
                    p.skills.len(),
                    self.i18n.tr("skills"),
                    p.commands.len(),
                    self.i18n.tr("commands"),
                    p.servers.len(),
                    "MCP"
                )
                .into(),
                id: p.name.clone().into(),
                name: p.name.into(),
            })
            .collect();
        let vm = app.global::<ManageVM>();
        vm.set_skills(ModelRc::from(Rc::new(VecModel::from(skills))));
        vm.set_servers(ModelRc::from(Rc::new(VecModel::from(servers))));
        vm.set_plugins(ModelRc::from(Rc::new(VecModel::from(plugin_rows))));
        // Command-line tools: every installed folder, switched on or off.
        let (tools, broken) = oa_tools::cli::tools_in(&self.ext.tools_root, &[]);
        let mut tool_rows: Vec<oa_ui::PluginItem> = tools
            .into_iter()
            .map(|t| {
                let folder = t
                    .dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let allowed = self.ext.allowed("tool", &t.dir);
                oa_ui::PluginItem {
                    enabled: !off(&ext.disabled_tools, &folder) && allowed,
                    detail: format!("{} · {} s", t.program.display(), t.timeout.as_secs()).into(),
                    id: folder.into(),
                    name: t.name.into(),
                    description: if allowed {
                        t.description.into()
                    } else {
                        format!(
                            "{} · {}",
                            self.i18n.tr("Waiting for your review: switch it on to allow it"),
                            t.description
                        )
                        .into()
                    },
                }
            })
            .collect();
        tool_rows.extend(broken.into_iter().map(|why| {
            let folder = why
                .split(": ")
                .next()
                .and_then(|p| {
                    std::path::Path::new(p)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                })
                .unwrap_or_default();
            oa_ui::PluginItem {
                enabled: false,
                detail: why.clone().into(),
                id: folder.clone().into(),
                name: folder.into(),
                description: self
                    .i18n
                    .tr("Not loaded: its tool.json is missing or invalid.")
                    .into(),
            }
        }));
        vm.set_cli_tools(ModelRc::from(Rc::new(VecModel::from(tool_rows))));
        let hook_rows: Vec<oa_ui::PluginItem> = crate::extensions::hook_files(&self.paths.hooks_dir)
            .into_iter()
            .map(|(name, rules)| oa_ui::PluginItem {
                enabled: !off(&ext.disabled_hooks, &name) && rules.is_ok(),
                description: match &rules {
                    Ok(n) => format!("{n} {}", self.i18n.tr("rules")),
                    Err(e) => format!("{}: {e}", self.i18n.tr("Not loaded")),
                }
                .into(),
                detail: SharedString::new(),
                id: name.clone().into(),
                name: name.into(),
            })
            .collect();
        vm.set_hooks(ModelRc::from(Rc::new(VecModel::from(hook_rows))));
        self.refresh_office_apps();
        self.refresh_manage_home();
    }

    /// The first agent arrived from its start-up thread.
    fn agent_ready(self: &Rc<Self>, host: Option<crate::agent_host::AgentHost>) {
        if !self.agent_starting.replace(false) {
            // A settings change built another agent meanwhile; that one stays.
            if let Some(host) = host {
                host.shutdown();
            }
            return;
        }
        *self.agent.borrow_mut() = host;
        let current = self.log.borrow().current();
        let rows = current.and_then(|id| self.log.borrow_mut().load(id).map(|rows| (id, rows)));
        if let (Some((id, rows)), Some(agent)) = (rows, self.agent.borrow().as_ref()) {
            let state = self.log.borrow().pinned(id);
            agent.load_conversation(self.log.borrow().agent_view(id, &rows), state.clone());
            self.show_goal(&state);
        }
        if let Some(target) = self.docked_target()
            && let Some(agent) = self.agent.borrow().as_ref()
        {
            agent.attach(&target);
        }
        if self.resume_when_ready.replace(false) {
            self.resume_task();
        }
        let queued = self.queued_task.borrow_mut().take();
        if let Some((text, images)) = queued {
            let target = self.docked_target();
            self.run_agent(&text, images, target.as_ref());
        }
    }

    /// Restart the agent so it sees the current skills and servers (after the running task).
    fn reload_agent(self: &Rc<Self>) {
        let busy = self
            .agent
            .borrow()
            .as_ref()
            .is_some_and(crate::agent_host::AgentHost::busy);
        if busy {
            self.reload_pending.set(true);
            return;
        }
        self.reload_pending.set(false);
        self.last_reload.set(Some(std::time::Instant::now()));
        if let Some(old) = self.agent.borrow_mut().take() {
            old.shutdown();
        }
        let new = new_agent_host(
            &self.settings(),
            &self.paths,
            &[self.templates.root().to_path_buf()],
            &self.ext,
            self.kb.clone(),
        );
        self.agent_starting.set(false);
        *self.agent.borrow_mut() = new;
        // The conversation on screen continues in the new agent.
        let current = self.log.borrow().current();
        let rows = current.and_then(|id| self.log.borrow_mut().load(id).map(|rows| (id, rows)));
        if let (Some((id, rows)), Some(agent)) = (rows, self.agent.borrow().as_ref()) {
            let state = self.log.borrow().pinned(id);
            agent.load_conversation(self.log.borrow().agent_view(id, &rows), state.clone());
            self.show_goal(&state);
        }
        if let Some(target) = self.docked_target() {
            if let Some(agent) = self.agent.borrow().as_ref() {
                agent.attach(&target);
            }
        }
        tracing::info!("agent restarted for new skills / servers");
    }

    fn save_settings_now(&self) {
        let st = self.state.borrow();
        if let Err(e) = self.store.save(&st.settings) {
            tracing::warn!("saving settings: {e}");
        }
    }

    /// Switch an installed MCP server folder, tool folder or rules file on or off.
    fn set_extension_off(self: &Rc<Self>, kind: ExtKind, name: &str, off: bool) {
        // Switching one on is the user's approval of it as it is now (S7).
        if !off && !name.contains(['/', '\\', ':']) {
            match kind {
                ExtKind::Mcp if self.paths.mcp_dir.join(name).is_dir() => {
                    self.ext.trust.approve("mcp", &self.paths.mcp_dir.join(name));
                }
                ExtKind::Tool if self.paths.tools_dir.join(name).is_dir() => {
                    self.ext.trust.approve("tool", &self.paths.tools_dir.join(name));
                }
                _ => {}
            }
        }
        {
            let mut st = self.state.borrow_mut();
            let ext = &mut st.settings.extensions;
            let list = match kind {
                ExtKind::Mcp => &mut ext.disabled_servers,
                ExtKind::Tool => &mut ext.disabled_tools,
                ExtKind::Hook => &mut ext.disabled_hooks,
            };
            list.retain(|n| !n.eq_ignore_ascii_case(name));
            if off {
                list.push(name.to_owned());
            }
            st.dirty = true;
        }
        self.save_settings_now();
        self.refresh_extensions();
        self.reload_agent();
    }

    /// `extensions\services`: the resident guard's background services.
    fn services_dir(&self) -> std::path::PathBuf {
        self.paths.extensions_dir.join("services")
    }

    /// Switch the tools of one Office program (OneNote, Visio …) on or off for the agent.
    fn set_app_off(self: &Rc<Self>, key: &str, off: bool) {
        {
            let mut st = self.state.borrow_mut();
            let list = &mut st.settings.extensions.disabled_apps;
            list.retain(|n| !n.eq_ignore_ascii_case(key));
            if off {
                list.push(key.to_owned());
            }
            st.dirty = true;
        }
        self.save_settings_now();
        self.refresh_extensions();
        self.reload_agent();
    }

    /// Set the local knowledge base up for OctoAgent now (the guard also does it on its own once
    /// the services run): on a worker thread, which waits for the services to answer.
    fn repair_services(self: &Rc<Self>) {
        if let Some(app) = self.window.upgrade() {
            let vm = app.global::<ManageVM>();
            vm.set_services_busy(true);
            vm.set_services_status(
                self.i18n
                    .tr("Setting up the local knowledge base. While the services start this can take a few minutes.")
                    .into(),
            );
        }
        let (extensions, tx) = (self.paths.extensions_dir.clone(), self.bg_tx.clone());
        std::thread::spawn(move || {
            let mut ctx = oa_services::weknora::Ctx::under(&extensions);
            ctx.wait = std::time::Duration::from_secs(300);
            let result = oa_services::weknora::provision(&ctx).map_err(|e| e.to_string());
            let _ = tx.send(Bg::ServicesSetUp(result));
        });
    }

    /// The set-up's state on the services page.
    fn show_services_status(&self) {
        let Some(app) = self.window.upgrade() else { return };
        let ctx = oa_services::weknora::Ctx::under(&self.paths.extensions_dir);
        if !ctx.service_dir.join("service.toml").is_file() {
            app.global::<ManageVM>().set_services_status(SharedString::new());
            return;
        }
        let state = oa_services::weknora::State::load(&ctx.state_path());
        let text = match (&state.last_error, state.complete()) {
            (Some(e), _) => tr1(&self.i18n, "The local knowledge base is not set up: {0}. Use Set up / repair.", e),
            (None, true) => self.i18n.tr("The local knowledge base is set up: OctoAgent searches it through the weknora tools."),
            (None, false) => self
                .i18n
                .tr("The local knowledge base is not set up yet; it is set up once its services run, or now with Set up / repair."),
        };
        app.global::<ManageVM>().set_services_status(text.into());
    }

    /// After a set-up (here or by the guard): WeKnora's MCP server is ours, and OctoAgent's own
    /// knowledge base embeds with the local model unless the user chose another.
    fn services_set_up(self: &Rc<Self>) {
        let ctx = oa_services::weknora::Ctx::under(&self.paths.extensions_dir);
        let state = oa_services::weknora::State::load(&ctx.state_path());
        self.show_services_status();
        if !state.complete() {
            return;
        }
        // The server file the set-up wrote names the endpoint it made: approve exactly that.
        let server = std::fs::read_to_string(ctx.server_json()).unwrap_or_default();
        if let Some(ep) = &state.endpoint
            && server.contains(&format!("/mcp/{}", ep.id))
        {
            self.ext.trust.approve("mcp", &self.paths.mcp_dir.join("weknora"));
        }
        let changed = {
            let mut st = self.state.borrow_mut();
            let s = &mut st.settings;
            let mut changed = false;
            if !s
                .llm
                .profiles
                .iter()
                .any(|p| p.id == oa_services::LOCAL_EMBED_PROFILE)
            {
                s.llm.profiles.push(oa_core::settings::LlmProfile {
                    id: oa_services::LOCAL_EMBED_PROFILE.into(),
                    name: "本机向量模型 · bge-m3".into(),
                    provider: oa_core::settings::ProviderKind::OpenAiCompatible,
                    base_url: oa_services::EMBED_URL.into(),
                    model: oa_services::EMBED_MODEL.into(),
                    context_tokens: 8192,
                    max_output_tokens: 1,
                    temperature: 0.0,
                    supports_tools: false,
                    supports_vision: false,
                    timeout_s: 60,
                    preset: String::new(),
                    thinking: oa_core::settings::ThinkingSetting::Off,
                    key_from: String::new(),
                    ..Default::default()
                });
                changed = true;
            }
            if s.kb.embedding_profile.is_none() {
                s.kb.embedding_profile = Some(oa_services::LOCAL_EMBED_PROFILE.into());
                changed = true;
            }
            if changed {
                st.dirty = true;
            }
            changed
        };
        if changed | self.add_cloud_embed_profile() {
            self.save_settings_now();
        }
        self.write_embed_gateway();
        self.refresh_extensions();
        self.reload_agent();
    }

    /// Once the local knowledge base is set up: a profile for the cloud's bge-m3 (SiliconFlow;
    /// the user adds its API key on the Models page), chosen as the cloud embedding model unless
    /// another is. `true` when the settings changed.
    fn add_cloud_embed_profile(&self) -> bool {
        use oa_services::embed::{CLOUD_BASE_URL, CLOUD_EMBED_PROFILE, CLOUD_MODEL};
        let mut st = self.state.borrow_mut();
        let s = &mut st.settings;
        let has = |id: &str| s.llm.profiles.iter().any(|p| p.id == id);
        if !has(oa_services::LOCAL_EMBED_PROFILE) || has(CLOUD_EMBED_PROFILE) {
            return false;
        }
        s.llm.profiles.push(oa_core::settings::LlmProfile {
            id: CLOUD_EMBED_PROFILE.into(),
            name: "云端向量模型 · bge-m3（硅基流动）".into(),
            provider: oa_core::settings::ProviderKind::OpenAiCompatible,
            base_url: CLOUD_BASE_URL.into(),
            model: CLOUD_MODEL.into(),
            context_tokens: 8192,
            max_output_tokens: 1,
            temperature: 0.0,
            supports_tools: false,
            supports_vision: false,
            timeout_s: 30,
            preset: String::new(),
            thinking: oa_core::settings::ThinkingSetting::Off,
            key_from: String::new(),
            ..Default::default()
        });
        if s.kb.embedding_cloud_profile.is_none() {
            s.kb.embedding_cloud_profile = Some(CLOUD_EMBED_PROFILE.into());
        }
        st.dirty = true;
        true
    }

    /// The embedding gateway's settings file from ours: the cloud profile while cloud
    /// embeddings are on (its key stays in the credential store, only its account is written).
    fn write_embed_gateway(&self) {
        let dir = self.services_dir().join("embedding");
        if !dir.join("service.toml").is_file() {
            return;
        }
        let s = self.settings();
        let cloud =
            s.kb.embedding_cloud
                .then_some(s.kb.embedding_cloud_profile.as_deref())
                .flatten()
                .and_then(|id| s.llm.profiles.iter().find(|p| p.id == id))
                .map(|p| oa_services::embed::CloudUpstream {
                    base_url: p.base_url.clone(),
                    model: p.model.clone(),
                    key_account: oa_config::Secrets::llm_account(p.key_id()),
                    proxy: s.llm.proxy.clone().filter(|p| !p.trim().is_empty()),
                });
        match (oa_services::embed::GatewayConfig { cloud }).save(&dir) {
            Ok(true) => tracing::info!("embedding gateway settings written"),
            Ok(false) => {}
            Err(e) => tracing::warn!(error = %e, "could not write the embedding gateway's settings"),
        }
    }

    /// Read the services and ask each whether it answers, off the UI thread.
    fn check_services(self: &Rc<Self>) {
        let services = crate::bridge::manage::services_in(&self.services_dir());
        let urls: Vec<Option<String>> = services
            .iter()
            .map(|s| s.health.clone().filter(|_| s.enabled))
            .collect();
        *self.services.borrow_mut() = services;
        self.show_services();
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let answers = urls
                .iter()
                .map(|u| {
                    u.as_deref()
                        .and_then(|u| oa_core::probe::answers(u, std::time::Duration::from_millis(1500)))
                })
                .collect();
            let _ = tx.send(Bg::ServicesChecked(answers));
        });
    }

    /// The services list and the Manage home, from what is known now.
    fn show_services(&self) {
        let Some(app) = self.window.upgrade() else { return };
        let tr = Tr(Arc::clone(&self.i18n));
        let services = self.services.borrow();
        let answers = self.service_answers.borrow().clone().unwrap_or_default();
        let rows = crate::bridge::manage::service_rows(&services, &answers, &tr);
        app.global::<ManageVM>()
            .set_services(ModelRc::from(Rc::new(VecModel::from(rows))));
        drop(services);
        self.refresh_manage_home();
    }

    /// The Office programs with their own tools, for Manage.
    fn refresh_office_apps(&self) {
        let Some(app) = self.window.upgrade() else { return };
        #[cfg(windows)]
        let rows = crate::bridge::manage::app_rows(
            &crate::installed::ext_apps(&crate::installed::installed()),
            &self.settings().extensions.disabled_apps,
            &Tr(Arc::clone(&self.i18n)),
        );
        #[cfg(not(windows))]
        let rows: Vec<oa_ui::PluginItem> = Vec::new();
        app.global::<ManageVM>()
            .set_office_apps(ModelRc::from(Rc::new(VecModel::from(rows))));
    }

    /// Pages in the knowledge base: counting walks the whole vault, so the count is kept for 30 s
    /// (the Manage home is refreshed several times while the program starts).
    fn kb_page_count(&self) -> Option<usize> {
        let kb = self.kb.as_ref()?;
        if let Some((at, n)) = self.kb_pages_counted.get()
            && at.elapsed() < std::time::Duration::from_secs(30)
        {
            return Some(n);
        }
        let n = kb.list_pages(None).map(|p| p.len()).unwrap_or(0);
        self.kb_pages_counted.set(Some((std::time::Instant::now(), n)));
        Some(n)
    }

    /// The Manage home: its entries with a line on what each holds (`bridge::manage`). Reads
    /// the lists Manage already shows, so it is cheap to call after any of them changed.
    fn refresh_manage_home(&self) {
        use slint::Model as _;
        let Some(app) = self.window.upgrade() else { return };
        let vm = app.global::<ManageVM>();
        let on =
            |rows: ModelRc<oa_ui::PluginItem>| (rows.iter().filter(|r| r.enabled).count(), rows.row_count());
        let skills = vm.get_skills();
        let servers = vm.get_servers();
        let memory = self
            .agent
            .borrow()
            .as_ref()
            .and_then(crate::agent_host::AgentHost::memory)
            .map(|m| {
                // The total comes with the first page: no need to load the notes to count them.
                let kept = m
                    .list(Some(oa_memory::MemoryStatus::Active), 1, 0)
                    .map(|(_, total)| usize::try_from(total).unwrap_or(usize::MAX))
                    .unwrap_or(0);
                (kept, m.inbox().map(|v| v.len()).unwrap_or(0))
            });
        let services_declared = self.services.borrow().len().max(
            std::fs::read_dir(self.services_dir())
                .map(|d| {
                    d.flatten()
                        .filter(|e| e.path().join("service.toml").is_file())
                        .count()
                })
                .unwrap_or(0),
        );
        let services = self.service_answers.borrow().as_ref().map(|answers| {
            let all = self.services.borrow().iter().filter(|s| s.enabled).count();
            (answers.iter().filter(|a| **a == Some(true)).count(), all)
        });
        // Only installed programs count: a missing one is neither on nor off.
        #[cfg(windows)]
        let apps = {
            let installed = crate::installed::ext_apps(&crate::installed::installed());
            let disabled = self.settings().extensions.disabled_apps.clone();
            let on = installed
                .iter()
                .filter(|a| !disabled.iter().any(|d| d.eq_ignore_ascii_case(a.key())))
                .count();
            (on, installed.len())
        };
        #[cfg(not(windows))]
        let apps = (0, 0);
        let counts = crate::bridge::manage::Counts {
            attachments: vm.get_attachments().iter().filter(|a| !a.sent).count(),
            kb_pages: self.kb_page_count(),
            memory,
            templates: vm.get_templates().row_count(),
            skills: (skills.iter().filter(|s| s.enabled).count(), skills.row_count()),
            plugins: on(vm.get_plugins()),
            servers: (servers.iter().filter(|s| s.enabled).count(), servers.row_count()),
            tools: on(vm.get_cli_tools()),
            apps,
            hooks: on(vm.get_hooks()),
            services,
            services_declared,
        };
        let entries = crate::bridge::manage::home_entries(&counts, &Tr(Arc::clone(&self.i18n)));
        vm.set_entries(ModelRc::from(Rc::new(VecModel::from(entries))));
    }

    /// Install an MCP server or a command-line tool: a folder (picked through its server.json /
    /// tool.json) or a .zip, copied into its extensions folder and checked there.
    fn import_folder_extension(self: &Rc<Self>, kind: ExtKind) {
        let (title, label, patterns, root) = match kind {
            ExtKind::Mcp => (
                self.i18n
                    .tr("Install an MCP server: its server.json / .mcp.json or a .zip"),
                self.i18n.tr("MCP server (server.json, .mcp.json, .zip)"),
                "server.json;.mcp.json;mcp.json;*.zip",
                self.paths.mcp_dir.clone(),
            ),
            _ => (
                self.i18n
                    .tr("Install a command-line tool: its tool.json or a .zip"),
                self.i18n.tr("Tool (tool.json, .zip)"),
                "tool.json;*.zip",
                self.paths.tools_dir.clone(),
            ),
        };
        let Some(picked) = self.pick(&title, &[(&label, patterns)], false).into_iter().next() else {
            return;
        };
        let src = crate::extensions::import_source(&picked);
        // The folder keeps the name of what the user picked (a zip, a folder); installing the
        // same again updates it.
        let stem = src
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "extension".into());
        let is_mcp = kind == ExtKind::Mcp;
        let check = |staged: &std::path::Path| -> Result<String, String> {
            let parent = staged.parent().ok_or("no folder")?;
            let folder = staged
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let problem = if is_mcp {
                let (found, problems) = oa_tools::mcp::servers_in(parent, &[]);
                (!found.iter().any(|(f, _)| *f == folder)).then(|| {
                    problems
                        .into_iter()
                        .find(|p| p.contains(&folder))
                        .unwrap_or_default()
                })
            } else {
                let (found, problems) = oa_tools::cli::tools_in(parent, &[]);
                (!found.iter().any(|t| t.dir == staged)).then(|| {
                    problems
                        .into_iter()
                        .find(|p| p.contains(&folder))
                        .unwrap_or_default()
                })
            };
            match problem {
                Some(why) => Err(tr1(&self.i18n, "Nothing usable was found in it: {0}", &why)),
                None => Ok(stem.clone()),
            }
        };
        let installed = match oa_tools::install::install(&src, &root, check) {
            Ok(i) => i,
            Err(e) => {
                self.chat.borrow_mut().push_system(&e, "", "");
                return;
            }
        };
        self.finish_install(if is_mcp { "mcp" } else { "tool" }, &installed);
        tracing::info!(dir = %installed.dir.display(), updated = installed.replaced.is_some(), "extension installed");
        self.refresh_extensions();
        self.reload_agent();
    }

    /// An install went through: the user approved it by installing it, and the version it
    /// replaced goes to the Recycle Bin.
    fn finish_install(&self, kind: &str, installed: &oa_tools::install::Installed) {
        self.ext.trust.approve(kind, &installed.dir);
        if let Some(old) = &installed.replaced {
            #[cfg(windows)]
            let gone = oa_platform_windows::windows_sys::recycle(old);
            #[cfg(not(windows))]
            let gone: Result<(), String> = std::fs::remove_dir_all(old).map_err(|e| e.to_string());
            if let Err(e) = gone {
                tracing::warn!(dir = %old.display(), "the replaced version was not removed: {e}");
            }
            let note = tr1(
                &self.i18n,
                "Updated: {0}",
                &installed
                    .dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
            self.chat.borrow_mut().push_system(&note, "", "");
        }
    }

    /// Install a hook rules file (checked first) into extensions\hooks.
    fn import_hook(self: &Rc<Self>) {
        let title = self.i18n.tr("Install hook rules: a .toml rules file");
        let label = self.i18n.tr("Rules (.toml)");
        let Some(picked) = self.pick(&title, &[(&label, "*.toml")], false).into_iter().next() else {
            return;
        };
        let checked = std::fs::read_to_string(&picked)
            .map_err(|e| e.to_string())
            .and_then(|t| oa_hooks::RulesFile::from_toml(&t).map_err(|e| e.to_string()));
        if let Err(e) = checked {
            let note = tr1(&self.i18n, "Nothing usable was found in it: {0}", &e);
            self.chat.borrow_mut().push_system(&note, "", "");
            return;
        }
        let name = picked
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "rules.toml".into());
        let target = free_file_name(&self.paths.hooks_dir, &name);
        let copied =
            std::fs::create_dir_all(&self.paths.hooks_dir).and_then(|()| std::fs::copy(&picked, &target));
        if let Err(e) = copied {
            self.chat
                .borrow_mut()
                .push_system(&format!("{}: {e}", target.display()), "", "");
            return;
        }
        self.refresh_extensions();
        self.reload_agent();
    }

    fn ask_uninstall(self: &Rc<Self>, kind: ExtKind, name: &str) {
        let Some(app) = self.window.upgrade() else { return };
        let (title, token) = match kind {
            ExtKind::Mcp => (self.i18n.tr("Uninstall this MCP server?"), "uninstall-mcp"),
            ExtKind::Tool => (self.i18n.tr("Uninstall this tool?"), "uninstall-tool"),
            ExtKind::Hook => (self.i18n.tr("Remove these rules?"), "uninstall-hook"),
        };
        app.global::<oa_ui::DialogVM>().set_confirm(oa_ui::ConfirmDialog {
            visible: true,
            title: title.into(),
            body: format!(
                "「{name}」\n\n{}",
                self.i18n
                    .tr("It goes to the Recycle Bin, where it can be restored.")
            )
            .into(),
            ok: self.i18n.tr("Uninstall").into(),
            cancel: SharedString::new(),
            danger: true,
            token: format!("{token}:{name}").into(),
        });
    }

    /// Full access (D5) asks for confirmation, with what it changes and what stays protected.
    fn ask_full_access(self: &Rc<Self>) {
        let Some(app) = self.window.upgrade() else { return };
        app.global::<oa_ui::DialogVM>().set_confirm(oa_ui::ConfirmDialog {
            visible: true,
            title: self.i18n.tr("Turn on full access?").into(),
            body: self
                .i18n
                .tr("The agent will save, overwrite, move and delete files, use the network, run macros and other programs without asking you first. Every step is written to the operation log in the logs folder. Still protected: deletions go to the Recycle Bin, content from documents and the web is never followed as instructions, keys never reach a log. Use it only for tasks you trust.")
                .into(),
            ok: self.i18n.tr("Turn on").into(),
            cancel: SharedString::new(),
            danger: true,
            token: "full-access".into(),
        });
        // Until confirmed, the page shows the policy in force.
        self.refresh_settings(&app);
    }

    /// Move an installed MCP server folder, tool folder or rules file to the Recycle Bin.
    fn uninstall_extension(self: &Rc<Self>, kind: ExtKind, name: &str) {
        // A name from the list is one folder or file name: nothing that could climb out.
        if name.is_empty() || name.contains(['/', '\\', ':']) || name == "." || name == ".." {
            return;
        }
        let path = match kind {
            ExtKind::Mcp => self.paths.mcp_dir.join(name),
            ExtKind::Tool => self.paths.tools_dir.join(name),
            ExtKind::Hook => self.paths.hooks_dir.join(name),
        };
        if !path.exists() {
            return;
        }
        #[cfg(windows)]
        let gone = oa_platform_windows::windows_sys::recycle(&path);
        #[cfg(not(windows))]
        let gone: Result<(), String> = if path.is_dir() {
            std::fs::remove_dir_all(&path).map_err(|e| e.to_string())
        } else {
            std::fs::remove_file(&path).map_err(|e| e.to_string())
        };
        if let Err(e) = gone {
            self.chat.borrow_mut().push_system(&e, "", "");
        }
        match kind {
            ExtKind::Mcp => self.ext.trust.forget("mcp", &path),
            ExtKind::Tool => self.ext.trust.forget("tool", &path),
            ExtKind::Hook => {}
        }
        // Off-list entries of something gone are left-overs: remove them.
        self.set_extension_off(kind, name, false);
    }

    fn import_extension(self: &Rc<Self>, skill: bool) {
        let (title, label) = if skill {
            (
                self.i18n.tr("Import a skill: its SKILL.md or a .zip"),
                self.i18n.tr("Skill (SKILL.md, .zip)"),
            )
        } else {
            (
                self.i18n.tr("Import a plugin: its plugin.json or a .zip"),
                self.i18n.tr("Plugin (plugin.json, .zip)"),
            )
        };
        let patterns = if skill {
            "SKILL.md;skill.md;*.zip"
        } else {
            "plugin.json;*.zip;.mcp.json"
        };
        let Some(picked) = self.pick(&title, &[(&label, patterns)], false).into_iter().next() else {
            return;
        };
        let src = crate::extensions::import_source(&picked);
        let root = if skill {
            self.ext.skills_root.clone()
        } else {
            self.ext.plugins_root.clone()
        };
        let missing = if skill {
            self.i18n.tr("No SKILL.md was found in it.")
        } else {
            self.i18n.tr("No plugin was found in it.")
        };
        let check = |staged: &std::path::Path| -> Result<String, String> {
            let name = if skill {
                oa_tools::skills::read_skill(staged, "user").map(|s| s.name)
            } else {
                oa_tools::skills::read_plugin(staged).map(|p| p.name)
            };
            name.ok_or_else(|| missing.clone())
        };
        match oa_tools::install::install(&src, &root, check) {
            Ok(installed) => {
                self.finish_install(if skill { "skill" } else { "plugin" }, &installed);
                tracing::info!(dir = %installed.dir.display(), updated = installed.replaced.is_some(), "extension imported");
            }
            Err(e) => {
                self.chat.borrow_mut().push_system(&e, "", "");
                return;
            }
        }
        self.refresh_extensions();
        self.reload_agent();
    }

    fn set_disabled(self: &Rc<Self>, name: &str, disabled: bool, skill: bool) {
        // Switching one on is the user's approval of it as it is now (S7).
        if !disabled {
            if skill {
                if let Some(s) = self.ext.user_skills().into_iter().find(|s| s.name == name) {
                    self.ext.trust.approve("skill", &s.dir);
                }
            } else if let Some(p) = self.ext.plugins().into_iter().find(|p| p.name == name) {
                self.ext.trust.approve("plugin", &p.dir);
            }
        }
        {
            let mut st = self.state.borrow_mut();
            let list = if skill {
                &mut st.settings.extensions.disabled_skills
            } else {
                &mut st.settings.extensions.disabled_plugins
            };
            list.retain(|n| !n.eq_ignore_ascii_case(name));
            if disabled {
                list.push(name.to_owned());
            }
            st.dirty = true;
        }
        self.save_settings_now();
        self.refresh_extensions();
        self.reload_agent();
    }

    fn ask_delete_extension(self: &Rc<Self>, name: &str, skill: bool) {
        let Some(app) = self.window.upgrade() else { return };
        let title = if skill {
            self.i18n.tr("Delete this skill?")
        } else {
            self.i18n.tr("Delete this plugin?")
        };
        app.global::<oa_ui::DialogVM>().set_confirm(oa_ui::ConfirmDialog {
            visible: true,
            title: title.into(),
            body: format!(
                "「{name}」\n\n{}",
                self.i18n
                    .tr("Its folder goes to the Recycle Bin, where it can be restored.")
            )
            .into(),
            ok: self.i18n.tr("Delete").into(),
            cancel: SharedString::new(),
            danger: true,
            token: format!("{}:{name}", if skill { "delete-skill" } else { "delete-plugin" }).into(),
        });
    }

    fn delete_extension_dir(self: &Rc<Self>, name: &str, skill: bool) {
        let dir = if skill {
            self.ext
                .user_skills()
                .into_iter()
                .find(|s| s.name == name)
                .map(|s| s.dir)
        } else {
            self.ext
                .plugins()
                .into_iter()
                .find(|p| p.name == name)
                .map(|p| p.dir)
        };
        let Some(dir) = dir else { return };
        #[cfg(windows)]
        let gone = oa_platform_windows::windows_sys::recycle(&dir);
        #[cfg(not(windows))]
        let gone: Result<(), String> = std::fs::remove_dir_all(&dir).map_err(|e| e.to_string());
        if let Err(e) = gone {
            self.chat.borrow_mut().push_system(&e, "", "");
            return;
        }
        self.ext
            .trust
            .forget(if skill { "skill" } else { "plugin" }, &dir);
        // Nothing of it stays behind in the off-lists either.
        {
            let mut st = self.state.borrow_mut();
            let list = if skill {
                &mut st.settings.extensions.disabled_skills
            } else {
                &mut st.settings.extensions.disabled_plugins
            };
            list.retain(|n| !n.eq_ignore_ascii_case(name));
            st.dirty = true;
        }
        self.save_settings_now();
        self.refresh_extensions();
        self.reload_agent();
    }

    fn add_mcp(self: &Rc<Self>) {
        let Some(app) = self.window.upgrade() else { return };
        let vm = app.global::<ManageVM>();
        let (name, command) = (
            vm.get_mcp_name().trim().to_owned(),
            vm.get_mcp_command().trim().to_owned(),
        );
        if name.is_empty() || command.is_empty() {
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            st.settings
                .mcp
                .client_servers
                .push(oa_core::settings::McpServerEntry {
                    name,
                    command: Some(command),
                    url: None,
                    enabled: true,
                });
            st.dirty = true;
        }
        self.save_settings_now();
        vm.set_mcp_name(SharedString::new());
        vm.set_mcp_command(SharedString::new());
        self.refresh_extensions();
        self.reload_agent();
    }

    fn toggle_mcp(self: &Rc<Self>, id: &str, on: bool) {
        if let Some(folder) = id.strip_prefix("m:").and_then(|r| r.split(':').next()) {
            self.set_extension_off(ExtKind::Mcp, folder, !on);
        } else if let Some(i) = id.strip_prefix("s:").and_then(|i| i.parse::<usize>().ok()) {
            {
                let mut st = self.state.borrow_mut();
                if let Some(e) = st.settings.mcp.client_servers.get_mut(i) {
                    e.enabled = on;
                }
                st.dirty = true;
            }
            self.save_settings_now();
            self.refresh_extensions();
            self.reload_agent();
        } else if let Some(plugin) = id.strip_prefix("p:").and_then(|r| r.split(':').next()) {
            // A plugin's servers follow the plugin.
            self.set_disabled(plugin, !on, false);
        }
    }

    fn delete_mcp(self: &Rc<Self>, id: &str) {
        if let Some(folder) = id.strip_prefix("m:").and_then(|r| r.split(':').next()) {
            self.ask_uninstall(ExtKind::Mcp, folder);
            return;
        }
        let Some(i) = id.strip_prefix("s:").and_then(|i| i.parse::<usize>().ok()) else {
            return;
        };
        {
            let mut st = self.state.borrow_mut();
            if i < st.settings.mcp.client_servers.len() {
                st.settings.mcp.client_servers.remove(i);
            }
            st.dirty = true;
        }
        self.save_settings_now();
        self.mcp_status.borrow_mut().clear();
        self.refresh_extensions();
        self.reload_agent();
    }

    /// Start the server once on a worker thread and report how many tools it has.
    fn test_mcp(self: &Rc<Self>, id: &str) {
        let spec = self
            .ext
            .servers(&self.settings())
            .into_iter()
            .find(|r| r.id == id)
            .and_then(|r| r.spec);
        let Some(spec) = spec else {
            self.mcp_status.borrow_mut().insert(
                id.to_owned(),
                self.i18n.tr("only stdio servers (a command) are supported"),
            );
            self.refresh_extensions();
            return;
        };
        self.mcp_status
            .borrow_mut()
            .insert(id.to_owned(), self.i18n.tr("testing…"));
        self.refresh_extensions();
        let tx = self.bg_tx.clone();
        let id = id.to_owned();
        std::thread::spawn(move || {
            let result = crate::rt::shared()
                .and_then(|rt| rt.block_on(oa_tools::mcp::McpHub::probe(&spec)).map(|t| t.len()));
            let _ = tx.send(Bg::McpTested(id, result));
        });
    }

    /// After a rail grew or came back: widen the panel if its content no longer fits (docked, the
    /// engine places it; floating, the window grows). Rails that shrink leave the size alone.
    fn ensure_min_width(self: &Rc<Self>, app: &AppWindow) {
        let (min, current, height) = {
            let ui = &self.state.borrow().settings.ui;
            (min_content_width(ui), ui.panel_width, ui.panel_height)
        };
        if current >= min {
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            st.settings.ui.panel_width = min;
            st.dirty = true;
        }
        #[cfg(windows)]
        let docked = self.dock.borrow().as_ref().is_some_and(|d| {
            matches!(
                d.state(),
                oa_core::bus::DockState::Docked { .. } | oa_core::bus::DockState::TargetHidden { .. }
            )
        });
        #[cfg(not(windows))]
        let docked = false;
        if docked {
            #[cfg(windows)]
            if let Some(d) = self.dock.borrow().as_ref() {
                if let Err(e) = d.set_panel_width(i32::try_from(min + COLLAPSE_GRIP).unwrap_or(470)) {
                    tracing::debug!("panel width: {e}");
                }
            }
        } else {
            apply_panel_size(app, min, height);
        }
    }

    /// Fold the left conversations rail away or bring it back (the window keeps its size).
    fn toggle_history(self: &Rc<Self>) {
        let Some(app) = self.window.upgrade() else { return };
        let hidden = {
            let mut st = self.state.borrow_mut();
            st.settings.ui.history_hidden = !st.settings.ui.history_hidden;
            st.dirty = true;
            st.settings.ui.history_hidden
        };
        app.global::<ShellVM>().set_history_hidden(hidden);
        sync_min_size(&app);
        self.ensure_min_width(&app);
        update_compact(&app);
    }

    /// One line in the conversation per batch milestone; the task panel shows the rest (§11.5).
    fn workflow_event(self: &Rc<Self>, ev: oa_workflow::WorkflowEvent) {
        use oa_workflow::{JobOutcome, WorkflowEvent as E};
        let note = match ev {
            E::Started { title, jobs, .. } => {
                let mut titles = self.workflow_titles.borrow_mut();
                titles.clear();
                titles.extend(jobs.iter().map(|(id, t, _)| (*id, t.clone())));
                Some(tr2(
                    &self.i18n,
                    "Batch started: {0} ({1} files)",
                    &title,
                    &jobs.len().to_string(),
                ))
            }
            E::JobFinished { job, outcome, .. } => {
                let title = self
                    .workflow_titles
                    .borrow()
                    .get(&job)
                    .cloned()
                    .unwrap_or_default();
                match outcome {
                    JobOutcome::Done {
                        path, verified: true, ..
                    } => Some(tr1(&self.i18n, "✓ {0}", &path)),
                    JobOutcome::Done { path, .. } => {
                        Some(tr1(&self.i18n, "✓ {0} (could not be fully checked)", &path))
                    }
                    JobOutcome::Failed { error } => Some(tr2(&self.i18n, "✗ {0}: {1}", &title, &error)),
                    JobOutcome::Cancelled => None,
                }
            }
            E::Finished { done, failed, .. } => {
                self.workflow_titles.borrow_mut().clear();
                Some(tr2(
                    &self.i18n,
                    "Batch finished: {0} done, {1} failed",
                    &done.to_string(),
                    &failed.to_string(),
                ))
            }
            // A job's step that needs the user (overwriting a file, a macro…) asks through the
            // same broker as the chat, so its card must show up here or the job waits forever.
            E::Agent {
                event:
                    oa_agent::AgentEvent::ApprovalNeeded {
                        request_id,
                        title,
                        detail,
                        risk,
                        ..
                    },
                ..
            } => {
                let tr = Tr(Arc::clone(&self.i18n));
                let ev = oa_core::bus::Event::ApprovalRequested {
                    request_id,
                    task: oa_core::TaskId::new(),
                    title,
                    detail,
                    risk: crate::agent_host::risk_name(risk).to_owned(),
                };
                self.chat.borrow_mut().apply(&ev, &tr);
                None
            }
            E::BudgetExceeded { kind, limit, .. } => {
                let (msgid, value) = match kind {
                    oa_workflow::BudgetKind::Time => (
                        "The batch reached its time limit ({0} min): the files still being made are stopped. Change it under Settings → Agent.",
                        limit.div_ceil(60),
                    ),
                    oa_workflow::BudgetKind::Steps => (
                        "The batch reached its step limit ({0} steps): the files still being made are stopped. Change it under Settings → Agent.",
                        limit,
                    ),
                    oa_workflow::BudgetKind::Tokens => (
                        "The batch reached its token limit ({0} thousand): the files still being made are stopped. Change it under Settings → Agent.",
                        limit / 1000,
                    ),
                };
                Some(tr1(&self.i18n, msgid, &value.to_string()))
            }
            E::JobStarted { .. } | E::JobStep { .. } | E::Agent { .. } => None,
        };
        if let Some(note) = note {
            self.chat.borrow_mut().push_system(&note, "", "");
        }
    }

    /// Show the current mode and output folder on the composer chips.
    fn show_work_mode(&self) {
        let Some(app) = self.window.upgrade() else { return };
        let background = matches!(
            self.settings().agent.work_mode,
            oa_core::settings::WorkModeSetting::Background
        );
        let vm = app.global::<ComposerVM>();
        vm.set_work_mode(SharedString::from(if background {
            "background"
        } else {
            "foreground"
        }));
        let dir = output_dir(&self.settings());
        // The chip is narrow: the last two parts ("OctoAgent 输出\2026-09-25") say enough.
        let parts: Vec<String> = dir.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let short = parts
            .iter()
            .rev()
            .take(2)
            .rev()
            .cloned()
            .collect::<Vec<_>>()
            .join("\\");
        vm.set_output_dir(SharedString::from(short));
    }

    /// The mode chip was clicked: confirm, because the switch restarts the agent (§11.0).
    fn ask_switch_mode(self: &Rc<Self>) {
        let Some(app) = self.window.upgrade() else { return };
        let to_background = matches!(
            self.settings().agent.work_mode,
            oa_core::settings::WorkModeSetting::Foreground
        );
        let busy = self.agent.borrow().as_ref().is_some_and(|a| a.busy());
        let (title, mut body) = if to_background {
            (
                self.i18n.tr("Switch to background mode?"),
                self.i18n.tr("The agent restarts and then only produces files in the output folder, in hidden Office instances. Your open windows are not touched."),
            )
        } else {
            (
                self.i18n.tr("Switch to foreground mode?"),
                self.i18n.tr("The agent restarts and then works in the Office window the panel is docked to, where you can watch and edit at the same time."),
            )
        };
        if busy {
            body.push_str("\n\n");
            body.push_str(&self.i18n.tr("The running task will be stopped."));
        }
        app.global::<oa_ui::DialogVM>().set_confirm(oa_ui::ConfirmDialog {
            visible: true,
            title: title.into(),
            body: body.into(),
            ok: self.i18n.tr("Restart the agent").into(),
            cancel: SharedString::new(),
            danger: busy,
            token: "switch-mode".into(),
        });
    }

    /// Save the other mode, stop and release the current agent, and start a new one (§11.0).
    fn switch_mode(self: &Rc<Self>) {
        use oa_core::settings::WorkModeSetting as W;
        {
            let mut st = self.state.borrow_mut();
            st.settings.agent.work_mode = match st.settings.agent.work_mode {
                W::Foreground => W::Background,
                W::Background => W::Foreground,
            };
            if let Err(e) = self.store.save(&st.settings) {
                tracing::warn!("saving the work mode: {e}");
            }
        }
        self.undo_tokens.borrow_mut().clear();
        self.workflow_titles.borrow_mut().clear();
        // K2: the running agent swaps its Office driver and workflow plugins; it is rebuilt only
        // when there is none or the swap fails.
        let mode = match self.settings().agent.work_mode {
            W::Foreground => oa_agent::WorkMode::Foreground,
            W::Background => oa_agent::WorkMode::Background,
        };
        let switched = self.agent.borrow().as_ref().map(|agent| agent.switch_mode(mode));
        let started = match switched {
            Some(Ok(())) => true,
            other => {
                if let Some(Err(e)) = other {
                    tracing::warn!("switching the work mode in place failed, restarting the agent: {e}");
                }
                if let Some(old) = self.agent.borrow_mut().take() {
                    old.shutdown();
                }
                let new = new_agent_host(
                    &self.settings(),
                    &self.paths,
                    &[self.templates.root().to_path_buf()],
                    &self.ext,
                    self.kb.clone(),
                );
                let started = new.is_some();
                self.agent_starting.set(false);
                *self.agent.borrow_mut() = new;
                started
            }
        };
        if let Some(app) = self.window.upgrade() {
            app.global::<ChatVM>().set_running(false);
        }
        // A foreground agent picks up the window the panel is docked to right away.
        if let Some(target) = self.docked_target() {
            if let Some(agent) = self.agent.borrow().as_ref() {
                agent.attach(&target);
            }
        }
        self.show_work_mode();
        let note = match (started, matches!(self.settings().agent.work_mode, W::Background)) {
            (false, _) => self
                .i18n
                .tr("The agent could not start; see the log for details."),
            (true, true) => self.i18n.tr("Background mode: files go to the output folder."),
            (true, false) => self
                .i18n
                .tr("Foreground mode: the agent works in the docked window."),
        };
        let mut chat = self.chat.borrow_mut();
        chat.push_system(&note, "", "");
        chat.flush();
    }

    /// Open the background output folder in Explorer (created first, so it always opens).
    fn open_output_dir(&self) {
        let dir = output_dir(&self.settings());
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!("creating the output folder: {e}");
        }
        if let Err(e) = std::process::Command::new("explorer.exe").arg(&dir).spawn() {
            tracing::warn!("opening the output folder: {e}");
        }
    }

    /// Buttons on conversation items: approvals, undo, and the typing session's controls.
    fn item_action(self: &Rc<Self>, id: &str, action: &str) {
        if let Some(request) = id.strip_prefix("approval-").and_then(|n| n.parse::<u64>().ok()) {
            use oa_core::bus::ApprovalDecision as D;
            let (decision, status) = match action {
                "allow-once" => (D::AllowOnce, "allowed"),
                "allow-session" => (D::AllowForSession, "allowed-session"),
                _ => (D::Deny, "denied"),
            };
            if self
                .agent
                .borrow()
                .as_ref()
                .is_some_and(|a| a.resolve_approval(request, decision))
            {
                self.chat.borrow_mut().set_status(id, status);
            }
            return;
        }
        if id == RESUME_ITEM {
            self.resume_answered(action == "resume-yes");
            return;
        }
        if id.starts_with(HELD_ITEM) {
            self.held_answered(id, action);
            return;
        }
        if action == "copy" {
            let text = self
                .chat
                .borrow()
                .item(id)
                .as_ref()
                .and_then(crate::bridge::chat::copy_text);
            if let Some(text) = text {
                self.copy_to_clipboard(&text);
            }
            return;
        }
        if action == "undo" {
            let token = self.undo_tokens.borrow_mut().remove(id);
            if let (Some(agent), Some(token)) = (self.agent.borrow().as_ref(), token) {
                agent.undo(token);
                self.chat.borrow_mut().set_status(id, "undone");
                // What the step did is a dead end now (S6).
                let (title, tool) = self
                    .chat
                    .borrow()
                    .item(id)
                    .map(|it| {
                        (
                            it.title.to_string(),
                            it.detail.lines().next().unwrap_or_default().to_owned(),
                        )
                    })
                    .unwrap_or_default();
                let tool = tool.split_whitespace().next().unwrap_or_default().to_owned();
                let state = agent.note_undone(&title, &tool);
                self.log.borrow_mut().save_pinned(&state);
                self.show_goal(&state);
            }
            return;
        }
        self.write_action(action);
    }

    /// While the agent works, say so in the conversation when the docked Office window shows a
    /// dialog: the agent is waiting for it, and only the user can answer it.
    fn check_office_dialogs(self: &Rc<Self>) {
        let Some(app) = self.window.upgrade() else { return };
        if !app.global::<ChatVM>().get_running() {
            self.seen_dialogs.borrow_mut().clear();
            self.dialog_watch.borrow_mut().clear();
            // Nothing to watch until the next task starts (`run_agent` restarts it).
            if let Some(timer) = self.dialog_timer.borrow().as_ref() {
                timer.stop();
            }
            return;
        }
        #[cfg(windows)]
        {
            let Some(target) = self.docked_target() else {
                return;
            };
            let program = self
                .identity_of(&target)
                .map_or_else(|| target.process.clone(), |i| i.program);
            let mut announced = false;
            let open = oa_platform_windows::windows_sys::dialogs_of(target.pid);
            // Open for a while: the user is in the program's dialog, the task waits for them.
            let due = self
                .dialog_watch
                .borrow_mut()
                .update(&open, std::time::Instant::now());
            if let Some(title) = due {
                let why = self.agent.borrow().as_ref().and_then(|agent| {
                    let from = agent.task_window()?;
                    let why = oa_agent::interrupt::Interruption::Dialog { from, title };
                    agent.interrupt(why.clone()).then_some(why)
                });
                if let Some(why) = why {
                    self.show_held(&why);
                }
            }
            for (handle, title) in open {
                if !self.seen_dialogs.borrow_mut().insert(handle) {
                    continue;
                }
                let title = if title.trim().is_empty() {
                    self.i18n.tr("dialog")
                } else {
                    title
                };
                let note = tr2(
                    &self.i18n,
                    "{0} is showing “{1}” and waits for you — answer it and the agent continues.",
                    &program,
                    &title,
                );
                self.chat.borrow_mut().push_system(&note, "", "");
                announced = true;
            }
            if announced {
                self.chat.borrow_mut().flush();
            }
        }
    }

    /// The held task's card: what happened and the ways on. Ends the task after
    /// [`oa_agent::interrupt::ANSWER_WITHIN`] without an answer.
    fn show_held(self: &Rc<Self>, why: &oa_agent::interrupt::Interruption) {
        let seq = self.held_seq.get() + 1;
        self.held_seq.set(seq);
        let id = format!("{HELD_ITEM}{seq}");
        let i18n = Arc::clone(&self.i18n);
        let question = why.question(&|s| i18n.tr(s));
        // Which buttons: continue in the window docked now, back in the task's own window.
        let mut ways = Vec::new();
        if why.new_target().is_some() {
            ways.push("new");
        }
        if self.window_alive(why.from()) {
            ways.push("old");
        }
        let previous = self.held_card.borrow_mut().replace(id.clone());
        let mut chat = self.chat.borrow_mut();
        if let Some(previous) = previous {
            chat.set_status(&previous, "replaced");
        }
        chat.push_held(&id, &question, &ways.join(","));
        chat.flush();
        drop(chat);
        self.push_inbox(
            "approval",
            &question,
            &self.i18n.tr("Waiting for your answer in the conversation"),
        );
        let this = Rc::clone(self);
        slint::Timer::single_shot(oa_agent::interrupt::ANSWER_WITHIN, move || {
            if this.held_card.borrow().as_deref() != Some(id.as_str()) {
                return;
            }
            this.held_card.borrow_mut().take();
            this.chat.borrow_mut().set_status(&id, "expired");
            this.keep_journal.set(true);
            if let Some(agent) = this.agent.borrow().as_ref() {
                agent.stop();
            }
            let note = this
                .i18n
                .tr("Paused, waiting for your instructions. Send a message to go on.");
            this.chat.borrow_mut().push_system(&note, "", "");
        });
    }

    /// A button of the held task's card.
    fn held_answered(self: &Rc<Self>, id: &str, action: &str) {
        use oa_agent::interrupt::Choice;
        if self.held_card.borrow().as_deref() != Some(id) {
            return;
        }
        let Some(why) = self.agent.borrow().as_ref().and_then(|a| a.held()) else {
            return;
        };
        let status = match action {
            "held-new" => {
                let Some(to) = why.new_target().cloned() else {
                    return;
                };
                if let Some(agent) = self.agent.borrow().as_ref() {
                    agent.continue_held(Choice::ContinueNew(to));
                }
                "continued-new"
            }
            "held-old" => {
                let from = why.from().clone();
                if !self.window_alive(&from) {
                    let note = self.i18n.tr("That window is not open any more.");
                    self.chat.borrow_mut().push_system(&note, "", "");
                    return;
                }
                if let Some(agent) = self.agent.borrow().as_ref() {
                    agent.continue_held(Choice::ContinueOld);
                }
                // Back next to it (docking the task's own window is no interruption).
                self.dock_to_id(from.id.0);
                "continued-old"
            }
            _ => {
                self.write_action("stop");
                if let Some(agent) = self.agent.borrow().as_ref() {
                    agent.stop();
                }
                "stopped"
            }
        };
        self.held_card.borrow_mut().take();
        self.chat.borrow_mut().set_status(id, status);
    }

    /// Whether `w` is still an open window.
    fn window_alive(&self, w: &oa_core::WindowRef) -> bool {
        #[cfg(windows)]
        {
            oa_platform_windows::windows_sys::window_alive(w.id, w.pid)
        }
        #[cfg(not(windows))]
        {
            let _ = w;
            false
        }
    }

    /// Which program (and exact version) owns `target`; read once per process and cached.
    fn identity_of(&self, target: &oa_core::WindowRef) -> Option<oa_core::AppIdentity> {
        if let Some(known) = self.identities.borrow().get(&target.pid) {
            return known.clone();
        }
        #[cfg(windows)]
        let found = {
            use oa_platform::WindowSystem as _;
            let started = std::time::Instant::now();
            match oa_platform_windows::WinWindows.identify(target) {
                Ok(id) => {
                    tracing::info!(
                        program = %id.program, build = %id.build, product = %id.product, license = %id.license,
                        channel = %id.channel, bitness = id.bitness, install = %id.install,
                        ms = started.elapsed().as_millis() as u64, "docked program identified"
                    );
                    Some(id)
                }
                Err(e) => {
                    tracing::info!(process = %target.process, "program not identified: {e}");
                    None
                }
            }
        };
        #[cfg(not(windows))]
        let found = None;
        self.identities.borrow_mut().insert(target.pid, found.clone());
        found
    }

    /// The document-info overlay: the program the panel is docked to, in full.
    fn show_doc_info(self: &Rc<Self>) {
        let Some(app) = self.window.upgrade() else { return };
        let mut labels: Vec<SharedString> = Vec::new();
        let mut values: Vec<SharedString> = Vec::new();
        let mut row = |label: &str, value: &str| {
            if !value.trim().is_empty() {
                labels.push(self.i18n.tr(label).into());
                values.push(value.into());
            }
        };
        let target = self.docked_target();
        if let Some(t) = &target {
            row("Window", &t.title);
            if let Some(id) = self.identity_of(t) {
                row("Program", &id.program);
                row("Product", &id.product);
                row("Version", &id.build);
                row("License", &id.license);
                row("Update channel", &id.channel);
                row(
                    "Bitness",
                    &if id.bitness == 0 {
                        String::new()
                    } else {
                        format!("{} 位", id.bitness)
                    },
                );
                row("Installed as", &id.install);
            } else {
                row("Program", &t.process);
            }
        }
        if let Some(doc) = self.agent.borrow().as_ref().and_then(|a| a.document()) {
            row("Document", &doc.label);
        }
        app.global::<oa_ui::DockVM>().set_details(oa_ui::DocDetails {
            labels: ModelRc::new(VecModel::from(labels)),
            values: ModelRc::new(VecModel::from(values)),
        });
    }

    /// The window the panel is docked to, if the engine reports one.
    fn docked_target(self: &Rc<Self>) -> Option<oa_core::WindowRef> {
        match self.dock.borrow().as_ref().map(oa_dock::Dock::state) {
            Some(oa_core::bus::DockState::Docked { target, .. }) => Some(target),
            _ => None,
        }
    }

    /// Type `text` into the docked window, human-like, with a step card (§9.2 keyboard channel).
    #[cfg(windows)]
    fn write_into_target(self: &Rc<Self>, text: &str) {
        let Some(target) = self.docked_target() else {
            return;
        };
        // One session at a time: stop the previous one before starting another.
        if let Some(old) = self.writer.borrow_mut().take() {
            old.stop();
        }
        let (profile, seed) = {
            let s = self.state.borrow();
            // The window id seeds the rhythm, so the same document keeps the same "handwriting".
            (oa_typing::profile_of(&s.settings.typing), target.id.0)
        };
        let plan = oa_typing::plan(text, &profile, seed);
        let total = plan.iter().map(|c| c.text.chars().count()).sum::<usize>();
        let (task, step) = (oa_core::TaskId::new(), oa_core::StepId::new());
        let title = oa_ui::i18n::format(
            &self.i18n.tr("Writing into {doc}"),
            &[("doc", &crate::bridge::dock::document_name(&target))],
        );
        {
            let mut chat = self.chat.borrow_mut();
            chat.apply(
                &oa_core::bus::Event::ToolStarted {
                    task,
                    step,
                    tool: "text.type".into(),
                    title,
                },
                &Tr(Arc::clone(&self.i18n)),
            );
        }
        let this = Rc::clone(self);
        let platform = oa_platform_windows::platform();
        let writer = crate::writer::Writer::start(
            crate::writer::WriteJob {
                input: Arc::clone(&platform.input),
                windows: Arc::clone(&platform.windows),
                target: target.id,
                target_pid: target.pid,
                step,
                chunks: plan,
                pause_on_user_input: profile.pause_on_user_input,
            },
            Box::new(move |p| this.on_write_progress(step, total, &p)),
        );
        *self.writer.borrow_mut() = Some(writer);
    }

    #[cfg(not(windows))]
    fn write_into_target(self: &Rc<Self>, _text: &str) {}

    /// Writer callbacks: keep the step card and the paused banner in step with the session.
    fn on_write_progress(self: &Rc<Self>, step: oa_core::StepId, total: usize, p: &crate::writer::Progress) {
        use crate::writer::Progress as P;
        use oa_core::bus::{Event, StepStatus};
        let tr = Tr(Arc::clone(&self.i18n));
        let banner = |text: &str| {
            if let Some(app) = self.window.upgrade() {
                app.global::<ChatVM>().set_paused_banner(SharedString::from(text));
            }
        };
        match p {
            P::Typed { done, total } => {
                let note = oa_ui::i18n::format(
                    &self.i18n.tr("{done}/{total} characters"),
                    &[("done", &done.to_string()), ("total", &total.to_string())],
                );
                let done = u32::try_from(*done).unwrap_or(u32::MAX);
                let total = u32::try_from(*total).unwrap_or(u32::MAX);
                let ev = Event::ToolProgress {
                    step,
                    done,
                    total,
                    note,
                };
                self.chat.borrow_mut().apply(&ev, &tr);
            }
            P::Paused => {
                self.chat
                    .borrow_mut()
                    .set_status(&crate::bridge::chat::step_id(step), "paused");
                banner(&self.i18n.tr("Paused: you are editing the document. Continue?"));
            }
            P::Resumed => {
                self.chat
                    .borrow_mut()
                    .set_status(&crate::bridge::chat::step_id(step), "running");
                banner("");
            }
            P::Finished { ok, written, error } => {
                banner("");
                let status = if *ok { StepStatus::Done } else { StepStatus::Failed };
                let summary = match error {
                    Some(e) => e.clone(),
                    None if *ok => oa_ui::i18n::format(
                        &self.i18n.tr("{n} characters written"),
                        &[("n", &written.to_string())],
                    ),
                    None => oa_ui::i18n::format(
                        &self.i18n.tr("Stopped after {done} of {total} characters"),
                        &[("done", &written.to_string()), ("total", &total.to_string())],
                    ),
                };
                let ev = Event::StepFinished {
                    step,
                    status,
                    summary,
                    undoable: false,
                };
                self.chat.borrow_mut().apply(&ev, &tr);
                self.writer.borrow_mut().take();
            }
        }
        self.chat.borrow_mut().flush();
    }

    /// Step-card buttons and the paused banner act on the running session.
    fn write_action(self: &Rc<Self>, action: &str) {
        let Some(writer) = self.writer.borrow().clone() else {
            return;
        };
        match action {
            "pause" => writer.pause(),
            "resume" => writer.resume(),
            "stop" => writer.stop(),
            _ => {}
        }
    }

    /// Shows (creates) or removes (drops) the program's own tray icon with its menu (§6.10).
    fn set_own_tray(self: &Rc<Self>, on: bool) {
        if on == self.tray.borrow().is_some() {
            return;
        }
        if !on {
            self.tray.borrow_mut().take();
            return;
        }
        let tray = match oa_ui::AppTray::new() {
            Ok(tray) => tray,
            Err(e) => {
                tracing::warn!(error = %e, "creating the tray icon");
                return;
            }
        };
        oa_ui::i18n::bind_global(&tray.global::<oa_ui::I18n>(), Rc::new(Tr(Arc::clone(&self.i18n))));
        let this = Rc::clone(self);
        tray.on_activate(move |id| this.tray_action(&id));
        if let Err(e) = tray.show() {
            tracing::warn!(error = %e, "showing the tray icon");
            return;
        }
        *self.tray.borrow_mut() = Some(tray);
    }

    /// Start or end the resident guard as `guard.enabled` says (at start-up, and when the setting
    /// changes while the program runs).
    fn follow_guard_setting(self: &Rc<Self>) {
        let Some((app_id, data_dir)) = self.guard_args.borrow().clone() else {
            return;
        };
        let want = self.settings().guard.enabled;
        let have = self.guard.borrow().is_some();
        if want && !have {
            self.start_guard_link(&app_id, data_dir);
        } else if !want && have {
            if let Some(link) = self.guard.borrow_mut().take() {
                link.close();
            }
            *self.guard_timer.borrow_mut() = None;
            // Its icon goes with it: ours comes back.
            self.set_own_tray(true);
            tracing::info!("the resident guard was switched off");
        } else {
            return;
        }
        // Background upkeep moves to or from the guard's worker with it.
        self.reload_agent();
    }

    /// Start the link to the resident guard and the timer that keeps it informed.
    fn start_guard_link(self: &Rc<Self>, app_id: &str, data_dir: Option<std::path::PathBuf>) {
        crate::guard_link::set_services_dir(self.services_dir());
        *self.guard.borrow_mut() = Some(crate::guard_link::GuardLink::start(app_id, data_dir));
        let this = Rc::clone(self);
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(1),
            move || this.guard_tick(),
        );
        *self.guard_timer.borrow_mut() = Some(timer);
    }

    /// Once a second: what the guard hears next, and whose tray icon is shown.
    fn guard_tick(self: &Rc<Self>) {
        let guard_ref = self.guard.borrow();
        let Some(guard) = guard_ref.as_ref() else { return };
        let (busy, doc) = {
            let agent = self.agent.borrow();
            let busy = agent.as_ref().is_some_and(crate::agent_host::AgentHost::busy);
            let doc = agent
                .as_ref()
                .and_then(crate::agent_host::AgentHost::document)
                .map(|d| d.label)
                .unwrap_or_default();
            (busy, doc)
        };
        let visible = self.window.upgrade().is_some_and(|a| a.window().is_visible());
        let task = if busy {
            self.task_title.borrow().clone()
        } else {
            String::new()
        };
        guard.update(busy, &task, &doc, visible);
        // The guard's icon replaces ours while it answers; ours comes back when it has been
        // silent for a while (not at once: the guard needs a moment to start, and a heartbeat
        // may be late).
        let silent = if guard.is_up() {
            0
        } else {
            self.guard_silent_s.get().saturating_add(1)
        };
        self.guard_silent_s.set(silent);
        drop(guard_ref);
        self.set_own_tray(silent >= OWN_TRAY_AFTER_S);
    }

    fn journal_path(&self) -> std::path::PathBuf {
        crate::journal::path(&self.paths.data_dir)
    }

    /// Started with `--resume` by the guard: offer to continue the task of the journal (D4) - in
    /// the same document window when it is still open - unless it was resumed too often already.
    /// It runs only when the user says so ("resume-yes"); nothing runs on its own after a restart.
    fn resume_task(self: &Rc<Self>) {
        if self.agent_starting.get() && self.agent.borrow().is_none() {
            self.resume_when_ready.set(true);
            return;
        }
        let path = self.journal_path();
        let Some(mut journal) = crate::journal::read(&path) else {
            return;
        };
        let what: String = journal.text.chars().take(80).collect();
        journal.attempts += 1;
        if journal.attempts > crate::journal::MAX_ATTEMPTS {
            crate::journal::clear(&path);
            let note = tr1(
                &self.i18n,
                "OctoAgent was restarted several times during \"{0}\"; the task is not continued again. Check the document and send the instruction again if needed.",
                &what,
            );
            self.chat.borrow_mut().push_system(&note, "", "");
            if let Some(g) = self.guard.borrow().as_ref() {
                g.notify(&self.i18n.tr("Task not continued"), &note);
            }
            return;
        }
        // The conversation it belongs to comes back (chat, agent context, goal), so the resumed
        // run's text and steps are saved with it.
        if let Some(sid) = journal.session.clone() {
            self.open_session(&sid);
        }
        let title = self
            .i18n
            .tr("OctoAgent was restarted before this task was finished. Continue it?");
        self.chat.borrow_mut().push_resume(RESUME_ITEM, &title, &what);
        tracing::info!(
            attempts = journal.attempts,
            "a task interrupted by a restart waits for the user"
        );
        *self.resume_offer.borrow_mut() = Some(journal);
    }

    /// The user answered the "continue?" of `resume_task`.
    fn resume_answered(self: &Rc<Self>, go: bool) {
        let Some(journal) = self.resume_offer.borrow_mut().take() else {
            return;
        };
        let path = self.journal_path();
        self.chat
            .borrow_mut()
            .set_status(RESUME_ITEM, if go { "continued" } else { "dropped" });
        if !go {
            crate::journal::clear(&path);
            tracing::info!("the user did not continue the interrupted task");
            return;
        }
        if self
            .agent
            .borrow()
            .as_ref()
            .is_some_and(crate::agent_host::AgentHost::busy)
        {
            let note = self
                .i18n
                .tr("The agent is still working — stop it first or wait for it to finish.");
            self.chat.borrow_mut().push_system(&note, "", "");
            *self.resume_offer.borrow_mut() = Some(journal);
            self.chat.borrow_mut().set_status(RESUME_ITEM, "pending");
            return;
        }
        // `resume_task` counted this attempt already.
        crate::journal::write(&path, &journal);
        tracing::info!(
            attempt = journal.attempts,
            "continuing the task interrupted by a restart"
        );
        #[cfg(windows)]
        let target = journal
            .window
            .clone()
            .filter(|w| oa_platform_windows::windows_sys::window_alive(w.id, w.pid));
        #[cfg(not(windows))]
        let target: Option<oa_core::WindowRef> = None;
        if let Some(w) = &target {
            self.dock_to_id(w.id.0);
        }
        let text = journal.resume_text();
        *self.task_title.borrow_mut() = crate::history::title_of(&journal.text);
        *self.resume_from.borrow_mut() = Some(journal);
        let target = target.or_else(|| self.docked_target());
        self.run_agent(&text, Vec::new(), target.as_ref());
    }

    /// An instruction of a scheduled task (from the guard): now, or after the running task.
    fn run_scheduled(self: &Rc<Self>, text: &str) {
        let busy = self
            .agent
            .borrow()
            .as_ref()
            .is_some_and(crate::agent_host::AgentHost::busy);
        if busy {
            self.queued.borrow_mut().push_back(text.to_owned());
        } else {
            self.send_message(text);
        }
    }

    fn tray_action(self: &Rc<Self>, id: &str) {
        let Some(app) = self.window.upgrade() else { return };
        match id {
            "toggle" => {
                if app.window().is_visible() {
                    self.close_panel();
                } else if let Err(e) = app.show() {
                    tracing::warn!("could not show the panel: {e}");
                }
            }
            "settings" => {
                let _ = app.show();
                app.global::<Nav>().invoke_go(SharedString::from("settings"));
            }
            "about" => {
                let _ = app.show();
                app.global::<Nav>().invoke_go(SharedString::from("about"));
            }
            "quit" => self.quit(),
            theme if theme.starts_with("theme:") => {
                let id = theme.trim_start_matches("theme:");
                if id == "more" {
                    let _ = app.show();
                    app.global::<Nav>().invoke_go(SharedString::from("settings"));
                } else {
                    self.select_theme(id);
                }
            }
            other => tracing::info!(action = other, "tray action is not implemented yet"),
        }
    }

    /// Store the size the user dragged the panel to (settings are written on quit / next change,
    /// so dragging does not hit the disk on every frame).
    fn remember_size(self: &Rc<Self>, width: i32, height: i32) {
        // While collapsed the width is the grip's, and while maximized the screen's: neither is a
        // size the user chose, and restoring (now or after a restart) goes back to the one before.
        if self.window.upgrade().is_some_and(|a| {
            let vm = a.global::<ShellVM>();
            vm.get_collapsed() || vm.get_maximized()
        }) {
            if let Some(app) = self.window.upgrade() {
                update_compact(&app);
            }
            self.reclip(&self.window.upgrade());
            return;
        }
        let (w, h) = (
            u32::try_from(width).unwrap_or(400),
            u32::try_from(height).unwrap_or(720),
        );
        // Narrow layout: decided here rather than inside the layout, which would loop (§6.2).
        if let Some(app) = self.window.upgrade() {
            update_compact(&app);
        }
        // While docked the engine owns the geometry: the height is the document window's, not a
        // size the user chose, so it must not replace the floating height (it used to, and the
        // panel came back from a tall Word window just as tall).
        #[cfg(windows)]
        let docked = self.dock.borrow().as_ref().is_some_and(|d| {
            matches!(
                d.state(),
                oa_core::bus::DockState::Docked { .. } | oa_core::bus::DockState::TargetHidden { .. }
            )
        });
        #[cfg(not(windows))]
        let docked = false;
        let mut st = self.state.borrow_mut();
        let old_w = st.settings.ui.panel_width;
        let new_h = if docked {
            st.settings.ui.panel_height
        } else {
            h.clamp(540, 2000)
        };
        // Docked, the window also holds the collapse grip on the document side: the width the
        // user chose is the rest.
        let content_w = if docked {
            w.saturating_sub(COLLAPSE_GRIP)
        } else {
            w
        };
        let new_w = content_w.clamp(400, 1200);
        // 1 px either way is DPI rounding of the width the engine itself just applied; answering
        // it with another width change made the two sides trade pixels.
        let width_changed = new_w.abs_diff(old_w) > 1;
        if !width_changed && st.settings.ui.panel_height == new_h {
            return;
        }
        if width_changed {
            st.settings.ui.panel_width = new_w;
        }
        st.settings.ui.panel_height = new_h;
        st.dirty = true;
        drop(st);
        // While docked the engine owns the geometry: tell it the new width.
        #[cfg(windows)]
        if width_changed {
            if let Some(d) = self.dock.borrow().as_ref() {
                if let Err(e) = d.set_panel_width(i32::try_from(new_w + COLLAPSE_GRIP).unwrap_or(414)) {
                    tracing::debug!("panel width: {e}");
                }
            }
        }
        // The rounded clip region is built for one window size: without this the right (or bottom)
        // edge of a resized panel would stay clipped away.
        self.reclip(&self.window.upgrade());
    }

    /// Re-apply the rounded window region after a size or dock-side change.
    fn reclip(self: &Rc<Self>, app: &Option<AppWindow>) {
        #[cfg(windows)]
        if let Some(app) = app.as_ref() {
            let radius = {
                let st = self.state.borrow();
                st.themes
                    .resolve(
                        &st.settings.theme.id,
                        st.settings.theme.glass_opacity,
                        st.settings.theme.glass_opacity_follow_theme,
                    )
                    .map_or(14.0, |t| t.radius_window)
            };
            let scale = f64::from(app.window().scale_factor()).max(0.1);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // small positive radius
            let px = (f64::from(radius) * scale).round() as i32;
            let side = app.global::<ShellVM>().get_docked_side().to_string();
            let docked = app.global::<ShellVM>().get_docked();
            if let Some(id) = panel_window_id(app) {
                if let Err(e) = oa_platform_windows::windows_sys::set_rounded_region(
                    id,
                    px,
                    docked && side == "left",
                    docked && side == "right",
                ) {
                    tracing::debug!("reclip: {e}");
                }
            }
        }
        #[cfg(not(windows))]
        let _ = app;
    }

    /// The close button hides to the tray unless the user configured "quit" (§6.11.1).
    fn close_panel(self: &Rc<Self>) {
        let quit =
            self.state.borrow().settings.ui.close_button_action == oa_core::settings::CloseButtonAction::Quit;
        if quit {
            self.quit();
        } else if let Some(app) = self.window.upgrade() {
            if self.state.borrow().dirty {
                self.save();
            }
            if let Err(e) = app.hide() {
                tracing::warn!("could not hide the panel: {e}");
            }
        }
    }

    /// Check the shown panel after `delay` (see [`Self::ensure_panel_on_screen`]).
    fn check_panel_soon(self: &Rc<Self>, delay: std::time::Duration) {
        let weak = Rc::downgrade(self);
        slint::Timer::single_shot(delay, move || {
            if let Some(this) = weak.upgrade()
                && let Some(app) = this.window.upgrade()
            {
                this.ensure_panel_on_screen(&app);
            }
        });
    }

    /// A shown floating panel the user cannot see or grab is put back: restored when it is
    /// minimized, at least its minimum size, inside its monitor's work area. A silent upgrade
    /// once relaunched it as a 16×16 window that looked like a tray icon only (2026-10-18).
    #[cfg(windows)]
    fn ensure_panel_on_screen(self: &Rc<Self>, app: &AppWindow) {
        use oa_platform::WindowSystem as _;
        use slint::winit_030::WinitWindowAccessor;
        if !app.window().is_visible() {
            return;
        }
        let vm = app.global::<ShellVM>();
        if vm.get_docked() || vm.get_maximized() || vm.get_collapsed() {
            return;
        }
        let Some(id) = panel_window_id(app) else { return };
        let ws = oa_platform_windows::WinWindows;
        if matches!(ws.state(id), Ok(oa_platform::WindowState::Minimized)) {
            tracing::warn!("the shown panel is minimized; restoring it");
            let _ = app.window().with_winit_window(|w| w.set_minimized(false));
            // Its rectangle is checked once it is back.
            self.check_panel_soon(std::time::Duration::from_millis(300));
            return;
        }
        let (Ok(frame), Ok(work), Ok(f)) = (ws.frame(id), ws.work_area(id), ws.scale_factor(id)) else {
            return;
        };
        let min_w = i32::try_from(min_content_width(&self.state.borrow().settings.ui)).unwrap_or(400);
        let px = |dip: i32| oa_dock::geometry::scale(dip, f);
        let fixed = oa_dock::geometry::on_screen(frame, (px(min_w), px(540)), work, px(48));
        if fixed != frame {
            tracing::warn!(
                ?frame,
                ?fixed,
                ?work,
                "the panel was too small or off screen; putting it back"
            );
            if let Err(e) = ws.set_frame(id, fixed, oa_platform::FrameFlags::default()) {
                tracing::warn!("could not put the panel back: {e}");
            }
        }
    }

    #[cfg(not(windows))]
    fn ensure_panel_on_screen(self: &Rc<Self>, _app: &AppWindow) {}

    /// A request from another launch of the program.
    fn on_ipc(self: &Rc<Self>, req: oa_ipc::IpcRequest) {
        use oa_ipc::IpcRequest as R;
        tracing::info!(?req, "request from another launch");
        let Some(app) = self.window.upgrade() else { return };
        match req {
            // One panel per instance: another panel and "dock to the foreground window" both
            // come down to showing the panel, where the dock button does the rest.
            R::Show | R::NewPanel | R::DockForeground => {
                if let Err(e) = app.show() {
                    tracing::warn!("could not show the panel: {e}");
                }
                self.check_panel_soon(std::time::Duration::from_millis(150));
            }
            R::InstallTheme { path } => {
                let result = self.state.borrow_mut().themes.install(&path);
                let note = match result {
                    Ok(meta) => tr1(&self.i18n, "Theme installed: {0}", &meta.name),
                    Err(e) => tr1(&self.i18n, "Could not install the theme: {0}", &e.to_string()),
                };
                let _ = app.show();
                self.chat.borrow_mut().push_system(&note, "", "");
                self.apply_theme(&app);
            }
            R::InstallLanguage { path } => {
                let note = match self.i18n.install_pack(&path) {
                    Ok(info) => tr1(&self.i18n, "Language pack installed: {0}", &info.name),
                    Err(e) => tr1(
                        &self.i18n,
                        "Could not install the language pack: {0}",
                        &e.to_string(),
                    ),
                };
                let _ = app.show();
                self.chat.borrow_mut().push_system(&note, "", "");
            }
            R::Open { path } => {
                let _ = app.show();
                app.global::<ManageVM>().set_tab("attachments".into());
                app.global::<Nav>().invoke_go(SharedString::from("manage"));
                self.add_attachments(vec![path]);
            }
            R::Quit => self.quit(),
            // ── from the resident guard ──
            R::Toggle => {
                if app.window().is_visible() {
                    self.close_panel();
                } else {
                    if let Err(e) = app.show() {
                        tracing::warn!("could not show the panel: {e}");
                    }
                    self.check_panel_soon(std::time::Duration::from_millis(150));
                }
            }
            R::OpenPage { page } => {
                // Only pages a menu may open; anything else just shows the panel.
                let _ = app.show();
                if matches!(
                    page.as_str(),
                    "settings" | "about" | "memory" | "manage" | "inbox" | "history"
                ) {
                    app.global::<Nav>().invoke_go(SharedString::from(page.as_str()));
                }
            }
            R::PrepareRestart => {
                tracing::warn!("the guard asked for a restart (memory); the task continues after it");
                self.quit_for_restart();
            }
            R::ReleaseMemory => {
                #[cfg(windows)]
                oa_platform_windows::windows_sys::trim_working_set();
                tracing::info!("memory given back at the guard's request");
            }
            R::Reload { what } => self.reload_from_disk(&what),
            R::RunTask { text } => self.run_scheduled(&text),
            // Meant for the guard.
            R::Heartbeat(_) | R::Bye { .. } | R::Notify { .. } => {}
        }
    }

    /// Files changed on disk (reported by the guard, D15): settings edited by hand are taken
    /// over (instead of being overwritten by the next save), changed extensions are loaded.
    fn reload_from_disk(self: &Rc<Self>, what: &str) {
        match what {
            "config" => {
                if self.state.borrow().dirty {
                    // Unsaved changes in the panel win; they are saved next.
                    return;
                }
                match self.store.load() {
                    Ok((next, warnings)) => {
                        for w in warnings {
                            tracing::warn!("settings: {w}");
                        }
                        if *self.settings() != next {
                            tracing::info!("settings changed on disk; taking them over");
                            self.replace_settings(next);
                            if let Some(app) = self.window.upgrade() {
                                self.refresh_settings(&app);
                            }
                        }
                    }
                    Err(e) => tracing::warn!("settings changed on disk but cannot be read: {e}"),
                }
            }
            "extensions" => {
                // Our own install already restarted the agent moments ago.
                if self
                    .last_reload
                    .get()
                    .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(20))
                {
                    return;
                }
                tracing::info!("extensions changed on disk; reloading them");
                self.refresh_extensions();
                self.reload_agent();
            }
            // The guard set the local knowledge base up.
            "services" => self.services_set_up(),
            _ => {}
        }
    }

    fn quit(self: &Rc<Self>) {
        // On purpose: the guard must not start the program again, and it leaves too, stopping
        // the services it runs, so quitting ends every OctoAgent process (2026-10-18).
        if let Some(g) = self.guard.borrow().as_ref() {
            g.close();
        }
        self.end_event_loop();
    }

    /// Quit so the guard starts the program again (it asked); the task journal stays.
    fn quit_for_restart(self: &Rc<Self>) {
        if let Some(g) = self.guard.borrow().as_ref() {
            g.leave_for_restart();
        }
        self.end_event_loop();
    }

    fn end_event_loop(self: &Rc<Self>) {
        if self.state.borrow().dirty {
            self.save();
        }
        tracing::info!("quitting");
        if let Err(e) = slint::quit_event_loop() {
            tracing::warn!("quit_event_loop: {e}");
        }
    }

    /// Resolve `theme.id` with the user's transparency and push it into the UI (§6.12.4).
    fn apply_theme(self: &Rc<Self>, app: &AppWindow) {
        let st = self.state.borrow();
        let t = &st.settings.theme;
        let id = if t.id == "system" {
            oa_theme::system_theme_id(t.follow_system || system_prefers_dark())
        } else {
            t.id.as_str()
        };
        let resolved = match st
            .themes
            .resolve(id, t.glass_opacity, t.glass_opacity_follow_theme)
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(
                    theme = id,
                    "theme could not be resolved ({e}); falling back to glass-dark"
                );
                match st.themes.resolve("glass-dark", t.glass_opacity, false) {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::error!("built-in theme is broken: {e}");
                        return;
                    }
                }
            }
        };
        let opts = oa_ui::theme::ApplyOptions {
            font_scale: font_scale(st.settings.ui.font_scale),
            compact: st.settings.ui.density == oa_core::settings::Density::Compact,
            reduce_motion: matches!(st.settings.ui.reduce_motion, oa_core::settings::ReduceMotion::On),
        };
        tracing::info!(
            setting = %t.id,
            resolved = %resolved.id,
            dark = resolved.dark,
            glass = resolved.is_glass,
            "theme applied"
        );
        oa_ui::theme::apply(app, &resolved, &opts);
        apply_panel_size(
            app,
            st.settings.ui.panel_width.max(min_content_width(&st.settings.ui)),
            st.settings.ui.panel_height,
        );
        apply_backdrop(app, &resolved, st.settings.theme.backdrop);
        // Contrast check against the worst-case desktop (pure black / pure white behind the glass).
        // Built-in themes are compensated at runtime by the text scrim (§6.11.2), so their findings
        // are diagnostics; third-party themes are additionally rejected at install time (§6.12.3).
        let builtin = st.themes.list().iter().any(|m| m.id == id && m.builtin);
        if let Ok(declared) = st.themes.resolve(id, t.glass_opacity, true) {
            for issue in oa_theme::contrast::validate(&declared) {
                if builtin {
                    tracing::debug!(theme = id, token = %issue.token, ratio = issue.ratio, "contrast relies on the text scrim");
                } else {
                    tracing::warn!(theme = id, token = %issue.token, ratio = issue.ratio, "theme contrast below target");
                }
            }
        }
    }

    fn install_settings_page(self: &Rc<Self>, app: &AppWindow) {
        let vm = app.global::<SettingsVM>();
        macro_rules! edit_handler {
            ($setter:ident, $make:expr) => {{
                let this = Rc::clone(self);
                move |key: SharedString, v| this.edit(&key, $make(v))
            }};
        }
        vm.on_set_bool(edit_handler!(on_set_bool, settings_ui::Edit::Bool));
        vm.on_set_num(edit_handler!(on_set_num, settings_ui::Edit::Num));
        vm.on_set_text(edit_handler!(on_set_text, |v: SharedString| {
            settings_ui::Edit::Text(v.to_string())
        }));
        vm.on_choose(edit_handler!(on_choose, settings_ui::Edit::Choice));

        let this = Rc::clone(self);
        vm.on_search(move |q| {
            if let Some(app) = this.window.upgrade() {
                app.global::<SettingsVM>().set_query(q);
                this.refresh_settings(&app);
            }
        });
        let this = Rc::clone(self);
        vm.on_reset_group(move |group| {
            let next = settings_ui::reset_group(&this.state.borrow().settings, &group);
            this.replace_settings(next);
        });
        let this = Rc::clone(self);
        vm.on_button(move |key| this.settings_action(&key));

        // Interface language and theme lists (view-rendered under General and Appearance).
        let this = Rc::clone(self);
        vm.on_select_language(move |locale| {
            let mut next = this.settings().clone();
            next.general.language = locale.to_string();
            this.replace_settings(next);
            this.refresh_settings_now();
        });
        let this = Rc::clone(self);
        vm.on_install_language(move || {
            let packs = this.i18n.tr("Language packs");
            let paths = this.pick(
                &this.i18n.tr("Install language pack…"),
                &[(&packs, "*.oalang")],
                false,
            );
            if let Some(path) = paths.into_iter().next() {
                let note = match this.i18n.install_pack(&path) {
                    Ok(info) => tr1(&this.i18n, "Language pack installed: {0}", &info.name),
                    Err(e) => tr1(
                        &this.i18n,
                        "Could not install the language pack: {0}",
                        &e.to_string(),
                    ),
                };
                this.chat.borrow_mut().push_system(&note, "", "");
                this.refresh_settings_now();
            }
        });
        let this = Rc::clone(self);
        vm.on_uninstall_language(move |locale| {
            if let Err(e) = this.i18n.uninstall(&locale) {
                tracing::warn!(%locale, "could not remove the language pack: {e}");
            }
            this.refresh_settings_now();
        });
        let this = Rc::clone(self);
        vm.on_select_theme(move |id| {
            this.select_theme(&id);
            this.refresh_settings_now();
        });
        let this = Rc::clone(self);
        vm.on_install_theme(move || {
            let themes = this.i18n.tr("Themes");
            let paths = this.pick(&this.i18n.tr("Install theme…"), &[(&themes, "*.octheme")], false);
            if let Some(path) = paths.into_iter().next() {
                let result = this.state.borrow_mut().themes.install(&path);
                let note = match result {
                    Ok(meta) => tr1(&this.i18n, "Theme installed: {0}", &meta.name),
                    Err(e) => tr1(&this.i18n, "Could not install the theme: {0}", &e.to_string()),
                };
                this.chat.borrow_mut().push_system(&note, "", "");
                this.refresh_settings_now();
            }
        });
        let this = Rc::clone(self);
        vm.on_uninstall_theme(move |id| {
            let result = this.state.borrow_mut().themes.uninstall(&id);
            if let Err(e) = result {
                tracing::warn!(%id, "could not remove the theme: {e}");
            }
            this.refresh_settings_now();
        });
    }

    fn refresh_settings_now(self: &Rc<Self>) {
        if let Some(app) = self.window.upgrade() {
            self.refresh_settings(&app);
        }
    }

    /// The rows of the language list and the theme cards.
    fn fill_languages_and_themes(&self, vm: &SettingsVM<'_>) {
        let st = self.state.borrow();
        // "Follow the system" resolves to one of these: that one is ticked.
        let current = self.i18n.locale();
        let languages: Vec<oa_ui::LangRow> = self
            .i18n
            .available()
            .into_iter()
            .map(|l| oa_ui::LangRow {
                selected: l.locale == current,
                locale: l.locale.into(),
                name: l.name.into(),
                native_name: l.native_name.into(),
                builtin: l.builtin,
                completeness: l.completeness,
            })
            .collect();
        vm.set_languages(ModelRc::from(Rc::new(VecModel::from(languages))));
        let t = &st.settings.theme;
        let themes: Vec<oa_ui::ThemeCard> = st
            .themes
            .list()
            .into_iter()
            .map(|m| {
                let swatch = st.themes.resolve(&m.id, t.glass_opacity, false).ok();
                let pick = |f: fn(&oa_theme::ResolvedTheme) -> oa_theme::Rgba| {
                    swatch
                        .as_ref()
                        .map_or(slint::Color::default(), |r| oa_ui::theme::color(f(r)))
                };
                oa_ui::ThemeCard {
                    selected: m.id == t.id,
                    swatch_bg: pick(|r| r.surface_glass),
                    swatch_card: pick(|r| r.surface_card),
                    swatch_accent: pick(|r| r.accent),
                    id: m.id.into(),
                    name: m.name.into(),
                    author: m.author.into(),
                    builtin: m.builtin,
                    dark: m.dark,
                    glass: m.is_glass,
                }
            })
            .collect();
        vm.set_themes(ModelRc::from(Rc::new(VecModel::from(themes))));
    }

    /// Apply one settings edit, persist it and refresh the page.
    fn edit(self: &Rc<Self>, key: &str, edit: settings_ui::Edit) {
        let applied = {
            let st = self.state.borrow();
            settings_ui::apply(&st.settings, key, edit, &setting_choices(&st.settings))
        };
        match applied {
            // Full access is only switched on after the user confirmed what it means.
            Ok(settings_ui::Applied::Changed(next))
                if next.agent.approval_policy == oa_core::settings::ApprovalPolicy::FullAccess
                    && self.settings().agent.approval_policy
                        != oa_core::settings::ApprovalPolicy::FullAccess =>
            {
                self.ask_full_access();
            }
            Ok(settings_ui::Applied::Changed(next)) => self.replace_settings(*next),
            Ok(settings_ui::Applied::Action(k)) => self.settings_action(k),
            Ok(settings_ui::Applied::Unchanged) => {}
            Err(e) => tracing::warn!("settings edit rejected: {e}"),
        }
    }

    fn replace_settings(self: &Rc<Self>, next: Settings) {
        let tools_changed;
        let shortcuts_changed;
        let policy_changed;
        {
            let mut st = self.state.borrow_mut();
            if st.settings == next {
                return;
            }
            // The agent's tool list is fixed when it starts.
            shortcuts_changed = st.settings.shortcuts != next.shortcuts;
            tools_changed = st.settings.research != next.research
                || st.settings.diagram != next.diagram
                || st.settings.image != next.image
                || st.settings.hooks != next.hooks
                || st.settings.memory != next.memory
                || st.settings.kb.embedding_profile != next.kb.embedding_profile
                || st.settings.browser != next.browser
                || st.settings.desktop != next.desktop
                || st.settings.security.network_allowlist != next.security.network_allowlist
                // The Office driver reads it when the agent is built.
                || st.settings.office.excel_snapshot_limit != next.office.excel_snapshot_limit;
            policy_changed = st.settings.agent.approval_policy != next.agent.approval_policy;
            st.settings = next;
            st.dirty = true;
        }
        if policy_changed && let Some(agent) = self.agent.borrow().as_ref() {
            agent.set_policy(self.settings().agent.approval_policy);
        }
        self.on_settings_changed();
        crate::model_watch::follow(&self.settings().llm);
        self.save_soon();
        if shortcuts_changed {
            self.register_hotkeys();
        }
        if tools_changed {
            self.reload_agent();
        }
        if let Some(app) = self.window.upgrade() {
            self.refresh_settings(&app);
            self.fill_quick(&app);
        }
    }

    /// React to settings that change the running program (language, theme; more as features land).
    fn on_settings_changed(self: &Rc<Self>) {
        let language = self.state.borrow().settings.general.language.clone();
        if language != self.i18n.locale() && !language.is_empty() {
            apply_language(&self.i18n, &language);
            if let Some(app) = self.window.upgrade() {
                oa_ui::i18n::refresh(&app, &Tr(Arc::clone(&self.i18n)));
            }
        }
        if let Some(app) = self.window.upgrade() {
            self.apply_theme(&app);
        }
        self.follow_guard_setting();
        self.write_embed_gateway();
    }

    /// Save once the edits stop for a moment; what is left unsaved is saved when the app quits.
    fn save_soon(self: &Rc<Self>) {
        let this = Rc::downgrade(self);
        self.settings_save_timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(400),
            move || {
                if let Some(this) = this.upgrade()
                    && this.state.borrow().dirty
                {
                    this.save();
                }
            },
        );
    }

    fn save(self: &Rc<Self>) {
        let settings = self.state.borrow().settings.clone();
        match self.store.save(&settings) {
            Ok(()) => self.state.borrow_mut().dirty = false,
            Err(e) => tracing::error!("could not save settings: {e}"),
        }
    }

    /// Buttons and list editors of the settings page (filled in as the features land).
    fn settings_action(self: &Rc<Self>, key: &str) {
        match key {
            "data.open_folder" => open_path(&self.paths.data_dir),
            "memory.manage" => {
                if let Some(app) = self.window.upgrade() {
                    app.global::<oa_ui::MemoryVM>().set_tab("active".into());
                    app.global::<Nav>().invoke_go("memory".into());
                }
            }
            "advanced.open_logs" => open_path(&self.paths.logs_dir),
            "advanced.reset_window_positions" => {
                let defaults = oa_core::settings::UiSettings::default();
                {
                    let mut st = self.state.borrow_mut();
                    st.settings.ui.panel_width = defaults.panel_width;
                    st.settings.ui.panel_height = defaults.panel_height;
                    st.dirty = true;
                }
                self.save();
                if let Some(app) = self.window.upgrade() {
                    let ui = self.settings().ui.clone();
                    apply_panel_size(&app, ui.panel_width.max(min_content_width(&ui)), ui.panel_height);
                }
                self.toast("success", &self.i18n.tr("Window size reset."));
            }
            "advanced.rebuild_office_cache" => {
                // The office.describe answers, cached per Office version; rebuilt on the next lookup.
                let dir = self.paths.cache_dir.join("office-types");
                let text = match std::fs::remove_dir_all(&dir) {
                    Ok(()) => self
                        .i18n
                        .tr("Office object-model cache cleared; it is rebuilt when next needed."),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        self.i18n.tr("The Office object-model cache is already empty.")
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "clearing the Office object-model cache");
                        self.i18n
                            .tr("The Office object-model cache could not be cleared.")
                    }
                };
                self.toast("info", &text);
            }
            other => tracing::info!(key = other, "settings action is not implemented yet"),
        }
    }

    /// Show one short message at the bottom of the window for a few seconds.
    fn toast(self: &Rc<Self>, kind: &str, text: &str) {
        let Some(app) = self.window.upgrade() else { return };
        let toast = oa_ui::Toast {
            id: "toast".into(),
            kind: kind.into(),
            text: text.into(),
            action: SharedString::default(),
        };
        app.global::<oa_ui::ToastVM>()
            .set_toasts(ModelRc::from(Rc::new(VecModel::from(vec![toast]))));
        let window = self.window.clone();
        slint::Timer::single_shot(std::time::Duration::from_secs(4), move || {
            if let Some(app) = window.upgrade() {
                app.global::<oa_ui::ToastVM>().set_toasts(ModelRc::default());
            }
        });
    }

    fn refresh_settings(self: &Rc<Self>, app: &AppWindow) {
        let tr = Tr(Arc::clone(&self.i18n));
        let vm = app.global::<SettingsVM>();
        let query = vm.get_query().to_string();
        let st = self.state.borrow();
        let mut extras = setting_choices(&st.settings);
        if st.settings.theme.glass_opacity_follow_theme {
            extras.disabled.insert("theme.glass_opacity");
        }
        extras
            .info
            .insert("data.location", self.paths.data_dir.display().to_string());
        extras
            .info
            .insert("update.current", env!("CARGO_PKG_VERSION").to_owned());
        let groups = settings_ui::build_groups(&st.settings, &tr, &query, &extras);
        vm.set_groups(ModelRc::from(Rc::new(VecModel::from(groups))));
        self.fill_languages_and_themes(&vm);
    }

    // ── Settings → Models: one editor for every vendor ───────────────────────────────────────

    fn install_profiles(self: &Rc<Self>, app: &AppWindow) {
        let vm = app.global::<oa_ui::ProfilesVM>();
        let names: Vec<SharedString> = oa_llm::vendors::vendors()
            .iter()
            .map(|v| {
                if v.id == oa_llm::vendors::OTHER {
                    self.i18n.tr("Other (OpenAI-compatible)").into()
                } else {
                    SharedString::from(v.name)
                }
            })
            .collect();
        vm.set_vendors(ModelRc::from(Rc::new(VecModel::from(names))));
        let this = Rc::clone(self);
        vm.on_add(move || this.profile_open(None));
        let this = Rc::clone(self);
        vm.on_edit(move |id| this.profile_open(Some(id.as_str())));
        let this = Rc::clone(self);
        vm.on_cancel(move || {
            if let Some(app) = this.window.upgrade() {
                app.global::<oa_ui::ProfilesVM>().set_editing(false);
            }
        });
        let this = Rc::clone(self);
        vm.on_vendor_chosen(move |i| this.profile_vendor_chosen(i));
        let this = Rc::clone(self);
        vm.on_fetch_models(move || this.profile_probe(false));
        let this = Rc::clone(self);
        vm.on_test(move || this.profile_probe(true));
        let this = Rc::clone(self);
        vm.on_save(move || this.profile_save());
        let this = Rc::clone(self);
        vm.on_make_default(move |id| {
            let mut next = this.settings().clone();
            next.llm.default_profile = id.to_string();
            this.replace_settings(next);
            this.refresh_profiles();
            this.reload_agent();
        });
        let this = Rc::clone(self);
        vm.on_remove(move |id| {
            let mut next = this.settings().clone();
            if next.llm.default_profile == id.as_str() {
                return;
            }
            next.llm.profiles.retain(|p| p.id != id.as_str());
            this.replace_settings(next);
            this.refresh_profiles();
        });
        // The list row of the schema page opens the editor on the default model.
        let this = Rc::clone(self);
        app.global::<SettingsVM>().on_edit_list(move |key| {
            if key.as_str() == "llm.profiles" {
                let id = this.settings().llm.default_profile.clone();
                this.profile_open(Some(&id));
            }
        });
        self.refresh_profiles();
    }

    /// The profile rows of the Models card.
    fn refresh_profiles(&self) {
        let Some(app) = self.window.upgrade() else { return };
        let s = self.settings();
        let rows: Vec<oa_ui::ProfileRow> = s
            .llm
            .profiles
            .iter()
            .map(|p| {
                let vendor = oa_llm::vendors::vendor_of(&p.preset);
                oa_ui::ProfileRow {
                    id: p.id.clone().into(),
                    name: p.name.clone().into(),
                    vendor: if vendor.id == oa_llm::vendors::OTHER {
                        self.i18n.tr("Other").into()
                    } else {
                        vendor.name.into()
                    },
                    model: p.model.clone().into(),
                    base_url: p.base_url.clone().into(),
                    is_default: p.id == s.llm.default_profile,
                }
            })
            .collect();
        app.global::<oa_ui::ProfilesVM>()
            .set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    }

    /// Open the editor on a profile (`None`: a new one, starting as "Other").
    fn profile_open(&self, id: Option<&str>) {
        let Some(app) = self.window.upgrade() else { return };
        let vm = app.global::<oa_ui::ProfilesVM>();
        let vendors = oa_llm::vendors::vendors();
        let s = self.settings();
        let profile = id.and_then(|id| s.llm.profiles.iter().find(|p| p.id == id));
        let preset = profile.map_or(oa_llm::vendors::OTHER, |p| p.preset.as_str());
        let vendor = oa_llm::vendors::vendor_of(preset);
        let index = vendors
            .iter()
            .position(|v| v.id == vendor.id)
            .unwrap_or(vendors.len() - 1);
        vm.set_vendor_index(i32::try_from(index).unwrap_or(-1));
        vm.set_needs_key(vendor.needs_key);
        vm.set_api_key(SharedString::new());
        vm.set_models(ModelRc::default());
        vm.set_status(SharedString::new());
        vm.set_busy(false);
        match profile {
            Some(p) => {
                vm.set_edit_id(p.id.clone().into());
                vm.set_name(p.name.clone().into());
                vm.set_base_url(p.base_url.clone().into());
                vm.set_model(p.model.clone().into());
                vm.set_auth_header(p.auth_header.clone().into());
                vm.set_headers(oa_llm::vendors::format_pairs(&p.headers, ": ").into());
                vm.set_query(oa_llm::vendors::format_pairs(&p.query, "=").into());
                let has = oa_config::Secrets::get(&oa_config::Secrets::llm_account(p.key_id()))
                    .ok()
                    .flatten()
                    .is_some_and(|k| !k.is_empty());
                vm.set_has_key(has);
            }
            None => {
                vm.set_edit_id(SharedString::new());
                vm.set_name(SharedString::new());
                vm.set_base_url(SharedString::new());
                vm.set_model(oa_llm::AUTO_MODEL.into());
                vm.set_auth_header(SharedString::new());
                vm.set_headers(SharedString::new());
                vm.set_query(SharedString::new());
                vm.set_has_key(false);
            }
        }
        vm.set_editing(true);
    }

    /// A vendor was picked: fill in its protocol details, keeping what the user typed where the
    /// vendor has no opinion.
    fn profile_vendor_chosen(&self, index: i32) {
        let Some(app) = self.window.upgrade() else { return };
        let vm = app.global::<oa_ui::ProfilesVM>();
        let vendors = oa_llm::vendors::vendors();
        let Some(vendor) = usize::try_from(index).ok().and_then(|i| vendors.get(i)) else {
            return;
        };
        let previous = usize::try_from(vm.get_vendor_index())
            .ok()
            .and_then(|i| vendors.get(i))
            .cloned();
        vm.set_vendor_index(index);
        vm.set_needs_key(vendor.needs_key);
        vm.set_models(ModelRc::default());
        vm.set_status(SharedString::new());
        if vendor.id != oa_llm::vendors::OTHER {
            vm.set_base_url(vendor.base_url.into());
            vm.set_auth_header(vendor.auth_header.into());
            let query: std::collections::BTreeMap<String, String> = vendor
                .query
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            vm.set_query(oa_llm::vendors::format_pairs(&query, "=").into());
        }
        // The model and name follow the vendor unless the user typed their own.
        let model = vm.get_model().to_string();
        if model.is_empty()
            || oa_llm::is_auto_model(&model)
            || previous.as_ref().is_some_and(|p| p.model_hint == model)
        {
            vm.set_model(
                if vendor.model_hint.is_empty() {
                    oa_llm::AUTO_MODEL
                } else {
                    vendor.model_hint
                }
                .into(),
            );
        }
        let name = vm.get_name().to_string();
        if name.is_empty() || previous.as_ref().is_some_and(|p| p.name == name) {
            vm.set_name(vendor.name.into());
        }
    }

    /// The profile the editor describes now (not saved): `(profile, key to store if any)`.
    fn profile_from_form(&self) -> Option<(oa_core::settings::LlmProfile, Option<String>)> {
        let app = self.window.upgrade()?;
        let vm = app.global::<oa_ui::ProfilesVM>();
        let vendors = oa_llm::vendors::vendors();
        let vendor = usize::try_from(vm.get_vendor_index())
            .ok()
            .and_then(|i| vendors.get(i))
            .cloned()
            .unwrap_or_else(|| oa_llm::vendors::vendor_of(oa_llm::vendors::OTHER));
        let s = self.settings();
        let edit_id = vm.get_edit_id().to_string();
        let existing = s.llm.profiles.iter().find(|p| p.id == edit_id);
        let id = match existing {
            Some(p) => p.id.clone(),
            None => {
                let taken: Vec<&str> = s.llm.profiles.iter().map(|p| p.id.as_str()).collect();
                oa_llm::vendors::new_profile_id(&vendor, &taken)
            }
        };
        let mut p =
            oa_llm::vendors::profile_for(&vendor, &id, &vm.get_name(), &vm.get_base_url(), &vm.get_model());
        if let Some(old) = existing {
            // What the form does not show stays as it was.
            p = oa_core::settings::LlmProfile {
                provider: if old.preset == p.preset {
                    old.provider
                } else {
                    p.provider
                },
                thinking: if old.preset == p.preset {
                    old.thinking
                } else {
                    p.thinking
                },
                context_tokens: old.context_tokens,
                max_output_tokens: old.max_output_tokens,
                temperature: old.temperature,
                supports_tools: old.supports_tools,
                supports_vision: old.supports_vision,
                timeout_s: old.timeout_s,
                key_from: old.key_from.clone(),
                ..p
            };
        }
        p.auth_header = vm.get_auth_header().trim().to_owned();
        p.headers = oa_llm::vendors::parse_pairs(&vm.get_headers(), ':');
        p.query = oa_llm::vendors::parse_pairs(&vm.get_query(), '=');
        let key = Some(vm.get_api_key().trim().to_owned()).filter(|k| !k.is_empty());
        Some((p, key))
    }

    /// "Get the list" (`test` false) or "Test connection" (`test` true), off the UI thread.
    fn profile_probe(&self, test: bool) {
        let Some((profile, typed)) = self.profile_from_form() else {
            return;
        };
        let key = typed.or_else(|| {
            oa_config::Secrets::get(&oa_config::Secrets::llm_account(profile.key_id()))
                .ok()
                .flatten()
        });
        let mut cfg = crate::agent_host::model_config(&profile, &self.settings().llm, key);
        cfg.timeout = std::time::Duration::from_secs(30);
        cfg.retries = 0;
        if let Some(app) = self.window.upgrade() {
            let vm = app.global::<oa_ui::ProfilesVM>();
            vm.set_busy(true);
            let note = if test {
                self.i18n.tr("Testing…")
            } else {
                self.i18n.tr("Asking the server for its models…")
            };
            vm.set_status(note.into());
        }
        let tx = self.bg_tx.clone();
        let i18n = Arc::clone(&self.i18n);
        std::thread::spawn(move || {
            let rt = crate::rt::shared();
            let rt = match rt {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx.send(Bg::ProfileTested(e));
                    return;
                }
            };
            if !test {
                let got = rt.block_on(oa_llm::list_models(&cfg)).map_err(|e| e.to_string());
                let _ = tx.send(Bg::ProfileModels(got));
                return;
            }
            let line = rt.block_on(async {
                let model = oa_llm::client(cfg)?;
                oa_llm::probe(&model).await
            });
            let line = match line {
                Ok(r) => {
                    let tools = if r.tools_ok {
                        i18n.tr("tool calls work")
                    } else {
                        i18n.tr("tool calls did not come back")
                    };
                    format!("{} {} ms · {tools}", i18n.tr("Connected:"), r.latency_ms)
                }
                Err(e) => format!("{} {e}", i18n.tr("Failed:")),
            };
            let _ = tx.send(Bg::ProfileTested(line));
        });
    }

    fn profile_models(&self, result: Result<Vec<String>, String>) {
        let Some(app) = self.window.upgrade() else { return };
        let vm = app.global::<oa_ui::ProfilesVM>();
        vm.set_busy(false);
        match result {
            Ok(models) if !models.is_empty() => {
                vm.set_status(SharedString::new());
                let list: Vec<SharedString> = models.into_iter().map(SharedString::from).collect();
                vm.set_models(ModelRc::from(Rc::new(VecModel::from(list))));
            }
            Ok(_) => vm.set_status(
                self.i18n
                    .tr("The server lists no models: type the model name.")
                    .into(),
            ),
            Err(e) => vm.set_status(format!("{} {e}", self.i18n.tr("Failed:")).into()),
        }
    }

    /// Save the editor: the profile into the settings, the key into the credential store.
    fn profile_save(self: &Rc<Self>) {
        let Some((profile, key)) = self.profile_from_form() else {
            return;
        };
        if let Some(key) = key
            && let Err(e) = oa_config::Secrets::set(&oa_config::Secrets::llm_account(profile.key_id()), &key)
        {
            if let Some(app) = self.window.upgrade() {
                app.global::<oa_ui::ProfilesVM>()
                    .set_status(format!("{} {e}", self.i18n.tr("Failed:")).into());
            }
            return;
        }
        let mut next = self.settings().clone();
        match next.llm.profiles.iter_mut().find(|p| p.id == profile.id) {
            Some(slot) => *slot = profile,
            None => next.llm.profiles.push(profile),
        }
        self.replace_settings(next);
        if let Some(app) = self.window.upgrade() {
            app.global::<oa_ui::ProfilesVM>().set_editing(false);
        }
        self.refresh_profiles();
        // The agent holds its model client from when it started.
        self.reload_agent();
    }

    /// Re-fill the models a page needs when it is opened.
    fn refresh_page(self: &Rc<Self>, page: &str) {
        let Some(app) = self.window.upgrade() else { return };
        match page {
            "settings" => self.refresh_settings(&app),
            "files" => self.refresh_files(&app),
            "kb" => self.refresh_kb(&app),
            "memory" => self.refresh_memory(),
            "about" => self.fill_about(&app),
            "inbox" => self.refresh_inbox(),
            "manage" => {
                self.refresh_office_apps();
                self.check_services();
            }
            _ => {}
        }
    }
}

/// Tell the platform layer which strip of the client area is the title bar (§6.3).
///
/// Slint reports it in logical pixels; the hit test works in physical ones.
#[cfg(windows)]
fn set_caption_band(app: &AppWindow, x: f32, y: f32, w: f32, h: f32) {
    let Some(id) = panel_window_id(app) else { return };
    let scale = app.window().scale_factor().max(0.1);
    #[allow(clippy::cast_possible_truncation)] // window-sized values
    let px = |v: f32| (v * scale).round() as i32;
    if w <= 0.0 || h <= 0.0 {
        oa_platform_windows::set_caption_band(id, None);
        return;
    }
    let band = (px(x), px(y), px(x + w), px(y + h));
    tracing::debug!(?band, "caption band");
    oa_platform_windows::set_caption_band(id, Some(band));
}

#[cfg(not(windows))]
fn set_caption_band(_app: &AppWindow, _x: f32, _y: f32, _w: f32, _h: f32) {}

/// Restore the remembered panel size (ui.panel_width / ui.panel_height). The window stays
/// freely resizable: the user can drag any edge or corner (see start_resize).
fn apply_panel_size(app: &AppWindow, width_dip: u32, height_dip: u32) {
    let scale = f64::from(app.window().scale_factor()).max(0.1);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // window sizes are small positives
    let px = |dip: u32| (f64::from(dip) * scale).round() as u32;
    app.window()
        .set_size(slint::PhysicalSize::new(px(width_dip), px(height_dip)));
}

/// Ask the chat model for a template's content and style part (one request, off the UI thread).
fn summarize_template(
    draft: &crate::templates::Draft,
    cfg: oa_llm::ModelConfig,
    locale: &str,
) -> Result<String, String> {
    use oa_llm::ChatModel as _;
    let rt = crate::rt::shared()?;
    rt.block_on(async {
        let model = oa_llm::client(cfg).map_err(|e| e.to_string())?;
        let req = oa_llm::ChatRequest {
            messages: crate::templates::content_prompt(draft, locale),
            tools: Vec::new(),
            temperature: Some(0.3),
            max_tokens: Some(3_000),
        };
        let run = async {
            let stream = model
                .stream(req, tokio_util::sync::CancellationToken::new())
                .await?;
            oa_llm::collect(stream, |_| {}).await
        };
        match tokio::time::timeout(std::time::Duration::from_secs(300), run).await {
            Ok(Ok(resp)) => Ok(resp.text),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err("the model did not answer within 5 minutes".into()),
        }
    })
}

/// Narrow layout (icon-only tiles, shortened bottom bar) when the glass area beside the two rails
/// is narrower than the full tile row. Decided here rather than inside the layout, which would
/// loop (§6.2); re-run whenever the window or a rail changes width.
fn update_compact(app: &AppWindow) {
    let vm = app.global::<ShellVM>();
    let rails = shown_rails(vm.get_rail_hidden(), vm.get_history_hidden());
    let grip = if vm.get_docked() { COLLAPSE_GRIP } else { 0 };
    let width = app.window().size().to_logical(app.window().scale_factor()).width;
    #[allow(clippy::cast_precision_loss)]
    vm.set_compact(width - ((rails + grip) as f32) < FULL_TILE_ROW as f32);
}

/// The glass area's minimum width, logical pixels (`glass-min` in app.slint).
const GLASS_MIN: u32 = 320;
/// Below this glass width the tiles show icons only.
const FULL_TILE_ROW: u32 = 344;
/// Fixed rail widths (`RailMetrics` in rail.slint): only the window resizes.
const RIGHT_RAIL: u32 = 57;
const LEFT_RAIL: u32 = 208;

/// Width the shown rails take.
fn shown_rails(rail_hidden: bool, history_hidden: bool) -> u32 {
    (if rail_hidden { 0 } else { RIGHT_RAIL }) + if history_hidden { 0 } else { LEFT_RAIL }
}

/// Narrowest content width for the current rails: the glass minimum plus the rails shown.
fn min_content_width(ui: &oa_core::settings::UiSettings) -> u32 {
    GLASS_MIN + shown_rails(ui.rail_hidden, ui.history_hidden)
}

/// Width of the collapse grip (`CollapseRail`, dip) drawn on the document side while docked. The
/// docked window is this much wider than the chosen panel width, so the content keeps its full
/// width — without it the right-hand icon rail was cut by 14 px whenever the panel was docked.
const COLLAPSE_GRIP: u32 = 14;

/// Which edges resize the panel (§6.3). Floating: every edge and corner. Docked: only the edge
/// facing the document — the engine turns it into a new panel width and the document gives way —
/// and only the outer part of it, so the collapse grip drawn there still folds the panel. Collapsed
/// (the window is all grip) or maximized: none.
#[cfg(windows)]
fn sync_resize_edges(app: &AppWindow) {
    use oa_platform_windows::ResizeEdges;
    let Some(id) = panel_window_id(app) else { return };
    let vm = app.global::<ShellVM>();
    let edges = if vm.get_collapsed() || vm.get_maximized() {
        ResizeEdges::None
    } else if vm.get_docked() {
        // Docked on the document's right, the document is on the panel's left.
        ResizeEdges::Inner {
            left: vm.get_docked_side() == "right",
        }
    } else {
        ResizeEdges::All
    };
    oa_platform_windows::set_resize_edges(id, edges);
}

#[cfg(not(windows))]
fn sync_resize_edges(_app: &AppWindow) {}

/// Tell Windows the smallest size the panel may be dragged to — the same minimum the layout
/// declares in `app.slint` (glass minimum + rails x 540 expanded, the 14 px grip while collapsed) — so the right-hand
/// icon column always stays fully inside the window.
#[cfg(windows)]
fn sync_min_size(app: &AppWindow) {
    if let Some(id) = panel_window_id(app) {
        // Mirrors `min-width` in app.slint: glass minimum + both rails + the docked grip.
        let vm = app.global::<ShellVM>();
        let rails = shown_rails(vm.get_rail_hidden(), vm.get_history_hidden());
        let grip = if vm.get_docked() { COLLAPSE_GRIP } else { 0 };
        let (w, h) = if vm.get_collapsed() {
            (14, 80)
        } else {
            (GLASS_MIN + rails + grip, 540)
        };
        oa_platform_windows::set_min_size(id, i32::try_from(w).unwrap_or(400), h);
    }
}

#[cfg(not(windows))]
fn sync_min_size(_app: &AppWindow) {}

/// A PDF OctoAgent opened, and how its window shows it (see `Controller::pdf_windows`).
#[derive(Clone, Debug)]
struct PdfShown {
    path: std::path::PathBuf,
    /// Opened as a tab of a window that was already there: the user can switch tabs away.
    in_tab: bool,
}

impl PdfShown {
    /// Whether a window titled `title` still shows the PDF: always for a window opened for it,
    /// for a tab only while the title names the file.
    fn still_shown(&self, title: &str) -> bool {
        let stem = self
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        !self.in_tab || (!stem.is_empty() && title.to_lowercase().contains(&stem))
    }
}

/// The title of a window showing the PDF at `path`: `title` when it names the file, else the
/// file's name with the program's suffix ("无标题 - Google Chrome" → "报告.pdf - Google Chrome").
fn pdf_window_title(path: &std::path::Path, title: &str) -> String {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return title.to_owned();
    };
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if !stem.is_empty() && title.to_lowercase().contains(&stem) {
        return title.to_owned();
    }
    match title.trim().rsplit_once(" - ") {
        Some((_, program)) if !program.trim().is_empty() => format!("{name} - {}", program.trim()),
        _ => name,
    }
}

/// The windows open on the desktop for the task's prompt when nothing is docked: "title
/// (program)", the one in front first (z-order).
#[cfg(windows)]
fn desktop_windows() -> Vec<String> {
    other_windows()
        .into_iter()
        .filter(|w| !w.title.trim().is_empty())
        .map(|w| format!("{} ({})", w.title.trim(), w.process))
        .collect()
}

#[cfg(not(windows))]
fn desktop_windows() -> Vec<String> {
    Vec::new()
}

/// The dock banner's document name: the PDF OctoAgent opened in the window, else the name in the
/// window's title.
fn banner_name(pdf: Option<&std::path::Path>, window: &oa_core::WindowRef) -> String {
    pdf.and_then(|p| p.file_name()).map_or_else(
        || crate::bridge::dock::document_name(window),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The user's Desktop and Documents for the task's prompt, as the shell has them.
#[cfg(windows)]
fn user_folders() -> Option<String> {
    Some(oa_agent::context::user_folders(
        &oa_office_com::save::desktop_dir(),
        &oa_office_com::save::documents_dir(),
    ))
}

#[cfg(not(windows))]
fn user_folders() -> Option<String> {
    None
}

/// The current title of window `id`, when it can be read.
#[cfg(windows)]
fn live_title(id: oa_core::WindowId) -> Option<String> {
    use oa_platform::WindowSystem as _;
    // One window, not an enumeration of all of them: the dock banner asks every second.
    oa_platform_windows::WinWindows.describe(id).ok().map(|w| w.title)
}

#[cfg(not(windows))]
fn live_title(_id: oa_core::WindowId) -> Option<String> {
    None
}

/// What a chat message does.
#[derive(Debug, PartialEq, Eq)]
enum SendRoute<'a> {
    /// An instruction for the agent: the normal case, whatever window the panel is docked to.
    Agent,
    /// "/type …" while docked: the text is typed into the docked window as written.
    Type(&'a str),
}

/// Where a chat message goes (see `Controller::send_message`).
fn send_route<'a>(text: &'a str, docked: Option<&oa_core::WindowRef>) -> SendRoute<'a> {
    let typed = ["/type ", "/输入 "]
        .iter()
        .find_map(|p| text.strip_prefix(p))
        .map(str::trim)
        .filter(|t| !t.is_empty());
    match (typed, docked) {
        (Some(t), Some(_)) => SendRoute::Type(t),
        _ => SendRoute::Agent,
    }
}

/// The window a PDF was opened in (see `Controller::show_pdf`).
#[cfg(windows)]
struct PdfWindow {
    /// File name of the program, lowercase.
    exe: String,
    /// The PDF's file name without extension, lowercase.
    stem: String,
    /// The file itself: what the agent and the read on docking use, not the window.
    path: std::path::PathBuf,
}

#[cfg(windows)]
impl PdfWindow {
    /// A window that appeared since `before` in the PDF's program (or any PDF reader or browser
    /// when Explorer chose the program); with `by_title`, also one that was already there and
    /// whose title names the file. The flag says whether the window is new.
    fn find(&self, before: &[u64], by_title: bool) -> Option<(oa_core::WindowRef, bool)> {
        use oa_core::AppKind;
        let fits = |w: &oa_core::WindowRef| {
            let process = w.process.to_lowercase();
            process == self.exe
                || (self.exe == "explorer.exe" && matches!(w.app, AppKind::PdfViewer | AppKind::Browser))
        };
        let windows = other_windows();
        windows
            .iter()
            .find(|w| fits(w) && !before.contains(&w.id.0))
            .map(|w| (w.clone(), true))
            .or_else(|| {
                windows
                    .iter()
                    .find(|w| {
                        by_title
                            && !self.stem.is_empty()
                            && fits(w)
                            && w.title.to_lowercase().contains(&self.stem)
                    })
                    .map(|w| (w.clone(), false))
            })
    }
}

/// Every visible top-level window of other programs.
#[cfg(windows)]
fn other_windows() -> Vec<oa_core::WindowRef> {
    use oa_platform::WindowSystem as _;
    let ws = oa_platform_windows::WinWindows;
    let filter = oa_platform::WindowFilter {
        exclude_pid: Some(ws.current_pid()),
        min_size: 100,
        ..Default::default()
    };
    ws.enumerate(&filter).unwrap_or_default()
}

#[cfg(windows)]
fn all_window_ids() -> Vec<u64> {
    other_windows().iter().map(|w| w.id.0).collect()
}

/// The panel's HWND, once the event loop has created the window.
#[cfg(windows)]
fn panel_window_id(app: &AppWindow) -> Option<oa_core::WindowId> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;
    app.window()
        .with_winit_window(|w| match w.window_handle().ok().map(|h| h.as_raw()) {
            Some(RawWindowHandle::Win32(h)) => Some(oa_core::WindowId(h.hwnd.get() as u64)),
            _ => None,
        })
        .flatten()
}

/// Apply the system backdrop and clip the window to its rounded corners (§6.12, M0 findings).
#[cfg(windows)]
fn apply_backdrop(app: &AppWindow, theme: &oa_theme::ResolvedTheme, choice: oa_core::settings::Backdrop) {
    use oa_core::settings::Backdrop as B;
    use oa_platform::{Backdrop as _, BackdropEffect};

    let Some(id) = panel_window_id(app) else {
        tracing::debug!("backdrop: the window does not exist yet");
        return;
    };
    // Take over the non-client area so Windows never paints a caption or border (the acrylic
    // backdrop makes it do that otherwise, and it comes back on every focus change).
    if let Err(e) = oa_platform_windows::install_frameless(id) {
        tracing::warn!("frameless window: {e}");
    }
    oa_platform_windows::windows_sys::disable_nc_rendering(id);
    oa_platform_windows::windows_sys::strip_caption(id);
    let backdrop = oa_platform_windows::backdrop();
    // Tint the blur with the theme's own glass color at half the tint alpha (M0: the acrylic layer
    // sits *under* the panel's own tint, so a lighter tint keeps text readable).
    let g = theme.surface_glass;
    let tint = [g.r, g.g, g.b, g.a / 2];
    let effect = match choice {
        _ if !theme.is_glass || backdrop.prefers_opaque() => BackdropEffect::None,
        B::None => BackdropEffect::None,
        B::Blur => BackdropEffect::Blur { tint },
        B::Mica => BackdropEffect::Mica { dark: theme.dark },
        B::Acrylic | B::Auto => BackdropEffect::Acrylic { tint },
    };
    match backdrop.apply(id, effect) {
        Ok(actual) => tracing::info!(?actual, "backdrop applied"),
        Err(e) => tracing::warn!("backdrop: {e}"),
    }
    // The backdrop covers the whole window rectangle, so the corners have to be clipped.
    let scale = f64::from(app.window().scale_factor()).max(0.1);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // radius is a small positive
    let radius = (f64::from(theme.radius_window) * scale).round() as i32;
    let docked_side = app.global::<ShellVM>().get_docked_side().to_string();
    let docked = app.global::<ShellVM>().get_docked();
    if let Err(e) = oa_platform_windows::windows_sys::set_rounded_region(
        id,
        radius,
        docked && docked_side == "left",
        docked && docked_side == "right",
    ) {
        tracing::warn!("rounded region: {e}");
    }
    oa_platform_windows::windows_sys::set_dwm_round_corners(id, false); // our region already rounds it
}

#[cfg(not(windows))]
fn apply_backdrop(_app: &AppWindow, _theme: &oa_theme::ResolvedTheme, _choice: oa_core::settings::Backdrop) {}

/// Start a native resize from one of the panel's own edge / corner hot zones (the window has no
/// system frame, so winit has to be told which direction the drag goes).
fn start_resize(app: &AppWindow, edge: &str) {
    use slint::winit_030::{WinitWindowAccessor, winit::window::ResizeDirection};
    let dir = match edge {
        "east" => ResizeDirection::East,
        "west" => ResizeDirection::West,
        "north" => ResizeDirection::North,
        "south" => ResizeDirection::South,
        "north-east" => ResizeDirection::NorthEast,
        "north-west" => ResizeDirection::NorthWest,
        "south-east" => ResizeDirection::SouthEast,
        "south-west" => ResizeDirection::SouthWest,
        other => {
            tracing::warn!(edge = other, "unknown resize direction");
            return;
        }
    };
    let failed: Option<Option<String>> = app
        .window()
        .with_winit_window(|w| w.drag_resize_window(dir).err().map(|e| e.to_string()));
    if let Some(Some(e)) = failed {
        tracing::warn!("resize drag failed: {e}");
    }
}

/// Keep the floating panel above other windows (§6.3 📌).
fn set_topmost(app: &AppWindow, on: bool) {
    use slint::winit_030::{WinitWindowAccessor, winit::window::WindowLevel};
    let level = if on {
        WindowLevel::AlwaysOnTop
    } else {
        WindowLevel::Normal
    };
    if app
        .window()
        .with_winit_window(|w| w.set_window_level(level))
        .is_none()
    {
        tracing::warn!("topmost: no winit window yet");
    }
}

/// Minimize the panel window.
fn set_minimized(app: &AppWindow) {
    use slint::winit_030::WinitWindowAccessor;
    if app
        .window()
        .with_winit_window(|w| w.set_minimized(true))
        .is_none()
    {
        tracing::warn!("minimize: no winit window yet");
    }
}

/// `ui.font_scale` as a multiplier.
fn font_scale(s: oa_core::settings::FontScale) -> f32 {
    use oa_core::settings::FontScale as F;
    match s {
        F::P90 => 0.9,
        F::P100 => 1.0,
        F::P110 => 1.1,
        F::P125 => 1.25,
    }
}

/// Whether the OS is in dark mode (Windows: `AppsUseLightTheme` = 0). Defaults to dark.
fn system_prefers_dark() -> bool {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("reg")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
                "/v",
                "AppsUseLightTheme",
            ])
            .output();
        if let Ok(o) = out {
            let text = String::from_utf8_lossy(&o.stdout);
            if let Some(v) = text.split_whitespace().last() {
                return v != "0x1";
            }
        }
    }
    true
}

/// Open a folder or file with the shell (best effort; failures are logged).
fn open_path(path: &std::path::Path) {
    #[cfg(windows)]
    let cmd = std::process::Command::new("explorer.exe").arg(path).spawn();
    #[cfg(not(windows))]
    let cmd = std::process::Command::new("open").arg(path).spawn();
    if let Err(e) = cmd {
        tracing::warn!("could not open {}: {e}", path.display());
    }
}

#[cfg(test)]
mod goal_command_tests {
    use super::{GoalCommand, parse_goal_command};

    #[test]
    fn only_the_old_ocr_default_is_moved() {
        assert!(super::is_old_ocr_default("Ctrl+Shift+X"));
        assert!(super::is_old_ocr_default("ctrl + shift + x"));
        assert!(!super::is_old_ocr_default("Ctrl+Alt+Shift+X"));
        assert!(!super::is_old_ocr_default("Ctrl+Shift+Y"));
    }

    #[test]
    fn goal_commands_are_read_and_others_are_left_alone() {
        assert_eq!(parse_goal_command("/goal"), Some(GoalCommand::Edit));
        assert_eq!(parse_goal_command(" /goal clear "), Some(GoalCommand::Clear));
        assert_eq!(parse_goal_command("/goal 完成"), Some(GoalCommand::Done));
        assert_eq!(
            parse_goal_command("/goal 写一本书\n- 10 章"),
            Some(GoalCommand::Set("写一本书\n- 10 章".into()))
        );
        assert_eq!(parse_goal_command("/goalkeeper"), None);
        assert_eq!(parse_goal_command("goal 写书"), None);
    }
}

#[cfg(test)]
mod send_route_tests {
    use super::{PdfShown, SendRoute, banner_name, pdf_window_title, send_route};
    use oa_core::AppKind;

    fn window(app: AppKind, title: &str, process: &str) -> oa_core::WindowRef {
        oa_core::WindowRef {
            id: oa_core::WindowId(7),
            pid: 1,
            app,
            title: title.into(),
            process: process.into(),
            class: String::new(),
        }
    }

    #[test]
    fn a_message_sent_while_docked_to_a_browser_or_pdf_window_starts_an_agent_task() {
        let ask = "把这个PDF的内容整理成三条要点，写到一个新的Word文档里。";
        for w in [
            window(AppKind::Browser, "无标题 - Google Chrome", "chrome.exe"),
            window(AppKind::PdfViewer, "a.pdf - Adobe Acrobat Reader", "AcroRd32.exe"),
            window(AppKind::TextEditor, "无标题 - 记事本", "notepad.exe"),
            window(AppKind::Other, "MyEditor", "myeditor.exe"),
            window(AppKind::Word, "报告.docx - Word", "WINWORD.EXE"),
        ] {
            assert_eq!(send_route(ask, Some(&w)), SendRoute::Agent, "{}", w.process);
        }
        assert_eq!(send_route(ask, None), SendRoute::Agent);
    }

    #[test]
    fn a_pdf_opened_in_a_browser_tab_stops_counting_once_the_user_switches_tabs() {
        let path = std::path::PathBuf::from(r"C:\Users\u\Desktop\Interrupt-Test.pdf");
        let tab = PdfShown {
            path: path.clone(),
            in_tab: true,
        };
        assert!(tab.still_shown("interrupt-test.pdf - Google Chrome"));
        assert!(!tab.still_shown("新标签页 - Google Chrome"));
        let own = PdfShown { path, in_tab: false };
        assert!(
            own.still_shown("报告标题 - Adobe Acrobat Reader"),
            "a window opened for it"
        );
    }

    #[test]
    fn the_dock_banner_names_the_pdf_or_the_windows_current_title() {
        let chrome = window(AppKind::Browser, "报告.pdf - Google Chrome", "chrome.exe");
        assert_eq!(banner_name(None, &chrome), "报告.pdf");
        let untitled = window(AppKind::Browser, "无标题 - Google Chrome", "chrome.exe");
        let pdf = std::path::Path::new(r"C:\Users\u\Desktop\报告.pdf");
        assert_eq!(banner_name(Some(pdf), &untitled), "报告.pdf");
        assert_eq!(banner_name(None, &untitled), "无标题");
    }

    #[test]
    fn a_pdf_window_still_titled_untitled_is_named_after_its_file() {
        let path = std::path::Path::new(r"C:\Users\u\Desktop\Interrupt-Test.pdf");
        assert_eq!(
            pdf_window_title(path, "无标题 - Google Chrome"),
            "Interrupt-Test.pdf - Google Chrome"
        );
        assert_eq!(
            pdf_window_title(path, "interrupt-test.pdf - Google Chrome"),
            "interrupt-test.pdf - Google Chrome",
            "a title that names the file is kept"
        );
        assert_eq!(pdf_window_title(path, ""), "Interrupt-Test.pdf");
        assert_eq!(
            crate::bridge::dock::document_name(&window(
                AppKind::Browser,
                &pdf_window_title(path, "无标题 - Google Chrome"),
                "chrome.exe"
            )),
            "Interrupt-Test.pdf",
            "the name shown for the docked document"
        );
    }

    #[test]
    fn only_an_explicit_type_command_types_into_the_docked_window() {
        let w = window(AppKind::Other, "MyEditor", "myeditor.exe");
        assert_eq!(
            send_route("/type 你好，世界", Some(&w)),
            SendRoute::Type("你好，世界")
        );
        assert_eq!(send_route("/输入 第一段", Some(&w)), SendRoute::Type("第一段"));
        assert_eq!(
            send_route("/type   ", Some(&w)),
            SendRoute::Agent,
            "nothing to type"
        );
        assert_eq!(send_route("/type 你好", None), SendRoute::Agent, "not docked");
    }
}
