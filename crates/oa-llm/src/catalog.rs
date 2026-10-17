//! Open-source model catalog (models.dev) support: lenient parsing of the
//! bundled snapshot, provider/protocol mapping, cache files and online fetch.
//!
//! The snapshot is a trimmed subset of `https://models.dev/api.json`:
//! `{ "<provider_id>": Provider, ... }`. Every field may be absent, some
//! fields are polymorphic (`interleaved` may be a bool or an object, effort
//! values may contain nulls), so parsing is fully `#[serde(default)]` and a
//! single broken model is skipped with a warning instead of failing the lot.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use crate::LlmError;
use crate::compat::ThinkingWire;

/// models.dev endpoint with the full live catalog.
pub const MODELS_DEV_URL: &str = "https://models.dev/api.json";

/// Wire protocol family a provider speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Protocol {
    /// OpenAI `/chat/completions` (the overwhelming majority).
    #[default]
    OpenAiChat,
    /// Anthropic Messages API.
    Anthropic,
    /// Google Gemini native API.
    Gemini,
    /// Protocols this client does not speak yet (Azure, Bedrock, Vertex).
    Unsupported,
}

/// One knob a model offers to control its thinking budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReasoningOption {
    /// Simple on/off toggle.
    Toggle,
    /// Categorical effort with the advertised values (nulls dropped).
    Effort {
        /// Advertised effort values, e.g. `["low","high","max"]`.
        values: Vec<String>,
    },
    /// Numeric token budget window.
    Budget {
        /// Lower bound if known.
        min: Option<i64>,
        /// Upper bound if known.
        max: Option<i64>,
    },
}

/// Normalized facts about one model.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelInfo {
    /// Model id as sent on the wire.
    pub id: String,
    /// Human-readable name.
    pub name: String,
    /// Family grouping (e.g. `deepseek-flash`).
    pub family: Option<String>,
    /// Whether the model accepts attachments (images etc.).
    pub attachment: bool,
    /// Whether the model supports reasoning/thinking.
    pub reasoning: bool,
    /// How its thinking can be controlled (parsed leniently).
    pub reasoning_options: Vec<ReasoningOption>,
    /// Whether tool calling works.
    pub tool_call: bool,
    /// Whether structured (JSON schema) output works.
    pub structured_output: bool,
    /// Field carrying interleaved reasoning (`"reasoning_content"` when the
    /// snapshot says `interleaved: true` or names the field explicitly).
    pub interleaved_field: Option<String>,
    /// Whether `modalities.input` includes `"image"`.
    pub input_images: bool,
    /// Context window in tokens.
    pub context: Option<u32>,
    /// Max output tokens.
    pub max_output: Option<u32>,
    /// USD per million input tokens.
    pub cost_input: Option<f64>,
    /// USD per million output tokens.
    pub cost_output: Option<f64>,
    /// Release date `YYYY-MM-DD`.
    pub release_date: Option<String>,
}

impl ModelInfo {
    /// Advertised effort values (empty when the model has no effort option).
    pub fn effort_values(&self) -> &[String] {
        for opt in &self.reasoning_options {
            if let ReasoningOption::Effort { values } = opt {
                return values;
            }
        }
        &[]
    }
}

/// Normalized facts about one provider.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderInfo {
    /// models.dev provider id (e.g. `alibaba-cn`).
    pub id: String,
    /// Human-readable name.
    pub name: String,
    /// AI-SDK package name; drives [`protocol_for`].
    pub npm: Option<String>,
    /// API base URL if the snapshot provides one.
    pub api: Option<String>,
    /// Env var names holding the api key.
    pub env: Vec<String>,
    /// Docs URL.
    pub doc: Option<String>,
    /// Models sorted by `release_date` descending.
    pub models: Vec<ModelInfo>,
}

/// The whole catalog, preserving snapshot order.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    providers: Vec<ProviderInfo>,
}

impl Catalog {
    /// Parse catalog JSON; a non-object document is a [`LlmError::Protocol`].
    /// Individual broken models are skipped with a warning.
    pub fn from_json(s: &str) -> Result<Catalog, LlmError> {
        let raw: BTreeMap<String, RawProvider> =
            serde_json::from_str(s).map_err(|e| LlmError::Protocol(format!("catalog json: {e}")))?;
        let mut providers = Vec::with_capacity(raw.len());
        // BTreeMap gives deterministic (alphabetical) order; models.dev is
        // alphabetical anyway.
        for (id, p) in raw {
            providers.push(p.into_info(id));
        }
        Ok(Catalog { providers })
    }

    /// The snapshot bundled at compile time; on parse failure an empty
    /// catalog is returned (with an `error!` log) so the app still starts.
    pub fn bundled() -> Catalog {
        static BUNDLED: std::sync::OnceLock<Catalog> = std::sync::OnceLock::new();
        BUNDLED
            .get_or_init(|| {
                let src = include_str!("../catalog/snapshot.json");
                match Catalog::from_json(src) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::error!(error = %e, "bundled catalog snapshot failed to parse");
                        Catalog::default()
                    }
                }
            })
            .clone()
    }

    /// All providers, in snapshot order.
    pub fn providers(&self) -> &[ProviderInfo] {
        &self.providers
    }

    /// Look up one provider by id.
    pub fn provider(&self, id: &str) -> Option<&ProviderInfo> {
        self.providers.iter().find(|p| p.id == id)
    }

    /// Look up one model within a provider.
    pub fn model(&self, provider: &str, model: &str) -> Option<&ModelInfo> {
        self.provider(provider)?.models.iter().find(|m| m.id == model)
    }

    /// Merge newer data in: per provider id the newer entry wins entirely;
    /// providers missing from `newer` stay in their original position.
    pub fn merge(&mut self, newer: Catalog) {
        for old in &mut self.providers {
            if let Some(n) = newer.providers.iter().find(|p| p.id == old.id) {
                *old = n.clone();
            }
        }
        for p in newer.providers {
            if self.provider(&p.id).is_none() {
                self.providers.push(p);
            }
        }
    }

    /// Load a previously cached catalog file; any failure yields `None`.
    pub fn load_cache(path: &Path) -> Option<Catalog> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| tracing::debug!(?path, error = %e, "catalog cache unreadable"))
            .ok()?;
        Catalog::from_json(&text)
            .map_err(|e| tracing::warn!(?path, error = %e, "catalog cache invalid"))
            .ok()
    }

    /// Atomically write the raw catalog JSON to `path` (tmp file + rename).
    pub fn save_cache(json: &str, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }
}

/// A local inference server preset (these are not in models.dev).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalPreset {
    /// Stable id, e.g. `ollama`.
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// Default OpenAI-compatible base URL.
    pub base_url: &'static str,
    /// How thinking is toggled on that server.
    pub thinking_wire: ThinkingWire,
}

/// Presets for the common local model servers.
pub const LOCAL_PRESETS: &[LocalPreset] = &[
    LocalPreset {
        id: "ollama",
        name: "Ollama",
        base_url: "http://127.0.0.1:11434/v1",
        // Ollama's `think` flag differs from reasoning_effort; send nothing.
        thinking_wire: ThinkingWire::None,
    },
    LocalPreset {
        id: "lmstudio",
        name: "LM Studio",
        base_url: "http://127.0.0.1:1234/v1",
        thinking_wire: ThinkingWire::None,
    },
    LocalPreset {
        id: "vllm",
        name: "vLLM",
        base_url: "http://127.0.0.1:8000/v1",
        thinking_wire: ThinkingWire::ChatTemplateKwargs,
    },
    LocalPreset {
        id: "sglang",
        name: "SGLang",
        base_url: "http://127.0.0.1:30000/v1",
        thinking_wire: ThinkingWire::ChatTemplateKwargs,
    },
    LocalPreset {
        id: "llamacpp",
        name: "llama.cpp",
        base_url: "http://127.0.0.1:8080/v1",
        thinking_wire: ThinkingWire::None,
    },
    // The DeepSeek web chat through ds-free-api (github.com/NIyueeE/ds-free-api), run on this
    // computer as a background service with the user's own DeepSeek account; model
    // `deepseek-default`, the key is one made in its /admin page.
    LocalPreset {
        id: "deepseek-web",
        name: "DeepSeek web (ds-free-api)",
        base_url: "http://127.0.0.1:22217/v1",
        thinking_wire: ThinkingWire::None,
    },
];

/// Protocol family for a provider, decided by its AI-SDK `npm` package.
pub fn protocol_for(p: &ProviderInfo) -> Protocol {
    match p.npm.as_deref() {
        Some("@ai-sdk/anthropic") => Protocol::Anthropic,
        Some("@ai-sdk/google") => Protocol::Gemini,
        Some("@ai-sdk/azure") | Some("@ai-sdk/amazon-bedrock") => Protocol::Unsupported,
        // Everything else (openai-compatible, openai, openrouter, groq,
        // cerebras, deepinfra, perplexity, xai, mistral, cohere, togetherai,
        // fireworks, ...) exposes an OpenAI-compatible chat endpoint;
        // google-vertex* variants are handled by the vertex check below.
        Some(n) => {
            if n.starts_with("@ai-sdk/google-vertex") {
                Protocol::Unsupported
            } else {
                Protocol::OpenAiChat
            }
        }
        None => Protocol::OpenAiChat,
    }
}

/// Base URL for a provider: the snapshot's `api` when present, else the
/// built-in table; `None` when neither knows.
pub fn base_url_for(p: &ProviderInfo) -> Option<String> {
    if let Some(api) = p.api.as_deref().filter(|a| !a.is_empty()) {
        return Some(api.trim_end_matches('/').to_string());
    }
    let table: &[(&str, &str)] = &[
        ("openai", "https://api.openai.com/v1"),
        ("anthropic", "https://api.anthropic.com/v1"),
        ("google", "https://generativelanguage.googleapis.com/v1beta"),
        ("xai", "https://api.x.ai/v1"),
        ("mistral", "https://api.mistral.ai/v1"),
        ("groq", "https://api.groq.com/openai/v1"),
        ("cohere", "https://api.cohere.ai/compatibility/v1"),
        ("perplexity", "https://api.perplexity.ai"),
        ("deepinfra", "https://api.deepinfra.com/v1/openai"),
        ("togetherai", "https://api.together.xyz/v1"),
        ("fireworks-ai", "https://api.fireworks.ai/inference/v1"),
        ("cerebras", "https://api.cerebras.ai/v1"),
    ];
    table
        .iter()
        .find(|(id, _)| *id == p.id)
        .map(|(_, u)| (*u).to_string())
}

/// Fetch the live catalog JSON (or `url`) so the caller can cache it.
pub async fn fetch_online(url: &str, proxy: Option<&str>, timeout: Duration) -> Result<String, LlmError> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(timeout);
    match proxy {
        Some(p) => {
            let px = reqwest::Proxy::all(p).map_err(|e| LlmError::Protocol(format!("invalid proxy: {e}")))?;
            builder = builder.proxy(px);
        }
        None => builder = builder.no_proxy(),
    }
    let client = builder
        .build()
        .map_err(|e| LlmError::Network(format!("http client: {e}")))?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| crate::http::map_reqwest_error(&e))?;
    let status = resp.status().as_u16();
    if status >= 400 {
        let body = resp.text().await.unwrap_or_default();
        return Err(LlmError::from_status(status, &body, None));
    }
    resp.text().await.map_err(|e| crate::http::map_reqwest_error(&e))
}

// ---------------------------------------------------------------------------
// Lenient wire shapes (private) -> normalized public structs
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RawProvider {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    npm: Option<String>,
    #[serde(default)]
    api: Option<String>,
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    doc: Option<String>,
    #[serde(default)]
    models: BTreeMap<String, serde_json::Value>,
}

impl RawProvider {
    fn into_info(self, fallback_id: String) -> ProviderInfo {
        let mut models: Vec<ModelInfo> = Vec::with_capacity(self.models.len());
        for (key, v) in &self.models {
            match serde_json::from_value::<RawModel>(v.clone()) {
                Ok(m) => models.push(m.into_info(key.clone())),
                Err(e) => {
                    tracing::warn!(provider = %fallback_id, model = %key, error = %e, "skipping unparseable catalog model")
                }
            }
        }
        // Newest first; models without a date sink to the bottom.
        models.sort_by(|a, b| {
            b.release_date
                .as_deref()
                .unwrap_or("")
                .cmp(a.release_date.as_deref().unwrap_or(""))
        });
        ProviderInfo {
            id: if self.id.is_empty() { fallback_id } else { self.id },
            name: self.name,
            npm: self.npm,
            api: self.api,
            env: self.env,
            doc: self.doc,
            models,
        }
    }
}

#[derive(Deserialize)]
struct RawModel {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    family: Option<String>,
    #[serde(default)]
    attachment: bool,
    #[serde(default)]
    reasoning: bool,
    #[serde(default)]
    reasoning_options: Vec<serde_json::Value>,
    #[serde(default)]
    tool_call: bool,
    #[serde(default)]
    structured_output: bool,
    #[serde(default)]
    interleaved: Option<serde_json::Value>,
    #[serde(default)]
    modalities: Option<serde_json::Value>,
    #[serde(default)]
    limit: Option<serde_json::Value>,
    #[serde(default)]
    cost: Option<serde_json::Value>,
    #[serde(default)]
    release_date: Option<String>,
}

impl RawModel {
    fn into_info(self, fallback_id: String) -> ModelInfo {
        ModelInfo {
            id: if self.id.is_empty() { fallback_id } else { self.id },
            name: self.name,
            family: self.family,
            attachment: self.attachment,
            reasoning: self.reasoning,
            reasoning_options: parse_reasoning_options(&self.reasoning_options),
            tool_call: self.tool_call,
            structured_output: self.structured_output,
            interleaved_field: parse_interleaved(self.interleaved.as_ref()),
            input_images: self
                .modalities
                .as_ref()
                .and_then(|m| m.get("input"))
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some("image"))),
            context: num_u32(self.limit.as_ref(), "context"),
            max_output: num_u32(self.limit.as_ref(), "output"),
            cost_input: num_f64(self.cost.as_ref(), "input"),
            cost_output: num_f64(self.cost.as_ref(), "output"),
            release_date: self.release_date,
        }
    }
}

use serde_json::Value;

/// Lenient reasoning-option parsing: unknown shapes are dropped, `null`
/// entries inside `effort.values` are skipped.
fn parse_reasoning_options(raw: &[Value]) -> Vec<ReasoningOption> {
    let mut out = Vec::new();
    for v in raw {
        match v.get("type").and_then(Value::as_str) {
            Some("toggle") => out.push(ReasoningOption::Toggle),
            Some("effort") => {
                let values = v
                    .get("values")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect::<Vec<String>>()
                    })
                    .unwrap_or_default();
                out.push(ReasoningOption::Effort { values });
            }
            Some("budget_tokens") => out.push(ReasoningOption::Budget {
                min: v.get("min").and_then(Value::as_i64),
                max: v.get("max").and_then(Value::as_i64),
            }),
            _ => {
                tracing::debug!(option = %v, "unknown reasoning option kind; ignored");
            }
        }
    }
    out
}

/// `interleaved` may be `true` (=> default field name) or an object naming
/// the `field`.
fn parse_interleaved(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Bool(true) => Some("reasoning_content".to_string()),
        Value::Object(o) => o
            .get("field")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| Some("reasoning_content".to_string())),
        _ => None,
    }
}

fn num_u32(obj: Option<&Value>, key: &str) -> Option<u32> {
    obj?.get(key).and_then(Value::as_u64).map(|x| x as u32)
}

fn num_f64(obj: Option<&Value>, key: &str) -> Option<f64> {
    obj?.get(key).and_then(Value::as_f64)
}

/// Test-only constructor of a blank model so other modules can build
/// `ModelInfo` values without spelling out 15 fields.
#[cfg(test)]
pub(crate) fn test_model(id: &str) -> ModelInfo {
    ModelInfo {
        id: id.to_string(),
        name: id.to_string(),
        family: None,
        attachment: false,
        reasoning: false,
        reasoning_options: Vec::new(),
        tool_call: false,
        structured_output: false,
        interleaved_field: None,
        input_images: false,
        context: None,
        max_output: None,
        cost_input: None,
        cost_output: None,
        release_date: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_has_many_providers() {
        let c = Catalog::bundled();
        assert!(
            c.providers().len() >= 20,
            "only {} providers",
            c.providers().len()
        );
    }

    #[test]
    fn bundled_contains_key_cn_and_global_providers() {
        let c = Catalog::bundled();
        for id in [
            "deepseek",
            "alibaba-cn",
            "moonshotai-cn",
            "zhipuai",
            "volcengine",
            "minimax-cn",
            "openai",
            "anthropic",
            "google",
            "xai",
        ] {
            assert!(c.provider(id).is_some(), "missing provider {id}");
        }
    }

    #[test]
    fn bundled_protocols() {
        let c = Catalog::bundled();
        let p = |id: &str| protocol_for(c.provider(id).expect("provider"));
        assert_eq!(p("minimax-cn"), Protocol::Anthropic);
        assert_eq!(p("anthropic"), Protocol::Anthropic);
        assert_eq!(p("google"), Protocol::Gemini);
        assert_eq!(p("deepseek"), Protocol::OpenAiChat);
        assert_eq!(p("openai"), Protocol::OpenAiChat);
    }

    #[test]
    fn bundled_google_base_url_from_builtin_table_or_api() {
        let c = Catalog::bundled();
        let g = c.provider("google").expect("google");
        let u = base_url_for(g).expect("base url");
        // Either the snapshot carries `api` or the built-in table answers.
        assert!(
            u == "https://generativelanguage.googleapis.com/v1beta" || u.starts_with("https://"),
            "{u}"
        );
    }

    #[test]
    fn base_url_strips_trailing_slash() {
        let p = ProviderInfo {
            id: "x".into(),
            name: String::new(),
            npm: None,
            api: Some("https://api.example.com/v1/".into()),
            env: vec![],
            doc: None,
            models: vec![],
        };
        assert_eq!(base_url_for(&p).as_deref(), Some("https://api.example.com/v1"));
    }

    #[test]
    fn base_url_unknown_provider_is_none() {
        let p = ProviderInfo {
            id: "nope".into(),
            name: String::new(),
            npm: None,
            api: None,
            env: vec![],
            doc: None,
            models: vec![],
        };
        assert_eq!(base_url_for(&p), None);
    }

    #[test]
    fn protocol_by_npm() {
        let mk = |npm: Option<&str>| ProviderInfo {
            id: "p".into(),
            name: String::new(),
            npm: npm.map(str::to_string),
            api: None,
            env: vec![],
            doc: None,
            models: vec![],
        };
        assert_eq!(protocol_for(&mk(Some("@ai-sdk/anthropic"))), Protocol::Anthropic);
        assert_eq!(protocol_for(&mk(Some("@ai-sdk/google"))), Protocol::Gemini);
        assert_eq!(protocol_for(&mk(Some("@ai-sdk/azure"))), Protocol::Unsupported);
        assert_eq!(
            protocol_for(&mk(Some("@ai-sdk/amazon-bedrock"))),
            Protocol::Unsupported
        );
        assert_eq!(
            protocol_for(&mk(Some("@ai-sdk/google-vertex"))),
            Protocol::Unsupported
        );
        assert_eq!(
            protocol_for(&mk(Some("@ai-sdk/openai-compatible"))),
            Protocol::OpenAiChat
        );
        assert_eq!(protocol_for(&mk(Some("@ai-sdk/openai"))), Protocol::OpenAiChat);
        assert_eq!(
            protocol_for(&mk(Some("@openrouter/ai-sdk-provider"))),
            Protocol::OpenAiChat
        );
        assert_eq!(protocol_for(&mk(Some("groq"))), Protocol::OpenAiChat);
        assert_eq!(protocol_for(&mk(None)), Protocol::OpenAiChat);
    }

    #[test]
    fn lenient_missing_fields() {
        let c = Catalog::from_json(r#"{"acme":{"id":"acme"}}"#).expect("ok");
        let p = c.provider("acme").expect("provider");
        assert_eq!(p.name, "");
        assert!(p.models.is_empty());
        assert_eq!(protocol_for(p), Protocol::OpenAiChat);
    }

    #[test]
    fn lenient_interleaved_bool_and_object() {
        let json = r#"{
            "p":{"id":"p","models":{
                "a":{"id":"a","interleaved":true},
                "b":{"id":"b","interleaved":{"field":"reasoning"}},
                "c":{"id":"c","interleaved":false}
            }}
        }"#;
        let c = Catalog::from_json(json).expect("ok");
        let p = c.provider("p").expect("p");
        assert_eq!(
            p.models
                .iter()
                .find(|m| m.id == "a")
                .and_then(|m| m.interleaved_field.as_deref()),
            Some("reasoning_content")
        );
        assert_eq!(
            p.models
                .iter()
                .find(|m| m.id == "b")
                .and_then(|m| m.interleaved_field.as_deref()),
            Some("reasoning")
        );
        assert_eq!(
            p.models
                .iter()
                .find(|m| m.id == "c")
                .and_then(|m| m.interleaved_field.as_deref()),
            None
        );
    }

    #[test]
    fn lenient_effort_values_with_nulls_and_unknown_kinds() {
        let json = r#"{
            "p":{"id":"p","models":{
                "m":{"id":"m","reasoning":true,"reasoning_options":[
                    {"type":"toggle"},
                    {"type":"effort","values":["low",null,"max"]},
                    {"type":"budget_tokens","min":1024,"max":32768},
                    {"type":"weird"},
                    null
                ]}
            }}
        }"#;
        let c = Catalog::from_json(json).expect("ok");
        let m = c.model("p", "m").expect("model");
        assert_eq!(
            m.reasoning_options,
            vec![
                ReasoningOption::Toggle,
                ReasoningOption::Effort {
                    values: vec!["low".into(), "max".into()]
                },
                ReasoningOption::Budget {
                    min: Some(1024),
                    max: Some(32768)
                },
            ]
        );
        assert_eq!(m.effort_values(), &["low".to_string(), "max".to_string()]);
    }

    #[test]
    fn broken_model_skipped_others_survive() {
        // "bad" has a wrong-typed `limit` (a string where an object is
        // expected inside a typed field) -> serde fails -> skipped.
        let json = r#"{
            "p":{"id":"p","models":{
                "good":{"id":"good","limit":{"context":4096,"output":1024}},
                "bad":{"id":"bad","reasoning_options":"not-an-array"}
            }}
        }"#;
        let c = Catalog::from_json(json).expect("ok");
        let p = c.provider("p").expect("p");
        assert_eq!(p.models.len(), 1);
        assert_eq!(p.models[0].id, "good");
        assert_eq!(p.models[0].context, Some(4096));
        assert_eq!(p.models[0].max_output, Some(1024));
    }

    #[test]
    fn non_object_document_is_protocol_error() {
        let e = Catalog::from_json("[1,2,3]").expect_err("should fail");
        assert!(matches!(e, LlmError::Protocol(_)));
        assert!(Catalog::from_json("not json at all").is_err());
    }

    #[test]
    fn models_sorted_by_release_date_desc() {
        let json = r#"{
            "p":{"id":"p","models":{
                "old":{"id":"old","release_date":"2024-01-01"},
                "new":{"id":"new","release_date":"2026-09-10"},
                "nodate":{"id":"nodate"}
            }}
        }"#;
        let c = Catalog::from_json(json).expect("ok");
        let ids: Vec<&str> = c
            .provider("p")
            .expect("p")
            .models
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(ids, vec!["new", "old", "nodate"]);
    }

    #[test]
    fn modalities_and_cost_parsed() {
        let json = r#"{
            "p":{"id":"p","models":{
                "m":{"id":"m","modalities":{"input":["text","image"],"output":["text"]},
                   "cost":{"input":0.14,"output":0.28,"cache_read":0.014}}
            }}
        }"#;
        let c = Catalog::from_json(json).expect("ok");
        let m = c.model("p", "m").expect("m");
        assert!(m.input_images);
        assert_eq!(m.cost_input, Some(0.14));
        assert_eq!(m.cost_output, Some(0.28));
    }

    #[test]
    fn merge_online_wins_and_keeps_local_only() {
        let old = Catalog::from_json(
            r#"{"a":{"id":"a","name":"Old","models":{"m":{"id":"m"}}},
               "b":{"id":"b","name":"OnlyOld","models":{}}}"#,
        )
        .expect("ok");
        let new = Catalog::from_json(
            r#"{"a":{"id":"a","name":"New","api":"https://new.example/v1","models":{}},
               "c":{"id":"c","name":"Newly","models":{}}}"#,
        )
        .expect("ok");
        let mut c = old;
        c.merge(new);
        let ids: Vec<&str> = c.providers().iter().map(|p| p.id.as_str()).collect();
        // b keeps its position (index 1); c appended.
        assert_eq!(ids, vec!["a", "b", "c"]);
        assert_eq!(c.provider("a").expect("a").name, "New");
        assert_eq!(
            c.provider("a").expect("a").api.as_deref(),
            Some("https://new.example/v1")
        );
        assert!(c.provider("a").expect("a").models.is_empty());
        assert_eq!(c.provider("b").expect("b").name, "OnlyOld");
    }

    #[test]
    fn cache_roundtrip() {
        let path = std::env::temp_dir().join(format!(
            "oa-llm-catalog-cache-{}-{}.json",
            std::process::id(),
            "roundtrip"
        ));
        let json = r#"{"p":{"id":"p","name":"P","models":{"m":{"id":"m"}}}}"#;
        Catalog::save_cache(json, &path).expect("save");
        let c = Catalog::load_cache(&path).expect("load");
        assert_eq!(c.provider("p").expect("p").name, "P");
        assert_eq!(c.model("p", "m").expect("m").id, "m");
        let _ = std::fs::remove_file(&path);
        assert!(Catalog::load_cache(&path).is_none());
    }

    #[test]
    fn load_cache_bad_json_is_none() {
        let path = std::env::temp_dir().join(format!("oa-llm-catalog-cache-{}-bad.json", std::process::id()));
        std::fs::write(&path, "{oops").expect("write");
        assert!(Catalog::load_cache(&path).is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn local_presets_table() {
        assert_eq!(LOCAL_PRESETS.len(), 6);
        let get = |id: &str| LOCAL_PRESETS.iter().find(|p| p.id == id).expect("preset");
        assert_eq!(get("ollama").base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(get("ollama").thinking_wire, ThinkingWire::None);
        assert_eq!(get("lmstudio").base_url, "http://127.0.0.1:1234/v1");
        assert_eq!(get("lmstudio").thinking_wire, ThinkingWire::None);
        assert_eq!(get("vllm").base_url, "http://127.0.0.1:8000/v1");
        assert_eq!(get("vllm").thinking_wire, ThinkingWire::ChatTemplateKwargs);
        assert_eq!(get("sglang").base_url, "http://127.0.0.1:30000/v1");
        assert_eq!(get("sglang").thinking_wire, ThinkingWire::ChatTemplateKwargs);
        assert_eq!(get("llamacpp").base_url, "http://127.0.0.1:8080/v1");
        assert_eq!(get("llamacpp").thinking_wire, ThinkingWire::None);
    }

    #[test]
    fn models_dev_url_constant() {
        assert_eq!(MODELS_DEV_URL, "https://models.dev/api.json");
    }
}
