//! Obsidian-compatible vault layout: schema/index/log, raw/, wiki/ (§12.3).

use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::convert::ConvertedDoc;
use crate::error::KbError;
use crate::profile::KbProfile;

/// Current UTC time as an RFC3339 string.
pub fn now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

/// Date part (YYYY-MM-DD) of the current UTC time.
pub fn today_utc() -> String {
    let now = OffsetDateTime::now_utc();
    format!("{:04}-{:02}-{:02}", now.year(), now.month() as u8, now.day())
}

/// YAML-escape a scalar: wrap in double quotes, escape `\` and `"`.
pub(crate) fn yaml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Parse a simple `key: "value"` YAML header delimited by `---` lines.
pub(crate) fn parse_yaml_header(content: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut lines = content.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return out;
    }
    for line in lines {
        let t = line.trim_end();
        if t == "---" {
            break;
        }
        if let Some((k, v)) = t.split_once(':') {
            let k = k.trim().to_string();
            let v_raw = v.trim();
            let v = if v_raw.len() >= 2 && v_raw.starts_with('"') && v_raw.ends_with('"') {
                let inner = &v_raw[1..v_raw.len() - 1];
                let mut s = String::with_capacity(inner.len());
                let mut esc = false;
                for c in inner.chars() {
                    if esc {
                        match c {
                            'n' => s.push('\n'),
                            c => s.push(c),
                        }
                        esc = false;
                    } else if c == '\\' {
                        esc = true;
                    } else {
                        s.push(c);
                    }
                }
                s
            } else {
                v_raw.to_string()
            };
            out.push((k, v));
        }
    }
    out
}

/// Slug for file names: keep CJK letters/digits, everything else becomes
/// '-', collapse repeats, cap at 60 chars.
pub fn slugify(title: &str) -> String {
    let mut s = String::new();
    for c in title.chars() {
        if c.is_alphanumeric() {
            s.extend(c.to_lowercase());
        } else {
            s.push('-');
        }
    }
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    let s = s.trim_matches('-').to_string();
    if s.len() > 60 {
        let mut cut = 60;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s[..cut].trim_end_matches('-').to_string()
    } else {
        s
    }
}

/// Normalize a URL for dedup: lowercase scheme/host, drop default port,
/// drop fragment and a single trailing '/'. Non-http(s) → `Blocked`.
pub fn normalize_url(url: &str) -> Result<String, KbError> {
    let mut parsed =
        url::Url::parse(url.trim()).map_err(|e| KbError::Invalid(format!("bad URL {url:?}: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(KbError::Blocked(format!(
            "scheme {:?} is not http/https",
            parsed.scheme()
        )));
    }
    parsed.set_fragment(None);
    let host = parsed.host_str().unwrap_or("").to_lowercase();
    let _ = parsed.set_host(Some(&host));
    let default_port = if parsed.scheme() == "http" { 80 } else { 443 };
    if parsed.port() == Some(default_port) {
        let _ = parsed.set_port(None);
    }
    if parsed.path() != "/" && parsed.path().ends_with('/') {
        let trimmed = parsed.path().trim_end_matches('/').to_string();
        parsed.set_path(&trimmed);
    }
    Ok(parsed.into())
}

/// Names Windows treats as devices (`CON.md` is the console, in any folder), characters it does
/// not allow in a file name (`a.md:stream` is an alternate data stream) and names it silently
/// rewrites (a trailing dot or space).
fn check_component(rel: &str, name: &str) -> Result<(), KbError> {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit() && c != '0'));
    if device
        || name.contains([':', '<', '>', '"', '|', '?', '*'])
        || name.ends_with(['.', ' '])
        || name.chars().any(char::is_control)
    {
        return Err(KbError::Invalid(format!(
            "path {rel:?} has a component ({name:?}) that is not a usable file name"
        )));
    }
    Ok(())
}

/// Reject `..`, absolute paths and drive letters; return the normalized
/// relative path.
fn sanitize_rel(rel: &str) -> Result<PathBuf, KbError> {
    let unified = rel.replace('\\', "/");
    if unified.is_empty() {
        return Err(KbError::Invalid("empty path".into()));
    }
    let mut out = PathBuf::new();
    for comp in Path::new(&unified).components() {
        match comp {
            Component::Normal(c) => {
                check_component(rel, &c.to_string_lossy())?;
                out.push(c);
            }
            Component::CurDir => {}
            _ => {
                return Err(KbError::Invalid(format!(
                    "path {rel:?} must be relative and stay inside the vault"
                )));
            }
        }
    }
    Ok(out)
}

fn read_to_string_limited(path: &Path, max_bytes: u64) -> Result<String, KbError> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > max_bytes {
        return Err(KbError::TooLarge {
            limit_mb: max_bytes / (1024 * 1024),
        });
    }
    Ok(std::fs::read_to_string(path)?)
}

fn dir_entries(path: &Path) -> Result<Vec<std::fs::DirEntry>, KbError> {
    let mut v = Vec::new();
    match std::fs::read_dir(path) {
        Ok(rd) => {
            for e in rd {
                v.push(e?);
            }
            Ok(v)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(v),
        Err(e) => Err(e.into()),
    }
}

fn dir_is_empty(path: &Path) -> Result<bool, KbError> {
    Ok(dir_entries(path)?.is_empty())
}

fn schema_text(p: &KbProfile) -> String {
    format!(
        "# 知识库约定：{}\n\n\
领域描述：{}\n\n\
## 目录约定\n\n\
- `raw/`：原始资料转换后的 Markdown，**只追加、不修改**；每个文件带 YAML 头（title、source、type、fetched_at、sha256、converter）。\n\
- `wiki/`：由 Agent 维护的主题页（概念、实体、流程、FAQ），页面之间用 `[[双链]]` 互相引用。\n\
- `attachments/`：原始文件副本与网页图片。\n\n\
## 页面规则\n\n\
- 每个 wiki 页面末尾必须有“来源”小节，列出对应的 raw 文件链接（如 `[[raw/2026-01-01-示例]]`）。\n\
- 页面命名：`wiki/<主题>.md`，名称简洁、使用中文或原文术语，不加日期前缀。\n\n\
## index.md 格式\n\n\
按主题分组列出所有 wiki 页面：`- [[页面名]] — 一句话摘要`。\n\n\
## log.md 格式\n\n\
只追加，每行一条：`- <RFC3339 时间> <事件描述>`。\n",
        p.name,
        if p.description.is_empty() {
            "（未填写）"
        } else {
            &p.description
        }
    )
}

fn index_text() -> String {
    "# 目录\n\n（尚无页面）\n".to_string()
}

fn log_text(when: &str, name: &str) -> String {
    format!("# 变更记录\n\n- {when} 创建知识库「{name}」\n")
}

/// An opened knowledge-base vault (§12.3).
pub struct Vault {
    root: PathBuf,
    managed_dir: PathBuf,
    profile: KbProfile,
}

impl Vault {
    /// Create a new vault in `root`; the directory must not exist or be empty.
    pub fn create(root: &Path, profile: KbProfile) -> Result<Vault, KbError> {
        if root.exists() && !dir_is_empty(root)? {
            return Err(KbError::Invalid(format!(
                "directory {} already exists and is not empty",
                root.display()
            )));
        }
        std::fs::create_dir_all(root)?;
        let managed = root.to_path_buf();
        for sub in ["raw", "wiki", "attachments"] {
            std::fs::create_dir_all(managed.join(sub))?;
        }
        std::fs::create_dir_all(root.join(".octoagent"))?;
        std::fs::write(managed.join("schema.md"), schema_text(&profile))?;
        std::fs::write(managed.join("index.md"), index_text())?;
        std::fs::write(
            managed.join("log.md"),
            log_text(&profile.created_at, &profile.name),
        )?;
        let v = Vault {
            root: root.to_path_buf(),
            managed_dir: managed,
            profile,
        };
        v.save_profile_bytes()?;
        Ok(v)
    }

    /// Open an existing vault. Without `.octoagent/kb.toml` (e.g. a user's
    /// own Obsidian vault), create the OctoAgent layout under
    /// `<root>/OctoAgent/` and touch nothing else.
    pub fn open(root: &Path) -> Result<Vault, KbError> {
        if !root.is_dir() {
            return Err(KbError::Invalid(format!("not a directory: {}", root.display())));
        }
        let profile_path = root.join(".octoagent").join("kb.toml");
        if profile_path.is_file() {
            let text = std::fs::read_to_string(&profile_path)?;
            let profile: KbProfile =
                toml::from_str(&text).map_err(|e| KbError::Invalid(format!("bad kb.toml: {e}")))?;
            Ok(Vault {
                root: root.to_path_buf(),
                managed_dir: root.to_path_buf(),
                profile,
            })
        } else {
            let managed = root.join("OctoAgent");
            std::fs::create_dir_all(&managed)?;
            for sub in ["raw", "wiki"] {
                std::fs::create_dir_all(managed.join(sub))?;
            }
            std::fs::create_dir_all(root.join("attachments"))?;
            let name = root
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "知识库".to_string());
            let profile = KbProfile::default_for(&name);
            for (file, content) in [
                ("schema.md", schema_text(&profile)),
                ("index.md", index_text().to_string()),
                ("log.md", log_text(&profile.created_at, &profile.name)),
            ] {
                let p = managed.join(file);
                if !p.exists() {
                    std::fs::write(&p, content)?;
                }
            }
            Ok(Vault {
                root: root.to_path_buf(),
                managed_dir: managed,
                profile,
            })
        }
    }

    /// Vault root (what Obsidian opens).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Directory OctoAgent owns (`root` or `root/OctoAgent`).
    pub fn managed_dir(&self) -> &Path {
        &self.managed_dir
    }

    /// Current profile.
    pub fn profile(&self) -> &KbProfile {
        &self.profile
    }

    fn profile_path(&self) -> PathBuf {
        self.root.join(".octoagent").join("kb.toml")
    }

    fn save_profile_bytes(&self) -> Result<(), KbError> {
        let p = self.profile_path();
        std::fs::create_dir_all(p.parent().unwrap_or(&self.root))?;
        let text = toml::to_string_pretty(&self.profile)
            .map_err(|e| KbError::Invalid(format!("cannot serialize profile: {e}")))?;
        std::fs::write(p, text)?;
        Ok(())
    }

    /// Update the profile and persist it to `.octoagent/kb.toml`.
    pub fn save_profile(&mut self, p: KbProfile) -> Result<(), KbError> {
        self.profile = p;
        self.save_profile_bytes()
    }

    /// Whether the root looks like an Obsidian vault (`.obsidian/` present).
    pub fn is_obsidian(&self) -> bool {
        self.root.join(".obsidian").is_dir()
    }

    fn resolve(&self, rel: &str) -> Result<PathBuf, KbError> {
        let sub = sanitize_rel(rel)?;
        let full = self.root.join(&sub);
        let norm = full.components().collect::<std::path::PathBuf>();
        if !norm.starts_with(&self.root) {
            return Err(KbError::Invalid(format!("path {rel:?} escapes the vault")));
        }
        Ok(norm)
    }

    /// Write a converted document into `raw/` as `YYYY-MM-DD-<slug>.md`
    /// (suffix `-2`, `-3`, ... on collision); returns the path relative to root.
    pub fn write_raw(&self, doc: &ConvertedDoc, meta: &RawMeta) -> Result<String, KbError> {
        let raw_dir = self.managed_dir.join("raw");
        std::fs::create_dir_all(&raw_dir)?;
        let slug = slugify(&doc.title);
        let slug = if slug.is_empty() { "untitled" } else { &slug };
        let stem = format!("{}-{}", today_utc(), slug);
        let header = format!(
            "---\ntitle: {}\nsource: {}\ntype: {}\nfetched_at: {}\nsha256: {}\nconverter: {}\n---\n",
            yaml_quote(&doc.title),
            yaml_quote(&meta.source),
            yaml_quote(&meta.kind),
            yaml_quote(&meta.fetched_at),
            yaml_quote(&meta.sha256),
            yaml_quote(&meta.converter)
        );
        let content = format!("{header}{}", doc.markdown);
        // `create_new` claims the name atomically: two ingests of one title at the same moment
        // must not overwrite each other (raw/ is append-only).
        let mut n = 1usize;
        let file_name = loop {
            let name = if n == 1 {
                format!("{stem}.md")
            } else {
                format!("{stem}-{n}.md")
            };
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(raw_dir.join(&name))
            {
                Ok(mut f) => {
                    use std::io::Write as _;
                    f.write_all(content.as_bytes())?;
                    break name;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
                Err(e) => return Err(e.into()),
            }
        };
        if !doc.attachments.is_empty() {
            let att = self.attachments_dir();
            std::fs::create_dir_all(&att)?;
            for (name, bytes) in &doc.attachments {
                let safe = sanitize_rel(name)?;
                if safe.components().count() != 1 {
                    return Err(KbError::Invalid(format!(
                        "attachment name {name:?} must be a plain file name"
                    )));
                }
                std::fs::write(att.join(&safe), bytes)?;
            }
        }
        let rel = self.managed_dir.join("raw").join(&file_name);
        let rel = rel
            .strip_prefix(&self.root)
            .map_err(|_| KbError::Invalid("raw path outside root".into()))?;
        Ok(rel.to_string_lossy().replace('\\', "/"))
    }

    /// Write a wiki page or `index.md`; `log.md` is append-only (use
    /// [`Vault::append_log`]).
    pub fn write_wiki_page(&self, rel: &str, content: &str) -> Result<(), KbError> {
        let unified = rel.replace('\\', "/");
        let ok = unified.starts_with("wiki/") || unified == "index.md";
        if !ok {
            return Err(KbError::Invalid(format!(
                "{rel:?}: only wiki/ pages and index.md may be written"
            )));
        }
        let full = self.resolve(&unified)?;
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(full, content)?;
        Ok(())
    }

    /// Append one line `- {RFC3339} {entry}` to log.md.
    pub fn append_log(&self, entry: &str) -> Result<(), KbError> {
        use std::io::Write as _;
        let p = self.managed_dir.join("log.md");
        // Append, never rewrite: ingests run side by side and a read-modify-write would drop the
        // line of whichever finished second. One line per entry (a newline inside would break
        // the log format).
        let entry = entry.replace(['\r', '\n'], " ");
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p)?;
        f.write_all(format!("- {} {}\n", now_rfc3339(), entry).as_bytes())?;
        Ok(())
    }

    /// Read a page inside the vault, truncated to `max_chars` chars.
    pub fn read_page(&self, rel: &str, max_chars: usize) -> Result<String, KbError> {
        let full = self.resolve(rel)?;
        let text = read_to_string_limited(&full, 64 * 1024 * 1024)?;
        if text.chars().count() > max_chars {
            let truncated: String = text.chars().take(max_chars).collect();
            Ok(format!(
                "{truncated}\n\n（内容已截断，共 {} 字）",
                text.chars().count()
            ))
        } else {
            Ok(text)
        }
    }

    /// List all `.md` files relative to root, excluding `.obsidian/` and
    /// `.octoagent/`. `folder` restricts to one top-level-relative subtree.
    pub fn list_pages(&self, folder: Option<&str>) -> Result<Vec<String>, KbError> {
        let start = match folder {
            Some(f) => self.resolve(f)?,
            None => self.root.clone(),
        };
        let mut out = Vec::new();
        let mut stack = vec![start];
        while let Some(dir) = stack.pop() {
            for e in dir_entries(&dir)? {
                let ft = match e.file_type() {
                    Ok(ft) => ft,
                    Err(_) => continue,
                };
                let name = e.file_name().to_string_lossy().into_owned();
                let path = e.path();
                if ft.is_dir() {
                    if name.starts_with('.') {
                        continue;
                    }
                    stack.push(path);
                } else if name.ends_with(".md") {
                    if let Ok(rel) = path.strip_prefix(&self.root) {
                        out.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
        }
        out.sort();
        Ok(out)
    }

    /// Find a raw file whose YAML header has the given sha256.
    pub fn find_by_hash(&self, sha256: &str) -> Result<Option<String>, KbError> {
        let raw_dir = self.managed_dir.join("raw");
        for e in dir_entries(&raw_dir)? {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".md") {
                continue;
            }
            let path = e.path();
            let Ok(text) = read_to_string_limited(&path, 8 * 1024 * 1024) else {
                continue;
            };
            let head: String = text.chars().take(8192).collect();
            let has = parse_yaml_header(&head)
                .into_iter()
                .any(|(k, v)| k == "sha256" && v == sha256);
            if has {
                if let Ok(rel) = path.strip_prefix(&self.root) {
                    return Ok(Some(rel.to_string_lossy().replace('\\', "/")));
                }
            }
        }
        Ok(None)
    }

    /// Attachments directory (Obsidian default name).
    pub fn attachments_dir(&self) -> PathBuf {
        self.root.join("attachments")
    }
}

/// Metadata written into the raw file's YAML header.
#[derive(Clone, Debug, PartialEq)]
pub struct RawMeta {
    /// Original source (URL, file path, "clipboard", ...).
    pub source: String,
    /// Kind: web|pdf|docx|xlsx|pptx|image|text|html|clipboard|document.
    pub kind: String,
    /// Fetch/convert time, RFC3339.
    pub fetched_at: String,
    /// SHA-256 of the original bytes (hex).
    pub sha256: String,
    /// Name of the converter that produced the Markdown.
    pub converter: String,
}

/// SHA-256 hex of some bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}
