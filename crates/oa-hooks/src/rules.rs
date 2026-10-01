//! Declarative hook rules loaded from TOML.

use std::sync::Arc;

use oa_kernel::{Context, Plugin, PluginError};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::{AfterToolCall, BeforeToolCall, Check, HookError, on_after_tool, on_before_tool};

/// Version of the rules file format this build reads.
pub const RULES_SCHEMA_VERSION: u32 = 1;

/// Serde names of `oa_agent::Risk`, kept in sync by a test.
pub const RISK_NAMES: [&str; 7] = [
    "read",
    "edit_doc",
    "save_file",
    "file_system",
    "network",
    "external",
    "destructive",
];

/// A rules file.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RulesFile {
    pub schema_version: u32,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    BeforeTool,
    AfterTool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    /// before_tool: require approval.
    Ask,
    /// before_tool: refuse the call.
    Deny,
    /// after_tool: append `message` to the tool result.
    Note,
}

/// Matches when the argument `key` (a top-level field) contains `contains`, ignoring case.
/// Non-string values are compared through their JSON text.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArgMatch {
    pub key: String,
    pub contains: String,
}

/// One rule. Empty `tools` / `risks` match anything.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub name: String,
    pub event: HookEvent,
    /// Tool names; `*` matches any run of characters (e.g. `file.*`).
    #[serde(default)]
    pub tools: Vec<String>,
    /// Risk names (see [`RISK_NAMES`]).
    #[serde(default)]
    pub risks: Vec<String>,
    #[serde(default)]
    pub arg: Option<ArgMatch>,
    /// after_tool only: `true` = successful calls, `false` = failed calls, absent = both.
    #[serde(default)]
    pub ok: Option<bool>,
    pub action: RuleAction,
    pub message: String,
}

/// JSON Schema of the rules file, for editors and the settings page.
#[must_use]
pub fn rules_schema() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(RulesFile)).unwrap_or_default()
}

impl RulesFile {
    /// Parses and validates a rules file.
    ///
    /// # Errors
    /// [`HookError`] for invalid TOML, an unsupported version or any invalid rule.
    pub fn from_toml(text: &str) -> Result<Self, HookError> {
        let file: Self = toml::from_str(text).map_err(|e| HookError::Parse(e.to_string()))?;
        if file.schema_version != RULES_SCHEMA_VERSION {
            return Err(HookError::Version {
                found: file.schema_version,
                expected: RULES_SCHEMA_VERSION,
            });
        }
        for rule in &file.rules {
            rule.validate()?;
        }
        Ok(file)
    }
}

impl Rule {
    fn validate(&self) -> Result<(), HookError> {
        let invalid = |reason: String| {
            Err(HookError::InvalidRule {
                rule: self.name.clone(),
                reason,
            })
        };
        let fits = match self.event {
            HookEvent::BeforeTool => matches!(self.action, RuleAction::Ask | RuleAction::Deny),
            HookEvent::AfterTool => self.action == RuleAction::Note,
        };
        if !fits {
            return invalid(format!(
                "action {:?} cannot be used with event {:?}",
                self.action, self.event
            ));
        }
        if self.ok.is_some() && self.event == HookEvent::BeforeTool {
            return invalid("`ok` only applies to after_tool rules".into());
        }
        if let Some(risk) = self.risks.iter().find(|r| !RISK_NAMES.contains(&r.as_str())) {
            return invalid(format!(
                "unknown risk `{risk}` (expected one of {})",
                RISK_NAMES.join(", ")
            ));
        }
        if self.tools.iter().any(|t| t.trim().is_empty()) {
            return invalid("empty tool pattern".into());
        }
        if self.arg.as_ref().is_some_and(|a| a.key.is_empty()) {
            return invalid("empty argument key".into());
        }
        if self.message.trim().is_empty() {
            return invalid("empty message".into());
        }
        Ok(())
    }

    fn matches(&self, tool: &str, risk: &str, args: &serde_json::Value) -> bool {
        (self.tools.is_empty() || self.tools.iter().any(|p| glob_match(p, tool)))
            && (self.risks.is_empty() || self.risks.iter().any(|r| r == risk))
            && self.arg.as_ref().is_none_or(|a| arg_contains(args, a))
    }

    fn check(&self, call: &BeforeToolCall) -> Option<Check> {
        if self.event != HookEvent::BeforeTool || !self.matches(&call.tool, &call.risk, &call.args) {
            return None;
        }
        Some(match self.action {
            RuleAction::Deny => Check::Deny(self.message.clone()),
            _ => Check::Ask(self.message.clone()),
        })
    }

    fn note(&self, call: &AfterToolCall) -> Option<String> {
        let outcome = self.ok.is_none_or(|ok| ok == call.ok);
        (self.event == HookEvent::AfterTool && outcome && self.matches(&call.tool, &call.risk, &call.args))
            .then(|| self.message.clone())
    }
}

/// `*` matches any run of characters (including none); everything else matches literally.
fn glob_match(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

fn arg_contains(args: &serde_json::Value, arg: &ArgMatch) -> bool {
    let Some(value) = args.get(&arg.key) else {
        return false;
    };
    let text = match value {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    text.to_lowercase().contains(&arg.contains.to_lowercase())
}

/// Registers a rules file's rules as hooks; unloading the plugin removes them.
pub struct RulesPlugin {
    name: String,
    rules: Arc<Vec<Rule>>,
}

impl RulesPlugin {
    /// Loads rules from TOML text; `name` identifies the source (e.g. the file path).
    ///
    /// # Errors
    /// See [`RulesFile::from_toml`].
    pub fn from_toml(name: impl Into<String>, text: &str) -> Result<Self, HookError> {
        let file = RulesFile::from_toml(text)?;
        Ok(Self {
            name: format!("hooks:{}", name.into()),
            rules: Arc::new(file.rules),
        })
    }

    /// Loads every rules file of a folder (`extensions\hooks\*.toml`) as one plugin. A file that
    /// does not parse is left out and reported; the others still apply.
    ///
    /// `files` are (source name, TOML text) pairs, in the order their rules should be checked.
    #[must_use]
    pub fn from_files(name: impl Into<String>, files: &[(String, String)]) -> (Self, Vec<String>) {
        let mut rules = Vec::new();
        let mut problems = Vec::new();
        for (source, text) in files {
            match RulesFile::from_toml(text) {
                Ok(file) => rules.extend(file.rules),
                Err(e) => problems.push(format!("{source}: {e}")),
            }
        }
        (
            Self {
                name: format!("hooks:{}", name.into()),
                rules: Arc::new(rules),
            },
            problems,
        )
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

impl Plugin for RulesPlugin {
    fn name(&self) -> &str {
        &self.name
    }

    fn apply(&self, ctx: &Context) -> Result<(), PluginError> {
        let rules = self.rules.clone();
        // Every matching rule contributes; this plugin's checks fold into one (strictest level),
        // and `before_tool` combines that with other plugins' answers.
        on_before_tool(ctx, move |call| {
            let checks: Vec<Check> = rules.iter().filter_map(|r| r.check(call)).collect();
            combine(checks)
        })?;
        let rules = self.rules.clone();
        on_after_tool(ctx, move |call| {
            let notes: Vec<String> = rules.iter().filter_map(|r| r.note(call)).collect();
            (!notes.is_empty()).then(|| notes.join("\n"))
        })?;
        Ok(())
    }
}

/// Folds one plugin's checks into one: the strictest level, with its reasons joined.
fn combine(checks: Vec<Check>) -> Option<Check> {
    let (deny, ask): (Vec<Check>, Vec<Check>) = checks.into_iter().partition(|c| matches!(c, Check::Deny(_)));
    let reasons = |checks: Vec<Check>| {
        checks
            .into_iter()
            .map(|c| match c {
                Check::Ask(r) | Check::Deny(r) => r,
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    if !deny.is_empty() {
        Some(Check::Deny(reasons(deny)))
    } else if !ask.is_empty() {
        Some(Check::Ask(reasons(ask)))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob() {
        assert!(glob_match("file.*", "file.write"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("document.save", "document.save"));
        assert!(!glob_match("document.save", "document.saved"));
        assert!(glob_match("*.save", "document.save"));
        assert!(glob_match("a*b*c", "a-x-b-y-c"));
        assert!(!glob_match("a*b*c", "a-x-c-y-b"));
        assert!(!glob_match("ab*ba", "aba"));
        assert!(!glob_match("file.*", "files.write"));
    }

    #[test]
    fn arg_matching_ignores_case_and_handles_non_strings() {
        let args = serde_json::json!({ "path": "C:/Docs/Report.DOCM", "count": 42 });
        let m = |key: &str, contains: &str| ArgMatch {
            key: key.into(),
            contains: contains.into(),
        };
        assert!(arg_contains(&args, &m("path", ".docm")));
        assert!(arg_contains(&args, &m("count", "42")));
        assert!(!arg_contains(&args, &m("missing", "x")));
    }

    #[test]
    fn combine_keeps_the_strictest_level() {
        let got = combine(vec![
            Check::Ask("a".into()),
            Check::Deny("d1".into()),
            Check::Deny("d2".into()),
        ]);
        assert_eq!(got, Some(Check::Deny("d1\nd2".into())));
        assert_eq!(
            combine(vec![Check::Ask("a".into())]),
            Some(Check::Ask("a".into()))
        );
        assert_eq!(combine(vec![]), None);
    }
}
