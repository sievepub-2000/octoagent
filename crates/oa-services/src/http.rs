//! HTTP/1.1 to services on this computer: `127.0.0.1`, `localhost` or `[::1]` only, never
//! through a proxy, `Connection: close`, JSON in and out, chunked answers decoded.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Host and port of `base` (`http://127.0.0.1:8080`), refused unless it is this computer.
fn host_port(base: &str) -> Result<(String, u16), String> {
    let rest = base
        .strip_prefix("http://")
        .ok_or_else(|| format!("{base}: only http:// on this computer"))?;
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || authority.starts_with('[') => (
            h.to_owned(),
            p.parse::<u16>().map_err(|_| format!("{base}: bad port"))?,
        ),
        _ => (authority.to_owned(), 80),
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if !matches!(bare, "127.0.0.1" | "localhost" | "::1") {
        return Err(format!("{base}: only services on this computer are reached"));
    }
    Ok((host, port))
}

/// One request. `path` starts with `/`; the answer is (status, body as JSON, `{}` when empty or
/// not JSON).
pub fn request(
    base: &str,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    bearer: Option<&str>,
    timeout: Duration,
) -> Result<(u16, serde_json::Value), String> {
    let (status, bytes) = raw(base, method, path, body, bearer, timeout)?;
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| serde_json::json!({}));
    Ok((status, value))
}

/// One request; the status and the raw body.
pub fn raw(
    base: &str,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    bearer: Option<&str>,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), String> {
    let (host, port) = host_port(base)?;
    // `localhost` may name ::1 first while the service listens on 127.0.0.1 only: try each.
    let addrs: Vec<_> = (host.trim_start_matches('[').trim_end_matches(']'), port)
        .to_socket_addrs()
        .map_err(|e| format!("{base}: {e}"))?
        .collect();
    let mut last = format!("{base}: no address");
    let mut stream = None;
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, timeout.min(Duration::from_secs(10))) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = format!("{base}: {e}"),
        }
    }
    let mut stream = stream.ok_or(last)?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    let payload = body.map(serde_json::Value::to_string).unwrap_or_default();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\nAccept: application/json\r\nUser-Agent: OctoAgent\r\n"
    );
    if body.is_some() {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    if let Some(token) = bearer {
        head.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    head.push_str("\r\n");
    // One write: a server that answers as soon as it has read the request then sees all of it.
    head.push_str(&payload);
    stream.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
    let mut answer = Vec::new();
    stream
        .read_to_end(&mut answer)
        .map_err(|e| format!("{base}{path}: {e}"))?;
    parse(&answer)
}

/// Status and body of a whole HTTP/1.1 answer.
pub(crate) fn parse(answer: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let split = answer
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("the answer has no header end")?;
    let head = String::from_utf8_lossy(&answer[..split]);
    let mut lines = head.lines();
    let status: u16 = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or("the answer has no status")?;
    let chunked = lines.any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let body = &answer[split + 4..];
    Ok((status, if chunked { dechunk(body)? } else { body.to_vec() }))
}

fn dechunk(mut body: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = body
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("a chunk has no size line")?;
        let size_text = String::from_utf8_lossy(&body[..line_end]);
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| format!("bad chunk size {size_text:?}"))?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if body.len() < size {
            return Err("a chunk is cut short".into());
        }
        out.extend_from_slice(&body[..size]);
        body = body.get(size + 2..).unwrap_or(&[]);
    }
}

/// Wait until `url` answers `200` (a loading llama-server answers 503; a foreign program on the
/// port answers something else), polling every 2 s until `deadline`.
pub fn wait_ok(url: &str, deadline: Instant) -> bool {
    let (base, path) = split_url(url);
    loop {
        if let Ok((200, _)) = raw(&base, "GET", &path, None, None, Duration::from_secs(5)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// `http://h:p/a/b` → (`http://h:p`, `/a/b`).
pub fn split_url(url: &str) -> (String, String) {
    let after = url.strip_prefix("http://").unwrap_or(url);
    match after.find('/') {
        Some(i) => (format!("http://{}", &after[..i]), after[i..].to_owned()),
        None => (url.to_owned(), "/".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_computer_is_reached() {
        assert!(host_port("http://127.0.0.1:8080").is_ok());
        assert!(host_port("http://localhost:8090/v1").is_ok());
        assert!(host_port("http://[::1]:8080").is_ok());
        assert!(host_port("http://example.com:80").is_err());
        assert!(host_port("https://127.0.0.1:8080").is_err());
        assert!(host_port("http://10.0.0.5:8080").is_err());
    }

    #[test]
    fn chunked_and_plain_answers_are_read() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(parse(plain).expect("plain"), (200, b"{}".to_vec()));
        let chunked = b"HTTP/1.1 404 Not Found\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3\r\n:1}\r\n0\r\n\r\n";
        assert_eq!(parse(chunked).expect("chunked"), (404, b"{\"a\":1}".to_vec()));
        assert!(parse(b"garbage").is_err());
    }

    #[test]
    fn a_round_trip_against_a_local_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).expect("read");
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = r#"{"data":{"id":"m1"}}"#;
            let _ = write!(
                s,
                "HTTP/1.1 201 Created\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            req
        });
        let (status, v) = request(
            &format!("http://127.0.0.1:{port}"),
            "POST",
            "/api/v1/models",
            Some(&serde_json::json!({"name": "bge-m3"})),
            Some("tok"),
            Duration::from_secs(5),
        )
        .expect("request");
        assert_eq!(status, 201);
        assert_eq!(v["data"]["id"], "m1");
        let req = server.join().expect("server");
        assert!(req.starts_with("POST /api/v1/models HTTP/1.1"));
        assert!(
            req.contains("Authorization: Bearer tok") && req.ends_with(r#"{"name":"bge-m3"}"#),
            "{req}"
        );
    }
}
