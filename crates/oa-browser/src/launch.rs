//! Finding the system Edge and starting it with a DevTools port of its own.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::process::{Child, Command};

use crate::BrowserError;

/// The browser to drive: `explicit`, then `OA_BROWSER_PATH`, then the system Edge or Chrome (on other
/// systems Edge, Chromium or Chrome from `PATH`). Nothing is downloaded.
pub(crate) fn find_browser(explicit: Option<&Path>) -> Result<PathBuf, BrowserError> {
    if let Some(p) = explicit {
        return if p.is_file() {
            Ok(p.to_path_buf())
        } else {
            Err(BrowserError::NotFound(format!("{} does not exist", p.display())))
        };
    }
    if let Some(p) = std::env::var_os("OA_BROWSER_PATH")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Ok(p);
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        // Edge first (it ships with Windows), then Chrome: LTSC and some managed editions have
        // no Edge browser at all, only the WebView2 runtime (measured on the dev machine).
        for exe in [
            r"Microsoft\Edge\Application\msedge.exe",
            r"Google\Chrome\Application\chrome.exe",
        ] {
            for var in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
                if let Some(base) = std::env::var_os(var) {
                    candidates.push(PathBuf::from(base).join(exe));
                }
            }
        }
    } else if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in [
                "microsoft-edge",
                "microsoft-edge-stable",
                "chromium",
                "chromium-browser",
                "google-chrome",
            ] {
                candidates.push(dir.join(name));
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file()).ok_or_else(|| {
        BrowserError::NotFound(
            "neither Microsoft Edge nor Google Chrome is installed where Windows puts it".into(),
        )
    })
}

/// Starts the browser on `profile` and returns it with the DevTools WebSocket URL.
///
/// `--remote-debugging-port=0` lets the browser pick a free port; it then writes the port and
/// path to `<profile>/DevToolsActivePort`, which is read here.
pub(crate) async fn launch(
    exe: &Path,
    profile: &Path,
    headless: bool,
    extra_args: &[String],
    timeout: Duration,
) -> Result<(Child, String), BrowserError> {
    std::fs::create_dir_all(profile).map_err(|e| BrowserError::Launch(format!("profile folder: {e}")))?;
    let port_file = profile.join("DevToolsActivePort");
    let _ = std::fs::remove_file(&port_file);
    let mut cmd = Command::new(exe);
    cmd.arg("--remote-debugging-port=0")
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-default-apps",
            "--disable-sync",
            "--window-size=1280,900",
        ]);
    if headless {
        cmd.arg("--headless=new");
    }
    cmd.args(extra_args)
        .arg("about:blank")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| BrowserError::Launch(format!("{}: {e}", exe.display())))?;
    let started = Instant::now();
    loop {
        if let Ok(text) = std::fs::read_to_string(&port_file) {
            let mut lines = text.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                if let Ok(port) = port.trim().parse::<u16>() {
                    return Ok((child, format!("ws://127.0.0.1:{port}{}", path.trim())));
                }
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            // An Edge already running on this profile takes the request over and this one exits.
            return Err(BrowserError::Launch(format!(
                "the browser exited ({status}); is another browser using {}?",
                profile.display()
            )));
        }
        if started.elapsed() > timeout {
            let _ = child.start_kill();
            return Err(BrowserError::Timeout(
                "the browser did not open its DevTools port".into(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
