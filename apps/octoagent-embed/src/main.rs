//! `octoagent-embed`: OctoAgent's embedding gateway (2026-10-17).
//!
//! It answers OpenAI-compatible `POST /v1/embeddings` at `127.0.0.1:8090` for WeKnora and
//! OctoAgent's own knowledge base and memory, always as `bge-m3` with 1024 dimensions. Text goes
//! to the cloud's bge-m3 first (`gateway.json`, written by the app from its settings; the key is
//! in the credential store) and to llama.cpp on this computer when the cloud is off or fails
//! (see `gateway`). The resident guard runs it from `extensions\services\embedding`; its output
//! goes to `logs\service-embedding.log`.
//!
//! `octoagent-embed [--dir <service folder>]` — the folder defaults to the program's own.

mod gateway;
mod server;

use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use gateway::Gateway;

fn main() {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(false)
        .with_writer(std::io::stdout)
        .init();
    if let Err(e) = run() {
        tracing::error!("octoagent-embed: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let dir = args
        .windows(2)
        .find(|w| w[0] == "--dir")
        .map(|w| PathBuf::from(&w[1]))
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(PathBuf::from))
        })
        .ok_or("no service folder")?;
    let address = oa_services::EMBED_URL
        .trim_start_matches("http://")
        .trim_end_matches("/v1")
        .to_owned();
    let listener = TcpListener::bind(&address).map_err(|e| format!("{address}: {e}"))?;
    let program = dir.join(if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    });
    let keys: gateway::KeySource =
        Box::new(|account| oa_config::secrets::Secrets::get(account).ok().flatten());
    let gw = Arc::new(
        Gateway::new(
            &dir,
            format!("http://127.0.0.1:{}", oa_services::embed::LOCAL_PORT),
            Some(program),
            keys,
        )
        .map_err(|e| e.to_string())?,
    );
    tracing::info!(%address, dir = %dir.display(), "embedding gateway listening");
    {
        let gw = Arc::clone(&gw);
        // llama.cpp is not started here: the first request that needs it starts it.
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(60));
                gw.tick();
            }
        });
    }
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let gw = Arc::clone(&gw);
                std::thread::spawn(move || serve(&gw, s));
            }
            Err(e) => tracing::warn!(error = %e, "accept failed"),
        }
    }
    gw.shutdown();
    Ok(())
}

fn serve(gw: &Gateway, mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let request = match server::read_request(&mut stream) {
        Ok(r) => r,
        Err(e) => {
            let _ = server::respond(&mut stream, 400, &error(&e.to_string()));
            return;
        }
    };
    let (status, body) = answer(gw, &request);
    let _ = server::respond(&mut stream, status, &body);
}

fn answer(gw: &Gateway, request: &server::Request) -> (u16, Value) {
    let model = oa_services::EMBED_MODEL;
    match (request.method.as_str(), request.path.trim_end_matches('/')) {
        ("GET", "/health") => gw.health(),
        ("GET", "/v1/models" | "/models") => (
            200,
            json!({"object": "list", "data": [{"id": model, "object": "model", "owned_by": "octoagent"}]}),
        ),
        ("POST", "/v1/embeddings" | "/embeddings") => {
            let inputs = match inputs_of(&request.body) {
                Ok(i) => i,
                Err(e) => return (400, error(&e)),
            };
            match gw.embed(&inputs) {
                Ok((vectors, _)) => {
                    let data: Vec<Value> = vectors
                        .into_iter()
                        .enumerate()
                        .map(|(i, v)| json!({"object": "embedding", "index": i, "embedding": v}))
                        .collect();
                    (
                        200,
                        json!({"object": "list", "data": data, "model": model,
                               "usage": {"prompt_tokens": 0, "total_tokens": 0}}),
                    )
                }
                Err(e) => {
                    tracing::error!(error = %e, "no side could embed");
                    (503, error(&e))
                }
            }
        }
        (_, "/health" | "/v1/models" | "/models" | "/v1/embeddings" | "/embeddings") => {
            (405, error("method not allowed"))
        }
        _ => (404, error("not found")),
    }
}

/// `input` as a string or an array of strings (token arrays are not accepted).
fn inputs_of(body: &[u8]) -> Result<Vec<String>, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("the body is not JSON: {e}"))?;
    match &v["input"] {
        Value::String(s) => Ok(vec![s.clone()]),
        Value::Array(items) => items
            .iter()
            .map(|i| {
                i.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| "`input` must be text or a list of texts".to_owned())
            })
            .collect(),
        _ => Err("`input` must be text or a list of texts".into()),
    }
}

fn error(message: &str) -> Value {
    json!({"error": {"message": message, "type": "server_error"}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_are_text_or_lists_of_text() {
        assert_eq!(inputs_of(br#"{"input":"a"}"#), Ok(vec!["a".to_owned()]));
        assert_eq!(
            inputs_of(br#"{"model":"x","input":["a","b"]}"#).map(|v| v.len()),
            Ok(2)
        );
        assert!(inputs_of(br#"{"input":[[1,2]]}"#).is_err());
        assert!(inputs_of(b"not json").is_err());
    }
}
