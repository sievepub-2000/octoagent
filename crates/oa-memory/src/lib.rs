//! Long-term memory (roadmap W1): a Rust rewrite of WeKnora's memory module (v0.8.2, MIT —
//! see `NOTICE`), for a single user.
//!
//! Memories are typed one-line statements (profile, preference, fact, task, interest). A new
//! statement about the same topic supersedes the old one; what the system infers or distils
//! waits in an inbox until the user confirms it; what the user deletes is tombstoned so it is
//! not re-derived. Each turn gets the standing traits plus the situational items that match
//! the question (lexical and semantic, fused), wrapped as background data. Background
//! distillation reads new messages per session, subjects that recur become interests, and a
//! daily review merges near-duplicates the model agrees are one statement.
//!
//! ```
//! # oa_memory::tokio_test_shim::block_on(async {
//! use oa_memory::{Memory, MemoryConfig, MemoryDeps, MemoryDraft, MemoryKind};
//!
//! let memory = Memory::open_in_memory(MemoryConfig::default(), MemoryDeps::default()).unwrap();
//! let statement = Memory::detect_explicit("记住：周报每周五下午交").unwrap();
//! memory.remember(MemoryDraft::explicit(MemoryKind::Preference, statement)).await.unwrap();
//! let recall = memory.recall("帮我写这周的周报").await;
//! assert!(recall.prompt.contains("周报每周五下午交"));
//! # });
//! ```

mod consolidate;
mod error;
mod extract;
mod learn;
mod llm;
mod memory;
mod model;
mod plugin;
mod prompts;
mod recall;
mod refine;
mod store;
mod store_aux;
mod text;
mod tools;
mod topics;

pub use error::MemoryError;
pub use extract::ExtractionReport;
pub use learn::{
    Experience, ExperienceDraft, Observation, ObservationStatus, Outcome, ReflectionReport, Scope,
    looks_like_correction,
};
pub use llm::{
    BoxFuture, Clock, Completion, Embedder, MemoryChat, ProfileChat, ProfileEmbedder, SystemClock,
    Transcript, TranscriptMessage,
};
pub use memory::{Memory, MemoryDeps};
pub use model::{
    ConsolidationResult, ConsolidationSkip, MemoryConfig, MemoryDraft, MemoryItem, MemoryKind, MemoryOrigin,
    MemorySettings, MemoryStatus, Millis, Tombstone, TopicStat, WriteMode, limits,
};
pub use plugin::MemoryPlugin;
pub use recall::Recall;
pub use refine::{ProposalStatus, SkillProposal};
pub use store_aux::Cursor;
pub use text::{
    REDACTED, fingerprint, memory_key, mostly_redacted, normalize_for_match, normalize_key, redact,
    sanitize_content, sanitize_topic, topic_key, topic_label_is_improvement, topic_looks_like_one_question,
    topic_similarity, topic_specific_enough, wrap_for_prompt,
};
pub use tools::{MemoryForget, MemoryRemember, MemorySearch, memory_tools};

impl Memory {
    /// The statement of a "记住：…" / "remember that …" directive in a user message, if any.
    #[must_use]
    pub fn detect_explicit(message: &str) -> Option<String> {
        text::detect_explicit(message)
    }

    /// The kind a note the user asked to keep most likely is, from its wording.
    #[must_use]
    pub fn infer_kind(content: &str) -> MemoryKind {
        text::infer_kind(content)
    }

    /// The well-known slot a note belongs to (称呼, 字体 …), or "" when none or several fit.
    #[must_use]
    pub fn infer_topic(content: &str) -> String {
        text::infer_topic(content)
    }
}

#[doc(hidden)]
pub mod tokio_test_shim {
    //! Lets doc examples run async code without a test macro.
    pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
        match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime.block_on(future),
            Err(e) => {
                tracing::error!(error = %e, "could not start a runtime for the example");
                std::process::abort()
            }
        }
    }
}

/// Every prompt of the memory module the user may edit (`prompts\memory\*.md`).
#[must_use]
pub fn editable_prompts() -> Vec<&'static oa_core::prompts::Prompt> {
    vec![
        &prompts::EXTRACTION_SYSTEM,
        &prompts::TOPIC_ADJUDICATION,
        &prompts::CONSOLIDATION,
        &learn::REFLECT_SYSTEM,
        &learn::MODEL_SYSTEM,
        &refine::REFINE_SYSTEM,
    ]
}
