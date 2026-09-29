//! Memory types, statuses and configuration.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Unix time in milliseconds; every stored timestamp uses it.
pub type Millis = i64;

/// Budgets (in characters) and bounds shared by the read and write paths.
pub mod limits {
    /// Resident block (profile / preference / interest) injected every turn.
    pub const BLOCK_CHARS: usize = 900;
    /// Query-matched situational items (fact / task) per turn.
    pub const RECALL_CHARS: usize = 600;
    pub const RECALL_MAX_ITEMS: usize = 5;
    /// One on-demand `memory.search`.
    pub const SEARCH_CHARS: usize = 2000;
    pub const SEARCH_MAX_ITEMS: usize = 20;
    pub const SEARCH_DEFAULT_ITEMS: usize = 10;
    /// Interests carried by the resident block.
    pub const RESIDENT_INTEREST_MAX_ITEMS: usize = 5;
    /// One stored statement.
    pub const CONTENT_MAX_CHARS: usize = 300;
    pub const TOPIC_MAX_CHARS: usize = 80;
    pub const DEFAULT_MAX_ITEMS: usize = 200;
    pub const MAX_MAX_ITEMS: usize = 2000;
    pub const MAX_TOMBSTONES: usize = 500;
    pub const DEFAULT_INTEREST_THRESHOLD: u32 = 3;
    pub const MAX_INTEREST_THRESHOLD: u32 = 20;
    pub const MAX_EXTRACT_INSTRUCTIONS_CHARS: usize = 1000;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    /// Who the user is.
    Profile,
    /// How they like to work.
    Preference,
    /// Stable facts about their projects or environment.
    Fact,
    /// What they are currently trying to finish.
    Task,
    /// What they keep asking about (promoted from recurring topics).
    Interest,
}

impl MemoryKind {
    /// Render order of the injected block.
    pub const ALL: [Self; 5] = [
        Self::Profile,
        Self::Preference,
        Self::Fact,
        Self::Task,
        Self::Interest,
    ];

    /// Standing traits injected every turn; the rest are matched against the query.
    #[must_use]
    pub fn is_resident(self) -> bool {
        matches!(self, Self::Profile | Self::Preference | Self::Interest)
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Profile => "profile",
            Self::Preference => "preference",
            Self::Fact => "fact",
            Self::Task => "task",
            Self::Interest => "interest",
        }
    }

    /// Unknown kinds (from a model or an old row) become `Fact`.
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "profile" => Self::Profile,
            "preference" => Self::Preference,
            "task" => Self::Task,
            "interest" => Self::Interest,
            _ => Self::Fact,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Profile => "About the user",
            Self::Preference => "Preferences",
            Self::Fact => "Relevant facts",
            Self::Task => "Ongoing tasks",
            Self::Interest => "Long-term focus",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryOrigin {
    /// The user asked for it to be remembered.
    Explicit,
    /// Distilled by background extraction or promoted from a recurring topic.
    Extracted,
    /// Written or edited in the memory manager.
    Manual,
}

impl MemoryOrigin {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Explicit => "explicit",
            Self::Extracted => "extracted",
            Self::Manual => "manual",
        }
    }

    pub(crate) fn parse(s: &str) -> Self {
        match s {
            "explicit" => Self::Explicit,
            "manual" => Self::Manual,
            _ => Self::Extracted,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryStatus {
    Active,
    /// Replaced by a newer statement about the same topic; kept to explain what changed.
    Superseded,
    /// Expired or pushed out by the capacity cap.
    Archived,
    /// Proposed by the system; waits for the user and is never injected into a prompt.
    Pending,
}

impl MemoryStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Superseded => "superseded",
            Self::Archived => "archived",
            Self::Pending => "pending",
        }
    }

    pub(crate) fn parse(s: &str) -> Self {
        match s {
            "superseded" => Self::Superseded,
            "archived" => Self::Archived,
            "pending" => Self::Pending,
            _ => Self::Active,
        }
    }
}

/// One remembered statement.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MemoryItem {
    pub id: String,
    pub kind: MemoryKind,
    pub content: String,
    /// Readable subject ("在用的数据库"); the retrieval handle when the statement only holds a value.
    pub topic: String,
    /// Identity of the subject; a new item with the same key supersedes the old one.
    pub normalized_key: String,
    /// 1..=5.
    pub importance: u8,
    pub origin: MemoryOrigin,
    pub status: MemoryStatus,
    pub source_session: String,
    pub source_message: String,
    pub valid_from: Millis,
    pub invalid_at: Option<Millis>,
    pub expires_at: Option<Millis>,
    /// For a pending proposal: the active item it would replace.
    pub replaces_id: String,
    pub superseded_by: String,
    pub last_used_at: Option<Millis>,
    pub use_count: u32,
    pub created_at: Millis,
    pub updated_at: Millis,
}

/// What a caller asks to be remembered; the write path fills in the rest.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryDraft {
    pub kind: MemoryKind,
    pub content: String,
    pub topic: String,
    pub importance: u8,
    pub origin: MemoryOrigin,
    /// A deduction about the user rather than something they said.
    pub inferred: bool,
    pub expires_at: Option<Millis>,
    pub source_session: String,
    pub source_message: String,
}

impl MemoryDraft {
    /// Something the user explicitly asked to be remembered.
    #[must_use]
    pub fn explicit(kind: MemoryKind, content: impl Into<String>) -> Self {
        Self {
            kind,
            content: content.into(),
            topic: String::new(),
            importance: 4,
            origin: MemoryOrigin::Explicit,
            inferred: false,
            expires_at: None,
            source_session: String::new(),
            source_message: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteMode {
    /// Only what the user explicitly asks to remember; no background model calls.
    #[default]
    ExplicitOnly,
    /// Additionally distil memories from conversations in the background.
    Auto,
}

/// Memory settings. Defaults follow the W1 decision: on, explicit-only, extracted items
/// wait for confirmation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryConfig {
    pub enabled: bool,
    pub write_mode: WriteMode,
    /// Extracted items become pending until the user confirms them.
    pub confirm_extracted: bool,
    pub max_items: usize,
    /// Debounce after a turn before distillation runs.
    pub extract_delay: Duration,
    /// Floor between two distillation runs.
    pub extract_min_interval: Duration,
    /// Separate conversations a topic must recur in before it becomes an interest.
    pub interest_threshold: u32,
    /// User rules appended to the distillation prompt.
    pub extract_instructions: String,
    /// Semantic recall when an embedder is configured.
    pub vector_recall: bool,
    /// Learn from finished tasks: record experiences, reflect on them, keep habits and lessons
    /// (see `learn`).
    pub learning: bool,
    /// Unreflected experiences that trigger a reflection.
    pub reflect_after: usize,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            write_mode: WriteMode::ExplicitOnly,
            confirm_extracted: true,
            max_items: limits::DEFAULT_MAX_ITEMS,
            extract_delay: Duration::from_secs(90),
            extract_min_interval: Duration::from_secs(300),
            interest_threshold: limits::DEFAULT_INTEREST_THRESHOLD,
            extract_instructions: String::new(),
            vector_recall: true,
            learning: true,
            reflect_after: 3,
        }
    }
}

impl MemoryConfig {
    /// Clamps every field into its valid range.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        if self.max_items == 0 {
            self.max_items = limits::DEFAULT_MAX_ITEMS;
        }
        self.max_items = self.max_items.min(limits::MAX_MAX_ITEMS);
        self.extract_delay = self
            .extract_delay
            .clamp(Duration::from_secs(5), Duration::from_secs(3600));
        self.extract_min_interval = self.extract_min_interval.min(Duration::from_secs(86_400));
        if self.interest_threshold == 0 {
            self.interest_threshold = limits::DEFAULT_INTEREST_THRESHOLD;
        }
        self.interest_threshold = self.interest_threshold.min(limits::MAX_INTEREST_THRESHOLD);
        self.reflect_after = self.reflect_after.clamp(1, 50);
        self.extract_instructions = self
            .extract_instructions
            .trim()
            .chars()
            .take(limits::MAX_EXTRACT_INSTRUCTIONS_CHARS)
            .collect::<String>()
            .trim()
            .to_owned();
        self
    }

    #[must_use]
    pub fn auto_extract(&self) -> bool {
        self.enabled && self.write_mode == WriteMode::Auto
    }
}

/// A subject the user keeps asking about, counted until it recurs enough to become an interest.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TopicStat {
    pub id: String,
    pub normalized_key: String,
    pub topic: String,
    /// Other wordings that resolved to this subject.
    pub aliases: Vec<String>,
    pub hits: u32,
    pub last_seen_at: Millis,
    pub promoted_at: Option<Millis>,
}

impl TopicStat {
    pub(crate) fn has_alias(&self, surface: &str) -> bool {
        let target = crate::text::topic_key(surface);
        !target.is_empty() && self.aliases.iter().any(|a| crate::text::topic_key(a) == target)
    }
}

/// A deliberately forgotten statement: topic and fingerprint only, never the text.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tombstone {
    pub topic: String,
    pub fingerprint: String,
    pub source_message: String,
    pub created_at: Millis,
}

/// The effective settings shown in the UI.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MemorySettings {
    pub enabled: bool,
    pub write_mode: WriteMode,
    pub confirm_extracted: bool,
    pub active_items: u64,
    pub pending_items: u64,
    pub max_items: usize,
}

/// Why a consolidation review changed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsolidationSkip {
    TooFewItems,
    NoCandidates,
    ModelUnavailable,
    ModelDeclined,
    TooSoon,
}

/// What one whole-store review did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ConsolidationResult {
    pub merged: usize,
    pub demoted: usize,
    pub expired: usize,
    pub reviewed: usize,
    pub candidates: usize,
    pub skipped: Option<ConsolidationSkip>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_is_clamped() {
        let cfg = MemoryConfig {
            max_items: 99_999,
            extract_delay: Duration::from_secs(1),
            interest_threshold: 0,
            extract_instructions: format!("  {}  ", "x".repeat(2000)),
            ..MemoryConfig::default()
        }
        .normalized();
        assert_eq!(cfg.max_items, limits::MAX_MAX_ITEMS);
        assert_eq!(cfg.extract_delay, Duration::from_secs(5));
        assert_eq!(cfg.interest_threshold, limits::DEFAULT_INTEREST_THRESHOLD);
        assert_eq!(
            cfg.extract_instructions.chars().count(),
            limits::MAX_EXTRACT_INSTRUCTIONS_CHARS
        );
    }

    #[test]
    fn defaults_follow_the_w1_decision() {
        let cfg = MemoryConfig::default();
        assert!(cfg.enabled && cfg.confirm_extracted && !cfg.auto_extract());
        assert_eq!(cfg.write_mode, WriteMode::ExplicitOnly);
    }

    #[test]
    fn kinds_round_trip_and_unknown_is_fact() {
        for kind in MemoryKind::ALL {
            assert_eq!(MemoryKind::parse(kind.as_str()), kind);
        }
        assert_eq!(MemoryKind::parse("hobby"), MemoryKind::Fact);
        assert!(MemoryKind::Interest.is_resident() && !MemoryKind::Task.is_resident());
    }
}
