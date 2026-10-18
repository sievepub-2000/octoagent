//! The main program's side of the resident guard (`octoagent-guard`, 2026-10-01).
//!
//! When `guard.enabled` is on, the program starts the guard if it is not running and sends it a
//! heartbeat every two seconds from its own thread - the state of the panel (busy, task,
//! document, shown) and how long the window has not handled its events, so a frozen window is
//! still reported. While the guard answers, it owns the notification-area icon and the program
//! hides its own. When the guard stops answering, the program starts it again (at most once a
//! minute) and shows its own icon meanwhile.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oa_ipc::{Heartbeat, IpcRequest};

const BEAT: Duration = Duration::from_secs(2);

/// `--no-guard` was given.
static DISABLED: AtomicBool = AtomicBool::new(false);

/// Record `--no-guard` (before anything asks [`upkeep_elsewhere`]).
pub fn set_disabled(disabled: bool) {
    DISABLED.store(disabled, Ordering::SeqCst);
}

fn guard_exe() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("octoagent-guard.exe")))
        .filter(|p| p.is_file())
}

/// Whether the resident guard (and its upkeep worker) takes the background work: it is on, not
/// disabled for this run, and installed next to the program.
#[must_use]
pub fn upkeep_elsewhere(settings: &oa_core::settings::Settings) -> bool {
    settings.guard.enabled && !DISABLED.load(Ordering::SeqCst) && guard_exe().is_some()
}
/// The guard answered the last heartbeat.
static UP: AtomicBool = AtomicBool::new(false);
/// `extensions\services`: an MCP server of the same name as a folder there is that service.
static SERVICES_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
/// Background services the agent used, and when.
static IN_USE: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());
/// How long one use keeps a service listed in the heartbeat (and so from stopping as idle).
const IN_USE_FOR: Duration = Duration::from_secs(60);

/// Where the background services are (once, at start).
pub fn set_services_dir(dir: PathBuf) {
    let _ = SERVICES_DIR.set(dir);
}

/// The agent is about to use the MCP server `name`. When it is one of the background services,
/// the next heartbeats ask the guard to start it (one waiting to be needed) and keep it running;
/// `true` when the guard is there to do that.
pub fn service_used(name: &str) -> bool {
    let Some(dir) = SERVICES_DIR.get() else {
        return false;
    };
    if name.contains(['/', '\\', '.']) || !dir.join(name).join("service.toml").is_file() {
        return false;
    }
    IN_USE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(name.to_lowercase(), Instant::now());
    UP.load(Ordering::SeqCst)
}

/// The services used within [`IN_USE_FOR`].
fn services_in_use() -> Vec<String> {
    let mut used = IN_USE.lock().unwrap_or_else(PoisonError::into_inner);
    used.retain(|_, at| at.elapsed() < IN_USE_FOR);
    used.keys().cloned().collect()
}

/// Time between two starts of the guard.
const RESPAWN_EVERY: Duration = Duration::from_secs(60);

/// Modal dialogs open on the UI thread (a file picker): while one is, the thread runs the
/// dialog's own message loop and the panel's timer cannot tick, but the program is not hung.
static MODAL: AtomicU32 = AtomicU32::new(0);

/// Held while a modal dialog runs on the UI thread; see [`modal`].
#[must_use]
pub struct Modal(());

impl Drop for Modal {
    fn drop(&mut self) {
        MODAL.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A modal dialog is about to run on the UI thread (until the returned value is dropped): the
/// heartbeat does not report the UI as stalled meanwhile, so the guard does not end it as hung.
pub fn modal() -> Modal {
    MODAL.fetch_add(1, Ordering::SeqCst);
    Modal(())
}

/// What the heartbeat reports as `ui_stall_ms`: how far the UI thread's last tick is behind,
/// when more than a beat; 0 while a modal dialog is open.
fn ui_stall_ms(behind_ms: u64, modal_open: bool) -> u64 {
    if modal_open || behind_ms <= BEAT.as_millis() as u64 {
        0
    } else {
        behind_ms
    }
}

/// Milliseconds on a monotonic clock (a wall-clock change must not look like a frozen window).
fn now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    u64::try_from(START.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The connection to the guard.
pub struct GuardLink {
    guard_id: String,
    state: Arc<Mutex<Heartbeat>>,
    ui_tick: Arc<AtomicU64>,
    up: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl GuardLink {
    /// Start the heartbeat thread (and the guard, when it is not running). `app_id` is this
    /// program's listener name; `data_dir` is handed on to the guard in portable mode.
    #[must_use]
    pub fn start(app_id: &str, data_dir: Option<PathBuf>) -> Self {
        let link = Self {
            guard_id: oa_ipc::guard_app_id(app_id),
            state: Arc::new(Mutex::new(Heartbeat {
                pid: std::process::id(),
                app_id: app_id.to_owned(),
                ..Heartbeat::default()
            })),
            ui_tick: Arc::new(AtomicU64::new(now_ms())),
            up: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
        };
        let (guard_id, state, ui_tick, up, stop) = (
            link.guard_id.clone(),
            Arc::clone(&link.state),
            Arc::clone(&link.ui_tick),
            Arc::clone(&link.up),
            Arc::clone(&link.stop),
        );
        let app_id = app_id.to_owned();
        let spawned = std::thread::Builder::new()
            .name("oa-guard-link".into())
            .spawn(move || {
                let mut last_spawn: Option<Instant> = None;
                let mut misses = 0u32;
                let mut last_round = Instant::now();
                while !stop.load(Ordering::SeqCst) {
                    // A round takes about one beat; a much longer one means the computer slept.
                    // The window did not stall then, nothing ran: do not report it as frozen.
                    // A modal dialog runs its own loop on the UI thread: the panel's timer waits.
                    let modal_open = MODAL.load(Ordering::SeqCst) > 0;
                    if last_round.elapsed() > BEAT * 5 || modal_open {
                        ui_tick.store(now_ms(), Ordering::SeqCst);
                    }
                    last_round = Instant::now();
                    let mut beat = state.lock().unwrap_or_else(PoisonError::into_inner).clone();
                    beat.services = services_in_use();
                    // The UI thread ticks every 30 ms; more than a beat behind means it is stuck.
                    let behind = now_ms().saturating_sub(ui_tick.load(Ordering::SeqCst));
                    beat.ui_stall_ms = ui_stall_ms(behind, modal_open);
                    let delivered = matches!(oa_ipc::send(&guard_id, &IpcRequest::Heartbeat(beat)), Ok(true));
                    up.store(delivered, Ordering::SeqCst);
                    UP.store(delivered, Ordering::SeqCst);
                    misses = if delivered { 0 } else { misses + 1 };
                    // Not there (first start, or it stopped): start it, at most once a minute.
                    if misses >= 1 && last_spawn.is_none_or(|t| t.elapsed() >= RESPAWN_EVERY) {
                        last_spawn = Some(Instant::now());
                        spawn_guard(&app_id, data_dir.as_deref());
                    }
                    std::thread::sleep(BEAT);
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("guard link thread: {e}");
        }
        link
    }

    /// The window handled its events (called from the UI thread's frequent timer).
    pub fn ui_alive(&self) {
        self.ui_tick.store(now_ms(), Ordering::SeqCst);
    }

    /// What the next heartbeat reports.
    pub fn update(&self, busy: bool, task: &str, doc: &str, visible: bool) {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        s.busy = busy;
        s.task = task.chars().take(120).collect();
        s.doc = doc.chars().take(120).collect();
        s.visible = visible;
    }

    /// The guard answered the last heartbeat.
    #[must_use]
    pub fn is_up(&self) -> bool {
        self.up.load(Ordering::SeqCst)
    }

    /// A Windows notification through the guard's icon (false when the guard is not there).
    pub fn notify(&self, title: &str, text: &str) -> bool {
        if !self.is_up() {
            return false;
        }
        matches!(
            oa_ipc::send(
                &self.guard_id,
                &IpcRequest::Notify {
                    title: title.to_owned(),
                    text: text.to_owned(),
                },
            ),
            Ok(true)
        )
    }

    /// Quitting on purpose: tell the guard not to restart the program.
    pub fn bye(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = oa_ipc::send(
            &self.guard_id,
            &IpcRequest::Bye {
                pid: std::process::id(),
            },
        );
    }

    /// Quitting, or the guard was switched off: stop the heartbeat, say goodbye and ask the guard
    /// to leave (it stops its services as it goes).
    pub fn close(&self) {
        self.bye();
        let _ = oa_ipc::send(&self.guard_id, &IpcRequest::Quit);
    }

    /// Quitting so the guard starts the program again (it asked): no goodbye.
    pub fn leave_for_restart(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Start `octoagent-guard.exe` from the program's folder.
fn spawn_guard(app_id: &str, data_dir: Option<&std::path::Path>) {
    let Some(exe) = guard_exe() else {
        tracing::info!("octoagent-guard.exe is not installed next to the program; running without the guard");
        return;
    };
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("--app-id").arg(app_id);
    if let Some(dir) = data_dir {
        cmd.arg("--data-dir").arg(dir);
    }
    match cmd.spawn() {
        Ok(child) => tracing::info!(pid = child.id(), "resident guard started"),
        Err(e) => tracing::warn!(exe = %exe.display(), "the resident guard could not be started: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_file_picker_is_not_reported_as_a_stalled_window() {
        let long = 120_000;
        assert_eq!(ui_stall_ms(long, false), long);
        assert_eq!(ui_stall_ms(long, true), 0);
        assert_eq!(ui_stall_ms(500, false), 0, "within a beat");
        assert_eq!(MODAL.load(Ordering::SeqCst), 0);
        {
            let _outer = modal();
            let _inner = modal();
            assert_eq!(MODAL.load(Ordering::SeqCst), 2);
        }
        assert_eq!(MODAL.load(Ordering::SeqCst), 0, "closing the dialogs ends it");
    }
}
