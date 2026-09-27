//! Provider dialects ("方言") for OpenAI-compatible endpoints.
//!
//! All per-provider quirks (how thinking is toggled, which max-tokens field
//! the endpoint accepts, whether `stream_options` is supported, whether the
//! model wraps its chain-of-thought in `<think>` tags inside `content`) live in
//! [`Compat`] so that the adapters never branch on a provider id.

use serde_json::{Value, json};

/// What the user picked in the UI; `Default` sends nothing (provider default).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingLevel {
    /// Send nothing; let the provider decide.
    #[default]
    Default,
    /// Explicitly disabled.
    Off,
    /// Light thinking.
    Low,
    /// Balanced thinking.
    Medium,
    /// Deep thinking.
    High,
    /// Deepest thinking the model advertises.
    Max,
}

/// How a provider wants thinking controlled on the OpenAI-compatible wire.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingWire {
    /// Unsupported / send nothing.
    #[default]
    None,
    /// `"reasoning_effort": "low"|"medium"|"high"` (Off → `"none"`).
    ReasoningEffort,
    /// Top-level `"enable_thinking": bool` (DashScope, SiliconFlow).
    EnableThinking,
    /// `"thinking": {"type": "enabled"|"disabled"}` (GLM, Doubao, DeepSeek).
    ThinkingType,
    /// `"chat_template_kwargs": {"enable_thinking": bool}` (vLLM/SGLang).
    ChatTemplateKwargs,
    /// Gemini native `generationConfig.thinkingConfig` (budget / level).
    GeminiThinking,
    /// Responses API `reasoning: {"effort": ...}` (none/minimal/low/medium/
    /// high/xhigh); `Max` maps to `xhigh` when the model advertises nothing.
    ResponsesReasoning,
}

/// Which max-tokens field the endpoint accepts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaxTokensField {
    /// Classic `"max_tokens"`.
    #[default]
    MaxTokens,
    /// Newer OpenAI `"max_completion_tokens"`.
    MaxCompletionTokens,
}

/// One provider's dialect; consumed by the OpenAI adapter when building
/// request bodies and interpreting streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Compat {
    /// How thinking on/off/effort is expressed on the wire.
    pub thinking_wire: ThinkingWire,
    /// `max_tokens` vs `max_completion_tokens`.
    pub max_tokens_field: MaxTokensField,
    /// Whether to send `"stream_options": {"include_usage": true}`.
    pub stream_usage: bool,
    /// Split `<think>…</think>` tags found inside `content` into Reasoning deltas.
    pub think_tags: bool,
    /// Connect directly, never through a proxy: the profile talks to a self-hosted runtime
    /// (vLLM, omlx, Ollama, LM Studio, llama.cpp) the user reaches on their own network. Such a
    /// server may sit on a public-range address (2.2.2.2 on a direct cable), which the private-range
    /// rule does not catch; through Clash a request there hung until it timed out (2026-09-25).
    pub direct: bool,
}

impl Default for Compat {
    fn default() -> Self {
        Self {
            thinking_wire: ThinkingWire::None,
            max_tokens_field: MaxTokensField::MaxTokens,
            stream_usage: true,
            think_tags: true,
            direct: false,
        }
    }
}

impl Compat {
    /// Dialect of a models.dev provider id; unknown ids get `Default`.
    pub fn for_provider(provider_id: &str) -> Compat {
        match provider_id {
            "openai" => Compat {
                thinking_wire: ThinkingWire::ReasoningEffort,
                max_tokens_field: MaxTokensField::MaxCompletionTokens,
                ..Compat::default()
            },
            "xai" | "groq" | "perplexity" | "mistral" | "fireworks-ai" | "togetherai" | "deepinfra"
            | "cerebras" | "openrouter" => Compat {
                thinking_wire: ThinkingWire::ReasoningEffort,
                ..Compat::default()
            },
            "alibaba-cn" | "siliconflow-cn" | "modelscope" => Compat {
                thinking_wire: ThinkingWire::EnableThinking,
                ..Compat::default()
            },
            "zhipuai" | "volcengine" | "deepseek" => Compat {
                thinking_wire: ThinkingWire::ThinkingType,
                ..Compat::default()
            },
            "google" => Compat {
                thinking_wire: ThinkingWire::GeminiThinking,
                think_tags: false,
                ..Compat::default()
            },
            _ => Compat::default(),
        }
    }
}

/// Canonical effort ordering used to snap a requested level onto the values
/// a model actually advertises.
const EFFORT_ORDER: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Adds the thinking fields for `level` to an OpenAI chat-completions body.
/// `model` (optional) narrows effort values.
pub fn apply_thinking(
    body: &mut Value,
    wire: ThinkingWire,
    level: ThinkingLevel,
    model: Option<&crate::catalog::ModelInfo>,
) {
    if matches!(level, ThinkingLevel::Default) {
        // Never touch the body: the provider default applies.
        return;
    }
    let obj = match body.as_object_mut() {
        Some(o) => o,
        None => return,
    };
    match wire {
        ThinkingWire::None => {}
        ThinkingWire::ReasoningEffort => {
            let effort = match level {
                ThinkingLevel::Default | ThinkingLevel::Off => "none".to_string(),
                ThinkingLevel::Low => "low".to_string(),
                ThinkingLevel::Medium => "medium".to_string(),
                ThinkingLevel::High => "high".to_string(),
                ThinkingLevel::Max => {
                    let values = effort_values(model);
                    // `max` if advertised, else `xhigh`, else `high`; the
                    // snap handles models with a narrower ladder.
                    let target = if values.iter().any(|v| v == "max") {
                        "max"
                    } else if values.iter().any(|v| v == "xhigh") {
                        "xhigh"
                    } else {
                        "high"
                    };
                    nearest_effort(&values, target)
                }
            };
            obj.insert("reasoning_effort".to_string(), json!(effort));
        }
        ThinkingWire::EnableThinking => {
            obj.insert(
                "enable_thinking".to_string(),
                json!(!matches!(level, ThinkingLevel::Off)),
            );
        }
        ThinkingWire::ThinkingType => {
            let t = if matches!(level, ThinkingLevel::Off) {
                "disabled"
            } else {
                "enabled"
            };
            obj.insert("thinking".to_string(), json!({"type": t}));
        }
        ThinkingWire::GeminiThinking => {
            // Gemini native wire: thinking lives inside `generationConfig`;
            // merge into an existing object instead of overwriting it.
            let gen_cfg = obj
                .entry("generationConfig".to_string())
                .or_insert_with(|| json!({}));
            if !gen_cfg.is_object() {
                *gen_cfg = json!({});
            }
            let cfg = match gen_cfg.as_object_mut() {
                Some(o) => o,
                None => return,
            };
            let tc = match level {
                ThinkingLevel::Default | ThinkingLevel::Off => json!({"thinkingBudget": 0}),
                ThinkingLevel::Low => json!({"thinkingLevel": "low", "includeThoughts": true}),
                // Gemini 3 only offers low/high; Medium/High/Max collapse to high.
                ThinkingLevel::Medium | ThinkingLevel::High | ThinkingLevel::Max => {
                    json!({"thinkingLevel": "high", "includeThoughts": true})
                }
            };
            cfg.insert("thinkingConfig".to_string(), tc);
        }
        ThinkingWire::ResponsesReasoning => {
            // Responses API wire: effort lives under a `reasoning` object.
            let effort: String = match level {
                ThinkingLevel::Default | ThinkingLevel::Off => "none".to_string(),
                ThinkingLevel::Low => "low".to_string(),
                ThinkingLevel::Medium => "medium".to_string(),
                ThinkingLevel::High => "high".to_string(),
                ThinkingLevel::Max => {
                    let values = effort_values(model);
                    // `max` is not a Responses effort value; prefer `xhigh`
                    // when advertised, else snap `xhigh` onto the ladder.
                    if values.iter().any(|v| v == "xhigh") || values.is_empty() {
                        "xhigh".to_string()
                    } else {
                        nearest_effort(&values, "xhigh")
                    }
                }
            };
            obj.insert("reasoning".to_string(), json!({"effort": effort}));
        }
        ThinkingWire::ChatTemplateKwargs => {
            let enable = !matches!(level, ThinkingLevel::Off);
            let entry = obj
                .entry("chat_template_kwargs".to_string())
                .or_insert_with(|| json!({}));
            if !entry.is_object() {
                *entry = json!({});
            }
            // Merge into an existing object instead of overwriting it.
            if let Some(o) = entry.as_object_mut() {
                o.insert("enable_thinking".to_string(), json!(enable));
            }
        }
    }
}

/// Effort values advertised by the model (empty when unknown).
fn effort_values(model: Option<&crate::catalog::ModelInfo>) -> Vec<String> {
    let Some(m) = model else {
        return Vec::new();
    };
    for opt in &m.reasoning_options {
        if let crate::catalog::ReasoningOption::Effort { values } = opt {
            return values.clone();
        }
    }
    Vec::new()
}

/// Snap `target` onto the closest advertised effort value (by canonical
/// order); returns `target` unchanged when the list is empty or the target
/// is not in the canonical order.
pub(crate) fn nearest_effort(values: &[String], target: &str) -> String {
    if values.is_empty() {
        return target.to_string();
    }
    if values.iter().any(|v| v == target) {
        return target.to_string();
    }
    let Some(ti) = EFFORT_ORDER.iter().position(|v| *v == target) else {
        return target.to_string();
    };
    let mut best: Option<(usize, &str)> = None;
    for v in values {
        if let Some(vi) = EFFORT_ORDER.iter().position(|e| e == v) {
            let d = vi.abs_diff(ti);
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, v.as_str()));
            }
        }
    }
    best.map(|(_, v)| v.to_string())
        .unwrap_or_else(|| target.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{ModelInfo, ReasoningOption};

    fn body() -> Value {
        json!({"model": "m", "messages": []})
    }

    #[test]
    fn default_compat_sends_nothing() {
        let mut b = body();
        apply_thinking(&mut b, ThinkingWire::None, ThinkingLevel::Default, None);
        assert!(b.get("reasoning_effort").is_none());
        assert!(b.get("enable_thinking").is_none());
        assert!(b.get("thinking").is_none());
        assert!(b.get("chat_template_kwargs").is_none());
    }

    #[test]
    fn default_level_never_touches_body_on_any_wire() {
        for wire in [
            ThinkingWire::None,
            ThinkingWire::ReasoningEffort,
            ThinkingWire::EnableThinking,
            ThinkingWire::ThinkingType,
            ThinkingWire::ChatTemplateKwargs,
        ] {
            let mut b = body();
            apply_thinking(&mut b, wire, ThinkingLevel::Default, None);
            assert_eq!(b, body(), "wire {wire:?} must not modify body");
        }
    }

    #[test]
    fn reasoning_effort_wire() {
        let mut b = body();
        apply_thinking(&mut b, ThinkingWire::ReasoningEffort, ThinkingLevel::Off, None);
        assert_eq!(b["reasoning_effort"], "none");
        let mut b = body();
        apply_thinking(&mut b, ThinkingWire::ReasoningEffort, ThinkingLevel::High, None);
        assert_eq!(b["reasoning_effort"], "high");
        let mut b = body();
        apply_thinking(&mut b, ThinkingWire::ReasoningEffort, ThinkingLevel::Max, None);
        assert_eq!(b["reasoning_effort"], "high");
    }

    #[test]
    fn enable_thinking_wire() {
        let mut b = body();
        apply_thinking(&mut b, ThinkingWire::EnableThinking, ThinkingLevel::Off, None);
        assert_eq!(b["enable_thinking"], false);
        let mut b = body();
        apply_thinking(&mut b, ThinkingWire::EnableThinking, ThinkingLevel::High, None);
        assert_eq!(b["enable_thinking"], true);
    }

    #[test]
    fn thinking_type_wire() {
        let mut b = body();
        apply_thinking(&mut b, ThinkingWire::ThinkingType, ThinkingLevel::Off, None);
        assert_eq!(b["thinking"]["type"], "disabled");
        let mut b = body();
        apply_thinking(&mut b, ThinkingWire::ThinkingType, ThinkingLevel::Low, None);
        assert_eq!(b["thinking"]["type"], "enabled");
    }

    #[test]
    fn chat_template_kwargs_wire() {
        let mut b = body();
        apply_thinking(&mut b, ThinkingWire::ChatTemplateKwargs, ThinkingLevel::Off, None);
        assert_eq!(b["chat_template_kwargs"]["enable_thinking"], false);
        let mut b = body();
        apply_thinking(
            &mut b,
            ThinkingWire::ChatTemplateKwargs,
            ThinkingLevel::Medium,
            None,
        );
        assert_eq!(b["chat_template_kwargs"]["enable_thinking"], true);
    }

    #[test]
    fn chat_template_kwargs_merges_existing_object() {
        let mut b = json!({"chat_template_kwargs": {"use_audio_in_video": true}});
        apply_thinking(
            &mut b,
            ThinkingWire::ChatTemplateKwargs,
            ThinkingLevel::High,
            None,
        );
        assert_eq!(b["chat_template_kwargs"]["enable_thinking"], true);
        assert_eq!(b["chat_template_kwargs"]["use_audio_in_video"], true);
    }

    #[test]
    fn max_level_prefers_model_max_then_xhigh_then_high() {
        let m_max = ModelInfo {
            reasoning_options: vec![ReasoningOption::Effort {
                values: vec!["low".into(), "high".into(), "max".into()],
            }],
            ..crate::catalog::test_model("m")
        };
        let mut b = body();
        apply_thinking(
            &mut b,
            ThinkingWire::ReasoningEffort,
            ThinkingLevel::Max,
            Some(&m_max),
        );
        assert_eq!(b["reasoning_effort"], "max");

        let m_xhigh = ModelInfo {
            reasoning_options: vec![ReasoningOption::Effort {
                values: vec!["low".into(), "xhigh".into()],
            }],
            ..crate::catalog::test_model("m")
        };
        let mut b = body();
        apply_thinking(
            &mut b,
            ThinkingWire::ReasoningEffort,
            ThinkingLevel::Max,
            Some(&m_xhigh),
        );
        assert_eq!(b["reasoning_effort"], "xhigh");
    }

    #[test]
    fn effort_snaps_to_nearest_advertised_value() {
        // Model advertises only none/minimal/low; "high" must snap to "low".
        let m = ModelInfo {
            reasoning_options: vec![ReasoningOption::Effort {
                values: vec!["none".into(), "minimal".into(), "low".into()],
            }],
            ..crate::catalog::test_model("m")
        };
        let mut b = body();
        apply_thinking(
            &mut b,
            ThinkingWire::ReasoningEffort,
            ThinkingLevel::Max,
            Some(&m),
        );
        assert_eq!(b["reasoning_effort"], "low");
        assert_eq!(nearest_effort(&["low".into(), "high".into()], "medium"), "low");
        assert_eq!(nearest_effort(&["xhigh".into()], "high"), "xhigh");
        assert_eq!(nearest_effort(&[], "high"), "high");
    }

    #[test]
    fn gemini_thinking_wire() {
        let mut b = body();
        apply_thinking(&mut b, ThinkingWire::GeminiThinking, ThinkingLevel::Off, None);
        assert_eq!(
            b["generationConfig"]["thinkingConfig"],
            json!({"thinkingBudget": 0})
        );
        let mut b = body();
        apply_thinking(&mut b, ThinkingWire::GeminiThinking, ThinkingLevel::Low, None);
        assert_eq!(
            b["generationConfig"]["thinkingConfig"],
            json!({"thinkingLevel": "low", "includeThoughts": true})
        );
        for level in [ThinkingLevel::Medium, ThinkingLevel::High, ThinkingLevel::Max] {
            let mut b = body();
            apply_thinking(&mut b, ThinkingWire::GeminiThinking, level, None);
            assert_eq!(
                b["generationConfig"]["thinkingConfig"],
                json!({"thinkingLevel": "high", "includeThoughts": true}),
                "level {level:?}"
            );
        }
    }

    #[test]
    fn gemini_thinking_merges_existing_generation_config() {
        let mut b = json!({"generationConfig": {"temperature": 0.7}});
        apply_thinking(&mut b, ThinkingWire::GeminiThinking, ThinkingLevel::High, None);
        assert_eq!(b["generationConfig"]["temperature"], 0.7);
        assert_eq!(b["generationConfig"]["thinkingConfig"]["thinkingLevel"], "high");
    }

    #[test]
    fn for_provider_table_rows() {
        assert_eq!(
            Compat::for_provider("openai").thinking_wire,
            ThinkingWire::ReasoningEffort
        );
        assert_eq!(
            Compat::for_provider("openai").max_tokens_field,
            MaxTokensField::MaxCompletionTokens
        );
        assert_eq!(
            Compat::for_provider("xai").thinking_wire,
            ThinkingWire::ReasoningEffort
        );
        assert_eq!(
            Compat::for_provider("groq").thinking_wire,
            ThinkingWire::ReasoningEffort
        );
        assert_eq!(
            Compat::for_provider("perplexity").thinking_wire,
            ThinkingWire::ReasoningEffort
        );
        assert_eq!(
            Compat::for_provider("mistral").thinking_wire,
            ThinkingWire::ReasoningEffort
        );
        assert_eq!(
            Compat::for_provider("fireworks-ai").thinking_wire,
            ThinkingWire::ReasoningEffort
        );
        assert_eq!(
            Compat::for_provider("togetherai").thinking_wire,
            ThinkingWire::ReasoningEffort
        );
        assert_eq!(
            Compat::for_provider("deepinfra").thinking_wire,
            ThinkingWire::ReasoningEffort
        );
        assert_eq!(
            Compat::for_provider("cerebras").thinking_wire,
            ThinkingWire::ReasoningEffort
        );
        assert_eq!(
            Compat::for_provider("openrouter").thinking_wire,
            ThinkingWire::ReasoningEffort
        );
        assert_eq!(
            Compat::for_provider("alibaba-cn").thinking_wire,
            ThinkingWire::EnableThinking
        );
        assert_eq!(
            Compat::for_provider("siliconflow-cn").thinking_wire,
            ThinkingWire::EnableThinking
        );
        assert_eq!(
            Compat::for_provider("modelscope").thinking_wire,
            ThinkingWire::EnableThinking
        );
        assert_eq!(
            Compat::for_provider("zhipuai").thinking_wire,
            ThinkingWire::ThinkingType
        );
        assert_eq!(
            Compat::for_provider("volcengine").thinking_wire,
            ThinkingWire::ThinkingType
        );
        assert_eq!(
            Compat::for_provider("deepseek").thinking_wire,
            ThinkingWire::ThinkingType
        );
        assert_eq!(
            Compat::for_provider("google").thinking_wire,
            ThinkingWire::GeminiThinking
        );
        assert!(!Compat::for_provider("google").think_tags);
        let d = Compat::for_provider("some-random-shop");
        assert_eq!(d.thinking_wire, ThinkingWire::None);
        assert_eq!(d.max_tokens_field, MaxTokensField::MaxTokens);
        assert!(d.stream_usage);
        assert!(d.think_tags);
    }

    #[test]
    fn thinking_level_serde_snake_case() {
        assert_eq!(
            serde_json::from_str::<ThinkingLevel>("\"off\"").expect("ok"),
            ThinkingLevel::Off
        );
        assert_eq!(
            serde_json::from_str::<ThinkingLevel>("\"medium\"").expect("ok"),
            ThinkingLevel::Medium
        );
        assert_eq!(ThinkingLevel::default(), ThinkingLevel::Default);
    }
}
