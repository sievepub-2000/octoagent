//! Kernel plugin (roadmap K2): the configured model as an `oa-kernel` service.
//!
//! [`LlmPlugin`] checks a [`ModelConfig`] and provides it as a [`ModelProfile`]. Switching model
//! is unloading one `LlmPlugin` and loading another; plugins that declare
//! `Deps::new().require::<ModelProfile>()` reload with the new profile.

use std::sync::Arc;

use oa_kernel::{Context, Plugin, PluginError};

use crate::{AnyModel, LlmError, ModelConfig};

/// The model the user selected. Hands out a fresh client per call, as the scheduler does for
/// each job. Deliberately not `Debug`: the config holds the API key.
pub struct ModelProfile {
    config: ModelConfig,
}

impl ModelProfile {
    /// A profile outside the kernel (the upkeep worker builds its services directly).
    #[must_use]
    pub fn new(config: ModelConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &ModelConfig {
        &self.config
    }

    /// A new client for this profile.
    pub fn client(&self) -> Result<AnyModel, LlmError> {
        crate::client(self.config.clone())
    }
}

/// Provides a [`ModelProfile`]. Fails (and provides nothing) when no client can be built from
/// the config, e.g. an empty base URL.
pub struct LlmPlugin {
    name: String,
    config: ModelConfig,
}

impl LlmPlugin {
    pub fn new(config: ModelConfig) -> Self {
        Self {
            name: format!("llm:{}", config.model),
            config,
        }
    }
}

impl Plugin for LlmPlugin {
    fn name(&self) -> &str {
        &self.name
    }

    fn apply(&self, ctx: &Context) -> Result<(), PluginError> {
        crate::client(self.config.clone())?;
        ctx.provide(Arc::new(ModelProfile {
            config: self.config.clone(),
        }))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use oa_kernel::{Deps, FnPlugin, Kernel, KernelStats, PluginState};

    use super::*;
    use crate::{ChatModel, Provider};

    fn cfg(model: &str, base_url: &str) -> ModelConfig {
        ModelConfig {
            provider: Provider::OpenAiCompatible,
            base_url: base_url.to_string(),
            model: model.to_string(),
            api_key: Some("sk-test".into()),
            context_tokens: 32_000,
            max_output_tokens: 512,
            temperature: 0.5,
            timeout: std::time::Duration::from_secs(60),
            retries: 1,
            proxy: None,
            compat: crate::Compat::default(),
            thinking: crate::ThinkingLevel::Default,
        }
    }

    #[test]
    fn provides_the_profile_until_unloaded() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let handle = ctx
            .plugin(LlmPlugin::new(cfg("qwen", "http://127.0.0.1:8080/v1")))
            .unwrap();
        assert_eq!(handle.name(), "llm:qwen");
        let profile = ctx.get::<ModelProfile>().unwrap();
        assert_eq!(profile.client().unwrap().config().model, "qwen");
        handle.dispose();
        assert!(ctx.get::<ModelProfile>().is_none());
        assert_eq!(kernel.stats(), KernelStats::default());
    }

    #[test]
    fn a_config_without_endpoint_fails_and_provides_nothing() {
        let kernel = Kernel::new();
        let handle = kernel.context().plugin(LlmPlugin::new(cfg("qwen", ""))).unwrap();
        assert_eq!(handle.state(), PluginState::Failed);
        assert!(handle.error().unwrap().contains("base_url"));
        assert!(kernel.context().get::<ModelProfile>().is_none());
    }

    #[test]
    fn switching_model_reloads_its_users() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        ctx.plugin(
            FnPlugin::new("agent", move |ctx| {
                let model = ctx.require::<ModelProfile>()?.config().model.clone();
                s.lock().unwrap().push(model);
                Ok(())
            })
            .with_deps(Deps::new().require::<ModelProfile>()),
        )
        .unwrap();
        let old = ctx
            .plugin(LlmPlugin::new(cfg("qwen", "http://127.0.0.1:8080/v1")))
            .unwrap();
        old.dispose();
        ctx.plugin(LlmPlugin::new(cfg("claude", "https://api.anthropic.com/v1")))
            .unwrap();
        assert_eq!(*seen.lock().unwrap(), ["qwen", "claude"]);
    }
}
