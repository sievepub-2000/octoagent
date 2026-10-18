//! Shared HTTP transport: client construction (proxy rules), retry loop,
//! timeout + cancellation handling and the SSE -> ChatDelta pump.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::LlmError;
use crate::chat_types::{ChatDelta, DeltaStream, ModelConfig};
use crate::sse::{SseEvent, SseParser};

/// Backoff delays between retries (task card: 0.5s, 2s, 5s).
const BACKOFF: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

/// Longest wait a `Retry-After` header is honoured for; longer ones wait this long.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

/// A rate limit asking for a longer wait than this is not waited out inside a request: the
/// service is out of capacity for a while (see [`LlmError::Unavailable`]).
const MAX_INLINE_WAIT: Duration = Duration::from_secs(10);

/// First-byte (response headers) deadline.
const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(30);

/// Max characters of an error body kept for diagnostics.
const ERROR_BODY_CAP: usize = 512;

/// Build a reqwest client honouring the proxy rules:
/// - explicit `cfg.proxy` wins (all traffic through it);
/// - otherwise keep reqwest's default behavior (system/env proxy, which
///   already honours the `NO_PROXY` env var) and additionally add a
///   never-proxy matcher for loopback / LAN hosts.
pub(crate) fn build_client(cfg: &ModelConfig) -> Result<reqwest::Client, LlmError> {
    let mut builder = reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
    if cfg.compat.direct && cfg.proxy.is_none() {
        // Self-hosted runtime: never through the system / env proxy.
        return builder
            .no_proxy()
            .build()
            .map_err(|e| LlmError::Network(format!("http client: {e}")));
    }
    match &cfg.proxy {
        Some(p) => {
            // Explicit proxy: route everything through it (no system proxy).
            let proxy =
                reqwest::Proxy::all(p).map_err(|e| LlmError::Protocol(format!("invalid proxy: {e}")))?;
            builder = builder.proxy(proxy);
        }
        None => {
            // Custom matcher: never proxy local/LAN hosts; everything else
            // falls back to the system/env proxy via `try_from_env`.
            let sys = system_proxy_url();
            let no_proxy = no_proxy_env();
            let proxy = reqwest::Proxy::custom(move |url: &reqwest::Url| {
                let host = url.host_str().unwrap_or("");
                if is_local_host(host) || no_proxy_match(host, &no_proxy) {
                    None
                } else {
                    sys.clone()
                }
            });
            builder = builder.proxy(proxy);
        }
    }
    builder
        .build()
        .map_err(|e| LlmError::Network(format!("http client: {e}")))
}

/// System/env proxy for the current process (if any), resolved once.
fn system_proxy_url() -> Option<reqwest::Url> {
    static SYS: std::sync::OnceLock<Option<reqwest::Url>> = std::sync::OnceLock::new();
    SYS.get_or_init(|| {
        // Read env vars the same way reqwest's system-proxy support does:
        // HTTPS_PROXY / ALL_PROXY (lowercase fallbacks included).
        for k in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
            if let Ok(v) = std::env::var(k) {
                if let Ok(u) = v.trim().parse::<reqwest::Url>() {
                    return Some(u);
                }
            }
        }
        None
    })
    .clone()
}

/// Loopback / private-LAN / link-local / mDNS hosts must never go through
/// a proxy (RFC 1918 + RFC 4193 + link-local + `.local` names).
pub(crate) fn is_local_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']);
    if h == "localhost" || h == "::1" || h.ends_with(".local") {
        return true;
    }
    if let Ok(v4) = h.parse::<std::net::Ipv4Addr>() {
        let o = v4.octets();
        return o[0] == 127
            || (o[0] == 10)
            || (o[0] == 192 && o[1] == 168)
            || (o[0] == 172 && (16..=31).contains(&o[1])) // 172.16.0.0/12
            || (o[0] == 169 && o[1] == 254); // link-local
    }
    if let Ok(v6) = h.parse::<std::net::Ipv6Addr>() {
        let s = v6.octets();
        // fe80::/10 (link-local) and fc00::/7 (unique local).
        return (s[0] == 0xfe && (s[1] & 0xc0) == 0x80) || (s[0] & 0xfe) == 0xfc;
    }
    false
}

/// Match `host` against a `NO_PROXY`-style comma-separated `list`:
/// exact host, `.example.com` / `example.com` (self **and** subdomains),
/// `*` (everything), or an IPv4 CIDR like `2.2.2.0/24`. Whitespace and
/// empty entries are ignored.
pub(crate) fn no_proxy_match(host: &str, list: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    for raw in list.split(',') {
        let item = raw.trim();
        if item.is_empty() {
            continue;
        }
        if item == "*" {
            return true;
        }
        let item = item.trim_start_matches(['.', '*']).to_ascii_lowercase();
        if item == h {
            return true;
        }
        if h.ends_with(&format!(".{item}")) {
            return true;
        }
        if let Some((net, bits)) = item.split_once('/') {
            if let (Ok(n), Ok(b)) = (net.parse::<std::net::Ipv4Addr>(), bits.parse::<u32>()) {
                if b <= 32 {
                    if let Ok(ip) = h.parse::<std::net::Ipv4Addr>() {
                        let mask: u32 = if b == 0 { 0 } else { u32::MAX << (32 - b) };
                        if u32::from(ip) & mask == u32::from(n) & mask {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

/// The `NO_PROXY` / `no_proxy` env var (empty when unset).
fn no_proxy_env() -> String {
    std::env::var("NO_PROXY")
        .or_else(|_| std::env::var("no_proxy"))
        .unwrap_or_default()
}

/// Map a reqwest error to an [`LlmError`] (never contains the api key).
pub(crate) fn map_reqwest_error(e: &reqwest::Error) -> LlmError {
    if e.is_timeout() {
        LlmError::Timeout
    } else if e.is_status() {
        let status = e.status().map(|s| s.as_u16()).unwrap_or(0);
        if status == 401 || status == 403 {
            LlmError::Unauthorized
        } else {
            LlmError::Http {
                status,
                body: truncate(&e.to_string(), ERROR_BODY_CAP),
            }
        }
    } else {
        LlmError::Network(truncate(&e.to_string(), ERROR_BODY_CAP))
    }
}

fn truncate(s: &str, cap: usize) -> String {
    s.chars().take(cap).collect()
}

/// Longest a single streamed answer may run in total, however steadily it streams.
const STREAM_TOTAL_CAP: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// POST `body` to `url`, stream the SSE response and map each event through
/// `handle`. Retries (connect failure / 429 / 5xx) happen only before any
/// delta was produced. Opening the request (up to the first byte) is bounded by
/// `cfg.timeout`; once streaming, `cfg.timeout` is the longest *silence* between two
/// chunks (a steady stream may run up to [`STREAM_TOTAL_CAP`]). A total bound
/// killed every answer longer than two minutes — a local model writing one chapter
/// of a paper at ~20 tokens/s (2026-09-26: 11 of 12 chapters lost).
pub(crate) async fn stream_deltas<H>(
    cfg: ModelConfig,
    url: String,
    headers: Vec<(&'static str, String)>,
    body: serde_json::Value,
    cancel: CancellationToken,
    handle: H,
) -> Result<DeltaStream, LlmError>
where
    H: FnMut(&SseEvent) -> Result<Vec<ChatDelta>, LlmError> + Send + 'static,
{
    let secret = cfg.api_key.clone();
    let client = build_client(&cfg)?;
    let deadline = tokio::time::Instant::now() + cfg.timeout;
    let headers = cfg.endpoint.apply(&headers, cfg.api_key.as_deref());
    let mut body = body;
    if crate::is_auto_model(&cfg.model) {
        let served = crate::served_model(&cfg).await?;
        body["model"] = serde_json::Value::String(served);
    }
    let body_text =
        serde_json::to_string(&body).map_err(|e| LlmError::Protocol(format!("serialize request: {e}")))?;

    let mut attempt = 0u32;
    let resp = loop {
        if cancel.is_cancelled() {
            return Err(LlmError::Cancelled);
        }
        match try_open(&client, &cfg, &url, &headers, &body_text, &cancel, deadline).await {
            Ok(resp) => break resp,
            Err((e, asked)) => {
                if !e.is_retryable() || attempt >= cfg.retries {
                    return Err(e);
                }
                // A rate limit says how long to wait (`Retry-After`); the deadline still applies.
                let delay = asked
                    .unwrap_or(BACKOFF[(attempt as usize).min(BACKOFF.len() - 1)])
                    .min(MAX_RETRY_AFTER);
                tracing::warn!(attempt, error = %e, "llm request failed before data; retrying");
                attempt += 1;
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = cancel.cancelled() => return Err(LlmError::Cancelled),
                    _ = tokio::time::sleep_until(deadline) => return Err(LlmError::Timeout),
                }
            }
        }
    };

    let pump = Pump {
        resp,
        parser: SseParser::new(),
        ready: std::collections::VecDeque::new(),
        deadline: tokio::time::Instant::now() + STREAM_TOTAL_CAP,
        idle: cfg.timeout,
        pending: Vec::new(),
        secret,
        cancel,
        finished: false,
        handle,
    };
    Ok(Box::pin(futures_util::stream::unfold(
        pump,
        |mut st| async move { st.next_delta().await.map(|r| (r, st)) },
    )))
}

/// State carried between stream polls.
struct Pump<H> {
    resp: reqwest::Response,
    parser: SseParser,
    ready: std::collections::VecDeque<ChatDelta>,
    /// Absolute cap for the whole stream.
    deadline: tokio::time::Instant,
    /// Longest silence between two chunks.
    idle: std::time::Duration,
    /// Bytes of a UTF-8 character split across two network chunks.
    pending: Vec<u8>,
    secret: Option<String>,
    cancel: CancellationToken,
    finished: bool,
    handle: H,
}

impl<H> Pump<H>
where
    H: FnMut(&SseEvent) -> Result<Vec<ChatDelta>, LlmError> + Send + 'static,
{
    async fn next_delta(&mut self) -> Option<Result<ChatDelta, LlmError>> {
        if self.finished {
            // `[DONE]` or the end of the transport came with several deltas parsed at once (the
            // last packet often holds the final arguments, `finish_reason`, `usage` and `[DONE]`):
            // they all go out before the end. Returning `None` here dropped every one but the
            // first, `Done` included.
            return self.ready.pop_front().map(Ok);
        }
        loop {
            if let Some(d) = self.ready.pop_front() {
                return Some(Ok(d));
            }
            // Every complete event out of the buffer. The parser marks `[DONE]` as seen as soon
            // as a chunk containing it is pushed, while the events before it in that chunk are
            // still queued: those come first (checking `done_seen` before draining lost them).
            while let Some(ev) = self.parser.next_event() {
                if ev.is_done() {
                    self.finished = true;
                    break;
                }
                match (self.handle)(&ev) {
                    Ok(deltas) => self.ready.extend(deltas),
                    Err(e) => {
                        self.finished = true;
                        self.ready.clear();
                        return Some(Err(e));
                    }
                }
            }
            if self.finished {
                // `[DONE]` seen: flush anything queued then stop.
                if let Some(d) = self.ready.pop_front() {
                    return Some(Ok(d));
                }
                return None;
            }
            // Need more bytes from the wire.
            match self.next_chunk().await {
                Ok(Some(chunk)) => {
                    // A chunk can end in the middle of a multi-byte character (Chinese text
                    // did, 2026-09-26): decode only the complete part, keep the rest.
                    self.pending.extend_from_slice(&chunk);
                    let text = take_utf8(&mut self.pending);
                    self.parser.push_str(&text);
                }
                Ok(None) => {
                    // Transport ended cleanly; dispatch a trailing event.
                    self.parser.finish();
                    while let Some(ev) = self.parser.next_event() {
                        if ev.is_done() {
                            break;
                        }
                        match (self.handle)(&ev) {
                            Ok(deltas) => self.ready.extend(deltas),
                            Err(e) => {
                                self.finished = true;
                                self.ready.clear();
                                return Some(Err(e));
                            }
                        }
                    }
                    self.finished = true;
                    if let Some(d) = self.ready.pop_front() {
                        return Some(Ok(d));
                    }
                    return None;
                }
                Err(e) => {
                    self.finished = true;
                    return Some(Err(e));
                }
            }
        }
    }

    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, LlmError> {
        let _ = &self.secret; // secret kept only so it can scrub error bodies
        if self.cancel.is_cancelled() {
            return Err(LlmError::Cancelled);
        }
        let remaining = self
            .deadline
            .saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(LlmError::Timeout);
        }
        let idle_until = (tokio::time::Instant::now() + self.idle).min(self.deadline);
        let chunk = tokio::select! {
            c = self.resp.chunk() => {
                // Convert to owned Vec<u8> so we do not depend on the bytes crate.
                c.map(|b| b.map(|b| b.to_vec())).map_err(|e| map_reqwest_error(&e))?
            }
            _ = self.cancel.cancelled() => return Err(LlmError::Cancelled),
            _ = tokio::time::sleep_until(idle_until) => return Err(LlmError::Timeout),
        };
        Ok(chunk)
    }
}

/// Take the longest complete UTF-8 prefix out of `buf`, leaving an incomplete trailing
/// character for the next chunk. Bytes that can never become valid are replaced (U+FFFD)
/// rather than failing the whole answer.
fn take_utf8(buf: &mut Vec<u8>) -> String {
    let mut out = String::new();
    loop {
        match std::str::from_utf8(buf) {
            Ok(s) => {
                out.push_str(s);
                buf.clear();
                return out;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                // SAFETY-free: `valid` bytes were just checked to be UTF-8.
                out.push_str(std::str::from_utf8(&buf[..valid]).unwrap_or_default());
                match e.error_len() {
                    // Incomplete character at the end: wait for more bytes.
                    None => {
                        buf.drain(..valid);
                        return out;
                    }
                    Some(bad) => {
                        out.push('\u{FFFD}');
                        buf.drain(..valid + bad);
                    }
                }
            }
        }
    }
}

/// One attempt: send the request, check status, return the response
/// (headers received = "first byte").
async fn try_open(
    client: &reqwest::Client,
    cfg: &ModelConfig,
    url: &str,
    headers: &[(String, String)],
    body: &str,
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
) -> Result<reqwest::Response, (LlmError, Option<Duration>)> {
    let url = cfg.endpoint.url_with_query(url);
    let mut rb = client
        .post(url.as_str())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .body(body.to_string());
    for (k, v) in headers {
        rb = rb.header(k.as_str(), v);
    }
    let first = FIRST_BYTE_TIMEOUT.min(remaining(deadline));
    if first.is_zero() {
        return Err((LlmError::Timeout, None));
    }
    let resp = tokio::select! {
        r = tokio::time::timeout(first, rb.send()) => {
            match r {
                Ok(Ok(resp)) => resp,
                Ok(Err(e)) => return Err((map_reqwest_error(&e), None)),
                Err(_) => return Err((LlmError::Timeout, None)),
            }
        }
        _ = cancel.cancelled() => return Err((LlmError::Cancelled, None)),
    };
    let status = resp.status().as_u16();
    if status >= 400 {
        let asked = retry_after(resp.headers());
        let body_text = read_error_body(resp).await;
        let error = LlmError::from_status(status, &body_text, cfg.api_key.as_deref());
        if matches!(status, 429 | 503)
            && let Some(wait) = asked.filter(|w| *w > MAX_INLINE_WAIT)
        {
            return Err((LlmError::Unavailable(unavailable_reason(&error, wait)), None));
        }
        return Err((error, asked));
    }
    Ok(resp)
}

/// What an unavailable service said, for people: the `error.message` of a JSON body (else the
/// body) and the wait it asked for.
fn unavailable_reason(error: &LlmError, wait: Duration) -> String {
    let said = match error {
        LlmError::Http { status, body } => serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("http status {status}: {body}")),
        other => other.to_string(),
    };
    format!("{said} (retry after {} s)", wait.as_secs())
}

/// The wait a rate-limited answer asks for: `retry-after-ms` (OpenAI) or `Retry-After` in
/// seconds. An HTTP-date form is ignored (the usual backoff applies). A value too large for a
/// `Duration` counts as the longest wait (it is capped at [`MAX_RETRY_AFTER`] anyway).
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim);
    let secs = |s: f64| Duration::try_from_secs_f64(s).unwrap_or(MAX_RETRY_AFTER);
    if let Some(ms) = value("retry-after-ms")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        return Some(secs(ms / 1000.0));
    }
    value("retry-after")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(secs)
}

fn remaining(deadline: tokio::time::Instant) -> Duration {
    deadline.saturating_duration_since(tokio::time::Instant::now())
}

async fn read_error_body(resp: reqwest::Response) -> String {
    match tokio::time::timeout(Duration::from_secs(5), resp.text()).await {
        Ok(Ok(t)) => t,
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_types::Provider;

    fn cfg_with(proxy: Option<String>) -> ModelConfig {
        ModelConfig {
            provider: Provider::OpenAiCompatible,
            base_url: "http://127.0.0.1:9/v1".to_string(),
            model: "m".to_string(),
            api_key: None,
            context_tokens: 1024,
            max_output_tokens: 64,
            temperature: 0.2,
            timeout: Duration::from_secs(30),
            retries: 1,
            proxy,
            compat: crate::compat::Compat::default(),
            thinking: crate::compat::ThinkingLevel::Default,
            endpoint: Default::default(),
        }
    }

    #[test]
    fn client_builds_without_proxy() {
        assert!(build_client(&cfg_with(None)).is_ok());
    }

    #[test]
    fn stream_deltas_needs_valid_base() {
        // A bogus url must fail fast (protocol error) without touching the
        // network.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("rt");
        let r = rt.block_on(stream_deltas(
            cfg_with(None),
            "not-a-url".to_string(),
            Vec::new(),
            serde_json::json!({}),
            CancellationToken::new(),
            |_| Ok(Vec::new()),
        ));
        assert!(r.is_err());
    }

    #[test]
    fn retry_after_headers_are_read() {
        let mut h = reqwest::header::HeaderMap::new();
        assert_eq!(retry_after(&h), None);
        h.insert("retry-after", "2".parse().expect("value"));
        assert_eq!(retry_after(&h), Some(Duration::from_secs(2)));
        h.insert("retry-after-ms", "150".parse().expect("value"));
        assert_eq!(retry_after(&h), Some(Duration::from_millis(150)));
        let mut date = reqwest::header::HeaderMap::new();
        date.insert(
            "retry-after",
            "Wed, 21 Oct 2026 07:28:00 GMT".parse().expect("value"),
        );
        assert_eq!(retry_after(&date), None);
        // A server's absurd value must not panic the client.
        let mut huge = reqwest::header::HeaderMap::new();
        huge.insert("retry-after", "1e300".parse().expect("value"));
        assert_eq!(retry_after(&huge), Some(MAX_RETRY_AFTER));
        huge.insert("retry-after-ms", "1e300".parse().expect("value"));
        assert_eq!(retry_after(&huge), Some(MAX_RETRY_AFTER));
    }

    /// A 429 that asks for 50 ms is retried after about 50 ms, not after the 0.5 s backoff.
    #[test]
    fn a_rate_limit_is_retried_after_the_wait_it_asks_for() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let answers = [
                "HTTP/1.1 429 Too Many Requests\r\nretry-after-ms: 50\r\ncontent-length: 4\r\nconnection: close\r\n\r\nbusy",
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {}\n\ndata: [DONE]\n\n",
            ];
            for answer in answers {
                let (mut sock, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 8192];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(answer.as_bytes());
            }
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let started = std::time::Instant::now();
        let opened = rt.block_on(stream_deltas(
            cfg_with(None),
            format!("http://127.0.0.1:{port}/v1/chat/completions"),
            Vec::new(),
            serde_json::json!({}),
            CancellationToken::new(),
            |_| Ok(Vec::new()),
        ));
        let waited = started.elapsed();
        assert!(opened.is_ok(), "{:?}", opened.err());
        assert!(waited < Duration::from_millis(450), "waited {waited:?}");
        server.join().expect("server");
    }

    /// ds-free-api with every DeepSeek account muted answers 429 "service overloaded" with
    /// `Retry-After: 30`: that fails at once as unavailable, without waiting or asking again.
    #[test]
    fn a_service_out_of_capacity_fails_at_once() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let body = r#"{"error":{"message":"service overloaded","type":"server_error","param":null,"code":"overloaded"}}"#;
            let answer = format!(
                "HTTP/1.1 429 Too Many Requests\r\nretry-after: 30\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let (mut sock, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 8192];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(answer.as_bytes());
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let started = std::time::Instant::now();
        let opened = rt.block_on(stream_deltas(
            cfg_with(None),
            format!("http://127.0.0.1:{port}/v1/chat/completions"),
            Vec::new(),
            serde_json::json!({}),
            CancellationToken::new(),
            |_| Ok(Vec::new()),
        ));
        assert!(started.elapsed() < Duration::from_secs(5));
        let error = opened.err().expect("unavailable");
        assert!(matches!(error, LlmError::Unavailable(_)), "{error:?}");
        let text = format!("Model error: {error}");
        assert!(crate::says_unavailable(&text), "{text}");
        assert!(text.contains("service overloaded (retry after 30 s)"), "{text}");
        server.join().expect("server");
    }

    #[test]
    fn client_builds_with_explicit_proxy() {
        assert!(build_client(&cfg_with(Some("http://127.0.0.1:3128".to_string()))).is_ok());
    }

    #[test]
    fn invalid_proxy_is_protocol_error() {
        let e = build_client(&cfg_with(Some("not a url".to_string()))).expect_err("should fail");
        assert!(matches!(e, LlmError::Protocol(_)));
    }

    #[test]
    fn local_host_detection() {
        assert!(is_local_host("localhost"));
        assert!(is_local_host("127.0.0.1"));
        assert!(is_local_host("127.5.5.5"));
        assert!(is_local_host("192.168.10.2"));
        assert!(is_local_host("10.1.2.3"));
        assert!(is_local_host("::1"));
        assert!(is_local_host("[::1]"));
        assert!(!is_local_host("8.8.8.8"));
        assert!(!is_local_host("api.openai.com"));
        assert!(!is_local_host("11.0.0.1")); // 10.*, not 11.*
        assert!(!is_local_host("192.169.1.1"));
    }

    #[test]
    fn local_host_ranges_extended() {
        assert!(is_local_host("172.20.1.1")); // 172.16.0.0/12
        assert!(is_local_host("172.16.0.1"));
        assert!(is_local_host("172.31.255.255"));
        assert!(!is_local_host("172.32.0.1")); // just outside /12
        assert!(is_local_host("169.254.1.1")); // link-local
        assert!(is_local_host("foo.local")); // mDNS
        assert!(is_local_host("fe80::1")); // IPv6 link-local
        assert!(is_local_host("fc00::5")); // IPv6 unique local
        assert!(is_local_host("fd12::3"));
        assert!(!is_local_host("2001:db8::1"));
        assert!(!is_local_host("2.2.2.2"));
    }

    #[test]
    fn utf8_split_across_chunks_is_reassembled() {
        let text = "龙山文化";
        let bytes = text.as_bytes();
        let mut buf = bytes[..4].to_vec(); // "龙" (3 bytes) + first byte of "山"
        assert_eq!(take_utf8(&mut buf), "龙");
        assert_eq!(buf.len(), 1, "the partial character waits");
        buf.extend_from_slice(&bytes[4..]);
        assert_eq!(take_utf8(&mut buf), "山文化");
        assert!(buf.is_empty());
        let mut bad = vec![b'a', 0xFF, b'b'];
        assert_eq!(
            take_utf8(&mut bad),
            "a\u{FFFD}b",
            "garbage is replaced, not fatal"
        );
    }

    #[test]
    fn no_proxy_exact_and_suffix() {
        assert!(no_proxy_match("api.foo.com", "api.foo.com"));
        assert!(!no_proxy_match("other.foo.com", "api.foo.com"));
        // Suffix form matches the domain itself and subdomains.
        assert!(no_proxy_match("example.com", ".example.com"));
        assert!(no_proxy_match("a.example.com", ".example.com"));
        assert!(no_proxy_match("example.com", "example.com"));
        assert!(no_proxy_match("deep.sub.example.com", "example.com"));
        assert!(!no_proxy_match("notexample.com", "example.com"));
    }

    #[test]
    fn no_proxy_star_and_spacing() {
        assert!(no_proxy_match("anything.at.all", "*"));
        assert!(no_proxy_match("api.foo.com", " 127.0.0.1 , ,  *.foo.com "));
        assert!(!no_proxy_match("api.bar.com", " 127.0.0.1 , , *.foo.com "));
        assert!(!no_proxy_match("x", ""));
    }

    #[test]
    fn no_proxy_cidr() {
        assert!(no_proxy_match("2.2.2.2", "2.2.2.0/24"));
        assert!(no_proxy_match("172.20.5.6", "172.16.0.0/12"));
        assert!(!no_proxy_match("2.2.3.2", "2.2.2.0/24"));
        assert!(!no_proxy_match("172.32.0.1", "172.16.0.0/12"));
        assert!(no_proxy_match("10.9.8.7", "0.0.0.0/0"));
    }
}
