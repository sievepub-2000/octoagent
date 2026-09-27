//! Image generation (roadmap S3) as the `image.generate` tool.
//!
//! Two wire protocols cover the services the design names:
//! - [`ImageApi::OpenAiCompatible`]: `POST {base}/images/generations` — OpenAI, and Doubao
//!   Seedream on Volcengine Ark (same request shape), plus most self-hosted gateways;
//! - [`ImageApi::DashScope`]: Tongyi Wanx on Alibaba DashScope — submit an asynchronous task,
//!   then poll it.
//!
//! Results come back as base64 or as download links; either way the bytes are checked to be an
//! image and written as a new file in the app's own output folder.

mod dashscope;
mod error;
mod openai;
mod save;
mod tool;

use std::{path::PathBuf, time::Duration};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use error::ImageError;
pub use tool::ImageGenerate;

pub const OPENAI_BASE: &str = "https://api.openai.com/v1";
pub const ARK_BASE: &str = "https://ark.cn-beijing.volces.com/api/v3";
pub const DASHSCOPE_BASE: &str = "https://dashscope.aliyuncs.com/api/v1";

/// Longest prompt passed on (the services' own limits are in this range).
pub const MAX_PROMPT: usize = 2000;
pub const MAX_COUNT: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageApi {
    OpenAiCompatible,
    DashScope,
}

/// Pixel size strings sent for each aspect, in the service's own format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sizes {
    pub square: String,
    pub landscape: String,
    pub portrait: String,
}

impl Sizes {
    #[must_use]
    pub fn openai() -> Self {
        Self {
            square: "1024x1024".into(),
            landscape: "1536x1024".into(),
            portrait: "1024x1536".into(),
        }
    }

    #[must_use]
    pub fn dashscope() -> Self {
        Self {
            square: "1024*1024".into(),
            landscape: "1280*720".into(),
            portrait: "720*1280".into(),
        }
    }

    fn get(&self, aspect: Aspect) -> &str {
        match aspect {
            Aspect::Square => &self.square,
            Aspect::Landscape => &self.landscape,
            Aspect::Portrait => &self.portrait,
        }
    }
}

/// One configured image service.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageProvider {
    /// Short id the user and the model refer to, e.g. `openai`, `seedream`, `wanx`.
    pub id: String,
    pub api: ImageApi,
    pub base_url: String,
    pub api_key: Option<String>,
    pub model: String,
    pub sizes: Sizes,
    /// Extra request fields merged into the body (OpenAI-compatible) or `parameters`
    /// (DashScope), e.g. `{"watermark": false}` for Seedream.
    #[serde(default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl std::fmt::Debug for ImageProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageProvider")
            .field("id", &self.id)
            .field("api", &self.api)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "***"))
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

impl ImageProvider {
    /// OpenAI images (`gpt-image-1` unless another model is given).
    #[must_use]
    pub fn openai(api_key: impl Into<String>, model: Option<&str>) -> Self {
        Self {
            id: "openai".into(),
            api: ImageApi::OpenAiCompatible,
            base_url: OPENAI_BASE.into(),
            api_key: Some(api_key.into()),
            model: model.unwrap_or("gpt-image-1").into(),
            sizes: Sizes::openai(),
            extra: serde_json::Map::new(),
        }
    }

    /// Doubao Seedream on Volcengine Ark; `model` is the model or endpoint id from the Ark console.
    #[must_use]
    pub fn seedream(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        let mut extra = serde_json::Map::new();
        extra.insert("watermark".into(), serde_json::Value::Bool(false));
        Self {
            id: "seedream".into(),
            api: ImageApi::OpenAiCompatible,
            base_url: ARK_BASE.into(),
            api_key: Some(api_key.into()),
            model: model.into(),
            sizes: Sizes {
                square: "2048x2048".into(),
                landscape: "2560x1440".into(),
                portrait: "1440x2560".into(),
            },
            extra,
        }
    }

    /// Tongyi Wanx on DashScope (`wanx2.1-t2i-turbo` unless another model is given).
    #[must_use]
    pub fn wanx(api_key: impl Into<String>, model: Option<&str>) -> Self {
        Self {
            id: "wanx".into(),
            api: ImageApi::DashScope,
            base_url: DASHSCOPE_BASE.into(),
            api_key: Some(api_key.into()),
            model: model.unwrap_or("wanx2.1-t2i-turbo").into(),
            sizes: Sizes::dashscope(),
            extra: serde_json::Map::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImageConfig {
    pub providers: Vec<ImageProvider>,
    /// Used when a request names none; defaults to the first provider.
    pub default_provider: Option<String>,
    /// Folder the app owns for generated images; created on first use.
    pub output_dir: PathBuf,
    /// Explicit proxy URL; `None` uses the system proxy.
    pub proxy: Option<String>,
    /// Per HTTP request.
    pub timeout: Duration,
    /// DashScope: time between task polls, and the longest total wait.
    pub poll_interval: Duration,
    pub max_wait: Duration,
}

impl Default for ImageConfig {
    fn default() -> Self {
        Self {
            providers: Vec::new(),
            default_provider: None,
            output_dir: std::env::temp_dir().join("OctoAgent").join("images"),
            proxy: None,
            timeout: Duration::from_secs(120),
            poll_interval: Duration::from_secs(2),
            max_wait: Duration::from_secs(180),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Aspect {
    #[default]
    Square,
    /// Wide, e.g. slide backgrounds and banners.
    Landscape,
    /// Tall, e.g. posters and phone screens.
    Portrait,
}

#[derive(Debug, Clone, Default)]
pub struct GenerateRequest {
    pub prompt: String,
    pub negative_prompt: Option<String>,
    pub aspect: Aspect,
    /// 1 to [`MAX_COUNT`].
    pub count: u8,
    /// Provider id; `None` = default.
    pub provider: Option<String>,
    /// File name stem; `None` = derived from the prompt.
    pub name: Option<String>,
}

/// One saved image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SavedImage {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
}

/// Where each generated image comes from before it is saved.
pub(crate) enum Payload {
    Bytes(Vec<u8>),
    Url(String),
}

pub struct Images {
    http: reqwest::Client,
    config: ImageConfig,
}

impl Images {
    /// # Errors
    /// [`ImageError::Network`] for an invalid proxy or HTTP client setup.
    pub fn new(config: ImageConfig) -> Result<Self, ImageError> {
        let net = |detail: String| ImageError::Network {
            provider: "(setup)".into(),
            detail,
        };
        let mut builder = reqwest::Client::builder()
            .user_agent(format!("OctoAgent/{}", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(config.timeout);
        if let Some(p) = &config.proxy {
            builder = builder.proxy(reqwest::Proxy::all(p).map_err(|e| net(format!("invalid proxy: {e}")))?);
        }
        let http = builder.build().map_err(|e| net(format!("http client: {e}")))?;
        Ok(Self { http, config })
    }

    #[must_use]
    pub fn config(&self) -> &ImageConfig {
        &self.config
    }

    /// Ids of the configured providers, default first.
    #[must_use]
    pub fn provider_ids(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self.config.providers.iter().map(|p| p.id.as_str()).collect();
        if let Some(d) = self.config.default_provider.as_deref()
            && let Some(pos) = ids.iter().position(|id| *id == d)
        {
            let id = ids.remove(pos);
            ids.insert(0, id);
        }
        ids
    }

    fn provider(&self, id: Option<&str>) -> Result<&ImageProvider, ImageError> {
        let id = id.or(self.config.default_provider.as_deref());
        match id {
            Some(id) => self
                .config
                .providers
                .iter()
                .find(|p| p.id == id)
                .ok_or_else(|| ImageError::UnknownProvider(id.to_owned())),
            None => self.config.providers.first().ok_or(ImageError::NoProvider),
        }
    }

    /// Generates images and saves each as a new file.
    ///
    /// # Errors
    /// [`ImageError`] for configuration, network, service or file problems.
    pub async fn generate(&self, req: &GenerateRequest) -> Result<Vec<SavedImage>, ImageError> {
        let provider = self.provider(req.provider.as_deref())?;
        let key = provider
            .api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| ImageError::MissingKey(provider.id.clone()))?;
        let prompt: String = req.prompt.chars().take(MAX_PROMPT).collect();
        let count = req.count.clamp(1, MAX_COUNT);
        let size = provider.sizes.get(req.aspect);
        tracing::info!(provider = %provider.id, model = %provider.model, count, size, "image generation");
        let payloads = match provider.api {
            ImageApi::OpenAiCompatible => {
                openai::generate(
                    &self.http,
                    provider,
                    key,
                    &prompt,
                    req.negative_prompt.as_deref(),
                    size,
                    count,
                )
                .await?
            }
            ImageApi::DashScope => {
                let job = dashscope::Job {
                    prompt: &prompt,
                    negative: req.negative_prompt.as_deref(),
                    size,
                    count,
                };
                dashscope::generate(
                    &self.http,
                    provider,
                    key,
                    &job,
                    self.config.poll_interval,
                    self.config.max_wait,
                )
                .await?
            }
        };
        let stem = save::file_stem(req.name.as_deref().unwrap_or(&prompt));
        let mut saved = Vec::with_capacity(payloads.len());
        for payload in payloads {
            let bytes = match payload {
                Payload::Bytes(b) => b,
                Payload::Url(url) => save::download(&self.http, &provider.id, &url).await?,
            };
            saved.push(save::write(&self.config.output_dir, &stem, &provider.id, bytes).await?);
        }
        Ok(saved)
    }
}
