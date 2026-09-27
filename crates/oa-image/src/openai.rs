//! OpenAI-compatible `POST {base}/images/generations` (OpenAI, Doubao Seedream on Ark, gateways).

use serde_json::{Map, Value, json};

use crate::{ImageError, ImageProvider, Payload, save};

/// Best human-readable message in an error body (`error.message`, `message`, or the text).
pub(crate) fn error_message(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let pick = |p: &str| v.pointer(p).and_then(Value::as_str).map(str::to_owned);
    pick("/error/message")
        .or_else(|| pick("/message"))
        .or_else(|| pick("/error/code"))
        .or_else(|| pick("/code"))
        .unwrap_or_else(|| body.chars().take(200).collect())
}

pub(crate) async fn generate(
    http: &reqwest::Client,
    p: &ImageProvider,
    key: &str,
    prompt: &str,
    negative: Option<&str>,
    size: &str,
    count: u8,
) -> Result<Vec<Payload>, ImageError> {
    let mut prompt = prompt.to_owned();
    if let Some(neg) = negative.filter(|n| !n.trim().is_empty()) {
        prompt.push_str("\n\nAvoid: ");
        prompt.push_str(neg);
    }
    let mut body = Map::new();
    body.insert("model".into(), json!(p.model));
    body.insert("prompt".into(), json!(prompt));
    body.insert("n".into(), json!(count));
    body.insert("size".into(), json!(size));
    for (k, v) in &p.extra {
        body.insert(k.clone(), v.clone());
    }
    let url = format!("{}/images/generations", p.base_url.trim_end_matches('/'));
    let net = |e: reqwest::Error| ImageError::Network {
        provider: p.id.clone(),
        detail: e.to_string(),
    };
    let resp = http
        .post(url)
        .bearer_auth(key)
        .json(&body)
        .send()
        .await
        .map_err(net)?;
    let status = resp.status();
    let text = resp.text().await.map_err(net)?;
    if !status.is_success() {
        return Err(ImageError::Status {
            provider: p.id.clone(),
            status: status.as_u16(),
            message: error_message(&text),
        });
    }
    let parse = |detail: String| ImageError::Parse {
        provider: p.id.clone(),
        detail,
    };
    let v: Value = serde_json::from_str(&text).map_err(|e| parse(e.to_string()))?;
    let data = v
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| parse("no `data` array".into()))?;
    let payloads: Vec<Payload> = data
        .iter()
        .filter_map(|item| {
            if let Some(b64) = item.get("b64_json").and_then(Value::as_str) {
                save::decode_base64(b64).map(Payload::Bytes)
            } else {
                item.get("url")
                    .and_then(Value::as_str)
                    .map(|u| Payload::Url(u.to_owned()))
            }
        })
        .collect();
    if payloads.is_empty() {
        return Err(parse("no image in `data`".into()));
    }
    Ok(payloads)
}
