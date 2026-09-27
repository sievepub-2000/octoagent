//! Browser control for the agent (D7; the user's decision #6 of 2026-09-25): the system Microsoft
//! Edge, started with a profile of its own under OctoAgent's data folder and without a window,
//! driven over the DevTools protocol. It is the agent's browser, not the user's: their tabs,
//! cookies and passwords are never touched. Nothing is downloaded and no other runtime is used.
//!
//! The agent reads a page as text plus a numbered list of what can be clicked or typed into
//! ([`PageView`]), acts by number, and — when the text is not enough (charts, captchas, layout) —
//! asks the chat model to look at a screenshot (`browser.screenshot`).
//!
//! ```no_run
//! # async fn demo() -> Result<(), oa_browser::BrowserError> {
//! let browser = oa_browser::Browser::new(oa_browser::BrowserConfig::new("C:/Users/me/AppData/Local/OctoAgent/browser"));
//! let page = browser.open("https://www.example.org").await?;
//! println!("{}", page.render());
//! let page = browser.click(1).await?;
//! browser.close().await;
//! # let _ = page; Ok(()) }
//! ```

mod cdp;
mod launch;
mod page;
mod tools;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};
use tokio::process::Child;

pub use page::{Element, PageView};
pub use tools::{BrowserPlugin, browser_tools};

use cdp::Cdp;

/// Failure driving the browser.
#[derive(Debug, thiserror::Error)]
pub enum BrowserError {
    #[error("browser not found: {0}")]
    NotFound(String),
    #[error("the browser could not start: {0}")]
    Launch(String),
    #[error("browser protocol error: {0}")]
    Protocol(String),
    #[error("timed out: {0}")]
    Timeout(String),
    #[error("{0}")]
    Page(String),
}

/// How the browser is started.
#[derive(Clone, Debug)]
pub struct BrowserConfig {
    /// Browser executable; `None` finds the system Edge.
    pub executable: Option<PathBuf>,
    /// Profile folder of the agent's own browser.
    pub profile_dir: PathBuf,
    /// Without a window (default). The user never sees this browser.
    pub headless: bool,
    /// More command-line switches (tests pass `--no-sandbox`).
    pub extra_args: Vec<String>,
    /// Longest wait for one page load or command.
    pub timeout: Duration,
    /// Characters of page text per read.
    pub max_text: usize,
    /// Hosts pages may come from (`example.org` also allows its subdomains; entries may be full
    /// addresses). Empty = any.
    pub allowed_hosts: Vec<String>,
    /// Close the browser after this long without a call (the plugin checks every 30 s).
    pub idle_close: Option<Duration>,
}

impl BrowserConfig {
    #[must_use]
    pub fn new(profile_dir: impl Into<PathBuf>) -> Self {
        Self {
            executable: None,
            profile_dir: profile_dir.into(),
            headless: true,
            extra_args: Vec::new(),
            timeout: Duration::from_secs(30),
            max_text: 12_000,
            allowed_hosts: Vec::new(),
            idle_close: Some(Duration::from_secs(300)),
        }
    }
}

struct Running {
    _child: Child,
    cdp: Cdp,
    session: String,
}

/// The agent's browser; started on first use, one page at a time.
pub struct Browser {
    cfg: BrowserConfig,
    state: tokio::sync::Mutex<Option<Running>>,
    last_used: parking_lot::Mutex<Instant>,
}

/// Addresses the agent may open.
fn allowed(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower == "about:blank"
}

/// The host of an http(s) address, lower-case, without port or credentials.
fn host_of(url: &str) -> Option<String> {
    let rest = url.trim().split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = if host.starts_with('[') {
        host.split(']').next().map(|h| format!("{h}]"))?
    } else {
        host.split(':').next()?.to_owned()
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Whether `url` may be loaded under `list` (see [`BrowserConfig::allowed_hosts`]).
fn host_allowed(url: &str, list: &[String]) -> bool {
    if list.is_empty() || url.trim().eq_ignore_ascii_case("about:blank") {
        return true;
    }
    let Some(host) = host_of(url) else { return false };
    list.iter().any(|entry| {
        let entry = entry.trim().to_ascii_lowercase();
        let entry = host_of(&entry).unwrap_or(entry);
        let entry = entry.trim_start_matches("*.").trim_start_matches('.');
        !entry.is_empty() && (host == entry || host.ends_with(&format!(".{entry}")))
    })
}

impl Browser {
    #[must_use]
    pub fn new(cfg: BrowserConfig) -> Self {
        Self {
            cfg,
            state: tokio::sync::Mutex::new(None),
            last_used: parking_lot::Mutex::new(Instant::now()),
        }
    }

    /// The settings it runs with.
    #[must_use]
    pub fn config(&self) -> &BrowserConfig {
        &self.cfg
    }

    fn check_host(&self, url: &str) -> Result<(), BrowserError> {
        if host_allowed(url, &self.cfg.allowed_hosts) {
            Ok(())
        } else {
            Err(BrowserError::Page(format!(
                "{url} is not on the network allow-list (Settings → Security); ask the user to add it"
            )))
        }
    }

    /// After a click or Enter: a page from a host off the allow-list is left at once.
    async fn guard_page(&self, cdp: &Cdp, session: &str, page: PageView) -> Result<PageView, BrowserError> {
        if host_allowed(&page.url, &self.cfg.allowed_hosts) {
            return Ok(page);
        }
        let _ = cdp
            .call(
                "Page.navigate",
                json!({ "url": "about:blank" }),
                Some(session),
                self.cfg.timeout,
            )
            .await;
        Err(BrowserError::Page(format!(
            "that led to {}, which is not on the network allow-list (Settings → Security); the page was closed",
            page.url
        )))
    }

    /// Closes the browser when it has not been used for [`BrowserConfig::idle_close`].
    pub async fn close_if_idle(&self) {
        let Some(limit) = self.cfg.idle_close else { return };
        if self.last_used.lock().elapsed() >= limit && self.is_running().await {
            tracing::info!("agent browser idle; closing it");
            self.close().await;
        }
    }

    /// Whether the browser process is up.
    pub async fn is_running(&self) -> bool {
        self.state.lock().await.is_some()
    }

    async fn start(&self) -> Result<Running, BrowserError> {
        let exe = launch::find_browser(self.cfg.executable.as_deref())?;
        let (child, url) = launch::launch(
            &exe,
            &self.cfg.profile_dir,
            self.cfg.headless,
            &self.cfg.extra_args,
            self.cfg.timeout,
        )
        .await?;
        let cdp = Cdp::connect(&url).await?;
        let targets = cdp
            .call("Target.getTargets", json!({}), None, self.cfg.timeout)
            .await?;
        let page = targets["targetInfos"]
            .as_array()
            .and_then(|t| t.iter().find(|t| t["type"] == "page"))
            .and_then(|t| t["targetId"].as_str())
            .map(str::to_owned);
        let target = match page {
            Some(id) => id,
            None => cdp
                .call(
                    "Target.createTarget",
                    json!({ "url": "about:blank" }),
                    None,
                    self.cfg.timeout,
                )
                .await?["targetId"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        };
        let attached = cdp
            .call(
                "Target.attachToTarget",
                json!({ "targetId": target, "flatten": true }),
                None,
                self.cfg.timeout,
            )
            .await?;
        let session = attached["sessionId"]
            .as_str()
            .ok_or_else(|| BrowserError::Protocol("no page session".into()))?
            .to_owned();
        tracing::info!(browser = %exe.display(), "agent browser started");
        Ok(Running {
            _child: child,
            cdp,
            session,
        })
    }

    /// Runs `f` on the page, starting the browser first when needed.
    async fn with_page<T>(
        &self,
        f: impl AsyncFnOnce(&Cdp, &str) -> Result<T, BrowserError>,
    ) -> Result<T, BrowserError> {
        *self.last_used.lock() = Instant::now();
        let mut state = self.state.lock().await;
        if state.is_none() {
            *state = Some(self.start().await?);
        }
        let running = state
            .as_ref()
            .ok_or_else(|| BrowserError::Protocol("not started".into()))?;
        let result = f(&running.cdp, &running.session).await;
        // A dead browser is started again on the next call.
        if matches!(result, Err(BrowserError::Protocol(_))) {
            *state = None;
        }
        result
    }

    async fn eval(&self, cdp: &Cdp, session: &str, expression: &str) -> Result<Value, BrowserError> {
        let reply = cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
                Some(session),
                self.cfg.timeout,
            )
            .await?;
        if let Some(ex) = reply.get("exceptionDetails") {
            let msg = ex["exception"]["description"]
                .as_str()
                .or(ex["text"].as_str())
                .unwrap_or("script error");
            return Err(BrowserError::Page(msg.to_owned()));
        }
        Ok(reply["result"]["value"].clone())
    }

    /// Waits until the page has loaded (or the timeout passed; the page is then read as it is).
    async fn settle(&self, cdp: &Cdp, session: &str) {
        let started = Instant::now();
        tokio::time::sleep(Duration::from_millis(150)).await;
        while started.elapsed() < self.cfg.timeout {
            match self.eval(cdp, session, "document.readyState").await {
                Ok(v) if v == "complete" => return,
                _ => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }

    async fn snapshot(&self, cdp: &Cdp, session: &str) -> Result<PageView, BrowserError> {
        let raw = self
            .eval(cdp, session, &page::snapshot_js(self.cfg.max_text))
            .await?;
        serde_json::from_str(raw.as_str().unwrap_or("{}"))
            .map_err(|e| BrowserError::Protocol(format!("page snapshot: {e}")))
    }

    /// Opens `url` (http or https) and reads it.
    pub async fn open(&self, url: &str) -> Result<PageView, BrowserError> {
        if !allowed(url) {
            return Err(BrowserError::Page(format!(
                "only http and https addresses can be opened, not {url}"
            )));
        }
        self.check_host(url)?;
        self.with_page(async |cdp, session| {
            let nav = cdp
                .call(
                    "Page.navigate",
                    json!({ "url": url }),
                    Some(session),
                    self.cfg.timeout,
                )
                .await?;
            if let Some(err) = nav
                .get("errorText")
                .and_then(Value::as_str)
                .filter(|e| !e.is_empty())
            {
                return Err(BrowserError::Page(format!("{url} could not be opened: {err}")));
            }
            self.settle(cdp, session).await;
            self.snapshot(cdp, session).await
        })
        .await
    }

    /// Reads the current page again (numbers are renewed).
    pub async fn read(&self) -> Result<PageView, BrowserError> {
        self.with_page(async |cdp, session| self.snapshot(cdp, session).await)
            .await
    }

    /// Clicks element `index` of the last read and reads the page it leads to.
    pub async fn click(&self, index: u32) -> Result<PageView, BrowserError> {
        self.with_page(async |cdp, session| {
            let done = self.eval(cdp, session, &page::click_js(index)).await?;
            if done == "missing" {
                return Err(BrowserError::Page(format!(
                    "there is no element {index}; read the page again with browser.read"
                )));
            }
            self.settle(cdp, session).await;
            let page = self.snapshot(cdp, session).await?;
            self.guard_page(cdp, session, page).await
        })
        .await
    }

    /// Types `text` into element `index`; with `submit`, presses Enter afterwards.
    pub async fn type_text(&self, index: u32, text: &str, submit: bool) -> Result<PageView, BrowserError> {
        self.with_page(async |cdp, session| {
            let done = self.eval(cdp, session, &page::fill_js(index, text)).await?;
            match done.as_str() {
                Some("ok") => {}
                Some("missing") => {
                    return Err(BrowserError::Page(format!(
                        "there is no element {index}; read the page again with browser.read"
                    )));
                }
                _ => return Err(BrowserError::Page(format!("element {index} does not take text"))),
            }
            if submit {
                for kind in ["keyDown", "keyUp"] {
                    let mut key =
                        json!({ "type": kind, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 });
                    if kind == "keyDown" {
                        key["text"] = json!("\r");
                    }
                    cdp.call("Input.dispatchKeyEvent", key, Some(session), self.cfg.timeout)
                        .await?;
                }
                self.settle(cdp, session).await;
            }
            let page = self.snapshot(cdp, session).await?;
            self.guard_page(cdp, session, page).await
        })
        .await
    }

    /// A PNG of what the page shows.
    pub async fn screenshot_png(&self) -> Result<Vec<u8>, BrowserError> {
        self.with_page(async |cdp, session| {
            let shot = cdp
                .call(
                    "Page.captureScreenshot",
                    json!({ "format": "png" }),
                    Some(session),
                    self.cfg.timeout,
                )
                .await?;
            base64::engine::general_purpose::STANDARD
                .decode(shot["data"].as_str().unwrap_or(""))
                .map_err(|e| BrowserError::Protocol(format!("screenshot: {e}")))
        })
        .await
    }

    /// Closes the browser (it starts again on the next call).
    pub async fn close(&self) {
        if let Some(running) = self.state.lock().await.take() {
            let _ = running
                .cdp
                .call("Browser.close", json!({}), None, Duration::from_secs(3))
                .await;
        }
    }

    /// Ends the browser process now, from any thread (plugin disposal).
    pub fn kill(&self) {
        if let Ok(mut state) = self.state.try_lock() {
            state.take();
        }
    }
}

/// The browser shared by the tools.
pub type SharedBrowser = Arc<Browser>;

#[cfg(test)]
mod tests {
    #[test]
    fn the_allow_list_matches_hosts_and_their_subdomains() {
        let list = vec![
            "gov.cn".to_owned(),
            "https://www.example.org/path".to_owned(),
            "*.edu".to_owned(),
        ];
        assert!(super::host_allowed("https://www.gov.cn/zhengce/", &list));
        assert!(super::host_allowed("http://gov.cn", &list));
        assert!(super::host_allowed("https://www.example.org:8443/x", &list));
        assert!(super::host_allowed("https://mit.edu/", &list));
        assert!(
            !super::host_allowed("https://notgov.cn/", &list),
            "suffix must be a whole label"
        );
        assert!(!super::host_allowed("https://gov.cn.evil.com/", &list));
        assert!(!super::host_allowed("https://user@evil.com/@gov.cn", &list));
        assert!(super::host_allowed("https://anything.io", &[]), "empty = any");
        assert!(super::host_allowed("about:blank", &list));
    }

    #[test]
    fn only_web_addresses_are_opened() {
        assert!(super::allowed("https://example.org"));
        assert!(super::allowed(" HTTP://x.cn/a"));
        assert!(!super::allowed("file:///C:/Users/me/secret.txt"));
        assert!(!super::allowed("javascript:alert(1)"));
        assert!(!super::allowed("chrome://settings"));
    }
}
