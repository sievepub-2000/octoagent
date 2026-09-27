//! Knowledge base (chapter 12). K1: vault, profile, converters, ingestion.
//! K2: FTS index, lint, facade, registry, prompt injection.
//! W2: vector store and hybrid (full-text + vector) search, after WeKnora v0.8.2 (MIT).
//! W3: wiki cross-links, likely duplicates, health report and autofix, after WeKnora v0.8.2 (MIT).

pub mod convert;
pub mod error;
pub mod fusion;
pub mod hybrid;
pub mod index;
pub mod ingest;
pub mod kb;
pub mod lint;
pub mod profile;
pub mod prompt;
pub mod registry;
pub mod vault;
pub mod vectors;
pub mod wiki_dedup;
pub mod wiki_health;
pub mod wiki_links;

pub use convert::{ConvertedDoc, Converters, ExternalConvert, SourceHint};
pub use error::KbError;
pub use hybrid::{HybridConfig, HybridSearch, SyncStats};
pub use index::{Hit, Index, IndexStats};
pub use ingest::{FetchPolicy, IngestStatus, Source, check_url_allowed, ingest};
pub use kb::KnowledgeBase;
pub use lint::{LintIssue, extract_wikilinks, lint};
pub use profile::{AutoUse, KbProfile};
pub use prompt::{persona_prompt, wrap_hits};
pub use registry::{KbEntry, KbRegistry};
pub use vault::{RawMeta, Vault, normalize_url, slugify};
pub use vectors::{Backoff, Embedder, VectorHit, VectorStore};
pub use wiki_health::{FixStats, HealthIssue, HealthReport, Severity, autofix, health};
pub use wiki_links::{LinkRef, linkify};
