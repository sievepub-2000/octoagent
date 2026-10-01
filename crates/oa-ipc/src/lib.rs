//! Single instance + IPC (§4.3). Implemented by task card v1-I1.
//!
//! The first process to call [`acquire`] creates a local-socket listener and becomes the
//! `Primary` instance. Any later process with the same `app_id` (and the same user) connects
//! to that listener, forwards its pending [`IpcRequest`]s and should exit (`Secondary`).
//!
//! The main program and the resident guard (`octoagent-guard`, 2026-10-01) each hold their own
//! listener and talk through [`send`]: the main program sends heartbeats to the guard,
//! the guard sends commands (show, restart, reload…) to the main program. See [`guard_app_id`].

use interprocess::local_socket::{GenericNamespaced, ListenerOptions, Stream, prelude::*};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Max bytes accepted on a single protocol line (anything larger is rejected).
const MAX_LINE_BYTES: u64 = 64 * 1024;
/// How long a client waits for the server's acknowledgement.
const ACK_TIMEOUT: Duration = Duration::from_secs(2);
/// Poll interval while joining the listener thread on `Primary` drop.
const JOIN_POLL: Duration = Duration::from_millis(10);
/// Max time `Primary::drop` waits for the listener thread.
const JOIN_BUDGET: Duration = Duration::from_secs(1);

/// The resident guard's listener name for the main program listening as `main_app_id`
/// (`OctoAgent` -> `OctoAgentGuard`; a portable copy has its own pair).
#[must_use]
pub fn guard_app_id(main_app_id: &str) -> String {
    format!("{main_app_id}Guard")
}

/// What the main program tells the guard every few seconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Heartbeat {
    /// The main program's process id.
    pub pid: u32,
    /// The listener name of that main program (what the guard sends its commands to).
    pub app_id: String,
    /// A task is running.
    pub busy: bool,
    /// Its instruction, shortened (empty when idle).
    pub task: String,
    /// The docked document, as shown in the panel (empty when none).
    pub doc: String,
    /// The window is shown.
    pub visible: bool,
    /// Milliseconds since the window last handled its events (0 when it is responsive): the
    /// heartbeat comes from its own thread, so a frozen window still reports.
    pub ui_stall_ms: u64,
}

/// A request one instance sends to the already-running primary instance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcRequest {
    /// Bring the panel up.
    Show,
    NewPanel,
    DockForeground,
    InstallTheme {
        path: PathBuf,
    },
    InstallLanguage {
        path: PathBuf,
    },
    /// Open some other file (e.g. as an attachment) with OctoAgent.
    Open {
        path: PathBuf,
    },
    Quit,
    // ── main program → guard ──
    /// The main program is alive (every 2 s).
    Heartbeat(Heartbeat),
    /// The main program is quitting on purpose: do not restart it.
    Bye {
        pid: u32,
    },
    /// Show a Windows notification.
    Notify {
        title: String,
        text: String,
    },
    // ── guard → main program ──
    /// Show the panel when hidden, hide it when shown (the tray icon's click).
    Toggle,
    /// Show the panel on one page ("settings", "about", "memory"…).
    OpenPage {
        page: String,
    },
    /// Save the running task's journal and quit: the guard starts the program again.
    PrepareRestart,
    /// Memory is high: drop caches and compact the conversation early.
    ReleaseMemory,
    /// Files under `extensions\` changed: reload what uses them.
    Reload {
        what: String,
    },
    /// Run an instruction as if the user typed it (scheduled tasks).
    RunTask {
        text: String,
    },
}

/// Errors that can happen while acquiring the single-instance lock.
#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol: {0}")]
    Protocol(String),
}

/// Result of [`acquire`].
pub enum Instance {
    /// This process is the first instance; `requests` receives requests from other instances
    /// on a background thread (named "oa-ipc").
    Primary(Primary),
    /// Another instance is running; every request in `forward` was delivered and acknowledged
    /// (this process should exit).
    Secondary,
}

type Waker = Arc<Mutex<Option<Box<dyn Fn() + Send + 'static>>>>;

/// The primary (first) instance. Dropping it stops the background listener thread.
pub struct Primary {
    rx: Receiver<IpcRequest>,
    name: String,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    waker: Waker,
}

impl Primary {
    /// Receiving end: one element per request. Stops listening when `Primary` is dropped.
    pub fn requests(&self) -> &Receiver<IpcRequest> {
        &self.rx
    }

    /// Register a callback invoked on the listener thread for every request received (an
    /// alternative to polling [`Self::requests`]; the app uses it to wake the UI loop).
    pub fn set_waker(&self, waker: Box<dyn Fn() + Send + 'static>) {
        *self.waker.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
    }
}

impl Drop for Primary {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocking accept() by connecting once to our own name.
        if let Ok(name) = self.name.as_str().to_ns_name::<GenericNamespaced>()
            && let Ok(_conn) = Stream::connect(name)
        {
            // Connection accepted; the thread will notice `stop` and exit.
        }
        if let Some(handle) = self.handle.take() {
            let deadline = Instant::now() + JOIN_BUDGET;
            while !handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(JOIN_POLL);
            }
            // If it is still alive we simply detach; the thread exits on its own once the
            // (now dropped) listener is released. No panic can leak: the thread body catches
            // panics per connection.
        }
    }
}

/// FNV-1a 64-bit hash, rendered as 16 hex digits (used to derive the per-user pipe name).
pub(crate) fn fnv1a_64(input: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Current user key: hash of `USERNAME` (Windows) or `USER`, falling back to "unknown".
fn user_key() -> String {
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "unknown".to_string());
    fnv1a_64(&user)
}

/// Socket/pipe name for an app id: `{app_id}-{user_key}.sock`.
fn socket_name(app_id: &str) -> String {
    format!("{app_id}-{}.sock", user_key())
}

/// Read one newline-terminated acknowledgement line and check its `ok` flag.
fn read_ack(conn: &mut impl Read) -> Result<(), IpcError> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1];
    loop {
        match conn.read(&mut tmp) {
            Ok(0) => break,
            Ok(_) => {
                buf.push(tmp[0]);
                if tmp[0] == b'\n' {
                    break;
                }
                if buf.len() as u64 > MAX_LINE_BYTES {
                    return Err(IpcError::Protocol("ack too large".into()));
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let v: serde_json::Value =
        serde_json::from_str(text.trim()).map_err(|e| IpcError::Protocol(format!("bad ack: {e}")))?;
    if v.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        Ok(())
    } else {
        Err(IpcError::Protocol(format!(
            "server rejected request: {}",
            text.trim()
        )))
    }
}

/// Try to connect to an existing instance and forward one request; returns `true` on success.
fn try_forward(name: &str, req: &IpcRequest) -> Result<bool, IpcError> {
    let ns = name.to_ns_name::<GenericNamespaced>()?;
    let mut conn = match Stream::connect(ns) {
        Ok(c) => c,
        Err(_) => return Ok(false),
    };
    let line = serde_json::to_string(req).map_err(|e| IpcError::Protocol(e.to_string()))?;
    conn.write_all(line.as_bytes())
        .and_then(|()| conn.write_all(b"\n"))?;
    conn.flush()?;

    // Read the acknowledgement with a 2 s timeout: interprocess sync streams have no
    // portable read timeout, so we do it on a helper thread + channel.
    let (tx, rx) = std::sync::mpsc::channel::<Result<(), IpcError>>();
    // The reader thread moves the stream in and reports through `tx`; on timeout we leak the
    // thread (it unblocks with EOF when the process exits), so the stream is leaked with it.
    let reader = std::thread::spawn(move || {
        let mut conn = std::mem::ManuallyDrop::new(conn);
        let result = read_ack(&mut *conn);
        // The receiver is gone after a timeout; nothing to report to then.
        let _ = tx.send(result);
    });
    match rx.recv_timeout(ACK_TIMEOUT) {
        Ok(res) => {
            // The reader thread already returned; join it to reap resources.
            let _ = reader.join();
            res?;
            Ok(true)
        }
        Err(_) => {
            // Timed out: the reader thread is stuck on a blocking read, but the connection
            // dies when the process exits, so it will unblock with EOF. Do not join.
            Err(IpcError::Protocol("ack timeout".into()))
        }
    }
}

/// Send one request to the instance listening as `app_id` (same user). `Ok(false)` when none
/// is listening; an error when it answered badly or not within 2 s.
pub fn send(app_id: &str, req: &IpcRequest) -> Result<bool, IpcError> {
    try_forward(&socket_name(app_id), req)
}

/// Forward all requests (or a single `Show` if none), returning `true` if this process is a
/// secondary instance.
fn forward_all(name: &str, forward: &[IpcRequest]) -> Result<bool, IpcError> {
    let first = match forward.first() {
        Some(r) => r,
        None => &IpcRequest::Show,
    };
    if !try_forward(name, first)? {
        return Ok(false);
    }
    // `first` is the synthesised `Show` when the list is empty, so there is no tail to send.
    for req in forward.iter().skip(1) {
        try_forward(name, req)?;
    }
    Ok(true)
}

/// Acquire the single-instance role for `app_id`. See module docs / task card for semantics.
pub fn acquire(app_id: &str, forward: &[IpcRequest]) -> Result<Instance, IpcError> {
    let name = socket_name(app_id);

    // Fast path: an instance is already listening.
    if forward_all(&name, forward)? {
        return Ok(Instance::Secondary);
    }

    // Become the primary; on a race (AddrInUse) wait 100 ms and retry the connect, up to 3 times.
    let mut listener = None;
    for attempt in 0..3u32 {
        let ns = name.as_str().to_ns_name::<GenericNamespaced>()?;
        match ListenerOptions::new().name(ns).create_sync() {
            Ok(l) => {
                listener = Some(l);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                std::thread::sleep(Duration::from_millis(100));
                if forward_all(&name, forward)? {
                    return Ok(Instance::Secondary);
                }
                if attempt == 2 {
                    return Err(IpcError::Protocol(format!(
                        "socket name {name} is occupied and no instance answers"
                    )));
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    let Some(listener) = listener else {
        return Err(IpcError::Protocol(format!(
            "could not acquire socket name {name}"
        )));
    };

    let (tx, rx) = mpsc::channel::<IpcRequest>();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let waker: Waker = Arc::new(Mutex::new(None));
    let waker_thread = Arc::clone(&waker);
    let thread_name = name.clone();

    let handle = std::thread::Builder::new()
        .name("oa-ipc".to_string())
        .spawn(move || {
            listener_thread(listener, &thread_name, tx, stop_thread, waker_thread);
        })
        .map_err(|e| {
            IpcError::Io(std::io::Error::other(format!(
                "spawn oa-ipc listener thread: {e}"
            )))
        })?;

    Ok(Instance::Primary(Primary {
        rx,
        name,
        stop,
        handle: Some(handle),
        waker,
    }))
}

/// Body of the background listener thread.
fn listener_thread(
    listener: interprocess::local_socket::Listener,
    _name: &str,
    tx: mpsc::Sender<IpcRequest>,
    stop: Arc<AtomicBool>,
    waker: Waker,
) {
    for conn in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match conn {
            Ok(conn) => {
                // One thread per connection: a client that connects and never sends a newline
                // would otherwise block every later launch behind its blocking read. A panic
                // in a handler only ends that handler thread.
                let tx = tx.clone();
                let waker = Arc::clone(&waker);
                let spawned = std::thread::Builder::new()
                    .name("oa-ipc-conn".to_string())
                    .spawn(move || handle_conn(conn, tx, waker));
                if let Err(e) = spawned {
                    tracing::error!("oa-ipc: cannot spawn a connection handler: {e}");
                }
            }
            Err(e) => tracing::warn!("oa-ipc: incoming connection failed: {e}"),
        }
    }
}

/// Handle one client connection: read one JSON line, reply with an ack, dispatch.
fn handle_conn(mut conn: Stream, tx: mpsc::Sender<IpcRequest>, waker: Waker) {
    let mut line = Vec::new();
    let mut tmp = [0u8; 1];
    loop {
        match conn.read(&mut tmp) {
            Ok(0) => break,
            Ok(_) => {
                line.push(tmp[0]);
                if tmp[0] == b'\n' {
                    break;
                }
                if line.len() as u64 > MAX_LINE_BYTES {
                    tracing::warn!("oa-ipc: request line exceeds 64 KiB; dropping connection");
                    return;
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                tracing::warn!("oa-ipc: read error: {e}");
                return;
            }
        }
    }

    let text = String::from_utf8_lossy(&line);
    let trimmed = text.trim();
    match serde_json::from_str::<IpcRequest>(trimmed) {
        Ok(req) => {
            let _ = conn.write_all(b"{\"ok\":true}\n");
            let _ = conn.flush();
            // Send first, then wake, so a waker that drains the channel sees the request.
            if tx.send(req).is_err() {
                tracing::warn!("oa-ipc: request channel closed; dropping request");
                return;
            }
            if let Some(cb) = waker.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                cb();
            }
        }
        Err(e) => {
            tracing::warn!("oa-ipc: unparseable request line: {e}");
            let msg = e.to_string().replace('\\', "\\\\").replace('"', "\\\"");
            let resp = format!("{{\"ok\":false,\"error\":\"{msg}\"}}\n");
            let _ = conn.write_all(resp.as_bytes());
            let _ = conn.flush();
        }
    }
}

/// Parse command-line arguments (without the program name) into requests.
///
/// Recognized: `--install-theme <f>`, `--install-language <f>`, `--new-panel`, `--dock`,
/// `--quit`. A bare file argument maps by extension: `.octheme` → `InstallTheme`,
/// `.oalang` → `InstallLanguage`, anything else → `Open`. Unknown `--flags` are ignored
/// with a warning.
pub fn requests_from_args<I: IntoIterator<Item = String>>(args: I) -> Vec<IpcRequest> {
    let mut out = Vec::new();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--install-theme" => match iter.next() {
                Some(f) => out.push(IpcRequest::InstallTheme {
                    path: PathBuf::from(f),
                }),
                None => tracing::warn!("oa-ipc: --install-theme requires a file argument"),
            },
            "--install-language" => match iter.next() {
                Some(f) => out.push(IpcRequest::InstallLanguage {
                    path: PathBuf::from(f),
                }),
                None => tracing::warn!("oa-ipc: --install-language requires a file argument"),
            },
            "--new-panel" => out.push(IpcRequest::NewPanel),
            "--dock" => out.push(IpcRequest::DockForeground),
            "--quit" => out.push(IpcRequest::Quit),
            other => {
                if let Some(flag) = other.strip_prefix("--") {
                    tracing::warn!("oa-ipc: ignoring unknown flag --{flag}");
                } else {
                    out.push(request_from_path(other));
                }
            }
        }
    }
    out
}

/// Map a bare file argument to a request by its extension.
fn request_from_path(path: &str) -> IpcRequest {
    let p = PathBuf::from(path);
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "octheme" => IpcRequest::InstallTheme { path: p },
        "oalang" => IpcRequest::InstallLanguage { path: p },
        _ => IpcRequest::Open { path: p },
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)] // tests may fail loudly
mod tests {
    use super::*;

    /// Unique app id per test run so we never collide with a real instance.
    fn unique_app_id(tag: &str) -> String {
        let r = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        format!("OctoAgentTest-{tag}-{}-{r:x}", std::process::id())
    }

    /// Wait until `f()` returns true, up to `dur`.
    fn wait_until(mut f: impl FnMut() -> bool, dur: Duration) -> bool {
        let deadline = Instant::now() + dur;
        loop {
            if f() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(JOIN_POLL);
        }
    }

    #[test]
    fn send_reaches_a_listener_and_reports_when_nobody_listens() {
        let id = unique_app_id("send");
        assert!(!send(&id, &IpcRequest::Toggle).expect("no listener is not an error"));
        let Instance::Primary(primary) = acquire(&id, &[]).expect("acquire") else {
            panic!("expected primary");
        };
        let beat = IpcRequest::Heartbeat(Heartbeat {
            pid: 42,
            app_id: "OctoAgent".into(),
            busy: true,
            task: "写周报".into(),
            doc: "Word · 周报.docx".into(),
            visible: true,
            ui_stall_ms: 0,
        });
        assert!(send(&id, &beat).expect("send"));
        assert!(send(&id, &IpcRequest::RunTask { text: "日报".into() }).expect("send"));
        let got: Vec<IpcRequest> = (0..2)
            .map(|_| primary.requests().recv_timeout(Duration::from_secs(2)).expect("request"))
            .collect();
        assert_eq!(got[0], beat);
        assert_eq!(got[1], IpcRequest::RunTask { text: "日报".into() });
    }

    #[test]
    fn fnv_hash_is_stable_and_hex() {
        let a = fnv1a_64("alice");
        let b = fnv1a_64("alice");
        assert_eq!(a, b);
        assert_eq!(a.len(), 16);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, fnv1a_64("bob"));
    }

    #[test]
    fn args_empty_yields_nothing() {
        assert!(requests_from_args(Vec::<String>::new()).is_empty());
    }

    #[test]
    fn args_flags() {
        let reqs = requests_from_args([
            "--new-panel".to_string(),
            "--dock".to_string(),
            "--quit".to_string(),
        ]);
        assert_eq!(
            reqs,
            vec![IpcRequest::NewPanel, IpcRequest::DockForeground, IpcRequest::Quit]
        );
    }

    #[test]
    fn args_install_flags() {
        let reqs = requests_from_args([
            "--install-theme".to_string(),
            "c:\\themes\\a.octheme".to_string(),
            "--install-language".to_string(),
            "c:\\langs\\zh.oalang".to_string(),
        ]);
        assert_eq!(
            reqs,
            vec![
                IpcRequest::InstallTheme {
                    path: PathBuf::from("c:\\themes\\a.octheme")
                },
                IpcRequest::InstallLanguage {
                    path: PathBuf::from("c:\\langs\\zh.oalang")
                },
            ]
        );
    }

    #[test]
    fn args_bare_files_by_extension() {
        let reqs = requests_from_args([
            "C:\\x\\cool.OCTHEME".to_string(),
            "C:\\x\\zh.OALANG".to_string(),
            "C:\\x\\notes.txt".to_string(),
        ]);
        assert_eq!(
            reqs,
            vec![
                IpcRequest::InstallTheme {
                    path: PathBuf::from("C:\\x\\cool.OCTHEME")
                },
                IpcRequest::InstallLanguage {
                    path: PathBuf::from("C:\\x\\zh.OALANG")
                },
                IpcRequest::Open {
                    path: PathBuf::from("C:\\x\\notes.txt")
                },
            ]
        );
    }

    #[test]
    fn args_unknown_flag_ignored() {
        let reqs = requests_from_args([
            "--bogus".to_string(),
            "--new-panel".to_string(),
            "--install-theme".to_string(),
        ]);
        assert_eq!(reqs, vec![IpcRequest::NewPanel]);
    }

    #[test]
    fn acquire_primary_then_secondary_forwards_in_order() {
        let app_id = unique_app_id("fwd");
        let inst = acquire(&app_id, &[]).expect("acquire primary");
        let Instance::Primary(primary) = inst else {
            panic!("expected Primary")
        };

        let forward = vec![
            IpcRequest::NewPanel,
            IpcRequest::InstallTheme {
                path: PathBuf::from("t.octheme"),
            },
            IpcRequest::Quit,
        ];
        match acquire(&app_id, &forward).expect("acquire secondary") {
            Instance::Secondary => {}
            Instance::Primary(_) => panic!("expected Secondary"),
        }

        let got: Vec<IpcRequest> = (0..forward.len())
            .map(|_| {
                primary
                    .requests()
                    .recv_timeout(Duration::from_secs(5))
                    .expect("request")
            })
            .collect();
        assert_eq!(got, forward);
    }

    #[test]
    fn secondary_without_forward_sends_show() {
        let app_id = unique_app_id("show");
        let inst = acquire(&app_id, &[]).expect("acquire primary");
        let Instance::Primary(primary) = inst else {
            panic!("expected Primary")
        };

        match acquire(&app_id, &[]).expect("acquire secondary") {
            Instance::Secondary => {}
            Instance::Primary(_) => panic!("expected Secondary"),
        }
        let got = primary
            .requests()
            .recv_timeout(Duration::from_secs(5))
            .expect("request");
        assert_eq!(got, IpcRequest::Show);
    }

    #[test]
    fn drop_primary_allows_new_primary() {
        let app_id = unique_app_id("drop");
        let inst = acquire(&app_id, &[]).expect("acquire primary");
        assert!(matches!(inst, Instance::Primary(_)));
        drop(inst);

        // The old listener must release the name; retry briefly to absorb OS teardown lag.
        let second = wait_until(
            || matches!(acquire(&app_id, &[]), Ok(Instance::Primary(_))),
            Duration::from_secs(5),
        );
        assert!(second, "expected a new Primary after dropping the first");
    }

    #[test]
    fn bad_json_does_not_crash_server() {
        let app_id = unique_app_id("bad");
        let inst = acquire(&app_id, &[]).expect("acquire primary");
        let Instance::Primary(primary) = inst else {
            panic!("expected Primary")
        };

        let name = socket_name(&app_id);
        let ns = name.as_str().to_ns_name::<GenericNamespaced>().expect("name");
        {
            let mut conn = Stream::connect(ns).expect("connect");
            conn.write_all(b"this is not json\n").expect("write");
            conn.flush().expect("flush");
            let mut ack = Vec::new();
            let mut tmp = [0u8; 1];
            loop {
                match conn.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(_) => {
                        ack.push(tmp[0]);
                        if tmp[0] == b'\n' {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let text = String::from_utf8_lossy(&ack);
            assert!(text.contains("\"ok\":false"), "expected ok:false, got {text}");
        }

        // The server is still alive: a valid request afterwards works.
        match acquire(&app_id, &[IpcRequest::NewPanel]).expect("acquire secondary") {
            Instance::Secondary => {}
            Instance::Primary(_) => panic!("expected Secondary"),
        }
        let got = primary
            .requests()
            .recv_timeout(Duration::from_secs(5))
            .expect("request");
        assert_eq!(got, IpcRequest::NewPanel);
    }

    #[test]
    fn set_waker_is_called() {
        let app_id = unique_app_id("wake");
        let inst = acquire(&app_id, &[]).expect("acquire primary");
        let Instance::Primary(primary) = inst else {
            panic!("expected Primary")
        };

        let fired = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&fired);
        primary.set_waker(Box::new(move || flag.store(true, Ordering::SeqCst)));

        match acquire(&app_id, &[IpcRequest::Show]).expect("acquire secondary") {
            Instance::Secondary => {}
            Instance::Primary(_) => panic!("expected Secondary"),
        }
        assert!(
            wait_until(|| fired.load(Ordering::SeqCst), Duration::from_secs(5)),
            "waker was not called"
        );
    }
}
