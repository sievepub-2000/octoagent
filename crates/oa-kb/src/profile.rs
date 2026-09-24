//! Knowledge-base profile: name, domain description, expert persona (§12.6).

use serde::{Deserialize, Serialize};

/// Whether the knowledge base is consulted automatically for every task
/// or only when the user mentions it (`@知识库`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoUse {
    /// Consult for every task.
    Always,
    /// Consult only when explicitly mentioned.
    Mention,
}

/// Per-vault profile stored in `.octoagent/kb.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KbProfile {
    /// Display name (also the default folder name).
    pub name: String,
    /// Domain description, e.g. "公司公文与行政制度".
    pub description: String,
    /// Expert persona injected into the system prompt.
    pub persona: String,
    /// Answer rules, e.g. "回答必须引用知识库页面".
    pub answer_rules: String,
    /// When this knowledge base should be consulted.
    pub auto_use: AutoUse,
    /// Creation time, RFC3339.
    pub created_at: String,
}

impl KbProfile {
    /// Default profile for a vault opened without `.octoagent/kb.toml`.
    pub fn default_for(name: &str) -> KbProfile {
        KbProfile {
            name: name.to_string(),
            description: String::new(),
            persona: String::new(),
            answer_rules: String::new(),
            auto_use: AutoUse::Mention,
            created_at: crate::vault::now_rfc3339(),
        }
    }
}
