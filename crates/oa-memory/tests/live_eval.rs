//! The golden sets (`tests/data/evalset.json`, `tests/data/topic_evalset.json`) against a real
//! model (D8). Ignored unless asked for; the model comes from the environment:
//!
//! ```text
//! set OA_MEMORY_EVAL=http://host:port/v1|model-name|api-key      (key may be empty)
//! cargo test -p oa-memory --test live_eval -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Every case prints PASS or FAIL with the reasons, then the pass rate. Nothing is asserted about
//! the rate unless `OA_MEMORY_EVAL_MIN` (0–100) is set: models differ, the numbers are for people.
//! Differences from WeKnora's harness: `context` lines are said before `lines` in the same
//! conversation (not marked as already read), and wording is matched loosely (substring,
//! case-insensitive), as the set's own comment asks.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::print_stdout)]

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use common::*;
use oa_llm::{ModelConfig, Provider};
use oa_memory::{
    Memory, MemoryChat, MemoryConfig, MemoryDeps, MemoryDraft, MemoryKind, MemoryStatus, ProfileChat,
};
use serde_json::Value;

/// `OA_MEMORY_EVAL=<base_url>|<model>|<key>`, or `None` (the tests then say how to run them).
fn model_from_env() -> Option<ModelConfig> {
    let spec = std::env::var("OA_MEMORY_EVAL").ok()?;
    let mut parts = spec.splitn(3, '|');
    let base_url = parts.next()?.trim().to_owned();
    let model = parts.next()?.trim().to_owned();
    let key = parts
        .next()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_owned);
    Some(ModelConfig {
        provider: Provider::OpenAiCompatible,
        base_url,
        model,
        api_key: key,
        context_tokens: 32_000,
        max_output_tokens: 2_000,
        temperature: 0.0,
        timeout: std::time::Duration::from_secs(120),
        retries: 1,
        proxy: None,
        compat: oa_llm::Compat::default(),
        thinking: oa_llm::ThinkingLevel::Off,
        endpoint: Default::default(),
    })
}

/// The real model through the same path the app uses (the kernel's `LlmPlugin`).
fn chat(model: &ModelConfig) -> Arc<dyn MemoryChat> {
    let kernel = oa_kernel::Kernel::new();
    let ctx = kernel.context();
    ctx.plugin(oa_llm::LlmPlugin::new(model.clone()))
        .expect("model config");
    let profile = ctx.get::<oa_llm::ModelProfile>().expect("model profile");
    Arc::new(ProfileChat(profile))
}

fn load(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

fn report(what: &str, passed: usize, total: usize) {
    let rate = if total == 0 {
        0.0
    } else {
        passed as f64 * 100.0 / total as f64
    };
    println!("\n{what}: {passed}/{total} passed ({rate:.0}%)");
    if let Some(min) = std::env::var("OA_MEMORY_EVAL_MIN")
        .ok()
        .and_then(|m| m.parse::<f64>().ok())
    {
        assert!(
            rate >= min,
            "{what}: {rate:.0}% is below OA_MEMORY_EVAL_MIN={min}"
        );
    }
}

/// One case of `evalset.json`; returns the reasons it failed (empty = pass).
async fn run_case(model: &ModelConfig, case: &Value) -> Vec<String> {
    let clock = FakeClock::at(T0);
    let transcript = FakeTranscript::new();
    let deps = MemoryDeps {
        chat: Some(chat(model)),
        embedder: None,
        transcript: Some(transcript.clone()),
        clock: clock.clone(),
    };
    let config = MemoryConfig {
        confirm_extracted: false,
        ..auto_config()
    };
    let memory = Memory::open_in_memory(config, deps).unwrap();
    let mut seeded = Vec::new();
    for e in case
        .get("existing")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = MemoryKind::parse(e.get("kind").and_then(Value::as_str).unwrap_or("fact"));
        let mut draft = MemoryDraft::explicit(kind, e.get("content").and_then(Value::as_str).unwrap_or(""));
        draft.topic = e.get("topic").and_then(Value::as_str).unwrap_or("").to_owned();
        seeded.push(memory.remember(draft).await.unwrap().id);
    }
    for line in strings(case, "context")
        .iter()
        .chain(strings(case, "lines").iter())
    {
        clock.advance(60_000);
        transcript.user("eval", clock.0.load(Ordering::SeqCst), line);
    }
    clock.advance(60_000);
    memory.schedule_extraction("eval");
    if let Err(e) = memory.run_extraction().await {
        return vec![format!("extraction failed: {e}")];
    }

    let live: Vec<_> = [MemoryStatus::Active, MemoryStatus::Pending]
        .into_iter()
        .flat_map(|s| memory.list(Some(s), 100, 0).unwrap().0)
        .collect();
    let new: Vec<_> = live.iter().filter(|i| !seeded.contains(&i.id)).collect();
    let texts: Vec<String> = new.iter().map(|i| i.content.to_lowercase()).collect();
    let mut why = Vec::new();
    let count = new.len() as u64;
    let min = case.get("expect_count_min").and_then(Value::as_u64);
    let max = case.get("expect_count_max").and_then(Value::as_u64);
    if min.is_some_and(|m| count < m) || max.is_some_and(|m| count > m) {
        why.push(format!("{count} notes, expected {min:?}..={max:?}"));
    }
    for kind in strings(case, "expect_kinds") {
        if !new.iter().any(|i| i.kind.as_str() == kind) {
            why.push(format!("no {kind} note"));
        }
    }
    for s in strings(case, "expect_substrings") {
        if !texts.iter().any(|t| t.contains(&s.to_lowercase())) {
            why.push(format!("nothing mentions “{s}”"));
        }
    }
    for s in strings(case, "reject_substrings") {
        if texts.iter().any(|t| t.contains(&s.to_lowercase())) {
            why.push(format!("a note mentions “{s}”"));
        }
    }
    if case.get("expect_expiry").and_then(Value::as_bool) == Some(true)
        && !new.iter().any(|i| i.expires_at.is_some())
    {
        why.push("no note expires".into());
    }
    let targets: Vec<usize> = case
        .get("expect_targets")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_u64).map(|n| n as usize).collect())
        .unwrap_or_default();
    for (action, target) in strings(case, "expect_actions").iter().zip(targets) {
        let Some(id) = seeded.get(target) else { continue };
        if live
            .iter()
            .any(|i| &i.id == id && i.status == MemoryStatus::Active)
        {
            why.push(format!("existing note {target} was not {action}d"));
        }
    }
    if !why.is_empty() {
        why.push(format!(
            "got: {:?}",
            new.iter()
                .map(|i| (i.kind.as_str(), i.content.as_str()))
                .collect::<Vec<_>>()
        ));
    }
    why
}

#[tokio::test]
#[ignore = "needs a real model: OA_MEMORY_EVAL=<base_url>|<model>|<key>"]
async fn extraction_evalset_against_a_real_model() {
    let Some(model) = model_from_env() else {
        println!("set OA_MEMORY_EVAL=<base_url>|<model>|<key> to run the evaluation");
        return;
    };
    let set = load("evalset.json");
    let cases = set["cases"].as_array().unwrap();
    let mut passed = 0;
    for case in cases {
        let name = case["name"].as_str().unwrap_or("?");
        let why = run_case(&model, case).await;
        if why.is_empty() {
            passed += 1;
            println!("PASS {name}");
        } else {
            println!("FAIL {name}: {}", why.join("; "));
        }
    }
    report("extraction", passed, cases.len());
}

#[tokio::test]
#[ignore = "needs a real model: OA_MEMORY_EVAL=<base_url>|<model>|<key>"]
async fn topic_evalset_against_a_real_model() {
    let Some(model) = model_from_env() else {
        println!("set OA_MEMORY_EVAL=<base_url>|<model>|<key> to run the evaluation");
        return;
    };
    let set = load("topic_evalset.json");
    let cases = set["cases"].as_array().unwrap();
    let mut passed = 0;
    for case in cases {
        let deps = MemoryDeps {
            chat: Some(chat(&model)),
            ..MemoryDeps::default()
        };
        let memory = Memory::open_in_memory(auto_config(), deps).unwrap();
        let (tracked, incoming) = (
            case["tracked"].as_str().unwrap_or(""),
            case["incoming"].as_str().unwrap_or(""),
        );
        let expected = case["same"].as_bool().unwrap_or(false);
        let got = memory.eval_same_subject(tracked, incoming).await;
        let name = case["name"].as_str().unwrap_or("?");
        if got == expected {
            passed += 1;
            println!(
                "PASS {name}: “{incoming}” {} “{tracked}”",
                if got { "=" } else { "≠" }
            );
        } else {
            println!(
                "FAIL {name}: “{incoming}” vs “{tracked}” judged {}, expected {} ({})",
                if got { "same" } else { "different" },
                if expected { "same" } else { "different" },
                case["why"].as_str().unwrap_or("")
            );
        }
    }
    report("topics", passed, cases.len());
}
