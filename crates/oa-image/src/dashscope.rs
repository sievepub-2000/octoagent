//! Tongyi Wanx on DashScope: submit an asynchronous text-to-image task, then poll it.

use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::{ImageError, ImageProvider, Payload, openai::error_message};

pub(crate) struct Job<'a> {
    pub(crate) prompt: &'a str,
    pub(crate) negative: Option<&'a str>,
    pub(crate) size: &'a str,
    pub(crate) count: u8,
}

async fn call(req: reqwest::RequestBuilder, p: &ImageProvider) -> Result<Value, ImageError> {
    let net = |e: reqwest::Error| ImageError::Network {
        provider: p.id.clone(),
        detail: e.to_string(),
    };
    let resp = req.send().await.map_err(net)?;
    let status = resp.status();
    let text = resp.text().await.map_err(net)?;
    if !status.is_success() {
        return Err(ImageError::Status {
            provider: p.id.clone(),
            status: status.as_u16(),
            message: error_message(&text),
        });
    }
    serde_json::from_str(&text).map_err(|e| ImageError::Parse {
        provider: p.id.clone(),
        detail: e.to_string(),
    })
}

fn text_at<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer).and_then(Value::as_str)
}

pub(crate) async fn generate(
    http: &reqwest::Client,
    p: &ImageProvider,
    key: &str,
    job: &Job<'_>,
    poll: Duration,
    max_wait: Duration,
) -> Result<Vec<Payload>, ImageError> {
    let base = p.base_url.trim_end_matches('/');
    let mut input = Map::new();
    input.insert("prompt".into(), json!(job.prompt));
    if let Some(neg) = job.negative.filter(|n| !n.trim().is_empty()) {
        input.insert("negative_prompt".into(), json!(neg));
    }
    let mut parameters = Map::new();
    parameters.insert("size".into(), json!(job.size));
    parameters.insert("n".into(), json!(job.count));
    for (k, v) in &p.extra {
        parameters.insert(k.clone(), v.clone());
    }
    let body = json!({ "model": p.model, "input": input, "parameters": parameters });
    let submit = http
        .post(format!("{base}/services/aigc/text2image/image-synthesis"))
        .bearer_auth(key)
        .header("X-DashScope-Async", "enable")
        .json(&body);
    let created = call(submit, p).await?;
    let task = text_at(&created, "/output/task_id")
        .ok_or_else(|| ImageError::Parse {
            provider: p.id.clone(),
            detail: "no task_id".into(),
        })?
        .to_owned();
    tracing::debug!(provider = %p.id, task = %task, "image task submitted");

    let deadline = Instant::now() + max_wait;
    loop {
        if Instant::now() + poll > deadline {
            return Err(ImageError::Timeout {
                provider: p.id.clone(),
                seconds: max_wait.as_secs(),
            });
        }
        tokio::time::sleep(poll).await;
        let state = call(http.get(format!("{base}/tasks/{task}")).bearer_auth(key), p).await?;
        match text_at(&state, "/output/task_status").unwrap_or("UNKNOWN") {
            "SUCCEEDED" => return finished(&state, p),
            "PENDING" | "RUNNING" => {}
            _ => {
                let message = text_at(&state, "/output/message")
                    .or_else(|| text_at(&state, "/output/code"))
                    .unwrap_or("the task failed");
                return Err(ImageError::Rejected {
                    provider: p.id.clone(),
                    message: message.to_owned(),
                });
            }
        }
    }
}

/// URLs of the images that succeeded; some may fail individually (e.g. moderation).
fn finished(state: &Value, p: &ImageProvider) -> Result<Vec<Payload>, ImageError> {
    let results = state
        .pointer("/output/results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let urls: Vec<Payload> = results
        .iter()
        .filter_map(|r| r.get("url").and_then(Value::as_str))
        .map(|u| Payload::Url(u.to_owned()))
        .collect();
    if urls.is_empty() {
        let message = results
            .iter()
            .find_map(|r| r.get("message").and_then(Value::as_str))
            .unwrap_or("no image was produced");
        return Err(ImageError::Rejected {
            provider: p.id.clone(),
            message: message.to_owned(),
        });
    }
    Ok(urls)
}
