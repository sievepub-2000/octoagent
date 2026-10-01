//! Headless end-to-end check of the agent chain: real model (settings default profile + key from
//! the credential store) → agent loop → document tools → live Office through COM.
//!
//!     cargo run -p octoagent --example agent_smoke -- "帮我新建一个 word 文件，标题是历史漫谈" "帮我生成一个目录"
//!
//! Background mode (§11.3, hidden Office instances, files into a folder):
//!
//!     $env:OA_SMOKE_MODE='background'; $env:OA_SMOKE_OUT='D:\tmp\out'; cargo run -p octoagent --example agent_smoke -- "..."
//!
//! Every argument is one user message, sent in order in the same conversation (so later messages
//! work on the document earlier ones created). Approvals are answered "allow once"; tool steps and
//! the answer are printed.
//!
//! `OA_SMOKE_SWITCH=1` uses the app's real Office plugins and, after the messages, switches the work
//! mode in place and back (K2): hidden instances must quit when leaving background mode, and
//! `workflow.submit` must exist only in background mode.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::sync::Arc;

use oa_office::kernel_plugin::{OfficeDriverPlugin, OfficeMode, OpenedDriver};
use octoagent::agent_host::{AgentHost, HostOptions, UiMsg, agent_config, chat_profile, model_config};

fn main() -> anyhow::Result<()> {
    // Logs go to stderr (and a temp folder); `RUST_LOG` picks what is shown.
    let _log = oa_telemetry::init(&oa_telemetry::LogConfig {
        logs_dir: std::env::temp_dir().join("octoagent-smoke-logs"),
        level: "warn".into(),
        diagnostic: false,
        also_stderr: true,
        retain_days: 1,
        file_prefix: "octoagent-smoke".into(),
        operations: false,
    })?;
    let mut prompts: Vec<String> = std::env::args().skip(1).collect();
    if prompts.is_empty() {
        prompts.push("帮我新建一个 word 文件，标题是历史漫谈，并写一段三句话的简介".into());
    }
    let mut settings = oa_core::settings::Settings::default();
    // OA_SMOKE_RESEARCH=you@example.com turns scholarly search on with that contact address.
    if let Ok(email) = std::env::var("OA_SMOKE_RESEARCH") {
        settings.research.enabled = true;
        settings.research.email = Some(email);
    }
    let background = std::env::var("OA_SMOKE_MODE").is_ok_and(|m| m == "background");
    let switch = std::env::var_os("OA_SMOKE_SWITCH").is_some();
    let timeout_ms = settings.office.com_timeout_s * 1000;
    let (mode, driver) = if background {
        (
            oa_agent::WorkMode::Background,
            Arc::new(oa_office_com::ComDriver::background(timeout_ms)),
        )
    } else {
        (
            oa_agent::WorkMode::Foreground,
            Arc::new(oa_office_com::ComDriver::new(timeout_ms, false)),
        )
    };
    // The driver is released here (quit below), not by the plugin, so nothing outlives the process.
    let quit = Arc::clone(&driver);
    let office_mode = if background {
        OfficeMode::Background
    } else {
        OfficeMode::Foreground
    };
    let startup_model = chat_profile(&settings.llm).map(|p| {
        let key = oa_config::Secrets::get(&oa_config::Secrets::llm_account(&p.id))
            .ok()
            .flatten();
        model_config(p, &settings.llm, key)
    });
    let output_dir = std::env::var_os("OA_SMOKE_OUT").map_or_else(
        || std::env::temp_dir().join("octoagent-smoke"),
        std::path::PathBuf::from,
    );
    println!("mode={mode:?} output_dir={}", output_dir.display());
    let host = AgentHost::new(HostOptions {
        mode,
        office: Some(if switch {
            Arc::new(move |m| match m {
                oa_agent::WorkMode::Foreground => {
                    oa_office_com::plugin::foreground(timeout_ms, false, settings.office.excel_snapshot_limit)
                }
                oa_agent::WorkMode::Background => {
                    oa_office_com::plugin::background(timeout_ms, settings.office.excel_snapshot_limit)
                }
            })
        } else {
            Arc::new(move |_| {
                let driver = Arc::clone(&driver);
                OfficeDriverPlugin::new(office_mode, move || {
                    Ok(OpenedDriver::new(
                        Arc::clone(&driver) as Arc<dyn oa_office::OfficeDriver>
                    ))
                })
            })
        }),
        output_dir,
        concurrency: 2,
        budget: oa_workflow::Budget::default(),
        allowed_dirs: Vec::new(),
        skills: std::sync::Arc::new(Vec::new()),
        mcp: Vec::new(),
        cli: Vec::new(),
        prime: None,
        upkeep_elsewhere: false,
        kb: None,
        kb_search: None,
        research: octoagent::agent_host::research_client(&settings),
        diagrams: None,
        images: None,
        hooks: None,
        model: startup_model,
        // OA_SMOKE_MEMORY=<folder> keeps long-term memory (memory.db) there across runs.
        memory: std::env::var_os("OA_SMOKE_MEMORY").and_then(|dir| {
            let dir = std::path::PathBuf::from(dir);
            octoagent::memory::memory_config(&settings)
                .map(|config| oa_memory::MemoryPlugin::new(dir.join("memory.db"), config, None, None))
        }),
        browser: None,
        desktop: false,
        app_tools: Vec::new(),
        app_skills: Vec::new(),
    })?;

    // The prompts run in a closure so a failing step still reaches the clean-up below: the hidden
    // Office instances are only quit by `shutdown`, and leaked ones would poison later runs.
    let outcome = (|| -> anyhow::Result<()> {
        for prompt in prompts {
            println!("\n==================== USER: {prompt}");
            let llm = &settings.llm;
            let profile = chat_profile(llm).ok_or_else(|| anyhow::anyhow!("no profile"))?;
            let key = oa_config::Secrets::get(&oa_config::Secrets::llm_account(&profile.id))?;
            let config = model_config(profile, llm, key);
            host.set_job_model(config.clone());
            let model = oa_llm::client(config)?;
            let today = time::OffsetDateTime::now_utc();
            let doc = host.document();
            let input = oa_agent::engine::TaskInput {
                text: prompt,
                images_png: Vec::new(),
                app: doc.as_ref().map(|d| d.app),
                doc_label: doc.as_ref().map(|d| d.label.clone()),
                doc_summary: None,
                scope: doc.as_ref().map_or_else(|| "smoke".into(), |d| d.label.clone()),
                today: format!(
                    "{:04}-{:02}-{:02}",
                    today.year(),
                    u8::from(today.month()),
                    today.day()
                ),
                year: today.year(),
            };
            host.send(model, agent_config(&settings.agent, "zh-CN"), input)
                .ok_or_else(|| anyhow::anyhow!("busy"))?;
            run_until_ended(&host)?;
        }
        if switch {
            check_mode_switch(&host)?;
        }
        Ok(())
    })();
    host.shutdown();
    // Quit the hidden instances here, not on a detached thread: the process is about to exit.
    quit.shutdown();
    outcome
}

fn run_until_ended(host: &AgentHost) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    loop {
        while let Some(msg) = host.try_recv() {
            match msg {
                UiMsg::Agent {
                    event: oa_agent::AgentEvent::Text(t),
                    ..
                } => print!("{t}"),
                UiMsg::Agent {
                    event: oa_agent::AgentEvent::Usage { .. } | oa_agent::AgentEvent::Finished { .. },
                    ..
                } => {}
                UiMsg::Agent {
                    event:
                        oa_agent::AgentEvent::ApprovalNeeded {
                            request_id,
                            title,
                            detail,
                            ..
                        },
                    ..
                } => {
                    println!("\n[approval #{request_id}] {title} :: {detail} -> allow once");
                    host.resolve_approval(request_id, oa_core::bus::ApprovalDecision::AllowOnce);
                }
                UiMsg::Agent {
                    event: oa_agent::AgentEvent::ToolStarted { tool, title, .. },
                    ..
                } => {
                    println!("\n[tool] {tool} · {title}");
                }
                UiMsg::Agent {
                    event: oa_agent::AgentEvent::ToolFinished { ok, summary, .. },
                    ..
                } => {
                    println!("[{}] {summary}", if ok { "ok" } else { "FAIL" });
                }
                UiMsg::Agent { event, .. } => println!("\n[event] {event:?}"),
                UiMsg::Ended { result, .. } => {
                    println!(
                        "\n[ended after {:.1}s] ok={} reason={:?} steps={} · document={:?}",
                        started.elapsed().as_secs_f32(),
                        result.ok,
                        result.reason,
                        result.steps,
                        host.document().map(|d| d.label)
                    );
                    return Ok(());
                }
                UiMsg::Workflow(ev) => {
                    use oa_workflow::WorkflowEvent as E;
                    match ev {
                        E::Started { title, jobs, .. } => println!("\n[batch] {title}: {} jobs", jobs.len()),
                        E::JobStep { title, .. } => println!("  [job step] {title}"),
                        E::Agent {
                            event:
                                oa_agent::AgentEvent::ApprovalNeeded {
                                    request_id,
                                    title,
                                    detail,
                                    ..
                                },
                            ..
                        } => {
                            println!("  [job approval #{request_id}] {title} :: {detail} -> allow once");
                            host.resolve_approval(request_id, oa_core::bus::ApprovalDecision::AllowOnce);
                        }
                        E::Agent {
                            event: oa_agent::AgentEvent::ToolFinished { ok, summary, .. },
                            ..
                        } => {
                            println!("  [job {}] {summary}", if ok { "ok" } else { "FAIL" });
                        }
                        E::JobFinished { outcome, .. } => println!("  [job] {outcome:?}"),
                        E::BudgetExceeded { kind, limit, .. } => println!("  [budget] {kind:?} limit {limit} reached"),
                        E::Finished {
                            done,
                            failed,
                            cancelled,
                            ..
                        } => {
                            println!("[batch done] done={done} failed={failed} cancelled={cancelled}");
                        }
                        E::JobStarted { .. } | E::Agent { .. } => {}
                    }
                }
                other => println!("\n[ui] {other:?}"),
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
        if started.elapsed().as_secs() > 600 {
            host.stop();
            anyhow::bail!("timed out");
        }
    }
}

/// Hidden Word instances started through automation (ours; the user's Word has no `/Automation`).
fn automation_words() -> usize {
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "@(Get-CimInstance Win32_Process -Filter \"name='WINWORD.EXE'\" | Where-Object CommandLine -like '*/Automation*').Count",
        ])
        .output();
    out.ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
        .unwrap_or(usize::MAX)
}

/// Switch the running agent's mode in place and back, checking what each mode must offer.
fn check_mode_switch(host: &AgentHost) -> anyhow::Result<()> {
    let batch = |h: &AgentHost| h.tool_names().contains(&"workflow.submit");
    // Word takes a moment to exit after `Quit`; wait for it rather than for a fixed time.
    let settle = || {
        let started = std::time::Instant::now();
        while automation_words() > 0 && started.elapsed() < std::time::Duration::from_secs(40) {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        println!(
            "[switch] hidden Word gone after {:.1}s",
            started.elapsed().as_secs_f32()
        );
    };
    println!(
        "\n[switch] start: mode={:?} workflow.submit={} hidden Word={}",
        host.mode(),
        batch(host),
        automation_words()
    );
    host.switch_mode(oa_agent::WorkMode::Foreground)?;
    settle();
    let (fg_batch, fg_words) = (batch(host), automation_words());
    println!("[switch] foreground: workflow.submit={fg_batch} hidden Word={fg_words}");
    host.switch_mode(oa_agent::WorkMode::Background)?;
    let bg_batch = batch(host);
    println!("[switch] background again: workflow.submit={bg_batch}");
    let ok = !fg_batch && fg_words == 0 && bg_batch;
    println!("[switch] {}", if ok { "PASS" } else { "FAIL" });
    anyhow::ensure!(ok, "mode switch check failed");
    Ok(())
}
