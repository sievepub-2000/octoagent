//! Watching the chat model's service (D10, 2026-10-01): whether its address accepts a
//! connection, checked every 30 s on a background thread, so starting a task never waits for the
//! network. When it cannot be reached and `llm.fallback_profile` names a model whose service can,
//! the next task uses that one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use oa_core::settings::{LlmProfile, LlmSettings};

const EVERY: Duration = Duration::from_secs(30);
const CONNECT: Duration = Duration::from_millis(1500);

struct Watch {
    url: Mutex<String>,
    reachable: AtomicBool,
}

static WATCH: OnceLock<Watch> = OnceLock::new();

/// Whether `url`'s host accepts a TCP connection; `None` when the address cannot be read.
#[must_use]
pub fn reachable(url: &str) -> Option<bool> {
    use std::net::ToSocketAddrs;
    let rest = url.split("://").nth(1)?;
    let host_port = rest.split('/').next()?;
    if host_port.is_empty() {
        return None;
    }
    let default_port = if url.starts_with("https") { 443 } else { 80 };
    let with_port = if host_port
        .rsplit_once(':')
        .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
    {
        host_port.to_owned()
    } else {
        format!("{host_port}:{default_port}")
    };
    let addrs: Vec<_> = with_port.to_socket_addrs().ok()?.collect();
    Some(
        addrs
            .iter()
            .any(|a| std::net::TcpStream::connect_timeout(a, CONNECT).is_ok()),
    )
}

fn chat_url(llm: &LlmSettings) -> String {
    crate::agent_host::chat_profile(llm)
        .map(|p| p.base_url.clone())
        .unwrap_or_default()
}

/// Start watching the chat model of `llm` (once per process).
pub fn start(llm: &LlmSettings) {
    let url = chat_url(llm);
    if WATCH
        .set(Watch {
            url: Mutex::new(url),
            reachable: AtomicBool::new(true),
        })
        .is_err()
    {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("oa-model-watch".into())
        .spawn(|| {
            let Some(w) = WATCH.get() else { return };
            loop {
                let url = w.url.lock().unwrap_or_else(PoisonError::into_inner).clone();
                // An address that cannot be read is not reported as down: the request will say why.
                let up = reachable(&url).unwrap_or(true);
                if w.reachable.swap(up, Ordering::SeqCst) != up {
                    tracing::warn!(%url, up, "model service reachability changed");
                }
                std::thread::sleep(EVERY);
            }
        });
    if let Err(e) = spawned {
        tracing::warn!("model watch thread: {e}");
    }
}

/// The settings changed: watch the (possibly new) chat model.
pub fn follow(llm: &LlmSettings) {
    if let Some(w) = WATCH.get() {
        let url = chat_url(llm);
        let mut current = w.url.lock().unwrap_or_else(PoisonError::into_inner);
        if *current != url {
            *current = url;
            // Unknown until the next check: assume it works.
            w.reachable.store(true, Ordering::SeqCst);
        }
    }
}

/// The profile a task should use instead of `profile`, when its service is known to be down and
/// a different, reachable fallback is configured.
#[must_use]
pub fn fallback_for<'a>(llm: &'a LlmSettings, profile: &LlmProfile) -> Option<&'a LlmProfile> {
    let down = WATCH.get().is_some_and(|w| {
        !w.reachable.load(Ordering::SeqCst)
            && *w.url.lock().unwrap_or_else(PoisonError::into_inner) == profile.base_url
    });
    if !down {
        return None;
    }
    let id = llm.fallback_profile.as_deref()?;
    let fallback = llm.profiles.iter().find(|p| p.id == id && p.id != profile.id)?;
    // Checked now (rare: only when the default is down).
    reachable(&fallback.base_url).unwrap_or(false).then_some(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_read_and_closed_ports_are_down() {
        assert_eq!(reachable("no scheme"), None);
        assert_eq!(reachable("http:///v1"), None);
        assert_eq!(reachable("http://127.0.0.1:1/v1"), Some(false));
    }

    #[test]
    fn no_fallback_without_a_watch_or_a_setting() {
        let llm = LlmSettings::default();
        let profile = &llm.profiles[0];
        assert!(fallback_for(&llm, profile).is_none());
    }
}
