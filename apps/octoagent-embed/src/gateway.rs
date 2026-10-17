//! Where each embedding request goes: the cloud's bge-m3 while it answers, this computer's
//! llama.cpp otherwise. A cloud failure (no answer, a refused key, used-up quota, vectors of the
//! wrong size) sends requests to this computer for [`CLOUD_PAUSE`]; then the cloud is tried again.
//! llama.cpp is started when first needed and, while the cloud serves, stopped after
//! [`LOCAL_IDLE`] without requests, so it holds no memory most of the time.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oa_services::embed::{CloudUpstream, GatewayConfig, MAX_INPUT_CHARS};
use serde_json::{Value, json};

/// How long requests stay on this computer after the cloud failed.
pub(crate) const CLOUD_PAUSE: Duration = Duration::from_secs(10 * 60);
/// How long llama.cpp may sit unused while the cloud serves.
pub(crate) const LOCAL_IDLE: Duration = Duration::from_secs(15 * 60);
/// How long llama.cpp may take to load the model.
const LOCAL_START: Duration = Duration::from_secs(180);
/// How often the settings file and the key are read again.
const RELOAD: Duration = Duration::from_secs(30);
/// Inputs per cloud request.
const CLOUD_BATCH: usize = 32;

/// Which side answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    Cloud,
    Local,
}

impl Route {
    fn name(self) -> &'static str {
        match self {
            Route::Cloud => "cloud",
            Route::Local => "local",
        }
    }
}

/// Reads an API key from the credential store by account name.
pub(crate) type KeySource = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

#[derive(Default)]
struct Cloud {
    loaded: Option<Instant>,
    upstream: Option<(CloudUpstream, String)>,
    paused_until: Option<Instant>,
    last_error: Option<String>,
}

struct Local {
    /// `http://127.0.0.1:8091`.
    base: String,
    /// llama-server; `None` never starts one (tests).
    program: Option<PathBuf>,
    child: Option<Child>,
    last_used: Instant,
    last_error: Option<String>,
}

pub(crate) struct Gateway {
    dir: PathBuf,
    rt: tokio::runtime::Runtime,
    keys: KeySource,
    cloud: Mutex<Cloud>,
    local: Mutex<Local>,
    in_flight: AtomicUsize,
}

impl Gateway {
    /// A gateway for the service folder `dir`, with llama.cpp at `local_base`.
    pub(crate) fn new(
        dir: &Path,
        local_base: String,
        program: Option<PathBuf>,
        keys: KeySource,
    ) -> std::io::Result<Self> {
        Ok(Self {
            dir: dir.to_path_buf(),
            rt: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?,
            keys,
            cloud: Mutex::new(Cloud::default()),
            local: Mutex::new(Local {
                base: local_base,
                program,
                child: None,
                last_used: Instant::now(),
                last_error: None,
            }),
            in_flight: AtomicUsize::new(0),
        })
    }

    /// The cloud side with its key, read again every [`RELOAD`]; `None` when it is off.
    fn cloud_upstream(&self) -> Option<(CloudUpstream, String)> {
        let mut cloud = self
            .cloud
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cloud.loaded.is_none_or(|t| t.elapsed() >= RELOAD) {
            cloud.loaded = Some(Instant::now());
            cloud.upstream = GatewayConfig::load(&self.dir).cloud.and_then(|up| {
                let key = (self.keys)(&up.key_account).filter(|k| !k.trim().is_empty())?;
                Some((up, key))
            });
        }
        cloud.upstream.clone()
    }

    /// The cloud side when it is on and not paused after a failure.
    fn cloud_ready(&self) -> Option<(CloudUpstream, String)> {
        let upstream = self.cloud_upstream()?;
        let cloud = self
            .cloud
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cloud.paused_until.is_some_and(|t| Instant::now() < t) {
            return None;
        }
        Some(upstream)
    }

    /// One vector per input, in order, and the side that made them.
    pub(crate) fn embed(&self, inputs: &[String]) -> Result<(Vec<Vec<f32>>, Route), String> {
        let inputs: Vec<String> = inputs
            .iter()
            .map(|s| {
                let clipped: String = s.chars().take(MAX_INPUT_CHARS).collect();
                // llama.cpp refuses an empty input.
                if clipped.trim().is_empty() {
                    " ".to_owned()
                } else {
                    clipped
                }
            })
            .collect();
        if inputs.is_empty() {
            return Ok((Vec::new(), Route::Local));
        }
        if let Some((up, key)) = self.cloud_ready() {
            match self.embed_cloud(&up, &key, &inputs) {
                Ok(v) => {
                    self.cloud
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .last_error = None;
                    return Ok((v, Route::Cloud));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "cloud embeddings failed; this computer takes over for 10 minutes");
                    let mut cloud = self
                        .cloud
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    cloud.paused_until = Some(Instant::now() + CLOUD_PAUSE);
                    cloud.last_error = Some(e);
                }
            }
        }
        self.embed_local(&inputs).map(|v| (v, Route::Local))
    }

    fn embed_cloud(&self, up: &CloudUpstream, key: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>, String> {
        let cfg = model_config(
            &up.base_url,
            &up.model,
            Some(key.to_owned()),
            up.proxy.clone(),
            false,
        );
        let mut out = Vec::with_capacity(inputs.len());
        for batch in inputs.chunks(CLOUD_BATCH) {
            let vectors = self
                .rt
                .block_on(oa_llm::embeddings::embed(&cfg, batch))
                .map_err(|e| e.to_string())?;
            out.extend(vectors);
        }
        checked(out)
    }

    fn embed_local(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>, String> {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        let result = self.ensure_local().and_then(|base| {
            let cfg = model_config(&format!("{base}/v1"), oa_services::EMBED_MODEL, None, None, true);
            self.rt
                .block_on(oa_llm::embeddings::embed(&cfg, inputs))
                .map_err(|e| e.to_string())
                .and_then(checked)
        });
        let mut local = self
            .local
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        local.last_used = Instant::now();
        local.last_error = result.as_ref().err().cloned();
        drop(local);
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        result
    }

    /// llama.cpp's address once it answers, started first when it is not running.
    fn ensure_local(&self) -> Result<String, String> {
        let mut local = self
            .local
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if answers(&local.base) {
            return Ok(local.base.clone());
        }
        let running = local
            .child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)));
        if !running {
            let program = local
                .program
                .clone()
                .ok_or_else(|| format!("{} does not answer", local.base))?;
            let model = oa_services::embed::model_path(&self.dir)
                .ok_or_else(|| format!("no model file in {}", self.dir.join("models").display()))?;
            tracing::info!(model = %model.display(), "starting llama.cpp on this computer");
            local.child = Some(spawn(&program, &self.dir, &model)?);
        }
        let deadline = Instant::now() + LOCAL_START;
        while Instant::now() < deadline {
            if answers(&local.base) {
                return Ok(local.base.clone());
            }
            if let Some(Ok(Some(status))) = local.child.as_mut().map(Child::try_wait) {
                local.child = None;
                return Err(format!(
                    "llama.cpp exited while loading ({status}); see its lines above in this log"
                ));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Err(format!(
            "llama.cpp did not answer within {} s",
            LOCAL_START.as_secs()
        ))
    }

    /// Start llama.cpp now, so the first request does not wait (when the cloud is off).
    pub(crate) fn warm_up(&self) {
        if self.cloud_upstream().is_none()
            && let Err(e) = self.ensure_local()
        {
            tracing::warn!(error = %e, "this computer's embedding model is not available");
        }
    }

    /// Stop llama.cpp when the cloud serves and nothing used it for [`LOCAL_IDLE`] (call every
    /// minute). Only a process this gateway started is stopped.
    pub(crate) fn tick(&self) {
        if self.cloud_upstream().is_none() || self.in_flight.load(Ordering::SeqCst) > 0 {
            return;
        }
        let mut local = self
            .local
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if local.last_used.elapsed() < LOCAL_IDLE {
            return;
        }
        if let Some(mut child) = local.child.take() {
            tracing::info!("llama.cpp unused for 15 minutes; stopping it");
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Stop llama.cpp (the gateway is quitting).
    pub(crate) fn shutdown(&self) {
        let mut local = self
            .local
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(mut child) = local.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// `/health`: `200` when either side can serve.
    pub(crate) fn health(&self) -> (u16, Value) {
        let cloud_on = self.cloud_upstream().is_some();
        let (paused, cloud_error) = {
            let c = self
                .cloud
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                c.paused_until.is_some_and(|t| Instant::now() < t),
                c.last_error.clone(),
            )
        };
        let (local_running, local_error, base) = {
            let mut l = self
                .local
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let running = l.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)));
            (running, l.last_error.clone(), l.base.clone())
        };
        let model = oa_services::embed::model_path(&self.dir);
        let local_possible = model.is_some() || local_running || answers(&base);
        let route = if cloud_on && !paused {
            Route::Cloud
        } else {
            Route::Local
        };
        let ok = (cloud_on && !paused) || local_possible;
        let body = json!({
            "status": if ok { "ok" } else { "unavailable" },
            "route": route.name(),
            "cloud": {"on": cloud_on, "paused": paused, "last_error": cloud_error},
            "local": {
                "running": local_running,
                "model": model.and_then(|m| m.file_name().map(|n| n.to_string_lossy().into_owned())),
                "last_error": local_error,
            },
        });
        (if ok { 200 } else { 503 }, body)
    }
}

/// Every vector has bge-m3's size; each is scaled to length 1 (both sides already are, about).
fn checked(vectors: Vec<Vec<f32>>) -> Result<Vec<Vec<f32>>, String> {
    let want = oa_services::EMBED_DIMENSION as usize;
    if let Some(v) = vectors.iter().find(|v| v.len() != want) {
        return Err(format!("{}-dimension vectors where bge-m3 makes {want}", v.len()));
    }
    Ok(vectors
        .into_iter()
        .map(|mut v| {
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm > 0.0 {
                v.iter_mut().for_each(|x| *x /= norm);
            }
            v
        })
        .collect())
}

fn model_config(
    base: &str,
    model: &str,
    key: Option<String>,
    proxy: Option<String>,
    direct: bool,
) -> oa_llm::ModelConfig {
    oa_llm::ModelConfig {
        provider: oa_llm::Provider::OpenAiCompatible,
        base_url: base.to_owned(),
        model: model.to_owned(),
        api_key: key,
        context_tokens: 8192,
        max_output_tokens: 1,
        temperature: 0.0,
        timeout: if direct {
            Duration::from_secs(120)
        } else {
            Duration::from_secs(30)
        },
        retries: u32::from(!direct),
        proxy: proxy.filter(|p| !p.trim().is_empty()),
        compat: oa_llm::Compat {
            direct,
            ..oa_llm::Compat::default()
        },
        thinking: oa_llm::ThinkingLevel::Off,
    }
}

fn answers(base: &str) -> bool {
    matches!(
        oa_services::http::raw(base, "GET", "/health", None, None, Duration::from_secs(2)),
        Ok((200, _))
    )
}

fn spawn(program: &Path, dir: &Path, model: &Path) -> Result<Child, String> {
    let mut cmd = Command::new(program);
    cmd.args(oa_services::embed::llama_args(model))
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.spawn().map_err(|e| format!("{}: {e}", program.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    /// A fake OpenAI-compatible embedding server: answers `/health` with 200 and
    /// `/v1/embeddings` with `status` and vectors of `dim`; counts embedding requests.
    fn fake(status: u16, dim: usize) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
        let base = format!(
            "http://{}",
            listener.local_addr().unwrap_or_else(|e| panic!("{e}"))
        );
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                let mut buf = vec![0; 1 << 20];
                let mut got = Vec::new();
                // Read until the whole body (Content-Length) is in.
                loop {
                    let n = s.read(&mut buf).unwrap_or(0);
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if got.len() >= end + 4 + len {
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&got).to_string();
                let (code, body) = if text.starts_with("GET /health") {
                    (200, "{}".to_owned())
                } else {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let body_start = text.find("\r\n\r\n").map_or(0, |i| i + 4);
                    let req: Value = serde_json::from_str(&text[body_start..]).unwrap_or(json!({}));
                    let n = req["input"].as_array().map_or(1, Vec::len);
                    let data: Vec<Value> = (0..n)
                        .map(|i| json!({"index": i, "embedding": vec![0.5_f32; dim]}))
                        .collect();
                    (status, json!({"data": data}).to_string())
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (base, hits)
    }

    fn gateway(cloud: Option<&str>, local: &str, key: Option<&'static str>) -> (Gateway, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        if let Some(base) = cloud {
            GatewayConfig {
                cloud: Some(CloudUpstream {
                    base_url: format!("{base}/v1"),
                    model: "BAAI/bge-m3".into(),
                    key_account: "llm/cloud-embed".into(),
                    proxy: None,
                }),
            }
            .save(dir.path())
            .unwrap_or_else(|e| panic!("{e}"));
        }
        let keys: KeySource = Box::new(move |account| {
            assert_eq!(account, "llm/cloud-embed");
            key.map(str::to_owned)
        });
        let g = Gateway::new(dir.path(), local.to_owned(), None, keys).unwrap_or_else(|e| panic!("{e}"));
        (g, dir)
    }

    fn texts() -> Vec<String> {
        vec!["输入速度".to_owned(), String::new()]
    }

    #[test]
    fn the_cloud_serves_when_it_answers() {
        let (cloud, cloud_hits) = fake(200, 1024);
        let (local, local_hits) = fake(200, 1024);
        let (g, _d) = gateway(Some(&cloud), &local, Some("sk-test"));
        let (v, route) = g.embed(&texts()).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((route, v.len(), v[0].len()), (Route::Cloud, 2, 1024));
        let norm: f32 = v[0].iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4, "unit length: {norm}");
        assert_eq!(
            (
                cloud_hits.load(Ordering::SeqCst),
                local_hits.load(Ordering::SeqCst)
            ),
            (1, 0)
        );
        assert_eq!(g.health().1["route"], "cloud");
    }

    #[test]
    fn a_used_up_quota_moves_requests_to_this_computer_for_a_while() {
        let (cloud, cloud_hits) = fake(429, 1024);
        let (local, local_hits) = fake(200, 1024);
        let (g, _d) = gateway(Some(&cloud), &local, Some("sk-test"));
        assert_eq!(g.embed(&texts()).map(|r| r.1), Ok(Route::Local));
        assert_eq!(g.embed(&texts()).map(|r| r.1), Ok(Route::Local));
        assert!(cloud_hits.load(Ordering::SeqCst) >= 1, "the cloud was tried");
        let tried = cloud_hits.load(Ordering::SeqCst);
        assert_eq!(g.embed(&texts()).map(|r| r.1), Ok(Route::Local));
        assert_eq!(
            cloud_hits.load(Ordering::SeqCst),
            tried,
            "paused: not tried again"
        );
        assert_eq!(local_hits.load(Ordering::SeqCst), 3);
        let (status, health) = g.health();
        assert_eq!((status, health["route"].as_str()), (200, Some("local")));
        assert_eq!(health["cloud"]["paused"], true);
    }

    #[test]
    fn vectors_of_another_model_are_never_used() {
        let (cloud, _) = fake(200, 768);
        let (local, _) = fake(200, 1024);
        let (g, _d) = gateway(Some(&cloud), &local, Some("sk-test"));
        let (v, route) = g.embed(&texts()).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((route, v[0].len()), (Route::Local, 1024));
    }

    #[test]
    fn without_a_key_or_settings_this_computer_serves() {
        let (cloud, cloud_hits) = fake(200, 1024);
        let (local, _) = fake(200, 1024);
        let (g, _d) = gateway(Some(&cloud), &local, None);
        assert_eq!(g.embed(&texts()).map(|r| r.1), Ok(Route::Local));
        let (g, _d) = gateway(None, &local, Some("sk-test"));
        assert_eq!(g.embed(&texts()).map(|r| r.1), Ok(Route::Local));
        assert_eq!(cloud_hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn neither_side_is_an_error_and_unhealthy() {
        let (cloud, _) = fake(503, 1024);
        let (g, _d) = gateway(Some(&cloud), "http://127.0.0.1:9", Some("sk-test"));
        assert!(g.embed(&texts()).is_err());
        assert_eq!(g.health().0, 503, "no model file and the cloud paused");
    }

    #[test]
    fn long_inputs_are_clipped() {
        let (local, _) = fake(200, 1024);
        let (g, _d) = gateway(None, &local, None);
        let long = "字".repeat(MAX_INPUT_CHARS * 3);
        assert!(g.embed(&[long]).is_ok());
    }
}
