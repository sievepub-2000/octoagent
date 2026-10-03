//! Whether a service answers: a model service (the health check, and the switch to the fallback
//! model) or a background service's health address (the guard's services).
//!
//! A TCP connection alone proves nothing on a computer whose proxy runs in TUN mode (Clash,
//! mihomo): the proxy accepts every connection itself and only then finds the host unreachable.
//! An `http://` address therefore has to answer a request with an HTTP status - any status,
//! 401 included: the service is there. An `https://` address is checked by connecting only (no
//! TLS client here).

use std::io::{Read as _, Write as _};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// `Some(true)` when the model service of `url` (an OpenAI-style base address) answers within
/// `timeout`, `Some(false)` when it does not, `None` when the address cannot be read. Its
/// `/models` is asked.
#[must_use]
pub fn reachable(url: &str, timeout: Duration) -> Option<bool> {
    request(url, timeout, true)
}

/// Whether `url` itself answers with any HTTP status (a service's health address).
#[must_use]
pub fn answers(url: &str, timeout: Duration) -> Option<bool> {
    request(url, timeout, false)
}

fn request(url: &str, timeout: Duration, models: bool) -> Option<bool> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let https = scheme.eq_ignore_ascii_case("https");
    let (host_port, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    // Credentials in the address (`user:pass@host`) are not ours to send anywhere.
    let host_port = host_port.rsplit('@').next().unwrap_or(host_port);
    if host_port.is_empty() {
        return None;
    }
    // `host:port` and `[v6]:port`; a bare `[v6]` has no port (its last `:` part ends in `]`).
    let has_port = host_port
        .rsplit_once(':')
        .is_some_and(|(_, p)| p.parse::<u16>().is_ok());
    let with_port = if has_port {
        host_port.to_owned()
    } else {
        format!("{host_port}:{}", if https { 443 } else { 80 })
    };
    let addrs: Vec<_> = with_port.to_socket_addrs().ok()?.collect();
    Some(addrs.iter().any(|a| {
        let Ok(mut stream) = TcpStream::connect_timeout(a, timeout) else {
            return false;
        };
        if https {
            return true;
        }
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        let path = if models {
            format!("{}/models", path.trim_end_matches('/'))
        } else {
            path.to_owned()
        };
        let request = format!("GET {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
        if stream.write_all(request.as_bytes()).is_err() {
            return false;
        }
        let mut head = [0u8; 5];
        stream.read_exact(&mut head).is_ok() && &head == b"HTTP/"
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn unreadable_addresses_are_none() {
        assert_eq!(reachable("no scheme", Duration::from_secs(1)), None);
        assert_eq!(reachable("http:///v1", Duration::from_secs(1)), None);
    }

    #[test]
    fn a_closed_port_is_down() {
        assert_eq!(
            reachable("http://127.0.0.1:1/v1", Duration::from_secs(1)),
            Some(false)
        );
    }

    #[test]
    fn a_listener_that_accepts_but_never_answers_is_down_and_an_http_answer_is_up() {
        // What a TUN proxy does for a host it cannot reach: accept, then nothing.
        let silent = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = silent.local_addr().expect("addr").port();
        let hold = std::thread::spawn(move || {
            let conn = silent.accept();
            std::thread::sleep(Duration::from_millis(1500));
            drop(conn);
        });
        assert_eq!(
            reachable(&format!("http://127.0.0.1:{port}/v1"), Duration::from_millis(500)),
            Some(false)
        );
        let _ = hold.join();

        let server = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = server.local_addr().expect("addr").port();
        let answer = std::thread::spawn(move || {
            if let Ok((mut s, _)) = server.accept() {
                let mut buf = [0u8; 512];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let _ = s.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
                req
            } else {
                String::new()
            }
        });
        assert_eq!(
            reachable(&format!("http://127.0.0.1:{port}/v1"), Duration::from_secs(2)),
            Some(true),
            "any HTTP status means the service is there"
        );
        assert!(
            answer
                .join()
                .expect("join")
                .starts_with("GET /v1/models HTTP/1.1")
        );
    }
}
