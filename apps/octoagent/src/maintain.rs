//! `octoagent --maintain <jobs>`: the upkeep the resident guard runs in a separate, low-priority
//! process while OctoAgent is idle (D1-D3, 2026-10-01), so the program the user works in only
//! operates Office:
//!
//! * `memory` - distil finished conversations into long-term memory, the daily review, reflection
//!   on finished tasks, skill drafts (the queue lives in the database; OctoAgent only adds to it);
//! * `kb` - the knowledge base's health check with its automatic repairs, and its vectors for new
//!   and changed pages;
//! * `summaries` - summaries of the older part of long conversations, so reopening one does not
//!   wait for the model in the middle of the next task;
//! * `all` - the three in turn.
//!
//! The worker opens the same databases as OctoAgent (they allow several processes). It uses the
//! model of the settings; without one, the jobs that need it are skipped. The guard ends it when
//! a task starts; everything it does is resumable.

use std::sync::Arc;

use anyhow::{Context as _, Result};
use oa_config::{Paths, SettingsStore};
use oa_core::settings::Settings;

use crate::cli::Args;

type JobFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Result<String>> + Send>>;

/// Conversations summarized per run (each is one model call).
const SUMMARIES_PER_RUN: usize = 5;
/// A summary is made again once this many messages were added after it.
const SUMMARY_REFRESH: usize = 20;

pub fn run(args: &Args, jobs: &str) -> Result<()> {
    let paths = match &args.data_dir {
        Some(dir) => Paths::under(dir),
        None => Paths::resolve().context("resolving the data directories")?,
    };
    paths.ensure().context("creating the data directories")?;
    let _log = oa_telemetry::init(&oa_telemetry::LogConfig {
        logs_dir: paths.logs_dir.clone(),
        level: "info".into(),
        diagnostic: false,
        also_stderr: false,
        retain_days: 7,
        file_prefix: "octoagent-maintain".into(),
        operations: false,
    })
    .context("starting the log")?;
    let (settings, _) = SettingsStore::split(&paths.config_dir)
        .load()
        .context("loading the settings")?;
    // Prompts the user edited are used here too.
    oa_core::prompts::set_dir(paths.prompts_dir.clone());

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let wanted: Vec<&str> = jobs.split(',').map(str::trim).filter(|j| !j.is_empty()).collect();
    let all = wanted.contains(&"all");
    tracing::info!(jobs, "upkeep worker started");
    let mut failed = Vec::new();
    for (job, f) in [
        ("memory", memory_job as fn(&Paths, &Settings) -> JobFuture),
        ("kb", kb_job),
        ("summaries", summaries_job),
    ] {
        if !(all || wanted.contains(&job)) {
            continue;
        }
        match rt.block_on(f(&paths, &settings)) {
            Ok(report) => tracing::info!(job, %report, "upkeep job done"),
            Err(e) => {
                tracing::warn!(job, "upkeep job failed: {e:#}");
                failed.push(job);
            }
        }
    }
    tracing::info!(?failed, "upkeep worker finished");
    if failed.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("upkeep jobs failed: {}", failed.join(", "))
    }
}

/// The chat model of the settings, with its key from the credential store.
fn chat_model(settings: &Settings) -> Option<oa_llm::ModelConfig> {
    let profile = crate::agent_host::chat_profile(&settings.llm)?;
    let key = oa_config::Secrets::get(&oa_config::Secrets::llm_account(profile.key_id()))
        .ok()
        .flatten();
    Some(crate::agent_host::model_config(profile, &settings.llm, key))
}

/// The knowledge base's embedding model, when one is set.
fn embedding_model(settings: &Settings) -> Option<oa_llm::ModelConfig> {
    let id = settings.kb.embedding_profile.as_deref()?;
    let profile = settings.llm.profiles.iter().find(|p| p.id == id)?;
    let key = oa_config::Secrets::get(&oa_config::Secrets::llm_account(profile.key_id()))
        .ok()
        .flatten();
    Some(crate::agent_host::model_config(profile, &settings.llm, key))
}

fn memory_job(paths: &Paths, settings: &Settings) -> JobFuture {
    let (paths, settings) = (paths.clone(), settings.clone());
    Box::pin(async move {
        let Some(config) = crate::memory::memory_config(&settings) else {
            return Ok("long-term memory is off".to_owned());
        };
        let Some(model) = chat_model(&settings) else {
            return Ok("no model configured".to_owned());
        };
        let transcript = crate::memory::StoreTranscript::open(&paths.data_dir.join("octoagent.db"))
            .map_err(anyhow::Error::msg)?;
        let deps = oa_memory::MemoryDeps {
            chat: Some(Arc::new(oa_memory::ProfileChat(Arc::new(
                oa_llm::ModelProfile::new(model),
            )))),
            embedder: embedding_model(&settings).map(|c| Arc::new(oa_memory::ProfileEmbedder(c)) as _),
            transcript: Some(Arc::new(transcript)),
            clock: Arc::new(oa_memory::SystemClock),
        };
        let memory = oa_memory::Memory::open(&paths.data_dir.join("memory.db"), config, deps)?;
        // Distillation of what was said (the daily review follows it), then what was done.
        let extracted = memory.run_extraction().await?;
        let mut report = format!("extraction {extracted:?}");
        if let Some(reflection) = memory.reflect_if_due().await {
            report.push_str(&format!("; reflection {reflection:?}"));
            if reflection.activated > 0 {
                let ext = crate::extensions::Extensions::new(
                    paths.skills_dir.clone(),
                    paths.plugins_dir.clone(),
                    paths.mcp_dir.clone(),
                    paths.tools_dir.clone(),
                );
                let installed: Vec<String> = ext
                    .enabled_skills(&settings)
                    .into_iter()
                    .map(|s| s.name)
                    .collect();
                if let Some(n) = memory.refine_if_due(&installed).await {
                    report.push_str(&format!("; {n} skill draft(s)"));
                }
            }
        }
        Ok(report)
    })
}

fn kb_job(paths: &Paths, settings: &Settings) -> JobFuture {
    let (paths, settings) = (paths.clone(), settings.clone());
    Box::pin(async move {
        let Some(kb) = crate::knowledge::open_default(&paths.kb_dir) else {
            return Ok("no knowledge base".to_owned());
        };
        let health = oa_kb::health(kb.vault())?;
        let mut report = format!("health {} ({} issues)", health.score, health.issues.len());
        if !health.issues.is_empty() {
            let fixed = oa_kb::autofix(&kb)?;
            report.push_str(&format!("; repaired {fixed:?}"));
        }
        if let Some(search) = crate::knowledge::hybrid(&kb, embedding_model(&settings))
            && search.semantic()
        {
            let stats = search.sync(kb.vault(), kb.chunk_chars()).await?;
            report.push_str(&format!("; vectors {stats:?}"));
        }
        Ok(report)
    })
}

fn summaries_job(paths: &Paths, settings: &Settings) -> JobFuture {
    let (paths, settings) = (paths.clone(), settings.clone());
    Box::pin(async move {
        let Some(config) = chat_model(&settings) else {
            return Ok("no model configured".to_owned());
        };
        let model = Arc::new(oa_llm::client(config)?);
        let store = oa_store::Store::open(&paths.data_dir.join("octoagent.db"))?;
        let cfg = crate::agent_host::agent_config(&settings.agent, "follow the user");
        let cancel = tokio_util::sync::CancellationToken::new();
        let mut made = 0;
        for session in store.list_sessions(200, false)? {
            if made >= SUMMARIES_PER_RUN {
                break;
            }
            let rows = store.list_messages(session.id)?;
            // The conversation's recorded dead ends go into the summary's "Tried and abandoned".
            let pinned = store
                .get_state(session.id)?
                .map(|s| oa_agent::pinned::PinnedState::from_json(s.goal_json.as_deref(), &s.abandoned_json))
                .unwrap_or_default();
            let messages = crate::history::agent_messages(&rows);
            let fresh = store
                .get_summary(session.id)?
                .is_some_and(|(_, made_from, _)| messages.len() < made_from + SUMMARY_REFRESH);
            if fresh {
                continue;
            }
            if let Some((cut, summary)) =
                oa_agent::engine::summarize_conversation(&messages, &cfg, &model, &pinned, &cancel).await
            {
                store.put_summary(session.id, cut, messages.len(), &summary)?;
                made += 1;
            }
        }
        Ok(format!("{made} conversation summary(ies) made"))
    })
}
