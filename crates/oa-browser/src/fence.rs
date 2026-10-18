//! Every request of the agent's browser — the pages it opens and everything they load: images,
//! scripts, frames, workers, new tabs it opens — stays off this computer and the local network and,
//! when there is an allow-list, inside it (G2b). A malicious page cannot use the agent's browser
//! to probe or drive the router, a NAS or cloud metadata.
//!
//! Requests are paused with the DevTools `Fetch` domain and continued or failed one by one.
//! Frames and workers of other sites run in targets of their own; auto-attach reaches them and
//! turns interception on there too before they run.
//!
//! WebSocket connections never reach DevTools interception (measured with Chromium 1194,
//! 2026-10-17); they, and every other connection, are also checked by the proxy in `gate`, which
//! connects only to the addresses it checked.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::cdp::{Cdp, Notifier};
use crate::{BrowserError, host_allowed, host_of, is_internal_ip, listed};

/// What a request needs before it may go.
#[derive(Debug, PartialEq, Eq)]
enum Check {
    Allow,
    Deny,
    /// Allowed as written; the name must not resolve to an internal address.
    Resolve(String),
}

fn classify(url: &str, list: &[String]) -> Check {
    let lower = url.trim_start().to_ascii_lowercase();
    if ["data:", "blob:", "about:"].iter().any(|p| lower.starts_with(p)) {
        return Check::Allow;
    }
    if !["http://", "https://", "ws://", "wss://"]
        .iter()
        .any(|p| lower.starts_with(p))
    {
        return Check::Deny;
    }
    if !host_allowed(url, list) {
        return Check::Deny;
    }
    match host_of(url) {
        Some(h) if !listed(&h, list) && !h.starts_with('[') && h.parse::<std::net::IpAddr>().is_err() => {
            Check::Resolve(h)
        }
        _ => Check::Allow,
    }
}

/// Whether `host` resolves to an internal address; lookups are remembered for the browser's
/// life, and one that fails or takes too long counts as outside (the browser then fails itself).
async fn resolves_inside(host: &str, cache: &Mutex<HashMap<String, bool>>) -> bool {
    if let Some(known) = cache.lock().get(host) {
        return *known;
    }
    let lookup = tokio::time::timeout(Duration::from_secs(3), tokio::net::lookup_host((host, 443))).await;
    let inside = match lookup {
        Ok(Ok(mut addrs)) => addrs.any(|a| is_internal_ip(a.ip())),
        _ => false,
    };
    cache.lock().insert(host.to_owned(), inside);
    inside
}

fn intercept_all() -> Value {
    json!({ "patterns": [{ "urlPattern": "*", "requestStage": "Request" }] })
}

fn auto_attach() -> Value {
    json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true })
}

/// Answers one paused request.
async fn answer(
    n: Notifier,
    params: Value,
    session: Option<String>,
    list: Arc<Vec<String>>,
    cache: Arc<Mutex<HashMap<String, bool>>>,
) {
    let Some(id) = params.get("requestId").and_then(Value::as_str) else {
        return;
    };
    let url = params
        .pointer("/request/url")
        .and_then(Value::as_str)
        .unwrap_or("");
    let allowed = match classify(url, &list) {
        Check::Allow => true,
        Check::Deny => false,
        Check::Resolve(host) => !resolves_inside(&host, &cache).await,
    };
    if allowed {
        n.send(
            "Fetch.continueRequest",
            json!({ "requestId": id }),
            session.as_deref(),
        );
    } else {
        tracing::info!(url, "agent browser: request blocked");
        n.send(
            "Fetch.failRequest",
            json!({ "requestId": id, "errorReason": "BlockedByClient" }),
            session.as_deref(),
        );
    }
}

/// Turns the fence on for the page `session` and keeps answering until the connection closes.
pub(crate) async fn start(
    cdp: &Cdp,
    session: &str,
    list: Vec<String>,
    timeout: Duration,
) -> Result<(), BrowserError> {
    let Some(mut events) = cdp.take_events() else {
        return Err(BrowserError::Protocol("browser events already taken".into()));
    };
    let n = cdp.notifier();
    let list = Arc::new(list);
    let cache: Arc<Mutex<HashMap<String, bool>>> = Arc::default();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            let session = event.get("sessionId").and_then(Value::as_str).map(str::to_owned);
            let params = event.get("params").cloned().unwrap_or(Value::Null);
            match event.get("method").and_then(Value::as_str) {
                Some("Fetch.requestPaused") => {
                    tokio::spawn(answer(
                        n.clone(),
                        params,
                        session,
                        Arc::clone(&list),
                        Arc::clone(&cache),
                    ));
                }
                Some("Target.attachedToTarget") => {
                    // A frame or worker of another site: fence it too, then let it run.
                    if let Some(child) = params.get("sessionId").and_then(Value::as_str) {
                        n.send("Fetch.enable", intercept_all(), Some(child));
                        n.send("Target.setAutoAttach", auto_attach(), Some(child));
                        n.send("Runtime.runIfWaitingForDebugger", json!({}), Some(child));
                    }
                }
                _ => {}
            }
        }
    });
    cdp.call("Fetch.enable", intercept_all(), Some(session), timeout)
        .await?;
    cdp.call("Target.setAutoAttach", auto_attach(), Some(session), timeout)
        .await?;
    // Pages the page opens itself (window.open, a form or link with target=_blank) are targets
    // of the browser, not of the page: attaching at the browser level fences them before they load.
    cdp.call("Target.setAutoAttach", auto_attach(), None, timeout)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Check, classify};

    #[test]
    fn requests_are_sorted_before_they_go() {
        let none: Vec<String> = Vec::new();
        assert_eq!(classify("data:image/png;base64,xx", &none), Check::Allow);
        assert_eq!(classify("blob:https://a.org/1", &none), Check::Allow);
        assert_eq!(classify("file:///C:/secret.txt", &none), Check::Deny);
        assert_eq!(classify("chrome://settings", &none), Check::Deny);
        assert_eq!(classify("http://192.168.1.1/cgi-bin/reboot", &none), Check::Deny);
        assert_eq!(classify("http://169.254.169.254/latest/", &none), Check::Deny);
        assert_eq!(classify("ws://localhost:9222/devtools", &none), Check::Deny);
        assert_eq!(classify("https://8.8.8.8/x.js", &none), Check::Allow);
        assert_eq!(
            classify("https://cdn.example.org/a.js", &none),
            Check::Resolve("cdn.example.org".into())
        );
        let list = vec!["gov.cn".to_owned(), "192.168.1.1".to_owned()];
        assert_eq!(
            classify("https://cdn.other.com/a.js", &list),
            Check::Deny,
            "off the list"
        );
        assert_eq!(
            classify("https://www.gov.cn/a.js", &list),
            Check::Resolve("www.gov.cn".into())
        );
        assert_eq!(
            classify("http://192.168.1.1/x", &list),
            Check::Allow,
            "listed itself"
        );
    }
}
