//! The prompt budget of the document tools (callpaths "Tool-list and prompt budget guard").
//!
//! The schemas of `document.edit`, `document.read` and `document.locate` go out with every model
//! request; the main model is a small local one. After the vocabulary was documented (S0a) the
//! edit schema alone was about 43 KB. Per-program schemas (`Tool::schema_for`) and terse
//! descriptions bring the three back under budget; this test keeps them there and prints the
//! sizes so growth is visible (`cargo test -p oa-tools --test budget -- --nocapture`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::print_stdout)]

use oa_agent::Tool;
use oa_core::AppKind;
use oa_tools::document::{DocumentEdit, DocumentLocate, DocumentRead};

/// Most bytes of the three schemas (compact JSON) while docked to Word, Excel or PowerPoint.
const PER_PROGRAM_BUDGET: usize = 18_000;
/// Most bytes when every program's vocabulary is shown (not docked, or in the background).
const ALL_PROGRAMS_BUDGET: usize = 22_000;

fn sizes(app: Option<AppKind>) -> Vec<(&'static str, usize)> {
    let tools: [&dyn Tool; 3] = [&DocumentEdit, &DocumentRead, &DocumentLocate];
    tools
        .iter()
        .map(|t| (t.name(), serde_json::to_string(&t.schema_for(app)).unwrap().len()))
        .collect()
}

#[test]
fn the_document_tool_schemas_stay_within_the_prompt_budget() {
    let mut report = Vec::new();
    for (app, budget) in [
        (Some(AppKind::Word), PER_PROGRAM_BUDGET),
        (Some(AppKind::Excel), PER_PROGRAM_BUDGET),
        (Some(AppKind::PowerPoint), PER_PROGRAM_BUDGET),
        (None, ALL_PROGRAMS_BUDGET),
    ] {
        let sizes = sizes(app);
        let total: usize = sizes.iter().map(|(_, n)| n).sum();
        let line = format!(
            "{:<12} {} = {total} bytes (budget {budget})",
            app.map_or("all".to_owned(), |a| format!("{a:?}")),
            sizes
                .iter()
                .map(|(name, n)| format!("{name} {n}"))
                .collect::<Vec<_>>()
                .join(" + ")
        );
        println!("{line}");
        if total > budget {
            // Where the bytes are: the largest definitions and operations of document.edit.
            let edit = DocumentEdit.schema_for(app);
            let mut parts: Vec<(String, usize)> = Vec::new();
            if let Some(defs) = edit.get("$defs").and_then(|d| d.as_object()) {
                for (name, d) in defs {
                    if name == "EditOp" {
                        for v in d["oneOf"].as_array().into_iter().flatten() {
                            let op = v["properties"]["op"]["const"].as_str().unwrap_or("(brief)");
                            parts.push((format!("op {op}"), serde_json::to_string(v).unwrap().len()));
                        }
                    } else {
                        parts.push((format!("def {name}"), serde_json::to_string(d).unwrap().len()));
                    }
                }
            }
            parts.sort_by_key(|p| std::cmp::Reverse(p.1));
            println!("  largest: {:?}", &parts[..parts.len().min(14)]);
        }
        report.push((line, total <= budget));
    }
    let over: Vec<&String> = report.iter().filter(|(_, ok)| !ok).map(|(l, _)| l).collect();
    assert!(
        over.is_empty(),
        "over budget (move prose into later doc paragraphs or document.capabilities):\n{over:#?}"
    );
}

#[test]
fn the_full_schemas_are_far_larger_than_what_the_model_is_shown() {
    // The full schema (descriptions in full) is what arguments are repaired and checked against.
    let full = serde_json::to_string(&DocumentEdit.schema()).unwrap().len();
    let word = serde_json::to_string(&DocumentEdit.schema_for(Some(AppKind::Word)))
        .unwrap()
        .len();
    assert!(word * 2 < full, "word {word} vs full {full}");
}
