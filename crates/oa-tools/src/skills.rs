//! Agent Skills (agentskills.io / SKILL.md) and plugins (2026-09-26).
//!
//! A skill is a folder with a `SKILL.md` — YAML front matter (`name`, `description`, optionally
//! `license`) and Markdown instructions — plus any reference files. The model sees only the index
//! (name + one line) in its system prompt and loads a skill when it needs it (`skill.load`), then
//! individual reference files (`skill.read`). Skills are text: nothing in them is executed.
//!
//! A plugin (the Claude / Codex plugin layout) is a folder with `.claude-plugin/plugin.json` or
//! `plugin.json`, and any of `skills/<name>/SKILL.md`, `commands/<name>.md` (slash commands the
//! user types in the composer) and `.mcp.json` (MCP servers).

use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use serde::{Deserialize, Serialize};

/// Bytes of a skill body or reference file returned to the model.
const MAX_TEXT: usize = 24 * 1024;
/// Reference files listed with a skill.
const MAX_LISTED: usize = 60;

/// One skill found on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub dir: PathBuf,
    /// "user" or "plugin:<plugin name>".
    pub source: String,
    /// Programs the skill is for (front matter `apps: publisher, powerpoint`, lower case, as in
    /// `AppKind` names); empty means any. The index lists the others by name only.
    pub apps: Vec<String>,
}

/// A slash command from a plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    pub body: String,
    pub plugin: String,
}

/// An MCP server declared by a plugin's `.mcp.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginServer {
    pub name: String,
    /// Empty for a server reached over HTTP.
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// `http(s)://` address of a server reached over HTTP (`"type": "http"`).
    pub url: Option<String>,
    /// Extra request headers of an HTTP server.
    pub headers: Vec<(String, String)>,
    pub plugin: String,
}

/// One installed plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginInfo {
    pub name: String,
    pub description: String,
    pub version: String,
    pub dir: PathBuf,
    pub skills: Vec<SkillInfo>,
    pub commands: Vec<CommandInfo>,
    pub servers: Vec<PluginServer>,
}

/// Front matter fields of a SKILL.md / command file, and the body after it.
pub fn front_matter(text: &str) -> (Vec<(String, String)>, String) {
    let text = text.trim_start_matches('\u{feff}');
    let Some(rest) = text
        .strip_prefix("---")
        .filter(|r| r.starts_with('\n') || r.starts_with("\r\n"))
    else {
        return (Vec::new(), text.to_owned());
    };
    let Some(end) = rest.find("\n---") else {
        return (Vec::new(), text.to_owned());
    };
    let head = &rest[..end];
    let body = rest[end + 4..].trim_start_matches(['\r', '\n']).to_owned();
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in head.lines() {
        let indented = line.starts_with(' ') || line.starts_with('\t');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if indented {
            // Continuation of a folded (`>`), literal (`|`) or plain multi-line value.
            if let Some((_, v)) = fields.last_mut() {
                if !v.is_empty() {
                    v.push(' ');
                }
                v.push_str(trimmed);
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let v = v.trim();
            let v = if matches!(v, ">" | "|" | ">-" | "|-") {
                ""
            } else {
                v
            };
            fields.push((k.trim().to_owned(), unquote(v).to_owned()));
        }
    }
    (fields, body)
}

fn unquote(v: &str) -> &str {
    let v = v.trim();
    if v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
    {
        &v[1..v.len() - 1]
    } else {
        v
    }
}

fn field<'a>(fields: &'a [(String, String)], key: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

/// Read one skill folder.
pub fn read_skill(dir: &Path, source: &str) -> Option<SkillInfo> {
    let text = std::fs::read_to_string(dir.join("SKILL.md"))
        .or_else(|_| std::fs::read_to_string(dir.join("skill.md")))
        .ok()?;
    let (fields, body) = front_matter(&text);
    let folder = dir.file_name()?.to_string_lossy().into_owned();
    let name = field(&fields, "name").map_or(folder, str::to_owned);
    let description = field(&fields, "description")
        .map(str::to_owned)
        .unwrap_or_else(|| {
            body.lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .unwrap_or("")
                .chars()
                .take(200)
                .collect()
        });
    let apps = field(&fields, "apps")
        .map(|v| {
            v.split(|c: char| c == ',' || c.is_whitespace())
                .map(|a| a.trim_matches(['[', ']', '"']).to_ascii_lowercase())
                .filter(|a| !a.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let license = field(&fields, "license").map(str::to_owned).or_else(|| {
        ["LICENSE", "LICENSE.txt", "LICENSE.md"]
            .iter()
            .find_map(|f| std::fs::read_to_string(dir.join(f)).ok())
            .map(|t| {
                t.lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("LICENSE")
                    .chars()
                    .take(60)
                    .collect()
            })
    });
    Some(SkillInfo {
        name,
        description,
        license,
        dir: dir.to_path_buf(),
        source: source.to_owned(),
        apps,
    })
}

/// Skills directly under `root` (each sub-folder with a SKILL.md), sorted by name.
pub fn skills_in(root: &Path, source: &str) -> Vec<SkillInfo> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<SkillInfo> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| read_skill(&e.path(), source))
        .collect();
    out.sort_by_key(|x| x.name.to_lowercase());
    out
}

/// Read one plugin folder.
pub fn read_plugin(dir: &Path) -> Option<PluginInfo> {
    let manifest = [
        dir.join(".claude-plugin").join("plugin.json"),
        dir.join(".codex-plugin").join("plugin.json"),
        dir.join("plugin.json"),
    ]
    .into_iter()
    .find_map(|p| std::fs::read_to_string(p).ok())
    .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
    let has_parts =
        dir.join("skills").is_dir() || dir.join("commands").is_dir() || dir.join(".mcp.json").is_file();
    if manifest.is_none() && !has_parts {
        return None;
    }
    let folder = dir.file_name()?.to_string_lossy().into_owned();
    let get = |k: &str| {
        manifest
            .as_ref()
            .and_then(|m| m.get(k))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    let name = get("name").unwrap_or(folder);
    let source = format!("plugin:{name}");
    let skills = skills_in(&dir.join("skills"), &source);
    let mut commands = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir.join("commands")) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("md")) {
                if let Ok(text) = std::fs::read_to_string(&p) {
                    let (fields, body) = front_matter(&text);
                    commands.push(CommandInfo {
                        name: p
                            .file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        description: field(&fields, "description").unwrap_or("").to_owned(),
                        body,
                        plugin: name.clone(),
                    });
                }
            }
        }
    }
    commands.sort_by(|a, b| a.name.cmp(&b.name));
    let servers = std::fs::read_to_string(dir.join(".mcp.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .map(|v| mcp_servers_of(&v, &name, dir))
        .unwrap_or_default();
    Some(PluginInfo {
        description: get("description").unwrap_or_default(),
        version: get("version").unwrap_or_default(),
        dir: dir.to_path_buf(),
        name,
        skills,
        commands,
        servers,
    })
}

/// `{"mcpServers": {"name": {"command": "...", "args": [...], "env": {...}}}}`, and servers at an
/// address: `{"type": "http", "url": "https://...", "headers": {...}}` (the Streamable HTTP
/// transport; the older `"type": "sse"` transport is not supported and is left out).
pub(crate) fn mcp_servers_of(v: &serde_json::Value, plugin: &str, dir: &Path) -> Vec<PluginServer> {
    let map = v
        .get("mcpServers")
        .or_else(|| v.get("servers"))
        .and_then(|m| m.as_object());
    let Some(map) = map else { return Vec::new() };
    let root = dir.display().to_string();
    let expand = |s: &str| {
        s.replace("${CLAUDE_PLUGIN_ROOT}", &root)
            .replace("${PLUGIN_ROOT}", &root)
    };
    map.iter()
        .filter_map(|(name, spec)| {
            let strings = |key: &str| -> Vec<(String, String)> {
                spec.get(key)
                    .and_then(|e| e.as_object())
                    .map(|e| {
                        e.iter()
                            .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), expand(v))))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let kind = spec.get("type").and_then(|t| t.as_str()).unwrap_or("");
            if let Some(url) = spec.get("url").and_then(|u| u.as_str()) {
                if kind.eq_ignore_ascii_case("sse") || !crate::mcp::is_http_url(url) {
                    return None;
                }
                return Some(PluginServer {
                    name: name.clone(),
                    command: String::new(),
                    args: Vec::new(),
                    env: Vec::new(),
                    url: Some(expand(url)),
                    headers: strings("headers"),
                    plugin: plugin.to_owned(),
                });
            }
            let command = spec.get("command")?.as_str()?;
            let args = spec
                .get("args")
                .and_then(|a| a.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).map(&expand).collect())
                .unwrap_or_default();
            let env = spec
                .get("env")
                .and_then(|e| e.as_object())
                .map(|e| {
                    e.iter()
                        .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), expand(v))))
                        .collect()
                })
                .unwrap_or_default();
            Some(PluginServer {
                name: name.clone(),
                command: expand(command),
                args,
                env,
                url: None,
                headers: Vec::new(),
                plugin: plugin.to_owned(),
            })
        })
        .collect()
}

/// Plugins directly under `root`, sorted by name.
pub fn plugins_in(root: &Path) -> Vec<PluginInfo> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<PluginInfo> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| read_plugin(&e.path()))
        .collect();
    out.sort_by_key(|x| x.name.to_lowercase());
    out
}

/// Install a skill or plugin from a folder or a .zip into `dest_root/<name>`; returns the new
/// folder. Zip entries that would land outside it are skipped (zip-slip).
pub fn install(src: &Path, dest_root: &Path) -> Result<PathBuf, String> {
    let stem = src
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "skill".into());
    let name: String = stem
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if src.is_dir() {
        check_importable(src)?;
    }
    let mut dest = dest_root.join(&name);
    let mut n = 2;
    while dest.exists() {
        dest = dest_root.join(format!("{name}-{n}"));
        n += 1;
    }
    std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    if src.is_dir() {
        copy_dir(src, &dest, 0)?;
    } else if src.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")) {
        let file = std::fs::File::open(src).map_err(|e| e.to_string())?;
        let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
            let Some(rel) = entry.enclosed_name() else {
                continue;
            };
            let out = dest.join(rel);
            if entry.is_dir() {
                let _ = std::fs::create_dir_all(&out);
                continue;
            }
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut f = std::fs::File::create(&out).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut f).map_err(|e| e.to_string())?;
        }
        // A zip that wraps everything in one top folder: use that folder's content.
        flatten_single_folder(&dest)?;
    } else if src
        .file_name()
        .is_some_and(|f| f.eq_ignore_ascii_case("SKILL.md"))
    {
        let dir = src.parent().ok_or("no folder")?;
        copy_dir(dir, &dest, 0)?;
    } else {
        return Err(format!(
            "{}: choose a skill or plugin folder, its SKILL.md, or a .zip",
            src.display()
        ));
    }
    Ok(dest)
}

/// Most a skill or plugin folder may hold: a SKILL.md picked in the wrong place (a drive root,
/// the Documents folder) must not copy that whole tree into the agent's reach.
const MAX_IMPORT_FILES: usize = 5_000;
const MAX_IMPORT_BYTES: u64 = 200 * 1024 * 1024;

/// Refuses a folder that cannot be a skill: a drive root, or one over the size limits.
/// Links are not followed (they are not copied either).
fn check_importable(src: &Path) -> Result<(), String> {
    if src.parent().is_none() {
        return Err(format!("{} is a whole drive, not a skill folder", src.display()));
    }
    let (mut files, mut bytes) = (0usize, 0u64);
    let mut stack = vec![(src.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > 12 {
            continue;
        }
        for e in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                if e.file_name() != ".git" && e.file_name() != "node_modules" {
                    stack.push((e.path(), depth + 1));
                }
            } else {
                files += 1;
                bytes += e.metadata().map_or(0, |m| m.len());
                if files > MAX_IMPORT_FILES || bytes > MAX_IMPORT_BYTES {
                    return Err(format!(
                        "{} holds more than {MAX_IMPORT_FILES} files or {} MB: pick the skill's own folder",
                        src.display(),
                        MAX_IMPORT_BYTES / 1024 / 1024
                    ));
                }
            }
        }
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path, depth: usize) -> Result<(), String> {
    if depth > 12 {
        return Ok(());
    }
    for e in std::fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
        let p = e.path();
        let target = to.join(e.file_name());
        // Links are left out: they could point anywhere on the computer.
        if e.file_type().is_ok_and(|k| k.is_symlink()) {
            continue;
        }
        if p.is_dir() {
            if e.file_name() == ".git" || e.file_name() == "node_modules" {
                continue;
            }
            std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
            copy_dir(&p, &target, depth + 1)?;
        } else {
            std::fs::copy(&p, &target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn flatten_single_folder(dest: &Path) -> Result<(), String> {
    let entries: Vec<_> = std::fs::read_dir(dest)
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();
    if entries.len() == 1 && entries[0].path().is_dir() && !dest.join("SKILL.md").exists() {
        let inner = entries[0].path();
        for e in std::fs::read_dir(&inner).map_err(|e| e.to_string())?.flatten() {
            std::fs::rename(e.path(), dest.join(e.file_name())).map_err(|e| e.to_string())?;
        }
        std::fs::remove_dir(&inner).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A relative path that stays inside its folder.
fn safe_relative(p: &str) -> Option<PathBuf> {
    let path = PathBuf::from(p.replace('\\', "/"));
    path.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then_some(path)
}

fn cap(mut s: String) -> String {
    if s.len() > MAX_TEXT {
        let mut end = MAX_TEXT;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str("\n…(truncated)");
    }
    s
}

fn list_files(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if depth < 3 {
                    stack.push((p, depth + 1));
                }
            } else if let Ok(rel) = p.strip_prefix(dir) {
                let rel = rel.to_string_lossy().replace('\\', "/");
                if !rel.eq_ignore_ascii_case("SKILL.md") {
                    out.push(rel);
                }
            }
            if out.len() >= MAX_LISTED {
                return out;
            }
        }
    }
    out.sort();
    out
}

// ── tools ──────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub struct LoadArgs {
    /// Skill name as listed under "Skills you can apply".
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub struct ReadArgs {
    /// Skill name.
    pub name: String,
    /// File inside the skill folder, e.g. "references/style.md".
    pub path: String,
}

/// `skill.load` — the instructions of one enabled skill.
pub struct SkillLoad(pub Arc<Vec<SkillInfo>>);
/// `skill.read` — one reference file of an enabled skill.
pub struct SkillRead(pub Arc<Vec<SkillInfo>>);

fn find<'a>(skills: &'a [SkillInfo], name: &str) -> Result<&'a SkillInfo, ToolError> {
    skills
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| {
            let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).take(40).collect();
            ToolError::InvalidArgs(format!(
                "no enabled skill named {name:?}; available: {}",
                names.join(", ")
            ))
        })
}

impl Tool for SkillLoad {
    fn name(&self) -> &'static str {
        "skill.load"
    }
    fn description(&self) -> &'static str {
        "Load the full instructions of a skill listed under 'Skills you can apply' before doing \
         the task it covers; the answer also lists its reference files (read them with \
         skill.read). Example: {\"name\":\"humanizer\"}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<LoadArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<LoadArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf(
            "Loading the skill {}",
            &[args.get("name").and_then(|n| n.as_str()).unwrap_or("")],
        )
    }
    fn run<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = crate::document::parse_args::<LoadArgs>(args)?;
            let skill = find(&self.0, &args.name)?;
            let text = std::fs::read_to_string(skill.dir.join("SKILL.md"))
                .or_else(|_| std::fs::read_to_string(skill.dir.join("skill.md")))
                .map_err(|e| ToolError::Retryable(format!("cannot read the skill: {e}")))?;
            let (_, body) = front_matter(&text);
            let files = list_files(&skill.dir);
            let content =
                serde_json::json!({ "name": skill.name, "instructions": cap(body), "files": files });
            Ok(ToolOutput {
                content: content.to_string(),
                summary: oa_i18n::tf("Loaded the skill {}", &[&skill.name]),
                undo: None,
                snapshot: None,
            })
        })
    }
}

impl Tool for SkillRead {
    fn name(&self) -> &'static str {
        "skill.read"
    }
    fn description(&self) -> &'static str {
        "Read one reference file of a loaded skill (text only). Example: \
         {\"name\":\"brand-guidelines\",\"path\":\"references/colors.md\"}"
    }
    fn schema(&self) -> serde_json::Value {
        crate::document::schema_of::<ReadArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<ReadArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, args: &serde_json::Value) -> String {
        oa_i18n::tf(
            "Reading skill material {}",
            &[args.get("path").and_then(|n| n.as_str()).unwrap_or("")],
        )
    }
    fn run<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = crate::document::parse_args::<ReadArgs>(args)?;
            let skill = find(&self.0, &args.name)?;
            let rel = safe_relative(&args.path)
                .ok_or_else(|| ToolError::InvalidArgs("the path must stay inside the skill folder".into()))?;
            let bytes = std::fs::read(skill.dir.join(&rel))
                .map_err(|e| ToolError::InvalidArgs(format!("{}: {e}", rel.display())))?;
            let text = String::from_utf8(bytes)
                .map_err(|_| ToolError::InvalidArgs(format!("{} is not a text file", rel.display())))?;
            Ok(ToolOutput {
                content: serde_json::json!({ "path": args.path, "text": cap(text) }).to_string(),
                summary: oa_i18n::tf("Read {}", &[&args.path]),
                undo: None,
                snapshot: None,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_matter_handles_quotes_and_folded_values() {
        let (f, body) = front_matter(
            "---\nname: humanizer\ndescription: >\n  Removes signs of\n  AI writing\nlicense: \"MIT\"\n---\n# Humanizer\n\nDo this.",
        );
        assert_eq!(field(&f, "name"), Some("humanizer"));
        assert_eq!(field(&f, "description"), Some("Removes signs of AI writing"));
        assert_eq!(field(&f, "license"), Some("MIT"));
        assert!(body.starts_with("# Humanizer"));
        let (f, body) = front_matter("no header here");
        assert!(f.is_empty());
        assert_eq!(body, "no header here");
    }

    #[test]
    fn skills_and_plugins_are_discovered_installed_and_loaded() {
        let root = std::env::temp_dir().join(format!("oa-skills-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("src").join("writing-coach");
        std::fs::create_dir_all(src.join("references")).expect("dirs");
        std::fs::write(
            src.join("SKILL.md"),
            "---\nname: writing-coach\ndescription: Tighten prose\n---\nSteps.",
        )
        .expect("skill");
        std::fs::write(src.join("references").join("rules.md"), "规则一").expect("ref");
        let skills_root = root.join("skills");
        let installed = install(&src, &skills_root).expect("install");
        let skills = skills_in(&skills_root, "user");
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].description, "Tighten prose");
        assert_eq!(list_files(&installed), vec!["references/rules.md".to_owned()]);
        assert!(safe_relative("../x").is_none() && safe_relative("references/rules.md").is_some());

        let plugin = root.join("plugins").join("sales");
        std::fs::create_dir_all(plugin.join(".claude-plugin")).expect("dirs");
        std::fs::create_dir_all(plugin.join("skills").join("call-prep")).expect("dirs");
        std::fs::create_dir_all(plugin.join("commands")).expect("dirs");
        std::fs::write(
            plugin.join(".claude-plugin").join("plugin.json"),
            r#"{"name":"sales","version":"1.2.0","description":"Sales"}"#,
        )
        .expect("manifest");
        std::fs::write(
            plugin.join("skills").join("call-prep").join("SKILL.md"),
            "---\nname: call-prep\ndescription: Prep a call\n---\n.",
        )
        .expect("skill");
        std::fs::write(
            plugin.join("commands").join("battlecard.md"),
            "---\ndescription: Build a battlecard\n---\nBuild a battlecard for $ARGUMENTS",
        )
        .expect("cmd");
        std::fs::write(
            plugin.join(".mcp.json"),
            r#"{"mcpServers":{"crm":{"command":"node","args":["${CLAUDE_PLUGIN_ROOT}/server.js"]}}}"#,
        )
        .expect("mcp");
        let plugins = plugins_in(&root.join("plugins"));
        assert_eq!(plugins.len(), 1);
        let p = &plugins[0];
        assert_eq!((p.name.as_str(), p.version.as_str()), ("sales", "1.2.0"));
        assert_eq!(p.skills[0].source, "plugin:sales");
        assert_eq!(p.commands[0].name, "battlecard");
        assert!(p.servers[0].args[0].ends_with("server.js") && !p.servers[0].args[0].contains("${"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
