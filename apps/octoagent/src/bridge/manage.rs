//! Manage, the management centre (2026-10-04): the entries of its home and the rows of the two
//! lists that are not extensions folders — the Office programs with their own tools, and the
//! resident guard's background services.
//!
//! The home is a two-level tree grouped by what the user is about: this conversation, knowledge,
//! abilities, safety and background. Each entry says in one line what it holds, so the home also
//! answers "what is set up here" without opening anything.

use std::path::{Path, PathBuf};

#[cfg(windows)]
use oa_office_com::apps::ExtApp;
use oa_ui::i18n::Translator;

/// What the home's one-liners count.
#[derive(Clone, Debug, Default)]
pub struct Counts {
    /// Attachments waiting for the next message.
    pub attachments: usize,
    /// Pages in the knowledge base; `None` when it is switched off.
    pub kb_pages: Option<usize>,
    /// Remembered notes, and notes waiting to be confirmed; `None` when memory is off.
    pub memory: Option<(usize, usize)>,
    pub templates: usize,
    /// (enabled, all) of each kind.
    pub skills: (usize, usize),
    pub plugins: (usize, usize),
    pub servers: (usize, usize),
    pub tools: (usize, usize),
    pub apps: (usize, usize),
    pub hooks: (usize, usize),
    /// (answering, all) background services; `None` until they were checked.
    pub services: Option<(usize, usize)>,
    /// Services declared in `extensions\services`, before they are checked.
    pub services_declared: usize,
}

fn of(tr: &dyn Translator, (on, all): (usize, usize)) -> String {
    if all == 0 {
        return tr.tr("None yet");
    }
    tr.tr("{0} of {1} on")
        .replace("{0}", &on.to_string())
        .replace("{1}", &all.to_string())
}

fn n(tr: &dyn Translator, count: usize) -> String {
    if count == 0 {
        tr.tr("None yet")
    } else {
        tr.tr("{0} in all").replace("{0}", &count.to_string())
    }
}

/// The home: every entry in its group, in order. `caption` is set on the first entry of a group.
pub fn home_entries(c: &Counts, tr: &dyn Translator) -> Vec<oa_ui::ManageEntry> {
    let attachments = if c.attachments == 0 {
        tr.tr("Nothing waiting")
    } else {
        tr.tr("{0} waiting for the next message")
            .replace("{0}", &c.attachments.to_string())
    };
    let kb = match c.kb_pages {
        None => tr.tr("Off"),
        Some(pages) => tr.tr("{0} pages").replace("{0}", &pages.to_string()),
    };
    let (memory, memory_attention) = match c.memory {
        None => (tr.tr("Off"), false),
        Some((kept, 0)) => (tr.tr("{0} notes").replace("{0}", &kept.to_string()), false),
        Some((kept, waiting)) => (
            tr.tr("{0} notes, {1} to confirm")
                .replace("{0}", &kept.to_string())
                .replace("{1}", &waiting.to_string()),
            true,
        ),
    };
    let services = match c.services {
        Some((up, all)) if all > 0 => tr
            .tr("{0} of {1} answering")
            .replace("{0}", &up.to_string())
            .replace("{1}", &all.to_string()),
        _ => n(tr, c.services_declared),
    };
    let services_attention = c.services.is_some_and(|(up, all)| up < all);
    let rows: [(&str, &str, &str, &str, String, bool); 11] = [
        (
            "conversation",
            "attachments",
            "paperclip",
            "Attachments",
            attachments,
            c.attachments > 0,
        ),
        ("knowledge", "kb", "book", "Knowledge base", kb, false),
        (
            "knowledge",
            "memory",
            "user",
            "Long-term memory",
            memory,
            memory_attention,
        ),
        (
            "knowledge",
            "templates",
            "template",
            "Templates",
            n(tr, c.templates),
            false,
        ),
        ("abilities", "skills", "layers", "Skills", of(tr, c.skills), false),
        (
            "abilities",
            "plugins",
            "grid",
            "Plugins",
            of(tr, c.plugins),
            false,
        ),
        (
            "abilities",
            "mcp",
            "link",
            "MCP servers",
            of(tr, c.servers),
            false,
        ),
        (
            "abilities",
            "tools",
            "keyboard",
            "Command-line tools",
            of(tr, c.tools),
            false,
        ),
        (
            "abilities",
            "apps",
            "file",
            "Office programs",
            of(tr, c.apps),
            false,
        ),
        ("safety", "hooks", "shield", "Rules", of(tr, c.hooks), false),
        (
            "safety",
            "services",
            "bot",
            "Background services",
            services,
            services_attention,
        ),
    ];
    let mut out = Vec::new();
    let mut group = "";
    for (g, id, icon, title, detail, attention) in rows {
        let caption = if g == group {
            String::new()
        } else {
            group = g;
            tr.tr(match g {
                "conversation" => "This conversation",
                "knowledge" => "Knowledge",
                "abilities" => "Abilities",
                _ => "Safety and background",
            })
        };
        out.push(oa_ui::ManageEntry {
            id: id.into(),
            caption: caption.into(),
            icon: icon.into(),
            title: tr.tr(title).into(),
            detail: detail.into(),
            attention,
        });
    }
    out
}

/// What each Office program with its own tools is for (shown under its name).
#[cfg(windows)]
fn app_purpose(app: ExtApp, tr: &dyn Translator) -> String {
    tr.tr(match app {
        ExtApp::OneNote => "Notebooks: find, read, create and add to pages",
        ExtApp::Outlook => "Mail, calendar and contacts (classic Outlook); sending always asks",
        ExtApp::Access => "Databases: tables, queries, changes",
        ExtApp::Publisher => "Publications: text, pictures, layout, PDF export",
        ExtApp::Project => "Project plans: tasks and resources",
        ExtApp::Visio => "Drawings: whole diagrams in one step, shapes, connectors, export",
    })
}

/// The Office programs list: every program with a tool set, installed or not.
#[cfg(windows)]
pub fn app_rows(installed: &[ExtApp], disabled: &[String], tr: &dyn Translator) -> Vec<oa_ui::PluginItem> {
    ExtApp::ALL
        .into_iter()
        .map(|app| {
            let here = installed.contains(&app);
            let off = disabled.iter().any(|d| d.eq_ignore_ascii_case(app.key()));
            let tools = app.tool_names().len();
            let detail = if here {
                tr.tr("{0} tools").replace("{0}", &tools.to_string())
            } else {
                tr.tr("Not installed on this computer")
            };
            oa_ui::PluginItem {
                id: app.key().into(),
                name: app.name().into(),
                description: app_purpose(app, tr).into(),
                detail: detail.into(),
                enabled: here && !off,
            }
        })
        .collect()
}

/// One background service as `extensions\services\<folder>\service.toml` declares it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    /// Folder name (the id the guard logs it under when the manifest names none).
    pub id: String,
    pub name: String,
    pub description: String,
    pub health: Option<String>,
    pub enabled: bool,
    /// Started by the guard when the agent first uses it.
    pub on_demand: bool,
}

#[derive(serde::Deserialize)]
struct Manifest {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: String,
    #[serde(default)]
    health: Option<String>,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    on_demand: bool,
}

fn yes() -> bool {
    true
}

/// The services in `root` (sorted by name); unreadable manifests are listed with the problem.
pub fn services_in(root: &Path) -> Vec<Service> {
    let Ok(dirs) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<Service> = dirs
        .flatten()
        .filter(|d| d.path().join("service.toml").is_file())
        .map(|d| {
            let id = d.file_name().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(d.path().join("service.toml")).unwrap_or_default();
            match toml::from_str::<Manifest>(&text) {
                Ok(m) => Service {
                    name: m.name.unwrap_or_else(|| id.clone()),
                    id,
                    description: m.description,
                    health: m.health,
                    enabled: m.enabled,
                    on_demand: m.on_demand,
                },
                Err(e) => Service {
                    name: id.clone(),
                    id,
                    description: format!("service.toml: {}", e.message()),
                    health: None,
                    enabled: false,
                    on_demand: false,
                },
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// A service's state for its row: `Some(true)` answers, `Some(false)` does not, `None` has no
/// health address (or was not checked).
pub fn service_rows(
    services: &[Service],
    answers: &[Option<bool>],
    tr: &dyn Translator,
) -> Vec<oa_ui::PluginItem> {
    services
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let state = if !s.enabled {
                tr.tr("Switched off in its service.toml")
            } else {
                match answers.get(i).copied().flatten() {
                    Some(true) => tr.tr("Running"),
                    Some(false) if s.on_demand => tr.tr("Not running; starts when it is used"),
                    Some(false) => tr.tr("Not answering; see its log"),
                    None => tr.tr("No health address to check"),
                }
            };
            let detail = match &s.health {
                Some(h) => format!("{state} · {h}"),
                None => state,
            };
            oa_ui::PluginItem {
                id: s.id.clone().into(),
                name: s.name.clone().into(),
                description: s.description.clone().into(),
                detail: detail.into(),
                enabled: s.enabled,
            }
        })
        .collect()
}

/// The log the guard writes a service's output to.
pub fn service_log(logs_dir: &Path, service: &Service) -> PathBuf {
    logs_dir.join(format!("service-{}.log", service.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Id;
    impl Translator for Id {
        fn tr(&self, m: &str) -> String {
            m.to_owned()
        }
        fn trc(&self, _: &str, m: &str) -> String {
            m.to_owned()
        }
        fn trn(&self, s: &str, p: &str, n: u64) -> String {
            if n == 1 { s.to_owned() } else { p.to_owned() }
        }
        fn locale(&self) -> String {
            "en-US".into()
        }
        fn revision(&self) -> u32 {
            0
        }
    }

    #[test]
    fn the_home_groups_every_entry_once_with_one_caption_per_group() {
        let c = Counts {
            attachments: 2,
            kb_pages: Some(12),
            memory: Some((5, 1)),
            templates: 0,
            skills: (3, 4),
            apps: (6, 6),
            services: Some((1, 2)),
            ..Counts::default()
        };
        let home = home_entries(&c, &Id);
        let ids: Vec<&str> = home.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "attachments",
                "kb",
                "memory",
                "templates",
                "skills",
                "plugins",
                "mcp",
                "tools",
                "apps",
                "hooks",
                "services"
            ]
        );
        let captions: Vec<&str> = home
            .iter()
            .map(|e| e.caption.as_str())
            .filter(|c| !c.is_empty())
            .collect();
        assert_eq!(
            captions,
            [
                "This conversation",
                "Knowledge",
                "Abilities",
                "Safety and background"
            ]
        );
        let detail = |id: &str| {
            home.iter()
                .find(|e| e.id == id)
                .map(|e| e.detail.to_string())
                .unwrap_or_default()
        };
        assert_eq!(detail("attachments"), "2 waiting for the next message");
        assert_eq!(detail("skills"), "3 of 4 on");
        assert_eq!(detail("templates"), "None yet");
        assert_eq!(detail("memory"), "5 notes, 1 to confirm");
        assert_eq!(detail("services"), "1 of 2 answering");
        // What needs a look stands out: pending memory, a service that does not answer.
        let attention: Vec<&str> = home
            .iter()
            .filter(|e| e.attention)
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(attention, ["attachments", "memory", "services"]);
    }

    #[cfg(windows)]
    #[test]
    fn office_programs_show_what_is_installed_and_switched_off() {
        let rows = app_rows(&[ExtApp::Visio, ExtApp::Publisher], &["VISIO".into()], &Id);
        assert_eq!(rows.len(), ExtApp::ALL.len());
        let row = |id: &str| rows.iter().find(|r| r.id == id).expect("row");
        assert!(!row("visio").enabled, "switched off");
        assert!(row("publisher").enabled);
        assert_eq!(
            row("publisher").detail,
            "{0} tools".replace("{0}", &ExtApp::Publisher.tool_names().len().to_string())
        );
        assert!(!row("outlook").enabled);
        assert_eq!(row("outlook").detail, "Not installed on this computer");
    }

    #[test]
    fn services_are_read_from_their_manifests() {
        let root = std::env::temp_dir().join(format!("oa-manage-services-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let make = |name: &str, toml: &str| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).expect("mkdir");
            std::fs::write(d.join("service.toml"), toml).expect("write");
        };
        make(
            "weknora",
            "name = \"weknora\"\ndescription = \"KB\"\ncommand = \"x.exe\"\nhealth = \"http://127.0.0.1:8080/health\"\n",
        );
        make("embedding", "command = \"y.exe\"\nenabled = false\n");
        make("broken", "command = [\n");
        std::fs::create_dir_all(root.join("not-a-service")).expect("mkdir");
        let found = services_in(&root);
        let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["broken", "embedding", "weknora"]);
        assert!(!found[0].enabled && found[0].description.starts_with("service.toml:"));
        let rows = service_rows(&found, &[None, None, Some(true)], &Id);
        assert_eq!(rows[1].detail, "Switched off in its service.toml");
        assert_eq!(rows[2].detail, "Running · http://127.0.0.1:8080/health");
        assert_eq!(
            service_log(Path::new("L"), &found[2]),
            Path::new("L").join("service-weknora.log")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
