//! A real CLI-Anything harness on PATH, found, imported and run through `cli.run`'s code path.
//!
//! `pip install "git+https://github.com/HKUDS/CLI-Anything.git#subdirectory=mermaid/agent-harness"`
//! (into a venv whose `Scripts` folder is on PATH, or named in `OA_CLIA_PATH`), then
//! `cargo test -p oa-tools --test cli_anything_live -- --ignored --nocapture`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use oa_tools::cli_anything;

#[test]
#[ignore = "needs the CLI-Anything mermaid harness installed"]
fn mermaid_harness_runs_through_cli_run() {
    let path = std::env::var_os("OA_CLIA_PATH")
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let harnesses = cli_anything::find_on_path(&path);
    println!("found: {harnesses:#?}");
    let h = harnesses
        .iter()
        .find(|h| h.software == "mermaid")
        .expect("cli-anything-mermaid on the path");
    assert!(h.skill.is_some(), "the installed SKILL.md is found");

    let tmp = std::env::temp_dir().join(format!("oa-clia-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let (tools, skills) = (tmp.join("tools"), tmp.join("skills"));
    cli_anything::import(h, &tools, &skills).expect("import");
    let (specs, problems) = oa_tools::cli::tools_in(&tools, &[]);
    assert!(problems.is_empty(), "{problems:?}");
    let skill = oa_tools::skills::skills_in(&skills, "user");
    println!("skill: {} — {}", skill[0].name, skill[0].description);

    let project = tmp.join("项目 1.json");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let args = serde_json::json!({"args": ["project", "new", "-o", project.to_string_lossy()]});
    let (code, out, err) = rt.block_on(oa_tools::cli::run(&specs[0], &args)).expect("run");
    println!("exit {code}\n{out}\n{err}");
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).expect("--json output");
    assert_eq!(v["action"], "new_project");
    assert!(project.is_file(), "the harness wrote the project");

    let args = serde_json::json!({"args": ["--project", project.to_string_lossy(), "diagram", "show"]});
    let (code, out, _) = rt.block_on(oa_tools::cli::run(&specs[0], &args)).expect("run");
    println!("exit {code}\n{out}");
    assert_eq!(code, 0);
    serde_json::from_str::<serde_json::Value>(&out).expect("--json output");
    let _ = std::fs::remove_dir_all(&tmp);
}
