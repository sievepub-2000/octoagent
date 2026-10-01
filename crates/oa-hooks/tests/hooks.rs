use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use oa_hooks::{
    AfterToolCall, BeforeToolCall, Check, HookError, RISK_NAMES, RulesPlugin, SessionStarted, Verdict,
    after_tool, before_tool, on_before_tool, rules_schema,
};
use oa_kernel::{FnPlugin, Kernel, KernelStats};

const RULES: &str = r#"
schema_version = 1

[[rules]]
name = "macro files"
event = "before_tool"
tools = ["document.save", "file.*"]
arg = { key = "path", contains = ".docm" }
action = "ask"
message = "macro file"

[[rules]]
name = "no deleting"
event = "before_tool"
risks = ["destructive"]
action = "deny"
message = "deleting is disabled"

[[rules]]
name = "failed writes"
event = "after_tool"
tools = ["file.*"]
ok = false
action = "note"
message = "check the folder is allowed"

[[rules]]
name = "any save"
event = "after_tool"
risks = ["save_file"]
action = "note"
message = "verify the saved file"
"#;

fn before(tool: &str, risk: &str, args: serde_json::Value) -> BeforeToolCall {
    BeforeToolCall {
        tool: tool.into(),
        risk: risk.into(),
        args,
    }
}

fn after(tool: &str, risk: &str, ok: bool) -> AfterToolCall {
    AfterToolCall {
        tool: tool.into(),
        risk: risk.into(),
        args: serde_json::json!({}),
        ok,
    }
}

#[test]
fn risk_names_match_the_agent() {
    use oa_agent::Risk;
    let all = [
        Risk::Read,
        Risk::EditDoc,
        Risk::SaveFile,
        Risk::FileSystem,
        Risk::Network,
        Risk::External,
        Risk::Destructive,
    ];
    let names: Vec<String> = all
        .iter()
        .map(|r| serde_json::to_value(r).unwrap().as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, RISK_NAMES);
}

#[test]
fn rules_ask_deny_and_pass() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    let plugin = RulesPlugin::from_toml("test", RULES).unwrap();
    assert_eq!(plugin.len(), 4);
    ctx.plugin(plugin).unwrap();

    let docm = serde_json::json!({ "path": "D:/Report.DOCM" });
    assert_eq!(
        before_tool(&ctx, &before("document.save", "save_file", docm.clone())),
        Verdict::Ask(vec!["macro file".into()])
    );
    assert_eq!(
        before_tool(&ctx, &before("file.write", "file_system", docm.clone())),
        Verdict::Ask(vec!["macro file".into()])
    );
    assert_eq!(
        before_tool(
            &ctx,
            &before(
                "document.save",
                "save_file",
                serde_json::json!({ "path": "a.docx" })
            )
        ),
        Verdict::Allow
    );
    assert_eq!(
        before_tool(&ctx, &before("document.read", "read", docm)),
        Verdict::Allow
    );
    assert_eq!(
        before_tool(
            &ctx,
            &before(
                "file.delete",
                "destructive",
                serde_json::json!({ "path": "x.docm" })
            )
        ),
        Verdict::Deny(vec!["deleting is disabled".into()])
    );
}

#[test]
fn after_rules_filter_on_outcome() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    ctx.plugin(RulesPlugin::from_toml("test", RULES).unwrap())
        .unwrap();
    assert_eq!(
        after_tool(&ctx, &after("file.write", "file_system", false)),
        ["check the folder is allowed"]
    );
    assert!(after_tool(&ctx, &after("file.write", "file_system", true)).is_empty());
    assert_eq!(
        after_tool(&ctx, &after("document.save", "save_file", true)),
        ["verify the saved file"]
    );
}

#[test]
fn deny_from_any_plugin_wins_and_unloading_removes_its_hooks() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    ctx.plugin(RulesPlugin::from_toml("test", RULES).unwrap())
        .unwrap();
    let guard = ctx
        .plugin(FnPlugin::new("read-only mode", |ctx| {
            on_before_tool(ctx, |call| {
                (call.risk != "read").then(|| Check::Deny("read-only mode".into()))
            })?;
            Ok(())
        }))
        .unwrap();
    let call = before(
        "document.save",
        "save_file",
        serde_json::json!({ "path": "a.docm" }),
    );
    assert_eq!(
        before_tool(&ctx, &call),
        Verdict::Deny(vec!["read-only mode".into()])
    );
    guard.dispose();
    assert_eq!(before_tool(&ctx, &call), Verdict::Ask(vec!["macro file".into()]));
    kernel.shutdown();
    assert_eq!(kernel.stats(), KernelStats::default());
}

#[test]
fn without_hooks_everything_is_allowed() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    assert_eq!(
        before_tool(&ctx, &before("file.delete", "destructive", serde_json::json!({}))),
        Verdict::Allow
    );
    assert!(after_tool(&ctx, &after("file.write", "file_system", false)).is_empty());
}

#[test]
fn session_events_reach_listeners() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    let started = Arc::new(AtomicUsize::new(0));
    let s = started.clone();
    ctx.plugin(FnPlugin::new("summaries", move |ctx| {
        let s = s.clone();
        ctx.on::<SessionStarted>(move |_| {
            s.fetch_add(1, Ordering::SeqCst);
        })?;
        Ok(())
    }))
    .unwrap();
    ctx.emit(&SessionStarted { session: "s1".into() });
    assert_eq!(started.load(Ordering::SeqCst), 1);
}

fn rule(body: &str) -> String {
    format!("schema_version = 1\n[[rules]]\nname = \"r\"\n{body}\n")
}

#[test]
fn invalid_files_are_rejected_whole() {
    let load_err = |text: &str| -> HookError { RulesPlugin::from_toml("bad", text).err().unwrap() };
    assert_eq!(load_err("schema_version = ").code(), "OA-AGENT-0201");
    assert_eq!(load_err("schema_version = 1\nextra = 2").code(), "OA-AGENT-0201");
    assert_eq!(load_err("schema_version = 2").code(), "OA-AGENT-0202");

    let cases = [
        (
            "event = \"before_tool\"\naction = \"note\"\nmessage = \"m\"",
            "cannot be used",
        ),
        (
            "event = \"after_tool\"\naction = \"deny\"\nmessage = \"m\"",
            "cannot be used",
        ),
        (
            "event = \"before_tool\"\nok = true\naction = \"ask\"\nmessage = \"m\"",
            "only applies",
        ),
        (
            "event = \"before_tool\"\nrisks = [\"dangerous\"]\naction = \"ask\"\nmessage = \"m\"",
            "unknown risk",
        ),
        (
            "event = \"before_tool\"\ntools = [\" \"]\naction = \"ask\"\nmessage = \"m\"",
            "empty tool",
        ),
        (
            "event = \"before_tool\"\naction = \"ask\"\nmessage = \"\"",
            "empty message",
        ),
    ];
    for (body, expected) in cases {
        let err = load_err(&rule(body));
        assert_eq!(err.code(), "OA-AGENT-0203", "{body}");
        assert!(err.to_string().contains(expected), "{body}: {err}");
    }
    assert_eq!(
        load_err(&rule("event = \"sometime\"\naction = \"ask\"\nmessage = \"m\"")).code(),
        "OA-AGENT-0201"
    );
}

#[test]
fn an_empty_file_loads_with_no_rules() {
    assert!(
        RulesPlugin::from_toml("empty", "schema_version = 1")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn schema_describes_the_file() {
    let schema = rules_schema().to_string();
    for field in ["schema_version", "rules", "before_tool", "contains"] {
        assert!(schema.contains(field), "{field} missing from schema");
    }
}

#[test]
fn a_folder_of_rules_files_loads_the_good_ones_and_reports_the_bad_one() {
    let good = "schema_version = 1\n[[rules]]\nname = \"no-delete\"\nevent = \"before_tool\"\ntools = [\"file.delete\"]\naction = \"deny\"\nmessage = \"no\"\n".to_owned();
    let other = "schema_version = 1\n[[rules]]\nname = \"ask-save\"\nevent = \"before_tool\"\ntools = [\"document.save\"]\naction = \"ask\"\nmessage = \"check\"\n".to_owned();
    let files = vec![
        ("a.toml".to_owned(), good),
        ("broken.toml".to_owned(), "[[[".to_owned()),
        ("b.toml".to_owned(), other),
    ];
    let (plugin, problems) = oa_hooks::RulesPlugin::from_files("extensions", &files);
    assert_eq!(plugin.len(), 2);
    assert_eq!(problems.len(), 1);
    assert!(problems[0].starts_with("broken.toml"), "{problems:?}");
}
