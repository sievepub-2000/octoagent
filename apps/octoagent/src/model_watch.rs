//! Watching the chat model's service (D10, 2026-10-01): whether it answers (see
//! `oa_core::probe`), checked every 30 s on a background thread, so starting a task never waits for the
//! network. When it cannot be reached and `llm.fallback_profile` names a model whose service can,
//! the next task uses that one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use oa_core::settings::{LlmProfile, LlmSettings};

const EVERY: Duration = Duration::from_secs(30);
const CONNECT: Duration = Duration::from_millis(1500);

struct Watch {
    url: Mutex<String>,
    reachable: AtomicBool,
}

static WATCH: OnceLock<Watch> = OnceLock::new();

/// Told (on the watch thread) when the chat model's service starts or stops answering.
static ON_CHANGE: OnceLock<Box<dyn Fn(bool) + Send + Sync>> = OnceLock::new();

/// Services that answered "unavailable for now" (`oa_llm::LlmError::Unavailable`), by base URL,
/// with when to try them again. The port answers, so the reachability watch cannot see it.
static UNAVAILABLE: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

/// How long a service that said it is out of capacity is passed over for the fallback.
pub const UNAVAILABLE_FOR: Duration = Duration::from_secs(10 * 60);

/// The service of `url` said it cannot answer for now: tasks use the fallback until `until`.
pub fn mark_unavailable(url: &str, until: Instant) {
    let mut list = UNAVAILABLE.lock().unwrap_or_else(PoisonError::into_inner);
    list.retain(|(u, _)| u != url);
    list.push((url.to_owned(), until));
}

/// Whether the service of `url` said lately that it cannot answer for now.
#[must_use]
pub fn unavailable(url: &str) -> bool {
    let mut list = UNAVAILABLE.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    list.retain(|(_, until)| *until > now);
    list.iter().any(|(u, _)| u == url)
}

/// Whether the service of `url` answers; `None` when the address cannot be read.
#[must_use]
pub fn reachable(url: &str) -> Option<bool> {
    oa_core::probe::reachable(url, CONNECT)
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
                    if let Some(f) = ON_CHANGE.get() {
                        f(up);
                    }
                }
                std::thread::sleep(EVERY);
            }
        });
    if let Err(e) = spawned {
        tracing::warn!("model watch thread: {e}");
    }
}

/// Call `f` (on the watch thread) whenever the chat model's service starts or stops answering.
pub fn on_change(f: impl Fn(bool) + Send + Sync + 'static) {
    let _ = ON_CHANGE.set(Box::new(f));
}

/// Whether the chat model's service answered at the last check (`true` until it is checked).
#[must_use]
pub fn chat_up() -> bool {
    !WATCH.get().is_some_and(|w| !w.reachable.load(Ordering::SeqCst))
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

/// The profile a task should use instead of `profile`, when its service is known to be down (or
/// said it is unavailable for now) and a different, reachable fallback is configured.
#[must_use]
pub fn fallback_for<'a>(llm: &'a LlmSettings, profile: &LlmProfile) -> Option<&'a LlmProfile> {
    let down = unavailable(&profile.base_url)
        || WATCH.get().is_some_and(|w| {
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
    fn an_unavailable_service_hands_tasks_to_the_fallback_until_its_time_is_up() {
        use std::io::{Read, Write};
        // The fallback's service: answers HTTP once (the reachability check asks it).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        });
        let mut llm = LlmSettings::default();
        let mut busy = llm.profiles[0].clone();
        busy.id = "busy".into();
        busy.base_url = "http://127.0.0.1:9/v1-busy".into();
        let mut spare = busy.clone();
        spare.id = "spare".into();
        spare.base_url = format!("http://127.0.0.1:{port}/v1");
        llm.profiles = vec![busy.clone(), spare];
        llm.fallback_profile = Some("spare".into());
        assert!(fallback_for(&llm, &busy).is_none(), "nothing said yet");
        mark_unavailable(&busy.base_url, Instant::now() + Duration::from_secs(60));
        assert_eq!(fallback_for(&llm, &busy).map(|p| p.id.as_str()), Some("spare"));
        mark_unavailable(&busy.base_url, Instant::now());
        assert!(!unavailable(&busy.base_url), "time is up");
        server.join().expect("server");
    }

    #[test]
    fn no_fallback_without_a_watch_or_a_setting() {
        let llm = LlmSettings::default();
        let profile = &llm.profiles[0];
        assert!(fallback_for(&llm, profile).is_none());
    }
}
