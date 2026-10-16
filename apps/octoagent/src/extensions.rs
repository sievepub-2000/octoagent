//! Skills, plugins and MCP servers as the app sees them (Manage → Skills / MCP / Plugins;
//! 2026-09-26): where they live, which are switched on, and the slash commands plugins bring.
//!
//! * skills: `<install>\extensions\skills\<name>\SKILL.md`
//! * plugins: `<install>\extensions\plugins\<name>\…`
//! * MCP servers: `<install>\extensions\mcp\<name>\server.json`, Settings (`mcp.client_servers`)
//!   and enabled plugins' `.mcp.json`
//! * command-line tools: `<install>\extensions\tools\<name>\tool.json`
//!
//! Everything installed is on unless its name is listed in `extensions.disabled_*` — and,
//! since S7, unless it is waiting for the user's review ([`crate::trust`]): skills, plugins, MCP
//! server folders and tools that appeared without being installed through Manage stay off.

use std::path::{Path, PathBuf};

use oa_core::settings::Settings;
use oa_tools::mcp::ServerSpec;
use oa_tools::skills::{CommandInfo, PluginInfo, SkillInfo};

pub struct Extensions {
    pub skills_root: PathBuf,
    pub plugins_root: PathBuf,
    pub mcp_root: PathBuf,
    pub tools_root: PathBuf,
    /// What this user approved.
    pub trust: crate::trust::TrustStore,
}

/// One MCP server for the Manage list.
pub struct ServerRow {
    /// "s:<index in settings>" or "p:<plugin>:<name>".
    pub id: String,
    pub name: String,
    pub command: String,
    /// "" (Settings), the plugin's name, or the installed folder.
    pub origin: String,
    /// "settings" | "installed" | "plugin".
    pub kind: &'static str,
    pub enabled: bool,
    pub spec: Option<ServerSpec>,
    /// Off until the user reviews it (it appeared without being installed through Manage, or it
    /// changed since it was approved).
    pub pending: bool,
}

fn listed(list: &[String], name: &str) -> bool {
    list.iter().any(|n| n.eq_ignore_ascii_case(name))
}

impl Extensions {
    pub fn new(
        skills_root: PathBuf,
        plugins_root: PathBuf,
        mcp_root: PathBuf,
        tools_root: PathBuf,
    ) -> Extensions {
        for dir in [&skills_root, &plugins_root, &mcp_root, &tools_root] {
            let _ = std::fs::create_dir_all(dir);
        }
        install_builtin(&skills_root);
        let trust = crate::trust::TrustStore::open(&[
            ("skill", &skills_root),
            ("plugin", &plugins_root),
            ("mcp", &mcp_root),
            ("tool", &tools_root),
        ]);
        Self::with_trust(skills_root, plugins_root, mcp_root, tools_root, trust)
    }

    /// With a given trust store (tests).
    pub fn with_trust(
        skills_root: PathBuf,
        plugins_root: PathBuf,
        mcp_root: PathBuf,
        tools_root: PathBuf,
        trust: crate::trust::TrustStore,
    ) -> Extensions {
        // The skills that ship with OctoAgent are approved by shipping them.
        for (name, _) in BUILTIN {
            let dir = skills_root.join(name);
            if dir.is_dir() && trust.check("skill", &dir) == crate::trust::Trust::Pending {
                trust.approve("skill", &dir);
            }
        }
        Extensions {
            skills_root,
            plugins_root,
            mcp_root,
            tools_root,
            trust,
        }
    }

    /// Whether the extension in `dir` may reach the agent. A skill the user edited by hand stays
    /// on (it is text they wrote); anything that runs programs is held back after a change.
    pub fn allowed(&self, kind: &str, dir: &Path) -> bool {
        match self.trust.check(kind, dir) {
            crate::trust::Trust::Approved => true,
            crate::trust::Trust::Changed => kind == "skill",
            crate::trust::Trust::Pending => false,
        }
    }

    /// Command-line tools installed in `extensions\tools` and switched on; folders that could not
    /// be read are logged.
    pub fn enabled_cli_tools(&self, s: &Settings) -> Vec<oa_tools::cli::CliSpec> {
        let (tools, problems) = oa_tools::cli::tools_in(&self.tools_root, &s.extensions.disabled_tools);
        for p in problems {
            tracing::warn!("command-line tool not loaded: {p}");
        }
        tools
            .into_iter()
            .filter(|t| self.allowed("tool", &t.dir))
            .collect()
    }

    /// prime-agent as a sub-agent, when its plugin is on and its program is set
    /// (`extensions\plugins\prime-agent\prime-agent.toml`).
    pub fn enabled_prime(&self, s: &Settings) -> Option<oa_tools::prime::PrimeSpec> {
        let dir = self.plugins_root.join(oa_tools::prime::FOLDER);
        let name = oa_tools::skills::read_plugin(&dir)?.name;
        if listed(&s.extensions.disabled_plugins, &name) || !self.allowed("plugin", &dir) {
            return None;
        }
        match oa_tools::prime::read(&dir) {
            Ok(spec) => spec,
            Err(e) => {
                tracing::warn!("prime-agent not loaded: {e}");
                None
            }
        }
    }

    pub fn user_skills(&self) -> Vec<SkillInfo> {
        oa_tools::skills::skills_in(&self.skills_root, "user")
    }

    pub fn plugins(&self) -> Vec<PluginInfo> {
        oa_tools::skills::plugins_in(&self.plugins_root)
    }

    /// Every skill, user and plugin, for the Manage list.
    pub fn all_skills(&self) -> Vec<SkillInfo> {
        let mut all = self.user_skills();
        for p in self.plugins() {
            all.extend(p.skills);
        }
        all
    }

    /// Skills offered to the agent.
    pub fn enabled_skills(&self, s: &Settings) -> Vec<SkillInfo> {
        let ext = &s.extensions;
        let mut out: Vec<SkillInfo> = self
            .user_skills()
            .into_iter()
            .filter(|k| !listed(&ext.disabled_skills, &k.name) && self.allowed("skill", &k.dir))
            .collect();
        for p in self
            .plugins()
            .into_iter()
            .filter(|p| !listed(&ext.disabled_plugins, &p.name) && self.allowed("plugin", &p.dir))
        {
            out.extend(
                p.skills
                    .into_iter()
                    .filter(|k| !listed(&ext.disabled_skills, &k.name)),
            );
        }
        out
    }

    /// Every MCP server, for the Manage list.
    pub fn servers(&self, s: &Settings) -> Vec<ServerRow> {
        let mut out: Vec<ServerRow> = s
            .mcp
            .client_servers
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let command = e.command.clone().unwrap_or_default();
                ServerRow {
                    id: format!("s:{i}"),
                    name: e.name.clone(),
                    // A command line, or else the address of a server reached over HTTP.
                    spec: if command.trim().is_empty() {
                        e.url
                            .as_deref()
                            .and_then(|u| ServerSpec::from_command_line(&e.name, u))
                    } else {
                        ServerSpec::from_command_line(&e.name, &command)
                    },
                    command: if command.is_empty() {
                        e.url.clone().unwrap_or_default()
                    } else {
                        command
                    },
                    origin: String::new(),
                    kind: "settings",
                    enabled: e.enabled,
                    // Typed in by the user in Settings.
                    pending: false,
                }
            })
            .collect();
        // Servers installed as folders of extensions\mcp.
        let (installed, problems) = oa_tools::mcp::servers_in(&self.mcp_root, &[]);
        for p in problems {
            tracing::warn!("MCP server not loaded: {p}");
        }
        for (folder, spec) in installed {
            let pending = !self.allowed("mcp", &self.mcp_root.join(&folder));
            out.push(ServerRow {
                id: format!("m:{folder}:{}", spec.name),
                name: spec.name.clone(),
                command: spec.display(),
                origin: format!("extensions\\mcp\\{folder}"),
                kind: "installed",
                enabled: !pending && !listed(&s.extensions.disabled_servers, &folder),
                spec: Some(spec),
                pending,
            });
        }
        for p in self.plugins() {
            let pending = !self.allowed("plugin", &p.dir);
            let on = !pending && !listed(&s.extensions.disabled_plugins, &p.name);
            for srv in p.servers {
                out.push(ServerRow {
                    id: format!("p:{}:{}", p.name, srv.name),
                    name: srv.name.clone(),
                    command: srv.url.clone().unwrap_or_else(|| {
                        std::iter::once(srv.command.clone())
                            .chain(srv.args.iter().cloned())
                            .collect::<Vec<_>>()
                            .join(" ")
                    }),
                    origin: p.name.clone(),
                    kind: "plugin",
                    enabled: on,
                    spec: Some(ServerSpec {
                        name: srv.name,
                        program: srv.command,
                        args: srv.args,
                        env: srv.env,
                        url: srv.url,
                        headers: srv.headers,
                    }),
                    pending,
                });
            }
        }
        out
    }

    /// MCP servers the agent may start (stdio ones with a command).
    pub fn enabled_servers(&self, s: &Settings) -> Vec<ServerSpec> {
        self.servers(s)
            .into_iter()
            .filter(|r| r.enabled)
            .filter_map(|r| r.spec)
            .collect()
    }

    /// The slash command `/name` from an enabled plugin.
    pub fn command(&self, s: &Settings, name: &str) -> Option<CommandInfo> {
        self.plugins()
            .into_iter()
            .filter(|p| !listed(&s.extensions.disabled_plugins, &p.name) && self.allowed("plugin", &p.dir))
            .flat_map(|p| p.commands)
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }
}

/// Skills that ship with OctoAgent (written for it; see `apps/octoagent/skills/`).
const BUILTIN: &[(&str, &str)] = &[
    (
        "chinese-plain-writing",
        include_str!("../skills/chinese-plain-writing/SKILL.md"),
    ),
    (
        "excel-analysis",
        include_str!("../skills/excel-analysis/SKILL.md"),
    ),
    (
        "book-production",
        include_str!("../skills/book-production/SKILL.md"),
    ),
    ("long-article", include_str!("../skills/long-article/SKILL.md")),
    ("ppt-animation", include_str!("../skills/ppt-animation/SKILL.md")),
    ("ppt-design", include_str!("../skills/ppt-design/SKILL.md")),
    ("poster-design", include_str!("../skills/poster-design/SKILL.md")),
    ("use-template", include_str!("../skills/use-template/SKILL.md")),
    (
        "word-long-document",
        include_str!("../skills/word-long-document/SKILL.md"),
    ),
];
const BUILTIN_MARKER: &str = ".octoagent-builtin";

/// Bring the built-in skills up to date (`oa_core::defaults::sync`): a new version replaces a
/// skill the user never edited, an edited one is left alone, and a deleted one stays deleted
/// until its text changes.
fn install_builtin(root: &Path) {
    // Versions before the sync record wrote a list of names once: carry it over, so a
    // built-in deleted then stays deleted and one still as shipped follows new versions.
    let marker = root.join(BUILTIN_MARKER);
    if let Ok(done) = std::fs::read_to_string(&marker) {
        for name in done.lines().map(str::trim).filter(|n| !n.is_empty()) {
            let Some((_, body)) = BUILTIN.iter().find(|(n, _)| *n == name) else {
                continue;
            };
            let rel = format!("{name}/SKILL.md");
            let on_disk = std::fs::read_to_string(root.join(name).join("SKILL.md")).ok();
            // An edited (or older) text is the user's: no record, so sync keeps it.
            if on_disk.as_deref().is_none_or(|t| t == *body) {
                let _ = oa_core::defaults::adopt(root, &rel, body);
            }
        }
        let _ = std::fs::remove_file(&marker);
    }
    let files: Vec<(String, String)> = BUILTIN
        .iter()
        .map(|(name, body)| (format!("{name}/SKILL.md"), (*body).to_owned()))
        .collect();
    if let Err(e) = oa_core::defaults::sync(root, &files) {
        tracing::warn!("built-in skills: {e}");
    }
}

/// What the user picked for an import: the folder to copy (from a SKILL.md, a plugin.json —
/// also inside `.claude-plugin/` — or a folder), or the .zip itself.
pub fn import_source(picked: &Path) -> PathBuf {
    let name = picked
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match name.as_str() {
        "tool.json" | "server.json" | ".mcp.json" | "mcp.json" => picked
            .parent()
            .map_or_else(|| picked.to_path_buf(), Path::to_path_buf),
        "skill.md" => picked
            .parent()
            .map_or_else(|| picked.to_path_buf(), Path::to_path_buf),
        "plugin.json" => {
            let dir = picked.parent().unwrap_or(picked);
            let is_manifest_dir = dir.file_name().is_some_and(|d| {
                let d = d.to_string_lossy().to_lowercase();
                d == ".claude-plugin" || d == ".codex-plugin"
            });
            if is_manifest_dir {
                dir.parent().unwrap_or(dir).to_path_buf()
            } else {
                dir.to_path_buf()
            }
        }
        _ => picked.to_path_buf(),
    }
}

/// `/name rest of the line` → the command's text with `$ARGUMENTS` filled in (appended when the
/// command has no placeholder). `None` when the message is not a known command.
pub fn expand_command(text: &str, find: impl Fn(&str) -> Option<CommandInfo>) -> Option<String> {
    let rest = text.strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let cmd = find(name.trim())?;
    let args = args.trim();
    Some(if cmd.body.contains("$ARGUMENTS") {
        cmd.body.replace("$ARGUMENTS", args)
    } else if args.is_empty() {
        cmd.body
    } else {
        format!("{}\n\n{args}", cmd.body)
    })
}

/// Hook rules files of `extensions\hooks` for the Manage list: (file name, rule count or the
/// reason it does not load).
pub fn hook_files(hooks_dir: &Path) -> Vec<(String, Result<usize, String>)> {
    let mut out: Vec<(String, Result<usize, String>)> = std::fs::read_dir(hooks_dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("toml")))
                .map(|p| {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let rules = std::fs::read_to_string(&p)
                        .map_err(|e| e.to_string())
                        .and_then(|t| oa_hooks::RulesFile::from_toml(&t).map_err(|e| e.to_string()))
                        .map(|f| f.rules.len());
                    (name, rules)
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|(n, _)| n.to_lowercase());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_commands_expand_with_their_arguments() {
        let find = |n: &str| {
            (n == "battlecard").then(|| CommandInfo {
                name: "battlecard".into(),
                description: String::new(),
                body: "Build a battlecard for $ARGUMENTS.".into(),
                plugin: "sales".into(),
            })
        };
        assert_eq!(
            expand_command("/battlecard 华为", find).as_deref(),
            Some("Build a battlecard for 华为.")
        );
        assert!(expand_command("/unknown x", find).is_none());
        assert!(expand_command("not a command", find).is_none());
    }

    #[test]
    fn builtin_skills_install_once_and_parse() {
        let root = std::env::temp_dir().join(format!("oa-builtin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("dir");
        install_builtin(&root);
        let skills = oa_tools::skills::skills_in(&root, "user");
        assert_eq!(skills.len(), BUILTIN.len());
        assert!(skills.iter().all(|s| !s.description.is_empty()));
        // A deleted built-in is not brought back.
        let _ = std::fs::remove_dir_all(root.join("ppt-design"));
        install_builtin(&root);
        assert!(!root.join("ppt-design").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_old_install_list_is_carried_over() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let write = |name: &str, text: &str| {
            std::fs::create_dir_all(root.join(name)).expect("dir");
            std::fs::write(root.join(name).join("SKILL.md"), text).expect("write");
        };
        let body = |name: &str| BUILTIN.iter().find(|(n, _)| *n == name).expect("b").1;
        // An older version installed three, the user deleted one and edited one.
        write("excel-analysis", body("excel-analysis"));
        write("word-long-document", "mine");
        std::fs::write(
            root.join(BUILTIN_MARKER),
            "excel-analysis\nword-long-document\nppt-design",
        )
        .expect("marker");
        install_builtin(root);
        assert!(!root.join(BUILTIN_MARKER).exists());
        assert!(!root.join("ppt-design").exists(), "deleted stays deleted");
        assert_eq!(
            std::fs::read_to_string(root.join("word-long-document").join("SKILL.md")).expect("w"),
            "mine"
        );
        // Built-ins the old list did not have yet are added.
        assert!(root.join("poster-design").join("SKILL.md").is_file());
        // A file still as shipped follows the next version.
        let next = vec![(
            "excel-analysis/SKILL.md".to_owned(),
            format!("{}\nnew", body("excel-analysis")),
        )];
        let r = oa_core::defaults::sync(root, &next).expect("sync");
        assert_eq!(r.written.len(), 1);
    }

    #[test]
    fn import_sources_resolve_to_the_folder() {
        assert_eq!(
            import_source(Path::new(r"C:\x\writer\SKILL.md")),
            PathBuf::from(r"C:\x\writer")
        );
        assert_eq!(
            import_source(Path::new(r"C:\x\sales\.claude-plugin\plugin.json")),
            PathBuf::from(r"C:\x\sales")
        );
        assert_eq!(
            import_source(Path::new(r"C:\x\pack.zip")),
            PathBuf::from(r"C:\x\pack.zip")
        );
    }
    #[test]
    fn a_skill_dropped_into_the_folder_waits_for_review_and_built_ins_do_not() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = |n: &str| tmp.path().join(n);
        install_builtin(&root("skills"));
        let dropped = root("skills").join("dropped");
        std::fs::create_dir_all(&dropped).expect("dir");
        std::fs::write(
            dropped.join("SKILL.md"),
            "---\nname: dropped\ndescription: d\n---\nbody",
        )
        .expect("write");
        let ext = Extensions::with_trust(
            root("skills"),
            root("plugins"),
            root("mcp"),
            root("tools"),
            crate::trust::TrustStore::in_memory(),
        );
        let s = Settings::default();
        let names: Vec<String> = ext.enabled_skills(&s).into_iter().map(|k| k.name).collect();
        assert!(
            names.contains(&"ppt-animation".to_owned()),
            "built-ins are approved: {names:?}"
        );
        assert!(
            !names.contains(&"dropped".to_owned()),
            "a dropped-in skill waits: {names:?}"
        );
        ext.trust.approve("skill", &dropped);
        assert!(ext.enabled_skills(&s).iter().any(|k| k.name == "dropped"));
    }
}
