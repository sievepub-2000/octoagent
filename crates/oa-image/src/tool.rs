//! `image.generate` as an agent tool.

use std::{future::Future, pin::Pin, sync::Arc};

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use serde::Deserialize;

use crate::{Aspect, GenerateRequest, ImageError, Images, MAX_COUNT, MAX_PROMPT};

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GenerateArgs {
    /// What to draw: subject, setting, style, lighting, composition. Any language.
    pub(crate) prompt: String,
    /// What to keep out of the picture.
    #[serde(default)]
    pub(crate) negative_prompt: Option<String>,
    #[serde(default)]
    pub(crate) aspect: Aspect,
    /// How many images (1-4, default 1).
    #[serde(default)]
    pub(crate) count: Option<u8>,
    /// Image service id (default: the user's default service).
    #[serde(default)]
    pub(crate) provider: Option<String>,
    /// File name without extension (default: from the prompt).
    #[serde(default)]
    pub(crate) name: Option<String>,
}

/// `image.generate`: creates pictures with the user's configured image service.
pub struct ImageGenerate(pub Arc<Images>);

fn clip(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

impl ImageGenerate {
    fn tool_error(&self, e: ImageError) -> ToolError {
        match e {
            ImageError::UnknownProvider(id) => ToolError::InvalidArgs(format!(
                "unknown image service `{id}`; available: {}",
                self.0.provider_ids().join(", ")
            )),
            ImageError::NoProvider | ImageError::MissingKey(_) => ToolError::Fatal(format!(
                "{e}. Tell the user to set up an image service (Settings → Image generation); do not retry."
            )),
            ImageError::Rejected { .. } => ToolError::Fatal(format!(
                "{e}. Rephrase the prompt, or tell the user why it was refused."
            )),
            e if e.is_transient() => ToolError::Retryable(e.to_string()),
            e => ToolError::Fatal(e.to_string()),
        }
    }
}

impl Tool for ImageGenerate {
    fn name(&self) -> &'static str {
        "image.generate"
    }

    fn description(&self) -> &'static str {
        "Generate pictures (illustrations, cover images, slide backgrounds, posters) with the user's \
         image service and save them as files; returns the file paths, which you can then insert \
         into the document with the document tools. Write a concrete, visual prompt. \
         Example: {\"prompt\":\"扁平插画风格，一群同事在明亮的办公室里围着白板讨论，暖色调\",\"aspect\":\"landscape\"}"
    }

    fn schema(&self) -> serde_json::Value {
        let mut schema = serde_json::to_value(schemars::schema_for!(GenerateArgs)).unwrap_or_default();
        let ids = self.0.provider_ids();
        if !ids.is_empty()
            && let Some(provider) = schema.pointer_mut("/properties/provider")
        {
            provider["description"] = serde_json::json!(format!(
                "Image service; one of {} (default {}).",
                ids.join(", "),
                ids[0]
            ));
        }
        schema
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    /// The prompt is sent to an external service.
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Network
    }

    fn title(&self, args: &serde_json::Value) -> String {
        let prompt = args.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
        oa_i18n::tf("Generating a picture: {}", &[&clip(prompt, 24)])
    }

    fn run<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args: GenerateArgs =
                serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
            let len = args.prompt.chars().count();
            if args.prompt.trim().is_empty() || len > MAX_PROMPT {
                return Err(ToolError::InvalidArgs(format!(
                    "prompt must be 1-{MAX_PROMPT} characters (got {len})"
                )));
            }
            let count = args.count.unwrap_or(1);
            if !(1..=MAX_COUNT).contains(&count) {
                return Err(ToolError::InvalidArgs(format!("count must be 1-{MAX_COUNT}")));
            }
            let request = GenerateRequest {
                prompt: args.prompt,
                negative_prompt: args.negative_prompt,
                aspect: args.aspect,
                count,
                provider: args.provider,
                name: args.name,
            };
            let saved = self.0.generate(&request).await.map_err(|e| self.tool_error(e))?;
            let provider = request.provider.as_deref().map_or_else(
                || {
                    self.0
                        .provider_ids()
                        .first()
                        .map(|s| (*s).to_owned())
                        .unwrap_or_default()
                },
                str::to_owned,
            );
            Ok(ToolOutput {
                content: serde_json::json!({ "provider": provider, "files": saved }).to_string(),
                summary: oa_i18n::tf(
                    "Generated {} pictures ({})",
                    &[&saved.len().to_string(), &provider.to_string()],
                ),
                undo: None,
                snapshot: None,
            })
        })
    }
}
