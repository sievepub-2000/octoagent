//! `MemoryPlugin`: memory as an `oa-kernel` service.

use std::{path::PathBuf, sync::Arc};

use oa_kernel::{Context, Deps, Plugin, PluginError};
use oa_llm::{ModelConfig, ModelProfile};
use oa_tools::plugin::{ToolHub, contribute};
use tokio_util::sync::CancellationToken;

use crate::{
    Memory, MemoryDeps,
    llm::{ProfileChat, ProfileEmbedder, SystemClock, Transcript},
    model::MemoryConfig,
    tools::memory_tools,
};

/// Opens the memory store, provides `Arc<Memory>`, runs the extraction scheduler and contributes
/// the memory tools. Requires the user's model (extraction, topics, consolidation); reloads
/// when it changes. Tools are contributed when a `ToolHub` is loaded.
pub struct MemoryPlugin {
    path: PathBuf,
    config: MemoryConfig,
    transcript: Option<Arc<dyn Transcript>>,
    embedding: Option<ModelConfig>,
    /// Run the distillation scheduler in this process (off when the resident guard's upkeep
    /// worker does it: finished conversations still queue up in the database for it).
    background: bool,
}

impl MemoryPlugin {
    /// `path` is the SQLite file; `embedding` is the `kb.embedding_profile` model, if any.
    pub fn new(
        path: impl Into<PathBuf>,
        config: MemoryConfig,
        transcript: Option<Arc<dyn Transcript>>,
        embedding: Option<ModelConfig>,
    ) -> Self {
        Self {
            path: path.into(),
            config,
            transcript,
            embedding,
            background: true,
        }
    }

    /// Leave distillation and the daily review to another process (`octoagent --maintain`).
    #[must_use]
    pub fn without_background(mut self) -> Self {
        self.background = false;
        self
    }
}

impl Plugin for MemoryPlugin {
    fn name(&self) -> &str {
        "memory"
    }

    fn deps(&self) -> Deps {
        Deps::new().require::<ModelProfile>().optional::<ToolHub>()
    }

    fn apply(&self, ctx: &Context) -> Result<(), PluginError> {
        let profile = ctx.require::<ModelProfile>()?;
        let deps = MemoryDeps {
            chat: Some(Arc::new(ProfileChat(profile))),
            embedder: self.embedding.clone().map(|c| Arc::new(ProfileEmbedder(c)) as _),
            transcript: self.transcript.clone(),
            clock: Arc::new(SystemClock),
        };
        let memory = Arc::new(Memory::open(&self.path, self.config.clone(), deps)?);
        ctx.provide(memory.clone())?;
        if !self.background {
            tracing::info!("memory: distillation runs in the upkeep worker");
        } else if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let cancel = CancellationToken::new();
            runtime.spawn(memory.clone().run_scheduler(cancel.clone()));
            ctx.on_dispose(move || cancel.cancel())?;
        } else {
            tracing::warn!("memory: no tokio runtime; background extraction disabled");
        }
        if ctx.get::<ToolHub>().is_some() {
            contribute(ctx, memory_tools(&memory))?;
        }
        Ok(())
    }
}
