//! Local model-server discovery: probe candidate hosts/ports for an
//! OpenAI-compatible `/v1/models` endpoint.
//!
//! Discovery must never leak through a system proxy (a proxy would answer
//! with junk or hang), so the client is built with `no_proxy()`. Results
//! keep the caller's host×port order for a stable UI.

use std::time::Duration;

use futures_util::StreamExt;

/// One local server that answered `/v1/models`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalEndpoint {
    /// e.g. `http://127.0.0.1:11434/v1`.
    pub base_url: String,
    /// Model ids reported by the server.
    pub models: Vec<String>,
}

/// Ports of the common local servers (ollama, lmstudio, vllm, llama.cpp,
/// sglang).
pub const DEFAULT_PORTS: &[u16] = &[11434, 1234, 8000, 8080, 30000];

/// Probe `http://{host}:{port}/v1/models` for every host×port concurrently
/// (never through a proxy); return the ones that answered with a model list,
/// in input order.
pub async fn discover_local(
    hosts: &[String],
    ports: &[u16],
    timeout: Duration,
) -> Vec<LocalEndpoint> {
    let client = match reqwest::Client::builder().no_proxy().timeout(timeout).build() {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "discovery client build failed");
            return Vec::new();
        }
    };
    // Cartesian product in (host, port) order.
    let jobs: Vec<(String, u16)> = hosts
        .iter()
        .flat_map(|h| ports.iter().map(move |p| (h.clone(), *p)))
        .collect();
    let mut results: Vec<Option<LocalEndpoint>> = vec![None; jobs.len()];
    let mut stream = futures_util::stream::iter(jobs.into_iter().enumerate())
        .map(|(i, (host, port))| {
            let client = &client;
            async move {
                let url = format!("http://{host}:{port}/v1/models");
                let got = probe_one(client, &url, timeout).await;
                (i, got)
            }
        })
        .buffer_unordered(16);
    while let Some((i, ep)) = stream.next().await {
        if let Some(ep) = ep {
            results[i] = Some(ep);
        }
    }
    results.into_iter().flatten().collect()
}

/// One probe: GET the url, parse `{"data":[{"id":...}]}`; `None` on any
/// failure or when the answer carries no models.
async fn probe_one(
    client: &reqwest::Client,
    url: &str,
    timeout: Duration,
) -> Option<LocalEndpoint> {
    let resp = tokio::time::timeout(timeout, client.get(url).send()).await.ok()?.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = tokio::time::timeout(timeout, resp.text()).await.ok()?.ok()?;
    let v: serde_json::Value = serde_json::from_str(&body).ok()?;
    let arr = v.get("data")?.as_array()?;
    let models: Vec<String> = arr
        .iter()
        .filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(str::to_string))
        .collect();
    if models.is_empty() {
        return None;
    }
    Some(LocalEndpoint {
        base_url: url.trim_end_matches("/models").trim_end_matches('/').to_string(),
        models,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tiny one-shot HTTP server answering `/v1/models` with `body`.
    fn spawn_mock(body: &'static str) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            // Accept a few connections; each gets the canned response.
            for stream in listener.incoming().take(4) {
                let Ok(mut stream) = stream else { continue };
                use std::io::Read;
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                use std::io::Write;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        port
    }

    #[tokio::test]
    async fn discovers_listening_port() {
        let port = spawn_mock(r#"{"data":[{"id":"m1"}]}"#);
        let hosts = vec!["127.0.0.1".to_string()];
        let found = discover_local(&hosts, &[port], Duration::from_secs(2)).await;
        assert_eq!(found.len(), 1, "found: {found:?}");
        assert_eq!(found[0].base_url, format!("http://127.0.0.1:{port}/v1"));
        assert_eq!(found[0].models, vec!["m1".to_string()]);
    }

    #[tokio::test]
    async fn silent_port_absent_from_results() {
        // Bind then drop to get a port that is (very likely) not listening.
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            l.local_addr().expect("addr").port()
        };
        let hosts = vec!["127.0.0.1".to_string()];
        let found = discover_local(&hosts, &[port], Duration::from_millis(300)).await;
        assert!(found.is_empty(), "unexpected: {found:?}");
    }

    #[tokio::test]
    async fn results_keep_input_order() {
        let p1 = spawn_mock(r#"{"data":[{"id":"a"}]}"#);
        let p2 = spawn_mock(r#"{"data":[{"id":"b"},{"id":"c"}]}"#);
        let hosts = vec!["127.0.0.1".to_string()];
        let found = discover_local(&hosts, &[p1, p2], Duration::from_secs(2)).await;
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].base_url, format!("http://127.0.0.1:{p1}/v1"));
        assert_eq!(found[1].models, vec!["b".to_string(), "c".to_string()]);
    }

    #[test]
    fn default_ports_table() {
        assert_eq!(DEFAULT_PORTS, &[11434u16, 1234, 8000, 8080, 30000]);
    }
}
