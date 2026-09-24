//! Knowledge base (chapter 12). K1: vault, profile, converters, ingestion.
//! K2: FTS index, lint, facade, registry, prompt injection.

pub mod convert;
pub mod error;
pub mod index;
pub mod ingest;
pub mod kb;
pub mod lint;
pub mod profile;
pub mod prompt;
pub mod registry;
pub mod vault;

pub use convert::{ConvertedDoc, Converters, ExternalConvert, SourceHint};
pub use error::KbError;
pub use index::{Hit, Index, IndexStats};
pub use ingest::{FetchPolicy, IngestStatus, Source, check_url_allowed, ingest};
pub use kb::KnowledgeBase;
pub use lint::{LintIssue, extract_wikilinks, lint};
pub use profile::{AutoUse, KbProfile};
pub use prompt::{persona_prompt, wrap_hits};
pub use registry::{KbEntry, KbRegistry};
pub use vault::{RawMeta, Vault, normalize_url, slugify};
