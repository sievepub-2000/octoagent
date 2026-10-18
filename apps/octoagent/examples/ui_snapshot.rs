//! Pictures of Manage without a screen (2026-10-04): renders the panel with the software renderer
//! and saves one PNG per state, in Chinese, with sample data — for checking the layout when the
//! desktop cannot be captured (locked, remote, CI).
//!
//!     cargo run -p octoagent --example ui_snapshot -- <out dir> [theme id]
//!
//! States: the Manage home, the home scrolled to its end, Skills, Office programs, Background
//! services, and the knowledge base opened from Manage (its back arrow leads to Manage).
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use oa_i18n::I18n;
use octoagent::bridge::manage::{Counts, Service, home_entries, service_rows};
use octoagent::i18n::Tr;
use slint::{ComponentHandle, ModelRc, VecModel};

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(rows)))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let out = PathBuf::from(args.next().unwrap_or_else(|| "ui-snapshot".into()));
    let theme = args.next().unwrap_or_else(|| "solid-light".into());
    std::fs::create_dir_all(&out)?;
    slint::BackendSelector::new()
        .renderer_name("software".into())
        .select()?;

    let app = oa_ui::AppWindow::new()?;
    let i18n = Arc::new(I18n::new(std::env::temp_dir().join("oa-snapshot-languages")));
    i18n.set_locale("zh-CN")?;
    let tr = Tr(Arc::clone(&i18n));
    oa_ui::i18n::bind_global(&app.global::<oa_ui::I18n>(), Rc::new(Tr(Arc::clone(&i18n))));
    let themes = oa_theme::ThemeRegistry::new(std::env::temp_dir().join("oa-snapshot-themes"));
    let resolved = themes.resolve(&theme, 0, true)?;
    oa_ui::theme::apply(&app, &resolved, &oa_ui::theme::ApplyOptions::default());
    app.window().set_size(slint::LogicalSize::new(600.0, 760.0));

    // Sample data, as a set-up with WeKnora and the embedding model would show it.
    let vm = app.global::<oa_ui::ManageVM>();
    let counts = Counts {
        attachments: 1,
        kb_pages: Some(3),
        memory: Some((12, 2)),
        templates: 2,
        skills: (5, 6),
        plugins: (1, 1),
        servers: (1, 1),
        tools: (0, 0),
        apps: (5, 6),
        hooks: (1, 1),
        services: Some((2, 2)),
        services_declared: 2,
    };
    vm.set_entries(model(home_entries(&counts, &tr)));
    #[cfg(windows)]
    {
        use oa_office_com::apps::ExtApp;
        vm.set_office_apps(model(octoagent::bridge::manage::app_rows(
            &ExtApp::ALL,
            &["project".to_owned()],
            &tr,
        )));
    }
    let services = vec![
        Service {
            id: "embedding".into(),
            name: "embedding".into(),
            description: "bge-m3 embeddings at http://127.0.0.1:8090/v1 (llama.cpp server)".into(),
            health: Some("http://127.0.0.1:8090/health".into()),
            enabled: true,
            on_demand: false,
        },
        Service {
            id: "weknora".into(),
            name: "weknora".into(),
            description: "WeKnora knowledge base at http://127.0.0.1:8080 (MCP: /mcp/<endpoint>)".into(),
            health: Some("http://127.0.0.1:8080/health".into()),
            enabled: true,
            on_demand: true,
        },
    ];
    vm.set_services(model(service_rows(&services, &[Some(true), Some(false)], &tr)));
    vm.set_skills(model(
        ["pdf", "docx", "pptx", "xlsx", "brand-guidelines", "meeting-notes"]
            .iter()
            .enumerate()
            .map(|(i, name)| oa_ui::SkillItem {
                id: (*name).into(),
                name: (*name).into(),
                description: "Sample skill description used for the snapshot.".into(),
                source: if i < 4 {
                    "anthropic-skills".into()
                } else {
                    "user".into()
                },
                license: "".into(),
                enabled: i != 5,
            })
            .collect(),
    ));

    // The states, each one frame after the previous change.
    type Step = Box<dyn Fn(&oa_ui::AppWindow)>;
    let steps: Vec<(&str, Step)> = vec![
        (
            "1-home",
            Box::new(|a| {
                a.global::<oa_ui::ManageVM>().set_tab("".into());
                a.global::<oa_ui::Nav>().invoke_go("manage".into());
            }),
        ),
        (
            "2-skills",
            Box::new(|a| a.global::<oa_ui::ManageVM>().set_tab("skills".into())),
        ),
        (
            "3-office-programs",
            Box::new(|a| a.global::<oa_ui::ManageVM>().set_tab("apps".into())),
        ),
        (
            "4-background-services",
            Box::new(|a| a.global::<oa_ui::ManageVM>().set_tab("services".into())),
        ),
        (
            "5-kb-from-manage",
            Box::new(|a| {
                a.global::<oa_ui::ManageVM>().set_tab("".into());
                a.global::<oa_ui::Nav>()
                    .invoke_open_from("kb".into(), "manage".into());
            }),
        ),
    ];
    app.show()?;
    let weak = app.as_weak();
    let index = Rc::new(std::cell::Cell::new(0usize));
    let timer = slint::Timer::default();
    let out2 = out.clone();
    timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(400),
        move || {
            let Some(a) = weak.upgrade() else { return };
            let i = index.get();
            // Odd ticks change the state, even ticks capture it (one frame later).
            let step = i / 2;
            if step >= steps.len() {
                let _ = slint::quit_event_loop();
                return;
            }
            if i % 2 == 0 {
                (steps[step].1)(&a);
            } else {
                match a.window().take_snapshot() {
                    Ok(buffer) => {
                        let path = out2.join(format!("{}.png", steps[step].0));
                        match image::RgbaImage::from_raw(
                            buffer.width(),
                            buffer.height(),
                            buffer.as_bytes().to_vec(),
                        ) {
                            Some(img) => match img.save(&path) {
                                Ok(()) => println!("{}", path.display()),
                                Err(e) => eprintln!("{}: {e}", path.display()),
                            },
                            None => eprintln!("snapshot buffer has an unexpected size"),
                        }
                    }
                    Err(e) => eprintln!("snapshot failed: {e}"),
                }
            }
            index.set(i + 1);
        },
    );
    slint::run_event_loop()?;
    Ok(())
}
