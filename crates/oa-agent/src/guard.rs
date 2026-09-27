//! Runaway-loop guards (§10.9): identical turns, all-error turns, parse
//! failures, unknown tools, step limits and "try a different approach" hints.

use std::collections::HashMap;

/// Which guard fired and stopped (or nudged) the loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardTrip {
    /// The exact same turn (text + tool calls) repeated too many times.
    IdenticalTurns,
    /// Too many consecutive turns where every tool call failed.
    AllErrorTurns,
    /// The model emitted unparseable tool arguments too many times in a row.
    ParseFailures,
    /// The model called unknown tools too many times in a row.
    UnknownTools,
    /// The per-task tool step limit was reached.
    StepLimit,
}

/// Thresholds for the guards (§10.9 defaults).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardConfig {
    /// Max tool steps per task (`agent.max_steps`).
    pub max_steps: u32,
    /// Consecutive identical turns before tripping.
    pub identical_turns: u32,
    /// Consecutive all-failing tool turns before tripping.
    pub all_error_turns: u32,
    /// Consecutive unparseable tool arguments before tripping.
    pub parse_failures: u32,
    /// Consecutive unknown-tool calls before tripping.
    pub unknown_tools: u32,
    /// Same tool + same args failing this many times triggers a hint.
    pub same_failure: u32,
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self {
            max_steps: 60,
            identical_turns: 3,
            all_error_turns: 8,
            parse_failures: 3,
            unknown_tools: 3,
            same_failure: 2,
        }
    }
}

/// Stateful per-task guard counters. The engine feeds every turn / step /
/// parse result in and stops the loop when a [`GuardTrip`] comes back.
#[derive(Debug)]
pub struct Guards {
    cfg: GuardConfig,
    steps: u32,
    last_signature: Option<String>,
    identical_streak: u32,
    all_error_streak: u32,
    parse_fail_streak: u32,
    unknown_tool_streak: u32,
    /// (tool, args) -> consecutive failure count.
    failures: HashMap<(String, String), u32>,
}

impl Guards {
    /// New guards with the given thresholds.
    pub fn new(cfg: GuardConfig) -> Self {
        Self {
            cfg,
            steps: 0,
            last_signature: None,
            identical_streak: 0,
            all_error_streak: 0,
            parse_fail_streak: 0,
            unknown_tool_streak: 0,
            failures: HashMap::new(),
        }
    }

    /// Called once per model turn with a signature of (assistant text + tool
    /// calls) and whether every tool in it failed.
    pub fn on_turn(&mut self, signature: &str, tool_count: u32, all_failed: bool) -> Option<GuardTrip> {
        self.on_turn_start(signature)
            .or_else(|| self.on_turn_end(tool_count, all_failed))
    }

    /// First half of [`Self::on_turn`], called *before* the turn's tools run: a turn identical to
    /// the previous ones trips here, so the repeated (possibly mutating) calls never execute.
    pub fn on_turn_start(&mut self, signature: &str) -> Option<GuardTrip> {
        // Identical-turn streak: reset on any different signature.
        if self.last_signature.as_deref() == Some(signature) {
            self.identical_streak += 1;
        } else {
            self.last_signature = Some(signature.to_string());
            self.identical_streak = 1;
        }
        (self.identical_streak >= self.cfg.identical_turns).then_some(GuardTrip::IdenticalTurns)
    }

    /// Second half of [`Self::on_turn`], called once the turn's tools have run.
    pub fn on_turn_end(&mut self, tool_count: u32, all_failed: bool) -> Option<GuardTrip> {
        // All-error-turn streak: text-only turns neither count nor reset.
        if tool_count > 0 {
            if all_failed {
                self.all_error_streak += 1;
                if self.all_error_streak >= self.cfg.all_error_turns {
                    return Some(GuardTrip::AllErrorTurns);
                }
            } else {
                self.all_error_streak = 0;
            }
        }
        None
    }

    /// Called once per executed tool call; trips when the step limit is hit.
    pub fn on_step(&mut self) -> Option<GuardTrip> {
        self.steps += 1;
        if self.steps > self.cfg.max_steps {
            return Some(GuardTrip::StepLimit);
        }
        None
    }

    /// Unparseable tool arguments; consecutive counter, cleared by
    /// [`Self::on_parse_success`].
    pub fn on_parse_failure(&mut self) -> Option<GuardTrip> {
        self.parse_fail_streak += 1;
        if self.parse_fail_streak >= self.cfg.parse_failures {
            return Some(GuardTrip::ParseFailures);
        }
        None
    }

    /// A successfully parsed tool call resets the parse-failure streak.
    pub fn on_parse_success(&mut self) {
        self.parse_fail_streak = 0;
    }

    /// The model called a tool that does not exist; consecutive counter.
    pub fn on_unknown_tool(&mut self) -> Option<GuardTrip> {
        self.unknown_tool_streak += 1;
        if self.unknown_tool_streak >= self.cfg.unknown_tools {
            return Some(GuardTrip::UnknownTools);
        }
        None
    }

    /// The model called a tool that exists: the unknown-tool streak is consecutive, so it resets.
    pub fn on_known_tool(&mut self) {
        self.unknown_tool_streak = 0;
    }

    /// Same tool + same args failing again: returns a hint for the model
    /// ("try a different approach"), never a trip.
    pub fn on_tool_result(&mut self, tool: &str, args: &str, ok: bool) -> Option<String> {
        if ok {
            self.failures.remove(&(tool.to_string(), args.to_string()));
            return None;
        }
        let key = (tool.to_string(), args.to_string());
        let count = self.failures.entry(key).or_insert(0);
        *count += 1;
        if *count >= self.cfg.same_failure {
            return Some(format!(
                "Tool `{tool}` has failed {count} times with the same arguments. Try a different approach: change the arguments, read the current state first, or use another tool."
            ));
        }
        None
    }

    /// Tool steps executed so far.
    pub fn steps(&self) -> u32 {
        self.steps
    }
}

/// Canonical signature of a turn: trimmed assistant text plus every tool call
/// (name + arguments). Arguments are re-serialized with sorted keys when
/// they parse as JSON, so two calls that differ only in key order produce
/// the same signature; unparseable arguments fall back to trimmed raw text.
pub fn turn_signature(text: &str, calls: &[(String, String)]) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(calls.len() + 1);
    parts.push(text.trim().to_string());
    for (name, args) in calls {
        let normalized = match serde_json::from_str::<serde_json::Value>(args) {
            Ok(v) => sort_json(&v),
            Err(_) => args.trim().to_string(),
        };
        parts.push(format!("{name}:{normalized}"));
    }
    parts.join("|")
}

/// Re-serialize a JSON value with object keys in sorted order (recursively).
fn sort_json(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let inner: Vec<String> = keys
                .iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::Value::String((*k).clone()),
                        sort_json(&map[*k])
                    )
                })
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        serde_json::Value::Array(arr) => {
            format!("[{}]", arr.iter().map(sort_json).collect::<Vec<_>>().join(","))
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guards() -> Guards {
        Guards::new(GuardConfig::default())
    }

    fn cfg(max_steps: u32, identical: u32, all_err: u32, parse: u32, unknown: u32, same: u32) -> GuardConfig {
        GuardConfig {
            max_steps,
            identical_turns: identical,
            all_error_turns: all_err,
            parse_failures: parse,
            unknown_tools: unknown,
            same_failure: same,
        }
    }

    #[test]
    fn default_thresholds() {
        let c = GuardConfig::default();
        assert_eq!(c.max_steps, 60);
        assert_eq!(c.identical_turns, 3);
        assert_eq!(c.all_error_turns, 8);
        assert_eq!(c.parse_failures, 3);
        assert_eq!(c.unknown_tools, 3);
        assert_eq!(c.same_failure, 2);
    }

    #[test]
    fn identical_turns_trip_and_reset() {
        let mut g = guards();
        assert_eq!(g.on_turn("same", 1, false), None);
        assert_eq!(g.on_turn("same", 1, false), None);
        assert_eq!(g.on_turn("same", 1, false), Some(GuardTrip::IdenticalTurns));
        // Different signature resets the streak.
        assert_eq!(g.on_turn("other", 1, false), None);
        assert_eq!(g.on_turn("other", 1, false), None);
        assert_eq!(g.on_turn("third", 1, false), None);
    }

    #[test]
    fn all_error_turns_trip_and_reset_on_success() {
        let mut g = Guards::new(cfg(60, 100, 3, 3, 3, 2));
        assert_eq!(g.on_turn("a", 1, true), None);
        assert_eq!(g.on_turn("b", 1, true), None);
        assert_eq!(g.on_turn("c", 1, true), Some(GuardTrip::AllErrorTurns));
        // Success resets the streak.
        g.on_turn("d", 1, false);
        assert_eq!(g.on_turn("e", 1, true), None);
        assert_eq!(g.on_turn("f", 1, true), None);
        assert_eq!(g.on_turn("g", 1, true), Some(GuardTrip::AllErrorTurns));
    }

    #[test]
    fn text_only_turns_do_not_count_as_errors() {
        let mut g = Guards::new(cfg(60, 100, 2, 3, 3, 2));
        assert_eq!(g.on_turn("t1", 0, true), None);
        assert_eq!(g.on_turn("t2", 0, true), None);
        assert_eq!(g.on_turn("t3", 0, true), None);
        // First real all-error turn starts the streak at 1.
        assert_eq!(g.on_turn("t4", 1, true), None);
        assert_eq!(g.on_turn("t5", 1, true), Some(GuardTrip::AllErrorTurns));
    }

    #[test]
    fn step_limit() {
        let mut g = Guards::new(cfg(3, 3, 8, 3, 3, 2));
        assert_eq!(g.on_step(), None);
        assert_eq!(g.on_step(), None);
        assert_eq!(g.on_step(), None);
        assert_eq!(g.steps(), 3);
        assert_eq!(g.on_step(), Some(GuardTrip::StepLimit));
        assert_eq!(g.steps(), 4);
    }

    #[test]
    fn parse_failures_consecutive() {
        let mut g = guards();
        assert_eq!(g.on_parse_failure(), None);
        assert_eq!(g.on_parse_failure(), None);
        g.on_parse_success();
        assert_eq!(g.on_parse_failure(), None);
        assert_eq!(g.on_parse_failure(), None);
        assert_eq!(g.on_parse_failure(), Some(GuardTrip::ParseFailures));
    }

    #[test]
    fn unknown_tools_consecutive() {
        let mut g = guards();
        assert_eq!(g.on_unknown_tool(), None);
        assert_eq!(g.on_unknown_tool(), None);
        assert_eq!(g.on_unknown_tool(), Some(GuardTrip::UnknownTools));
    }

    #[test]
    fn same_failure_hint_after_threshold() {
        let mut g = guards();
        assert_eq!(g.on_tool_result("word.write", "{\"a\":1}", false), None);
        let hint = g.on_tool_result("word.write", "{\"a\":1}", false);
        assert!(hint.is_some());
        assert!(hint.expect("hint").contains("word.write"));
        // Success clears the counter; the cycle starts over.
        assert_eq!(g.on_tool_result("word.write", "{\"a\":1}", true), None);
        assert_eq!(g.on_tool_result("word.write", "{\"a\":1}", false), None);
        assert!(g.on_tool_result("word.write", "{\"a\":1}", false).is_some());
    }

    #[test]
    fn same_failure_hint_counts_per_args() {
        let mut g = guards();
        assert_eq!(g.on_tool_result("t", "{\"a\":1}", false), None);
        assert_eq!(g.on_tool_result("t", "{\"a\":2}", false), None);
        // Different args do not share a counter.
        assert_eq!(
            g.on_tool_result("t", "{\"a\":1}", false)
                .map(|s| s.contains("word")),
            Some(false)
        );
    }

    #[test]
    fn signature_json_key_order_irrelevant() {
        let a = turn_signature("hi", &[("word.write".into(), "{\"b\":2,\"a\":1}".into())]);
        let b = turn_signature("hi", &[("word.write".into(), "{\"a\":1,\"b\":2}".into())]);
        assert_eq!(a, b);
    }

    #[test]
    fn signature_trims_whitespace_and_distinguishes() {
        let a = turn_signature("  hello \n", &[]);
        let b = turn_signature("hello", &[]);
        assert_eq!(a, b);
        let c = turn_signature("hello", &[("t".into(), "{}".into())]);
        assert_ne!(a, c);
    }

    #[test]
    fn signature_unparseable_args_falls_back_to_raw() {
        let a = turn_signature("x", &[("t".into(), "{oops ".into())]);
        let b = turn_signature("x", &[("t".into(), "{oops ".into())]);
        let c = turn_signature("x", &[("t".into(), "{other}".into())]);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn signature_nested_json_sorted() {
        let a = turn_signature("", &[("t".into(), "{\"o\":{\"z\":1,\"a\":2}}".into())]);
        let b = turn_signature("", &[("t".into(), "{\"o\":{\"a\":2,\"z\":1}}".into())]);
        assert_eq!(a, b);
    }
}
