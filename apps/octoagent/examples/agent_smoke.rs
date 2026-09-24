//! Headless end-to-end check of the agent chain: real model (settings default profile + key from
//! the credential store) → agent loop → document tools → live Office through COM.
//!
//!     cargo run -p octoagent --example agent_smoke -- "帮我新建一个 word 文件，标题是历史漫谈" "帮我生成一个目录"
//!
//! Every argument is one user message, sent in order in the same conversation (so later messages
//! work on the document earlier ones created). Approvals are answered "allow once"; tool steps and
//! the answer are printed.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::sync::Arc;

use octoagent::agent_host::{AgentHost, UiMsg, agent_config, chat_profile, model_config};

fn main() -> anyhow::Result<()> {
    let mut prompts: Vec<String> = std::env::args().skip(1).collect();
    if prompts.is_empty() {
        prompts.push("帮我新建一个 word 文件，标题是历史漫谈，并写一段三句话的简介".into());
    }
    let settings = oa_core::settings::Settings::default();
    let office: Option<Arc<dyn oa_office::OfficeDriver>> =
        Some(Arc::new(oa_office_com::ComDriver::new(settings.office.com_timeout_s * 1000, false)));
    let host = AgentHost::new(office)?;

    for prompt in prompts {
        println!("\n==================== USER: {prompt}");
        let llm = &settings.llm;
        let profile = chat_profile(llm).ok_or_else(|| anyhow::anyhow!("no profile"))?;
        let key = oa_config::Secrets::get(&oa_config::Secrets::llm_account(&profile.id))?;
        let model = oa_llm::client(model_config(profile, llm, key))?;
        let today = time::OffsetDateTime::now_utc();
        let doc = host.document();
        let input = oa_agent::engine::TaskInput {
            text: prompt,
            images_png: Vec::new(),
            app: doc.as_ref().map(|d| d.app),
            doc_label: doc.as_ref().map(|d| d.label.clone()),
            doc_summary: None,
            scope: doc.as_ref().map_or_else(|| "smoke".into(), |d| d.label.clone()),
            today: format!("{:04}-{:02}-{:02}", today.year(), u8::from(today.month()), today.day()),
            year: today.year(),
        };
        host.send(model, agent_config(&settings.agent, "zh-CN"), input).ok_or_else(|| anyhow::anyhow!("busy"))?;
        run_until_ended(&host)?;
    }
    Ok(())
}

fn run_until_ended(host: &AgentHost) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    loop {
        while let Some(msg) = host.try_recv() {
            match msg {
                UiMsg::Agent { event: oa_agent::AgentEvent::Text(t), .. } => print!("{t}"),
                UiMsg::Agent { event: oa_agent::AgentEvent::Usage { .. } | oa_agent::AgentEvent::Finished { .. }, .. } => {}
                UiMsg::Agent { event: oa_agent::AgentEvent::ApprovalNeeded { request_id, title, detail, .. }, .. } => {
                    println!("\n[approval #{request_id}] {title} :: {detail} -> allow once");
                    host.resolve_approval(request_id, oa_core::bus::ApprovalDecision::AllowOnce);
                }
                UiMsg::Agent { event: oa_agent::AgentEvent::ToolStarted { tool, title, .. }, .. } => {
                    println!("\n[tool] {tool} · {title}");
                }
                UiMsg::Agent { event: oa_agent::AgentEvent::ToolFinished { ok, summary, .. }, .. } => {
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
