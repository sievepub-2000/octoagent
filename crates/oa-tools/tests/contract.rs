//! The tool contract (docs/design/13-工具接口契约.md) over every tool of this crate that can be
//! built without Office: the document and file tools, `office.describe`, `document.capabilities`,
//! `office.invoke`, the skill, MCP and CLI tools and `prime.delegate`.
//!
//! Each rule is checked by `oa_agent::contract`; today's known violations are listed in
//! `contract_allowlist.txt`. The list may only shrink: a new violation fails the test, and so does
//! a listed one that was fixed (delete its line).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::print_stdout)]

use std::sync::Arc;

use oa_agent::Tool;
use oa_agent::contract::{Violation, check_tool, examples_of, ratchet};
use oa_agent::registry::ToolRegistry;

/// Every tool of the crate, built with empty configurations.
fn registry() -> ToolRegistry {
    let mut reg = ToolRegistry::new();
    oa_tools::register_all(&mut reg);
    reg.register(Arc::new(oa_tools::skills::SkillLoad(Arc::new(Vec::new()))));
    reg.register(Arc::new(oa_tools::skills::SkillRead(Arc::new(Vec::new()))));
    reg.register(Arc::new(oa_tools::cli::CliList(Arc::new(Vec::new()))));
    reg.register(Arc::new(oa_tools::cli::CliRun(Arc::new(Vec::new()))));
    let hub = Arc::new(oa_tools::mcp::McpHub::new(Vec::new()));
    reg.register(Arc::new(oa_tools::mcp::McpList(Arc::clone(&hub))));
    reg.register(Arc::new(oa_tools::mcp::McpCall(hub)));
    reg.register(Arc::new(oa_tools::prime::PrimeDelegate(
        oa_tools::prime::PrimeSpec {
            program: "prime-agent.exe".into(),
            provider: None,
            model: None,
            timeout: std::time::Duration::from_secs(60),
            extra_args: Vec::new(),
        },
    )));
    reg
}

/// TC-13: the step-card title of each example is in the user's language (here Chinese): it has
/// a character outside ASCII. Titles made of the arguments only (a label, a path) are allowlisted.
fn untranslated_titles(tool: &dyn Tool) -> Vec<Violation> {
    let Ok(examples) = examples_of(tool.description()) else {
        return Vec::new();
    };
    examples
        .iter()
        .enumerate()
        .filter(|(_, e)| tool.title(e).is_ascii())
        .map(|(i, e)| Violation {
            rule: "TC-13",
            tool: tool.name().to_owned(),
            key: format!("title{}-untranslated", i + 1),
            detail: format!(
                "the title of example {} is not translated: {}",
                i + 1,
                tool.title(e)
            ),
        })
        .collect()
}

#[test]
fn every_tool_keeps_the_contract_or_is_a_known_exception() {
    oa_i18n::use_builtin_globally("zh-CN");
    let reg = registry();
    let mut found = Vec::new();
    for tool in reg.iter() {
        found.extend(check_tool(tool.as_ref()));
        found.extend(untranslated_titles(tool.as_ref()));
    }
    found.sort();
    for v in &found {
        println!("{}  # {}", v.entry(), v.detail);
    }
    if let Err(problems) = ratchet(&found, include_str!("contract_allowlist.txt")) {
        panic!("the tool contract changed:\n{problems}");
    }
}

#[test]
fn the_registry_offers_the_new_tools_where_they_belong() {
    let reg = registry();
    let word = reg.names(Some(oa_core::AppKind::Word));
    for name in [
        "document.capabilities",
        "office.invoke",
        "office.describe",
        "document.edit",
    ] {
        assert!(word.contains(&name), "{name} for Word: {word:?}");
    }
    let none = reg.names(None);
    assert!(none.contains(&"document.capabilities"));
    assert!(
        !none.contains(&"office.invoke"),
        "no object model without an Office document"
    );
}

#[test]
fn every_tool_with_required_fields_names_them_when_they_are_missing() {
    let reg = registry();
    for tool in reg.iter() {
        let schema = tool.schema();
        let required: Vec<&str> = schema["required"]
            .as_array()
            .map(|r| r.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default();
        if required.is_empty() {
            continue;
        }
        let e = tool
            .check(&serde_json::json!({}))
            .expect_err(&format!("{}: {{}} lacks {required:?}", tool.name()))
            .to_string();
        assert!(
            required.iter().any(|f| e.contains(f)),
            "{}: the error should name a missing field: {e}",
            tool.name()
        );
    }
}
