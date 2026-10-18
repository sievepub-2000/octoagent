//! `octoagent-guard`: OctoAgent's resident guard (2026-10-01).
//!
//! It owns the notification-area icon (a click opens OctoAgent), starts with Windows when the
//! user wants OctoAgent to, and watches the main program: a crash, a hang or runaway memory
//! makes it start OctoAgent again, which continues the task it was doing (see `supervisor`). It
//! keeps the computer awake while a task runs, shows notifications, and does upkeep (see
//! `upkeep`). The main program starts the guard; the two talk over `oa-ipc`.
//!
//! The guard is deliberately small: no UI toolkit, no model, no Office. Everything that touches a
//! document stays in the main program.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod services;
#[cfg(windows)]
mod supervisor;
#[cfg(windows)]
mod upkeep;
#[cfg(windows)]
mod win;

#[cfg(not(windows))]
fn main() {
    eprintln!("octoagent-guard runs on Windows only");
}

#[cfg(windows)]
fn main() {
    if let Err(e) = guard::run() {
        // No console: the log is the only place left.
        tracing::error!("octoagent-guard: {e}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod guard {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::{Duration, Instant, SystemTime};

    use oa_config::{Paths, SettingsStore};
    use oa_core::settings::Settings;
    use oa_ipc::{Instance, IpcRequest};

    use crate::services::{self, Services};
    use crate::supervisor::{Action, Limits, Notice, Observation, Reason, Supervisor};
    use crate::upkeep::{self, GuardState, Level};
    use crate::win::{self, MenuItem, Process, TrayHandle};

    /// The Run value of the guard.
    const RUN_VALUE: &str = "OctoAgentGuard";
    const TICK: Duration = Duration::from_millis(500);
    /// A changed folder is reported once it has been still this long.
    const SETTLE: Duration = Duration::from_secs(2);

    // Menu commands.
    const CMD_OPEN: u32 = 1;
    const CMD_DOCK: u32 = 2;
    const CMD_SETTINGS: u32 = 3;
    const CMD_LOGS: u32 = 4;
    const CMD_HEALTH: u32 = 5;
    const CMD_OPLOG: u32 = 6;
    const CMD_SCHEDULES: u32 = 7;
    const CMD_BACKUP: u32 = 8;
    const CMD_QUIT: u32 = 9;
    const CMD_STATUS: u32 = 10;
    const CMD_RESTORE: u32 = 11;
    /// Time between two checks of the daily jobs and the scheduled tasks.
    const JOBS_EVERY: Duration = Duration::from_secs(30);
    /// The daily jobs wait for OctoAgent to be idle this long.
    const DAY: u64 = 24 * 3600;
    /// Time between two runs of the upkeep worker (D1-D3).
    const WORKER_EVERY: Duration = Duration::from_secs(30 * 60);
    /// OctoAgent idle this long before the worker starts.
    const WORKER_IDLE: Duration = Duration::from_secs(120);
    /// The daily health check waits this long after the guard starts: WeKnora and the embedding
    /// service take a while to answer, and a check right away reported them as problems.
    const HEALTH_SETTLE: Duration = Duration::from_secs(180);
    /// A pass of the supervisor loop takes about `TICK`; one this long means the computer slept.
    const SUSPEND_GAP: Duration = Duration::from_secs(15);

    /// Command line.
    #[derive(Debug, Default)]
    struct Args {
        /// Started by Windows at sign-in.
        at_login: bool,
        /// The main program's listener name (it passes its own).
        app_id: Option<String>,
        /// Portable / test data folder, handed on to the main program.
        data_dir: Option<PathBuf>,
    }

    fn parse_args() -> Args {
        let mut out = Args::default();
        let mut it = std::env::args().skip(1);
        while let Some(a) = it.next() {
            match a.as_str() {
                "--at-login" => out.at_login = true,
                "--app-id" => out.app_id = it.next(),
                "--data-dir" => out.data_dir = it.next().map(PathBuf::from),
                other => tracing::warn!(arg = other, "unknown argument ignored"),
            }
        }
        out
    }

    /// What the menu and other threads ask of the supervisor thread.
    enum Command {
        Menu(u32),
        Ipc(IpcRequest),
        /// A health check finished on its worker thread (`manual`: asked from the menu).
        HealthDone {
            health: upkeep::Health,
            manual: bool,
        },
        /// A backup finished.
        BackupDone {
            result: Result<PathBuf, String>,
            manual: bool,
        },
        /// Setting WeKnora up for OctoAgent finished (S8).
        ProvisionDone(Result<oa_services::weknora::Report, String>),
        /// Something OctoAgent reloads for changed in `extensions` or `config` (D15).
        Changed(&'static str),
    }

    /// State the menu reads (filled by the supervisor thread).
    #[derive(Default)]
    struct Shared {
        status: String,
    }

    fn load_settings(paths: &Paths) -> (Settings, Option<SystemTime>) {
        let store = SettingsStore::split(&paths.config_dir);
        let settings = match store.load() {
            Ok((s, warnings)) => {
                for w in warnings {
                    tracing::warn!("settings: {w}");
                }
                s
            }
            Err(e) => {
                tracing::warn!("settings could not be read ({e}); using the defaults");
                Settings::default()
            }
        };
        (settings, settings_stamp(paths))
    }

    /// When the settings files last changed.
    fn settings_stamp(paths: &Paths) -> Option<SystemTime> {
        std::fs::read_dir(&paths.config_dir)
            .ok()?
            .flatten()
            .filter_map(|e| e.metadata().ok()?.modified().ok())
            .max()
    }

    pub(crate) fn run() -> Result<(), String> {
        let args = parse_args();
        let paths = match &args.data_dir {
            Some(dir) => Paths::under(dir),
            None => Paths::resolve().map_err(|e| format!("data folders: {e}"))?,
        };
        paths.ensure().map_err(|e| format!("data folders: {e}"))?;
        let _log = oa_telemetry::init(&oa_telemetry::LogConfig {
            logs_dir: paths.logs_dir.clone(),
            level: "info".into(),
            diagnostic: false,
            also_stderr: false,
            retain_days: 7,
            file_prefix: "octoagent-guard".into(),
            operations: false,
        })
        .map_err(|e| format!("log: {e}"))?;
        let (settings, stamp) = load_settings(&paths);

        // Started at sign-in although the user no longer wants that (the Run value is removed
        // below too, but this start was already on its way).
        // The Run entry belongs to the installed copy; a portable copy or a test run
        // (`--data-dir`) never touches it.
        let installed = args.data_dir.is_none();
        if args.at_login && !(settings.guard.enabled && settings.general.autostart) {
            tracing::info!("started at sign-in, but start-up is off: leaving");
            if installed {
                sync_run_entry(&settings);
            }
            return Ok(());
        }

        let main_app_id = args.app_id.clone().unwrap_or_else(|| "OctoAgent".to_owned());
        let guard_id = oa_ipc::guard_app_id(&main_app_id);
        let primary = match oa_ipc::acquire(&guard_id, &[]) {
            Ok(Instance::Primary(p)) => p,
            Ok(Instance::Secondary) => {
                tracing::info!("another guard is running; it was asked to show OctoAgent");
                return Ok(());
            }
            Err(e) => return Err(format!("single instance: {e}")),
        };

        let i18n = Arc::new(oa_i18n::I18n::new(paths.languages_dir.clone()));
        if i18n.set_locale(&settings.general.language).is_err() {
            let _ = i18n.set_locale("system");
        }
        oa_i18n::set_global(Arc::clone(&i18n));
        if installed {
            sync_run_entry(&settings);
        }
        tracing::info!(version = env!("CARGO_PKG_VERSION"), main = %main_app_id, "guard started");

        let main_exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("octoagent.exe")))
            .ok_or("cannot locate octoagent.exe")?;
        let (tx, rx) = mpsc::channel::<Command>();
        let shared = Arc::new(Mutex::new(Shared {
            status: oa_i18n::t("OctoAgent is not running"),
        }));

        // IPC requests become commands of the supervisor thread.
        {
            let tx = tx.clone();
            std::thread::Builder::new()
                .name("guard-ipc".into())
                .spawn(move || {
                    while let Ok(req) = primary.requests().recv() {
                        if tx.send(Command::Ipc(req)).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
        }

        let menu_shared = Arc::clone(&shared);
        let menu = move || {
            let status = menu_shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .status
                .clone();
            vec![
                MenuItem::new(CMD_OPEN, oa_i18n::t("Open OctoAgent")),
                MenuItem::new(CMD_DOCK, oa_i18n::t("Dock to the current window")),
                MenuItem::separator(),
                MenuItem {
                    enabled: false,
                    ..MenuItem::new(CMD_STATUS, status)
                },
                MenuItem::new(CMD_HEALTH, oa_i18n::t("Run the health check")),
                MenuItem::new(CMD_OPLOG, oa_i18n::t("Operation log")),
                MenuItem::new(CMD_SCHEDULES, oa_i18n::t("Scheduled tasks…")),
                MenuItem::new(CMD_BACKUP, oa_i18n::t("Back up now")),
                MenuItem::new(CMD_RESTORE, oa_i18n::t("Restore the latest backup…")),
                MenuItem::new(CMD_LOGS, oa_i18n::t("Open the logs folder")),
                MenuItem::new(CMD_SETTINGS, oa_i18n::t("Settings…")),
                MenuItem::separator(),
                MenuItem::new(CMD_QUIT, oa_i18n::t("Quit OctoAgent")),
            ]
        };
        let menu_tx = tx.clone();
        let on_command = move |id: u32| {
            let _ = menu_tx.send(Command::Menu(id));
        };
        let ctx = Context {
            paths,
            main_exe,
            main_app_id,
            data_dir: args.data_dir.clone(),
            shared,
            settings,
            stamp,
            tx: tx.clone(),
        };
        let launch_main = args.at_login;
        let mut supervisor = None;
        win::run_tray("OctoAgent", CMD_OPEN, menu, on_command, |tray| {
            let spawned = std::thread::Builder::new()
                .name("guard-supervisor".into())
                .spawn(move || supervise(ctx, &rx, &tray, launch_main));
            match spawned {
                Ok(handle) => supervisor = Some(handle),
                Err(e) => tracing::error!("supervisor thread: {e}"),
            }
        })?;
        // The supervisor owns the services and stops them as it returns. Returning from main
        // first ended the process with them still running: the next guard or setup found an
        // embedding gateway nobody owned (2026-10-18).
        if let Some(handle) = supervisor {
            let _ = tx.send(Command::Menu(CMD_QUIT));
            let deadline = Instant::now() + Duration::from_secs(15);
            while !handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                tracing::warn!("the supervisor did not stop in time; services may still run");
            }
        }
        tracing::info!("guard stopped");
        Ok(())
    }

    /// The Run value follows `general.autostart` (and `guard.enabled`): the guard is what starts
    /// with Windows, and it opens OctoAgent in the background.
    fn sync_run_entry(settings: &Settings) {
        let want = settings.guard.enabled && settings.general.autostart;
        let command = std::env::current_exe()
            .ok()
            .map(|exe| format!("\"{}\" --at-login", exe.display()));
        let current = win::run_entry(RUN_VALUE);
        let result = match (want, command) {
            (true, Some(cmd)) if current.as_deref() != Some(cmd.as_str()) => {
                win::set_run_entry(RUN_VALUE, Some(&cmd))
            }
            (false, _) if current.is_some() => win::set_run_entry(RUN_VALUE, None),
            _ => Ok(()),
        };
        if let Err(e) = result {
            tracing::warn!("start-up entry: {e}");
        }
    }

    struct Context {
        paths: Paths,
        main_exe: PathBuf,
        main_app_id: String,
        data_dir: Option<PathBuf>,
        shared: Arc<Mutex<Shared>>,
        settings: Settings,
        stamp: Option<SystemTime>,
        /// For worker threads to report back.
        tx: mpsc::Sender<Command>,
    }

    impl Context {
        /// Run the health check on a worker thread.
        fn start_health(&self, main: upkeep::MainState, manual: bool) {
            let (paths, settings, tx) = (self.paths.clone(), self.settings.clone(), self.tx.clone());
            let _ = std::thread::Builder::new()
                .name("guard-health".into())
                .spawn(move || {
                    let health = upkeep::health_check(&paths, &settings, main);
                    let _ = tx.send(Command::HealthDone { health, manual });
                });
        }

        /// Set WeKnora up for OctoAgent on a worker thread (it waits for both services to answer).
        fn start_provision(&self) {
            let (extensions, tx) = (self.paths.extensions_dir.clone(), self.tx.clone());
            let _ = std::thread::Builder::new()
                .name("guard-provision".into())
                .spawn(move || {
                    let ctx = oa_services::weknora::Ctx::under(&extensions);
                    let result = oa_services::weknora::provision(&ctx).map_err(|e| e.to_string());
                    let _ = tx.send(Command::ProvisionDone(result));
                });
        }

        /// Back up on a worker thread.
        fn start_backup(&self, manual: bool) {
            let (paths, keep, tx) = (
                self.paths.clone(),
                self.settings.guard.backup_keep,
                self.tx.clone(),
            );
            let _ = std::thread::Builder::new()
                .name("guard-backup".into())
                .spawn(move || {
                    let result = upkeep::backup(&paths, keep.max(1));
                    let _ = tx.send(Command::BackupDone { result, manual });
                });
        }

        /// The newest operation log in Notepad.
        fn open_operation_log(&self) {
            let newest = std::fs::read_dir(&self.paths.logs_dir)
                .ok()
                .into_iter()
                .flat_map(|rd| rd.flatten())
                .filter(|e| e.file_name().to_string_lossy().starts_with("operations."))
                .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
            match newest {
                Some(e) => {
                    let _ = std::process::Command::new("notepad.exe").arg(e.path()).spawn();
                }
                None => win::open_path(&self.paths.logs_dir),
            }
        }

        /// Start the upkeep worker (`octoagent --maintain all`) without a window, below normal
        /// priority.
        fn start_worker(&self) -> Option<std::process::Child> {
            use std::os::windows::process::CommandExt;
            let mut cmd = std::process::Command::new(&self.main_exe);
            if let Some(dir) = &self.data_dir {
                cmd.arg("--data-dir").arg(dir);
            }
            cmd.args(["--maintain", "all"])
                // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
                .creation_flags(0x0800_0000 | 0x0000_4000);
            match cmd.spawn() {
                Ok(child) => {
                    tracing::info!(pid = child.id(), "upkeep worker started");
                    Some(child)
                }
                Err(e) => {
                    tracing::warn!("upkeep worker could not be started: {e}");
                    None
                }
            }
        }

        /// Start the main program; returns its process id.
        fn launch(&self, resume: bool, shown: bool) -> Option<u32> {
            let mut cmd = std::process::Command::new(&self.main_exe);
            if let Some(dir) = &self.data_dir {
                cmd.arg("--data-dir").arg(dir);
            }
            if resume {
                cmd.arg("--resume");
            }
            cmd.arg(if shown { "--show" } else { "--start-hidden" });
            match cmd.spawn() {
                Ok(child) => {
                    tracing::info!(pid = child.id(), resume, shown, "OctoAgent started");
                    Some(child.id())
                }
                Err(e) => {
                    tracing::error!(exe = %self.main_exe.display(), "OctoAgent could not be started: {e}");
                    None
                }
            }
        }

        fn send(&self, req: &IpcRequest) -> bool {
            match oa_ipc::send(&self.main_app_id, req) {
                Ok(delivered) => delivered,
                Err(e) => {
                    tracing::warn!(?req, "request to OctoAgent failed: {e}");
                    false
                }
            }
        }

        /// The latest lines of the main program's log, for a crash record.
        fn log_tail(&self, lines: usize) -> String {
            let newest = std::fs::read_dir(&self.paths.logs_dir)
                .ok()
                .into_iter()
                .flat_map(|rd| rd.flatten())
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    n.starts_with("octoagent.") && n.ends_with(".log")
                })
                .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
            let Some(entry) = newest else { return String::new() };
            let text = std::fs::read(entry.path())
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            let all: Vec<&str> = text.lines().collect();
            all[all.len().saturating_sub(lines)..].join("\n")
        }

        fn record_crash(&self, pid: u32, reason: Reason) {
            let stamp = time::OffsetDateTime::now_local()
                .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
                .format(&time::macros::format_description!(
                    "[year][month][day]-[hour][minute][second]"
                ))
                .unwrap_or_default();
            let path = self.paths.crashes_dir.join(format!("guard-{stamp}-{pid}.txt"));
            let body = format!(
                "OctoAgent {version} (pid {pid}) stopped: {reason:?}\n\nLast lines of its log:\n{tail}\n",
                version = env!("CARGO_PKG_VERSION"),
                tail = self.log_tail(200),
            );
            match std::fs::create_dir_all(&self.paths.crashes_dir).and_then(|()| std::fs::write(&path, body))
            {
                Ok(()) => {
                    tracing::warn!(?reason, pid, file = %path.display(), "OctoAgent stopped; record written")
                }
                Err(e) => tracing::warn!(?reason, pid, "crash record not written: {e}"),
            }
        }
    }

    fn notice_text(notice: &Notice) -> (String, String) {
        let why = |r: &Reason| match r {
            Reason::Crashed(_) => oa_i18n::t("it stopped unexpectedly"),
            Reason::Hung => oa_i18n::t("it stopped responding"),
            Reason::Memory => oa_i18n::t("it used too much memory"),
        };
        match notice {
            Notice::Restarted(r) => (
                oa_i18n::t("OctoAgent was restarted"),
                oa_i18n::tf(
                    "OctoAgent was restarted because {}; it continues its task.",
                    &[&why(r)],
                ),
            ),
            Notice::GaveUp(r) => (
                oa_i18n::t("OctoAgent keeps stopping"),
                oa_i18n::tf(
                    "OctoAgent stopped again because {}, three times in ten minutes; it was not restarted. See the logs folder.",
                    &[&why(r)],
                ),
            ),
        }
    }

    /// The supervisor thread: IPC, menu commands, watching, acting.
    fn supervise(mut ctx: Context, rx: &Receiver<Command>, tray: &TrayHandle, launch_at_start: bool) {
        let mut sup = Supervisor::new(Limits::from_settings(&ctx.settings.guard));
        let mut process: Option<Process> = None;
        let mut last_settings_check = Instant::now();
        let mut last_memory = Instant::now() - Duration::from_secs(10);
        let mut memory_mb = None;
        let mut status = String::new();
        let mut low_memory_warned: Option<Instant> = None;
        let mut state = GuardState::load(&ctx.paths);
        let started = Instant::now();
        let mut last_jobs = Instant::now() - JOBS_EVERY;
        let mut watch = upkeep::Watch::default();
        let mut last_watch = Instant::now();
        // Windows reports changes as they happen (2026-10-18; the folders used to be walked every
        // 5 s); the walk stays for a folder that cannot be watched.
        let watch_failed = Arc::new(AtomicBool::new(false));
        let mut changed: BTreeMap<&'static str, Instant> = BTreeMap::new();
        for (what, dir, recursive) in [
            ("extensions", ctx.paths.extensions_dir.clone(), true),
            ("config", ctx.paths.config_dir.clone(), false),
        ] {
            let (tx, failed) = (ctx.tx.clone(), Arc::clone(&watch_failed));
            let spawned = std::thread::Builder::new()
                .name(format!("guard-watch-{what}"))
                .spawn(move || {
                    let result = win::watch_dir(&dir, recursive, |rel| {
                        if rel.is_none_or(|rel| upkeep::change_counts(what, &rel)) {
                            let _ = tx.send(Command::Changed(what));
                        }
                    });
                    if let Err(e) = result {
                        tracing::warn!(what, "watching for changes failed; checking every 5 s: {e}");
                        failed.store(true, Ordering::SeqCst);
                    }
                });
            if spawned.is_err() {
                watch_failed.store(true, Ordering::SeqCst);
            }
        }
        let mut health_running = false;
        let mut backup_running = false;
        let mut schedule_warned: Option<String> = None;
        upkeep::ensure_schedules_file(&ctx.paths.config_dir);
        // Background services (extensions\services): up before OctoAgent needs them; stopped
        // when this function returns (Drop).
        let services_root = ctx.paths.extensions_dir.join("services");
        let _ = std::fs::create_dir_all(&services_root);
        services::prepare_all(&services_root);
        let (mut services, events, problems) = Services::start(&services_root, &ctx.paths.logs_dir);
        // WeKnora set up for OctoAgent (S8): once both services run, and again after a failure
        // (after 1, 5, then 30 minutes).
        let mut provisioning = false;
        let mut provision_failures = 0u32;
        let mut next_provision = Instant::now();
        let mut provision_error: Option<String> = None;
        for p in problems {
            tracing::warn!("service not used: {p}");
        }
        notify_services(&ctx, tray, events);
        let mut worker: Option<std::process::Child> = None;
        // The first run waits a few minutes after the guard starts (not at sign-in at once).
        let mut last_worker = Instant::now() - WORKER_EVERY + Duration::from_secs(300);
        let mut last_busy = Instant::now();
        let mut last_pass = Instant::now();
        if launch_at_start && ctx.settings.general.start_hidden {
            if let Some(pid) = ctx.launch(false, false) {
                sup.watch(pid, Instant::now());
            }
        } else if launch_at_start && let Some(pid) = ctx.launch(false, true) {
            sup.watch(pid, Instant::now());
        }
        loop {
            match rx.recv_timeout(TICK) {
                Ok(Command::Ipc(req)) => match req {
                    IpcRequest::Heartbeat(beat) => {
                        // The services its agent used lately: started when they wait to be needed.
                        let now = Instant::now();
                        let mut events = Vec::new();
                        for name in &beat.services {
                            events.extend(services.want(name, now));
                        }
                        notify_services(&ctx, tray, events);
                        sup.on_heartbeat(beat, now);
                    }
                    IpcRequest::Bye { pid } => sup.on_bye(pid),
                    IpcRequest::Notify { title, text } => {
                        if ctx.settings.guard.notifications {
                            tray.notify(&title, &text, false);
                        }
                    }
                    // Another start of the guard (or the main program's "show") opens OctoAgent.
                    IpcRequest::Show => open_main(&ctx, &mut sup, None),
                    IpcRequest::Quit => {
                        tray.quit();
                        return;
                    }
                    other => tracing::debug!(?other, "request not meant for the guard"),
                },
                Ok(Command::HealthDone { health, manual }) => {
                    health_running = false;
                    state.last_health = upkeep::unix_now();
                    state.save(&ctx.paths);
                    let (problems, repaired) = (health.count(Level::Problem), health.count(Level::Repaired));
                    tracing::info!(problems, repaired, report = ?health.report, "health check done");
                    if (manual || problems > 0) && ctx.settings.guard.notifications {
                        let text = if problems == 0 {
                            oa_i18n::tf("Everything is in order ({} repaired).", &[&repaired.to_string()])
                        } else {
                            let first = health
                                .findings
                                .iter()
                                .find(|f| f.level == Level::Problem)
                                .map(|f| f.text.clone())
                                .unwrap_or_default();
                            oa_i18n::tf(
                                "{} problem(s), {} repaired. First: {}",
                                &[&problems.to_string(), &repaired.to_string(), &first],
                            )
                        };
                        tray.notify(&oa_i18n::t("Health check"), &text, problems > 0);
                    }
                    if manual && let Some(report) = &health.report {
                        let _ = std::process::Command::new("notepad.exe").arg(report).spawn();
                    }
                }
                Ok(Command::Changed(what)) => {
                    changed.insert(what, Instant::now());
                }
                Ok(Command::ProvisionDone(result)) => {
                    provisioning = false;
                    match result {
                        Ok(report) => {
                            provision_failures = 0;
                            provision_error = None;
                            tracing::info!(?report, "WeKnora is set up for OctoAgent");
                            if (!report.created.is_empty() || report.server_json_written)
                                && sup.pid().is_some()
                            {
                                ctx.send(&IpcRequest::Reload {
                                    what: "services".to_owned(),
                                });
                            }
                        }
                        Err(why) => {
                            provision_failures += 1;
                            let wait = match provision_failures {
                                1 => 60,
                                2 => 300,
                                _ => 1800,
                            };
                            next_provision = Instant::now() + Duration::from_secs(wait);
                            tracing::warn!(%why, retry_in_s = wait, "WeKnora not set up");
                            // Once per distinct problem.
                            if provision_error.as_deref() != Some(why.as_str())
                                && ctx.settings.guard.notifications
                            {
                                tray.notify(&oa_i18n::t("Background services"), &why, true);
                            }
                            provision_error = Some(why);
                        }
                    }
                }
                Ok(Command::BackupDone { result, manual }) => {
                    backup_running = false;
                    match result {
                        Ok(dir) => {
                            state.last_backup = upkeep::unix_now();
                            state.save(&ctx.paths);
                            tracing::info!(dir = %dir.display(), "backup done");
                            if manual {
                                tray.notify(
                                    &oa_i18n::t("Backup"),
                                    &oa_i18n::tf("Backed up to {}", &[&dir.display().to_string()]),
                                    false,
                                );
                            }
                        }
                        Err(e) => {
                            tracing::warn!("backup failed: {e}");
                            if manual || ctx.settings.guard.notifications {
                                tray.notify(
                                    &oa_i18n::t("Backup"),
                                    &oa_i18n::tf("The backup failed: {}", &[&e]),
                                    true,
                                );
                            }
                        }
                    }
                }
                Ok(Command::Menu(id)) => match id {
                    CMD_OPEN => open_main(&ctx, &mut sup, Some(IpcRequest::Toggle)),
                    CMD_HEALTH if !health_running => {
                        health_running = true;
                        let main = main_state(&sup);
                        ctx.start_health(main, true);
                    }
                    CMD_OPLOG => ctx.open_operation_log(),
                    CMD_SCHEDULES => {
                        let file = upkeep::ensure_schedules_file(&ctx.paths.config_dir);
                        let _ = std::process::Command::new("notepad.exe").arg(file).spawn();
                    }
                    CMD_BACKUP if !backup_running => {
                        backup_running = true;
                        ctx.start_backup(true);
                    }
                    CMD_RESTORE if backup_running => tray.notify(
                        &oa_i18n::t("Restore the backup"),
                        &oa_i18n::t("A backup is being made; try again in a minute."),
                        true,
                    ),
                    CMD_RESTORE => {
                        // The upkeep worker has the databases open: it goes first.
                        if let Some(mut w) = worker.take() {
                            let _ = w.kill();
                            let _ = w.wait();
                        }
                        restore_latest(&ctx, &mut sup, &mut process, tray);
                    }
                    CMD_DOCK => open_main(&ctx, &mut sup, Some(IpcRequest::DockForeground)),
                    CMD_SETTINGS => open_main(
                        &ctx,
                        &mut sup,
                        Some(IpcRequest::OpenPage {
                            page: "settings".into(),
                        }),
                    ),
                    CMD_LOGS => win::open_path(&ctx.paths.logs_dir),
                    CMD_QUIT => {
                        if let Some(mut w) = worker.take() {
                            let _ = w.kill();
                        }
                        if let Some(pid) = sup.pid() {
                            sup.on_bye(pid);
                            ctx.send(&IpcRequest::Quit);
                        }
                        win::keep_awake(false);
                        tray.quit();
                        return;
                    }
                    _ => {}
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }

            let now = Instant::now();
            if now.duration_since(last_pass) >= SUSPEND_GAP {
                tracing::info!(
                    secs = now.duration_since(last_pass).as_secs(),
                    "the computer was asleep; OctoAgent gets a fresh grace period"
                );
                sup.resumed(now);
            }
            last_pass = now;
            // Settings changed on disk (the settings page, or by hand).
            if now.duration_since(last_settings_check) >= Duration::from_secs(5) {
                last_settings_check = now;
                let stamp = settings_stamp(&ctx.paths);
                if stamp != ctx.stamp {
                    let (settings, stamp) = load_settings(&ctx.paths);
                    ctx.settings = settings;
                    ctx.stamp = stamp;
                    // Switched off (on the settings page or in the file): the guard leaves.
                    if !ctx.settings.guard.enabled {
                        tracing::info!("the guard was switched off in the settings; leaving");
                        if ctx.data_dir.is_none() {
                            sync_run_entry(&ctx.settings);
                        }
                        if let Some(mut w) = worker.take() {
                            let _ = w.kill();
                        }
                        win::keep_awake(false);
                        tray.quit();
                        return;
                    }
                    sup.set_limits(Limits::from_settings(&ctx.settings.guard));
                    if ctx.data_dir.is_none() {
                        sync_run_entry(&ctx.settings);
                    }
                    tracing::info!("settings reloaded");
                }
            }

            // The process handle follows the watched pid.
            if process.as_ref().map(Process::pid) != sup.pid() {
                process = sup.pid().and_then(Process::open);
                memory_mb = None;
            }
            let exited = process
                .as_ref()
                .and_then(|p| p.exit_code().map(|code| (p.pid(), code)));
            if now.duration_since(last_memory) >= Duration::from_secs(5) {
                last_memory = now;
                memory_mb = process.as_ref().and_then(Process::memory_mb);
                // The whole computer is short of memory (D7): say so, at most every half hour.
                if win::memory_load().is_some_and(|load| load >= 95)
                    && low_memory_warned.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1800))
                {
                    low_memory_warned = Some(now);
                    tracing::warn!("physical memory is almost full");
                    if ctx.settings.guard.notifications {
                        tray.notify(
                            &oa_i18n::t("Memory is almost full"),
                            &oa_i18n::t("Windows is almost out of memory. Close programs you do not need; OctoAgent may slow down or be restarted."),
                            true,
                        );
                    }
                }
            }
            let actions = sup.tick(Observation { exited, memory_mb }, now);
            if exited.is_some() {
                process = None;
            }
            for action in actions {
                match action {
                    Action::Launch { resume, shown } => {
                        if let Some(pid) = ctx.launch(resume, shown) {
                            sup.watch(pid, Instant::now());
                        }
                    }
                    Action::Send(req) => {
                        ctx.send(&req);
                    }
                    Action::Terminate { pid } => {
                        tracing::warn!(pid, "ending OctoAgent");
                        if let Some(p) = process.as_ref().filter(|p| p.pid() == pid) {
                            p.terminate();
                        }
                    }
                    Action::KeepAwake(on) => win::keep_awake(on),
                    Action::RecordCrash { pid, reason } => ctx.record_crash(pid, reason),
                    Action::Notify(notice) => {
                        if ctx.settings.guard.notifications {
                            let (title, text) = notice_text(&notice);
                            tray.notify(&title, &text, matches!(notice, Notice::GaveUp(_)));
                        }
                    }
                }
            }

            // Changes on disk (D15): OctoAgent reloads what changed.
            if now.duration_since(last_watch) >= Duration::from_secs(5) {
                last_watch = now;
                // WeKnora waiting to be needed is started for its first setup (or a repair).
                if !provisioning && now >= next_provision && provision_pending(&ctx.paths.extensions_dir) {
                    for name in ["embedding", "weknora"] {
                        let events = services.want(name, now);
                        notify_services(&ctx, tray, events);
                    }
                }
                let events = services.tick(now);
                notify_services(&ctx, tray, events);
                if !provisioning
                    && now >= next_provision
                    && needs_provision(&ctx.paths.extensions_dir, &services)
                {
                    provisioning = true;
                    // Checked again in a minute at the earliest even when this run ends early.
                    next_provision = now + Duration::from_secs(60);
                    ctx.start_provision();
                }
                if watch_failed.load(Ordering::SeqCst) {
                    for what in watch.changed(&ctx.paths) {
                        changed.insert(what, now - SETTLE);
                    }
                }
            }
            // Reported once the folder has been still for a moment (a copy in progress keeps
            // changing it).
            let settled: Vec<&'static str> = changed
                .iter()
                .filter(|(_, at)| now.duration_since(**at) >= SETTLE)
                .map(|(what, _)| *what)
                .collect();
            for what in settled {
                changed.remove(what);
                if sup.pid().is_some() {
                    tracing::info!(what, "files changed on disk; asking OctoAgent to reload");
                    ctx.send(&IpcRequest::Reload {
                        what: what.to_owned(),
                    });
                }
            }

            // The upkeep worker (D1-D3): while OctoAgent is idle; a task that starts ends it (what
            // it did stays done, the rest waits for the next run).
            let busy = sup.beat().is_some_and(|b| b.busy);
            if busy {
                last_busy = now;
            }
            if let Some(w) = worker.as_mut() {
                match w.try_wait() {
                    Ok(Some(status)) => {
                        tracing::info!(%status, "upkeep worker finished");
                        worker = None;
                    }
                    Ok(None) if busy => {
                        tracing::info!("a task started; upkeep worker stopped until the next run");
                        let _ = w.kill();
                        let _ = w.wait();
                        worker = None;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        tracing::warn!("upkeep worker: {e}");
                        worker = None;
                    }
                }
            } else if !busy
                && now.duration_since(last_busy) >= WORKER_IDLE
                && now.duration_since(last_worker) >= WORKER_EVERY
            {
                last_worker = now;
                worker = ctx.start_worker();
            }

            // Daily jobs (when OctoAgent is not working) and scheduled tasks.
            if now.duration_since(last_jobs) >= JOBS_EVERY {
                last_jobs = now;
                let main = main_state(&sup);
                let today_secs = upkeep::unix_now();
                if !main.busy {
                    if ctx.settings.guard.health_check_daily
                        && !health_running
                        && now.duration_since(started) >= HEALTH_SETTLE
                        && today_secs.saturating_sub(state.last_health) >= DAY
                    {
                        health_running = true;
                        ctx.start_health(main, false);
                    }
                    if ctx.settings.guard.backup_keep > 0
                        && !backup_running
                        && today_secs.saturating_sub(state.last_backup) >= DAY
                    {
                        backup_running = true;
                        ctx.start_backup(false);
                    }
                }
                match upkeep::load_schedules(&ctx.paths.config_dir) {
                    Ok(tasks) => {
                        schedule_warned = None;
                        let local = time::OffsetDateTime::now_local()
                            .unwrap_or_else(|_| time::OffsetDateTime::now_utc());
                        for task in upkeep::due(&tasks, local, &state.schedule_runs) {
                            tracing::info!(name = %task.name, "scheduled task due");
                            run_scheduled(&ctx, &mut sup, &task.instruction);
                            state.schedule_runs.insert(
                                task.name.clone(),
                                format!(
                                    "{:04}-{:02}-{:02}",
                                    local.year(),
                                    u8::from(local.month()),
                                    local.day()
                                ),
                            );
                            state.save(&ctx.paths);
                        }
                    }
                    Err(e) => {
                        // Said once per distinct problem.
                        if schedule_warned.as_deref() != Some(e.as_str()) {
                            tracing::warn!("scheduled tasks: {e}");
                            if ctx.settings.guard.notifications {
                                tray.notify(&oa_i18n::t("Scheduled tasks"), &e, true);
                            }
                            schedule_warned = Some(e);
                        }
                    }
                }
            }

            // The tooltip and the menu's status line.
            let new_status = match sup.beat() {
                Some(b) if b.busy => oa_i18n::tf("OctoAgent is working: {}", &[&clip(&b.task, 60)]),
                Some(_) => oa_i18n::t("OctoAgent is ready"),
                None if sup.pid().is_some() => oa_i18n::t("OctoAgent is starting…"),
                None => oa_i18n::t("OctoAgent is not running"),
            };
            if new_status != status {
                status = new_status;
                tray.tip(&format!("OctoAgent · {status}"));
                ctx.shared.lock().unwrap_or_else(PoisonError::into_inner).status = status.clone();
            }
        }
    }

    /// Whether WeKnora still needs setting up for OctoAgent: it is installed and running (with the
    /// embedding service), and the set-up is incomplete, failed last time, or its MCP server file
    /// is gone.
    fn needs_provision(extensions: &std::path::Path, services: &Services) -> bool {
        let up = |name: &str| {
            services
                .states()
                .iter()
                .any(|(n, s)| n == name && matches!(s, services::State::Running | services::State::External))
        };
        up("weknora") && up("embedding") && provision_pending(extensions)
    }

    /// WeKnora is not (fully) set up for OctoAgent, or its last setup failed.
    fn provision_pending(extensions: &std::path::Path) -> bool {
        let ctx = oa_services::weknora::Ctx::under(extensions);
        let state = oa_services::weknora::State::load(&ctx.state_path());
        !state.complete() || state.last_error.is_some() || !ctx.server_json().is_file()
    }

    /// Tell the user about services that were restarted or given up.
    fn notify_services(ctx: &Context, tray: &TrayHandle, events: Vec<services::Event>) {
        for e in events {
            let (text, warning) = match &e {
                services::Event::Restarted(name) => (
                    oa_i18n::tf(
                        "The background service {} stopped and was started again.",
                        &[name],
                    ),
                    false,
                ),
                services::Event::GaveUp(name) => (
                    oa_i18n::tf(
                        "The background service {} keeps stopping; it was left stopped. See its log in the logs folder.",
                        &[name],
                    ),
                    true,
                ),
                services::Event::StartFailed { name, why } => (
                    oa_i18n::tf("The background service {} could not be started: {}", &[name, why]),
                    true,
                ),
            };
            tracing::info!(?e, "service event");
            if ctx.settings.guard.notifications {
                tray.notify(&oa_i18n::t("Background services"), &text, warning);
            }
        }
    }

    fn main_state(sup: &Supervisor) -> upkeep::MainState {
        upkeep::MainState {
            running: sup.pid().is_some(),
            busy: sup.beat().is_some_and(|b| b.busy),
        }
    }

    /// Hand a scheduled instruction to OctoAgent, starting it (in the background) first when it
    /// is not running.
    fn run_scheduled(ctx: &Context, sup: &mut Supervisor, instruction: &str) {
        let req = IpcRequest::RunTask {
            text: instruction.to_owned(),
        };
        // Already listening (perhaps before its first heartbeat): no second start.
        if ctx.send(&req) {
            return;
        }
        if sup.pid().is_none()
            && let Some(pid) = ctx.launch(false, false)
        {
            sup.watch(pid, Instant::now());
        }
        // Delivered once it listens.
        let app_id = ctx.main_app_id.clone();
        std::thread::spawn(move || {
            for _ in 0..120 {
                std::thread::sleep(Duration::from_millis(500));
                if matches!(oa_ipc::send(&app_id, &req), Ok(true)) {
                    return;
                }
            }
            tracing::warn!("a scheduled task could not be handed to OctoAgent");
        });
    }

    /// Restore the latest backup after asking: OctoAgent is closed first and started again after.
    fn restore_latest(ctx: &Context, sup: &mut Supervisor, process: &mut Option<Process>, tray: &TrayHandle) {
        let Some(from) = upkeep::latest_backup(&ctx.paths) else {
            tray.notify(
                &oa_i18n::t("Backup"),
                &oa_i18n::t("There is no backup yet."),
                true,
            );
            return;
        };
        let question = oa_i18n::tf(
            "Replace the current conversations, memory, knowledge base and settings with the backup {}? Everything changed since then is lost. OctoAgent is closed while this happens.",
            &[&from
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()],
        );
        if !win::confirm(&oa_i18n::t("Restore the backup"), &question) {
            return;
        }
        // Close OctoAgent (on purpose: not a crash) and wait for it to go.
        let was_running = sup.pid();
        if let Some(pid) = was_running {
            sup.on_bye(pid);
            ctx.send(&IpcRequest::Quit);
            for _ in 0..40 {
                if process.as_ref().is_none_or(|p| p.exit_code().is_some()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            if let Some(p) = process.as_ref().filter(|p| p.exit_code().is_none()) {
                p.terminate();
            }
        }
        let result = upkeep::restore(&ctx.paths, &from);
        match &result {
            Ok(()) => tracing::warn!(from = %from.display(), "backup restored"),
            Err(e) => tracing::error!("restore failed: {e}"),
        }
        let text = match result {
            Ok(()) => oa_i18n::t("The backup was restored."),
            Err(e) => oa_i18n::tf("The backup could not be restored: {}", &[&e]),
        };
        tray.notify(&oa_i18n::t("Restore the backup"), &text, false);
        if was_running.is_some()
            && let Some(pid) = ctx.launch(false, true)
        {
            sup.watch(pid, Instant::now());
        }
    }

    fn clip(s: &str, n: usize) -> String {
        let t: String = s.chars().take(n).collect();
        if s.chars().count() > n {
            format!("{t}…")
        } else {
            t
        }
    }

    /// Bring OctoAgent up: send `then` to the running program, or start it (shown) when it is not
    /// running.
    fn open_main(ctx: &Context, sup: &mut Supervisor, then: Option<IpcRequest>) {
        let req = then.clone().unwrap_or(IpcRequest::Show);
        // Already listening (perhaps before its first heartbeat): no second start.
        if ctx.send(&req) {
            return;
        }
        // Not running (or not answering yet): a fresh start shows the window; a requested page is
        // sent once it listens.
        if sup.pid().is_none() {
            if let Some(pid) = ctx.launch(false, true) {
                sup.watch(pid, Instant::now());
                if let Some(req) = then.filter(|r| !matches!(r, IpcRequest::Toggle | IpcRequest::Show)) {
                    let app_id = ctx.main_app_id.clone();
                    std::thread::spawn(move || {
                        for _ in 0..40 {
                            std::thread::sleep(Duration::from_millis(500));
                            if matches!(oa_ipc::send(&app_id, &req), Ok(true)) {
                                break;
                            }
                        }
                    });
                }
            }
        }
    }
}
