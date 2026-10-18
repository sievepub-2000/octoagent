//! OpenAI-compatible text embeddings (`POST {base}/embeddings`), shared by long-term memory
//! and knowledge-base retrieval. The profile is an ordinary [`ModelConfig`] whose `model` is
//! the embedding model (the `kb.embedding_profile` setting).

use serde_json::{Value, json};

use crate::{LlmError, ModelConfig, http::build_client};

/// Longest single input sent; embedding models truncate anyway and some reject oversize input.
const MAX_INPUT_CHARS: usize = 8000;

/// Embeds `inputs` in one request; the result has one vector per input, in input order.
///
/// # Errors
/// [`LlmError`] for transport failures, a rejected key, a non-success status, or a response
/// whose vectors do not line up with the inputs.
pub async fn embed(cfg: &ModelConfig, inputs: &[String]) -> Result<Vec<Vec<f32>>, LlmError> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    let base = cfg.base_url.trim_end_matches('/');
    if base.is_empty() {
        return Err(LlmError::Protocol("empty base_url".to_string()));
    }
    let clipped: Vec<String> = inputs
        .iter()
        .map(|s| s.chars().take(MAX_INPUT_CHARS).collect())
        .collect();
    let mut request = build_client(cfg)?
        .post(cfg.endpoint.url_with_query(&format!("{base}/embeddings")))
        .timeout(cfg.timeout)
        .json(&json!({ "model": cfg.model, "input": clipped }));
    let protocol: Vec<(&'static str, String)> = cfg
        .api_key
        .as_deref()
        .filter(|k| !k.is_empty())
        .map(|k| ("authorization", format!("Bearer {k}")))
        .into_iter()
        .collect();
    for (k, v) in cfg.endpoint.apply(&protocol, cfg.api_key.as_deref()) {
        request = request.header(k, v);
    }
    let response = request.send().await.map_err(|e| {
        if e.is_timeout() {
            LlmError::Timeout
        } else {
            LlmError::Network(e.to_string())
        }
    })?;
    let status = response.status().as_u16();
    let body = response
        .text()
        .await
        .map_err(|e| LlmError::Network(e.to_string()))?;
    if status == 401 || status == 403 {
        return Err(LlmError::Unauthorized);
    }
    if !(200..300).contains(&status) {
        return Err(LlmError::Http {
            status,
            body: body.chars().take(300).collect(),
        });
    }
    parse(&body, inputs.len())
}

fn parse(body: &str, expected: usize) -> Result<Vec<Vec<f32>>, LlmError> {
    let v: Value = serde_json::from_str(body).map_err(|e| LlmError::Protocol(format!("embeddings: {e}")))?;
    let data = v
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| LlmError::Protocol("embeddings: no `data` array".into()))?;
    let mut out: Vec<Option<Vec<f32>>> = vec![None; expected];
    for (position, item) in data.iter().enumerate() {
        let index = item
            .get("index")
            .and_then(Value::as_u64)
            .map_or(position, |i| i as usize);
        let vector: Vec<f32> = item
            .get("embedding")
            .and_then(Value::as_array)
            .ok_or_else(|| LlmError::Protocol("embeddings: item without `embedding`".into()))?
            .iter()
            .map(|x| x.as_f64().unwrap_or(0.0) as f32)
            .collect();
        if let Some(slot) = out.get_mut(index) {
            *slot = Some(vector);
        }
    }
    out.into_iter()
        .map(|v| v.filter(|v| !v.is_empty()))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| LlmError::Protocol(format!("embeddings: expected {expected} vectors")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_follow_the_declared_index() {
        let body = r#"{"data":[{"index":1,"embedding":[3,4]},{"index":0,"embedding":[1,2]}]}"#;
        assert_eq!(parse(body, 2).unwrap(), vec![vec![1.0, 2.0], vec![3.0, 4.0]]);
    }

    #[test]
    fn missing_vectors_are_an_error() {
        assert!(parse(r#"{"data":[{"index":0,"embedding":[1]}]}"#, 2).is_err());
        assert!(parse(r#"{"data":[{"index":0,"embedding":[]}]}"#, 1).is_err());
        assert!(parse(r#"{"error":"x"}"#, 1).is_err());
    }
}
