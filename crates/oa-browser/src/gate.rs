//! The agent's browser reaches the network only through this proxy on 127.0.0.1 (S2a,
//! 2026-10-18). Every connection it opens — pages, sub-resources and WebSockets, which the
//! DevTools fence in `fence` never sees — passes the same check: the allow-list, and no address
//! inside this computer or the local network unless that host is listed.
//!
//! The browser is started with `--proxy-server` pointing here and `--proxy-bypass-list=<-loopback>`
//! (without it Chromium sends `localhost` direct, past any proxy). HTTPS and WebSockets arrive as
//! `CONNECT host:port`; plain HTTP as absolute-form requests, sent on with `Connection: close` so
//! one browser connection never carries a second request to another host. A name is looked up
//! here and the connection goes to the addresses that were checked, so a name cannot resolve to an
//! internal address for the check and another for the connection.
//!
//! With an upstream proxy (the model proxy or the system's), allowed connections go through it as
//! they did before this proxy existed.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::{host_allowed, is_internal_ip, listed};

/// Longest request head accepted from the browser.
const MAX_HEAD: usize = 64 * 1024;

/// The running proxy; it stops when dropped.
pub(crate) struct Gate {
    port: u16,
    task: tokio::task::JoinHandle<()>,
}

impl Gate {
    /// Command-line switches that send the browser through this proxy.
    pub(crate) fn browser_args(&self) -> Vec<String> {
        vec![
            format!("--proxy-server=http://127.0.0.1:{}", self.port),
            "--proxy-bypass-list=<-loopback>".to_owned(),
        ]
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// An HTTP proxy the browser's connections go through, as `host:port`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Upstream {
    host: String,
    port: u16,
}

/// Reads `http://host:port` (or bare `host:port`). Other kinds of proxy are not supported here:
/// `None`, and the browser connects directly.
pub(crate) fn upstream(proxy: &str) -> Option<Upstream> {
    let p = proxy.trim();
    let rest = match p.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => rest,
        Some(_) => return None,
        None => p,
    };
    let authority = rest.split('/').next()?.rsplit('@').next()?;
    let (host, port) = split_host_port(authority, 80)?;
    Some(Upstream { host, port })
}

/// Starts the proxy for `list` (see [`crate::BrowserConfig::allowed_hosts`]).
pub(crate) async fn start(list: Vec<String>, upstream: Option<Upstream>) -> std::io::Result<Gate> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let list = Arc::new(list);
    let upstream = Arc::new(upstream);
    let task = tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let (list, upstream) = (Arc::clone(&list), Arc::clone(&upstream));
            tokio::spawn(async move {
                if let Err(e) = serve(sock, &list, upstream.as_ref().as_ref()).await {
                    tracing::debug!("agent browser proxy: {e}");
                }
            });
        }
    });
    Ok(Gate { port, task })
}

/// What the browser asked for.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    connect: bool,
    host: String,
    port: u16,
    /// What goes to the server (direct) or to the upstream proxy; empty for a direct `CONNECT`.
    head: Vec<u8>,
    upstream_head: Vec<u8>,
}

/// `host:port`, `[v6]:port` or a bare host → (host as written in URLs, port).
fn split_host_port(authority: &str, default: u16) -> Option<(String, u16)> {
    let authority = authority.trim();
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (h, after) = rest.split_once(']')?;
        (format!("[{h}]"), after.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p)),
            None => (authority.to_owned(), None),
        }
    };
    let port = match port {
        Some(p) => p.parse().ok()?,
        None => default,
    };
    (!host.is_empty() && host != "[]").then(|| (host.to_ascii_lowercase(), port))
}

/// Parses the browser's request head (without the blank line).
fn parse(head: &str) -> Option<Request> {
    let mut lines = head.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    let headers: Vec<&str> = lines.filter(|l| !l.is_empty()).collect();
    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host_port(target, 443)?;
        return Some(Request {
            connect: true,
            host,
            port,
            head: Vec::new(),
            upstream_head: format!("{head}\r\n\r\n").into_bytes(),
        });
    }
    let (scheme, rest) = target.split_once("://")?;
    let default = match scheme.to_ascii_lowercase().as_str() {
        "http" | "ws" => 80,
        _ => return None,
    };
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let authority = authority.rsplit('@').next()?;
    let (host, port) = split_host_port(authority, default)?;
    let path = if path.starts_with('?') {
        format!("/{path}")
    } else {
        path.to_owned()
    };
    let upgrade = headers.iter().any(|h| header_is(h, "upgrade"));
    let kept: Vec<&str> = headers
        .iter()
        .copied()
        .filter(|h| !header_is(h, "proxy-connection") && !header_is(h, "proxy-authorization"))
        .filter(|h| upgrade || (!header_is(h, "connection") && !header_is(h, "keep-alive")))
        .collect();
    let mut tail = String::new();
    for h in &kept {
        tail.push_str(h);
        tail.push_str("\r\n");
    }
    if !upgrade {
        tail.push_str("Connection: close\r\n");
    }
    tail.push_str("\r\n");
    Some(Request {
        connect: false,
        host,
        port,
        head: format!("{method} {path} {version}\r\n{tail}").into_bytes(),
        upstream_head: format!("{method} {target} {version}\r\n{tail}").into_bytes(),
    })
}

fn header_is(line: &str, name: &str) -> bool {
    line.split_once(':')
        .is_some_and(|(n, _)| n.trim().eq_ignore_ascii_case(name))
}

/// The addresses `host` may be reached at, or `None` when it must not be reached at all.
async fn admit(host: &str, port: u16, list: &[String]) -> Option<Vec<SocketAddr>> {
    if !host_allowed(&format!("http://{host}:{port}/"), list) {
        return None;
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Some(vec![SocketAddr::new(ip, port)]);
    }
    let lookup = tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((bare, port))).await;
    let addrs: Vec<SocketAddr> = match lookup {
        Ok(Ok(a)) => a.collect(),
        _ => return None,
    };
    if addrs.is_empty() || (!listed(host, list) && addrs.iter().any(|a| is_internal_ip(a.ip()))) {
        return None;
    }
    Some(addrs)
}

async fn serve(mut browser: TcpStream, list: &[String], upstream: Option<&Upstream>) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(4096);
    let end = loop {
        let mut chunk = [0u8; 4096];
        let n = browser.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return refuse(&mut browser, "400 Bad Request").await;
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let rest = buf[end + 4..].to_vec();
    let Some(req) = parse(&head) else {
        return refuse(&mut browser, "400 Bad Request").await;
    };
    let Some(addrs) = admit(&req.host, req.port, list).await else {
        tracing::info!(host = %req.host, port = req.port, "agent browser: connection blocked");
        return refuse(&mut browser, "403 Forbidden").await;
    };
    // A listed host inside this computer or network is reached directly, never through a proxy.
    let upstream = upstream.filter(|_| !addrs.iter().all(|a| is_internal_ip(a.ip())));
    let mut server = match upstream {
        Some(u) => TcpStream::connect((u.host.trim_start_matches('[').trim_end_matches(']'), u.port)).await?,
        None => TcpStream::connect(&addrs[..]).await?,
    };
    match (req.connect, upstream) {
        (true, None) => {
            browser
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await?
        }
        (_, Some(_)) => server.write_all(&req.upstream_head).await?,
        (false, None) => server.write_all(&req.head).await?,
    }
    server.write_all(&rest).await?;
    tokio::io::copy_bidirectional(&mut browser, &mut server).await?;
    Ok(())
}

async fn refuse(browser: &mut TcpStream, status: &str) -> std::io::Result<()> {
    browser
        .write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes())
        .await
}

#[cfg(test)]
mod tests {
    use super::{Upstream, admit, parse, split_host_port, upstream};

    #[test]
    fn connect_and_absolute_requests_are_read() {
        let r = parse("CONNECT example.org:443 HTTP/1.1\r\nHost: example.org:443").unwrap();
        assert!(r.connect);
        assert_eq!((r.host.as_str(), r.port), ("example.org", 443));
        let r = parse("CONNECT [::1]:9222 HTTP/1.1").unwrap();
        assert_eq!((r.host.as_str(), r.port), ("[::1]", 9222));

        let r = parse(
            "GET http://a.org:8080/x?y=1 HTTP/1.1\r\nHost: a.org:8080\r\nProxy-Connection: keep-alive\r\nConnection: keep-alive\r\nAccept: */*",
        )
        .unwrap();
        assert!(!r.connect);
        assert_eq!((r.host.as_str(), r.port), ("a.org", 8080));
        let head = String::from_utf8(r.head).unwrap();
        assert!(head.starts_with("GET /x?y=1 HTTP/1.1\r\n"), "{head}");
        assert!(
            head.contains("Accept: */*\r\n") && head.ends_with("Connection: close\r\n\r\n"),
            "{head}"
        );
        assert!(!head.contains("keep-alive"), "{head}");
        let up = String::from_utf8(r.upstream_head).unwrap();
        assert!(up.starts_with("GET http://a.org:8080/x?y=1 HTTP/1.1\r\n"), "{up}");

        // A WebSocket upgrade keeps its Connection header.
        let r = parse("GET http://a.org/ws HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: websocket").unwrap();
        let head = String::from_utf8(r.head).unwrap();
        assert!(
            head.contains("Connection: Upgrade") && !head.contains("close"),
            "{head}"
        );
        // The host comes from the authority, never from user info.
        assert_eq!(
            parse("GET http://gov.cn@127.0.0.1/ HTTP/1.1").unwrap().host,
            "127.0.0.1"
        );
        assert!(parse("GET /relative HTTP/1.1").is_none());
        assert!(parse("GET ftp://a.org/ HTTP/1.1").is_none());
    }

    #[test]
    fn host_and_port_are_split() {
        assert_eq!(split_host_port("A.org", 80), Some(("a.org".into(), 80)));
        assert_eq!(
            split_host_port("[fe80::1]:81", 80),
            Some(("[fe80::1]".into(), 81))
        );
        assert_eq!(split_host_port("a.org:x", 80), None);
        assert_eq!(
            upstream("http://127.0.0.1:7890"),
            Some(Upstream {
                host: "127.0.0.1".into(),
                port: 7890
            })
        );
        assert_eq!(upstream("127.0.0.1:7890").map(|u| u.port), Some(7890));
        assert_eq!(upstream("socks5://127.0.0.1:7891"), None);
    }

    #[tokio::test]
    async fn internal_addresses_need_their_own_entry() {
        let none: Vec<String> = Vec::new();
        for host in [
            "127.0.0.1",
            "localhost",
            "[::1]",
            "192.168.1.1",
            "169.254.169.254",
            "2130706433",
        ] {
            assert!(admit(host, 80, &none).await.is_none(), "{host}");
        }
        assert!(admit("8.8.8.8", 443, &none).await.is_some());
        let list = vec!["127.0.0.1".to_owned()];
        assert!(admit("127.0.0.1", 9222, &list).await.is_some(), "listed itself");
        assert!(
            admit("localhost", 9222, &list).await.is_none(),
            "another name for it is not"
        );
        assert!(admit("8.8.8.8", 443, &list).await.is_none(), "off the list");
    }

    /// Sends `request` through a gate for `list` and returns the whole answer.
    async fn through(list: &[&str], request: String) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let gate = super::start(list.iter().map(|s| (*s).to_owned()).collect(), None)
            .await
            .unwrap();
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", gate.port))
            .await
            .unwrap();
        s.write_all(request.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), s.read_to_end(&mut out)).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test]
    async fn allowed_requests_go_through_and_the_rest_are_refused() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = server.accept().await {
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = c.read(&mut buf).await.unwrap_or(0);
                    let first = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_owned();
                    let _ = c
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{first}",
                                first.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                });
            }
        });
        let get = format!("GET http://127.0.0.1:{port}/page HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        let answer = through(&["127.0.0.1"], get.clone()).await;
        assert!(
            answer.starts_with("HTTP/1.1 200") && answer.ends_with("GET /page HTTP/1.1"),
            "{answer}"
        );
        assert!(
            through(&[], get).await.starts_with("HTTP/1.1 403"),
            "this computer is off limits"
        );
        let connect = format!("CONNECT localhost:{port} HTTP/1.1\r\n\r\n");
        assert!(
            through(&["127.0.0.1"], connect).await.starts_with("HTTP/1.1 403"),
            "only as listed"
        );
        let connect = format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n\r\n");
        assert!(
            through(&["127.0.0.1"], connect)
                .await
                .starts_with("HTTP/1.1 200 Connection Established")
        );
    }
}
