//! Real-machine check of the background Office driver (design §11.3): hidden instances produce
//! files without any window appearing and without touching the foreground.
//!
//!     cargo run -p oa-office-com --example bg_office -- <output dir>
#![allow(clippy::print_stdout, clippy::print_stderr)]

#[cfg(not(windows))]
fn main() {
    eprintln!("bg_office drives Microsoft Office through COM and runs on Windows only");
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    imp::main()
}

#[cfg(windows)]
mod imp {

    use oa_office::{
        EditOp, InsertAt, OfficeDriver, OfficeRequest, OfficeResponse, SaveTarget, Target, WriteMode,
    };

    #[allow(unsafe_code)]
    fn foreground() -> String {
        // SAFETY: GetForegroundWindow has no preconditions.
        let h = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        format!("{:?}", h.0)
    }

    /// Process ids of running WINWORD.EXE / EXCEL.EXE.
    fn office_pids() -> Vec<u32> {
        let mut pids = Vec::new();
        for image in ["WINWORD.EXE", "EXCEL.EXE"] {
            let Ok(out) = std::process::Command::new("tasklist")
                .args(["/FO", "CSV", "/NH", "/FI", &format!("IMAGENAME eq {image}")])
                .output()
            else {
                continue;
            };
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let fields: Vec<&str> = line.split("\",\"").collect();
                if fields.len() > 1 {
                    if let Ok(pid) = fields[1].trim_matches('"').parse() {
                        pids.push(pid);
                    }
                }
            }
        }
        pids
    }

    pub(crate) fn main() -> Result<(), Box<dyn std::error::Error>> {
        let out = std::path::PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".tmp/bg-out".into()));
        std::fs::create_dir_all(&out)?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let driver = oa_office_com::ComDriver::background(15_000);
        let before = office_pids();
        let fg0 = foreground();
        println!("foreground before: {fg0}");
        let t = std::time::Instant::now();
        rt.block_on(async {
            for (kind, name, ops) in [
                (
                    oa_core::DocKind::Word,
                    "后台测试.docx",
                    vec![EditOp::WriteText {
                        target: Target::Document,
                        at: InsertAt::End,
                        text: "后台模式生成的文档\n第二段：没有窗口，也不抢焦点。".into(),
                        style: None,
                        format: None,
                    }],
                ),
                (
                    oa_core::DocKind::Excel,
                    "后台测试.xlsx",
                    vec![
                        EditOp::WriteRange {
                            sheet: None,
                            top_left: "A1".into(),
                            values: vec![
                                vec!["季度".into(), "销售额".into()],
                                vec!["Q1".into(), 120.into()],
                                vec!["Q2".into(), 150.into()],
                            ],
                        },
                        EditOp::SetFormula {
                            sheet: None,
                            address: "B4".into(),
                            formula: "=SUM(B2:B3)".into(),
                            fill_to: None,
                            array: false,
                            r1c1: false,
                        },
                    ],
                ),
            ] {
                let created = driver
                    .submit(OfficeRequest::Create {
                        kind,
                        template: None,
                        visible: false,
                    })
                    .await;
                let Ok(Ok(OfficeResponse::Created { session, window, .. })) = created else {
                    println!("{kind:?}: create failed: {created:?}");
                    continue;
                };
                println!(
                    "{kind:?}: created session {session:?}, window reported: {}",
                    window.is_some()
                );
                let applied = driver
                    .submit(OfficeRequest::Apply {
                        session,
                        ops,
                        mode: WriteMode::Instant,
                        label: "bg".into(),
                        control: oa_office::RunControl::new(),
                        progress: std::sync::Arc::new(|_| {}),
                    })
                    .await;
                println!(
                    "{kind:?}: apply -> {:?}",
                    applied.map(|r| r.map(|x| format!("{x:?}").chars().take(120).collect::<String>()))
                );
                let path = out.join(name).display().to_string();
                let saved = driver
                    .submit(OfficeRequest::Save {
                        session,
                        target: SaveTarget::SaveAs { path: path.clone() },
                    })
                    .await;
                println!("{kind:?}: save -> {:?}", saved.map(|r| r.map(|_| ())));
                let read = driver
                    .submit(OfficeRequest::Read {
                        session,
                        query: oa_office::ReadQuery::Summary,
                    })
                    .await;
                if let Ok(Ok(OfficeResponse::Read(r))) = read {
                    let s = r.data.to_string();
                    println!(
                        "{kind:?}: read back {} chars: {}",
                        s.len(),
                        s.chars().take(160).collect::<String>()
                    );
                }
                let closed = driver.submit(OfficeRequest::Close { session, save: false }).await;
                println!(
                    "{kind:?}: close -> {:?}; file exists: {}",
                    closed.map(|r| r.is_ok()),
                    std::path::Path::new(&path).exists()
                );
                println!("foreground now: {}", foreground());
            }
        });
        driver.shutdown();
        // Did Quit really end the hidden instances we started? Poll only our own process ids.
        let ours: Vec<u32> = office_pids()
            .into_iter()
            .filter(|p| !before.contains(p))
            .collect();
        println!("hidden instances started by this run: {ours:?}");
        for i in 0..20 {
            let alive: Vec<u32> = office_pids().into_iter().filter(|p| ours.contains(p)).collect();
            if alive.is_empty() {
                println!("hidden instances gone {i} s after shutdown");
                break;
            }
            if i == 19 {
                println!("hidden instances STILL running 20 s after shutdown: {alive:?}");
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
        let fg1 = foreground();
        println!(
            "foreground after: {fg1} (unchanged: {}) · {:.1}s",
            fg0 == fg1,
            t.elapsed().as_secs_f32()
        );
        Ok(())
    }
}
