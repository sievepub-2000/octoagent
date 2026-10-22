//! File operations the user asks for in plain words (2026-09-26): copy, move / rename, delete and
//! list files — plus the one path policy every file-touching tool shares.
//!
//! Path policy ([`resolve`]):
//! - a bare name or relative path is taken relative to the default folder (the Desktop in the
//!   foreground, the run's output folder in the background);
//! - `..` segments are refused (no climbing out of a folder);
//! - an absolute path must lie inside one of the allowed folders (`security.allowed_dirs` plus the
//!   default folder); in the background only the output folder is allowed.
//!
//! Deleting always goes to the Recycle Bin (never a permanent delete) and always asks the user.

use std::path::{Component, Path, PathBuf};
use std::pin::Pin;

use oa_agent::args::schema_of;
use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput, WorkMode};
use serde::{Deserialize, Serialize};

use crate::document::decode;

/// The folder bare names resolve to: the Desktop (foreground) or the output folder (background).
pub(crate) fn default_dir(ctx: &ToolContext) -> PathBuf {
    match ctx.mode {
        WorkMode::Background => ctx
            .output_dir
            .as_ref()
            .map(|d| d.as_path().to_path_buf())
            .unwrap_or_else(crate::document::desktop),
        WorkMode::Foreground => crate::document::desktop(),
    }
}

/// Folders the agent may touch in this context.
pub(crate) fn allowed_roots(ctx: &ToolContext) -> Vec<PathBuf> {
    let mut roots = vec![default_dir(ctx)];
    if ctx.mode == WorkMode::Foreground {
        roots.extend(ctx.allowed_dirs.iter().cloned());
    }
    roots
}

/// Lexically normalise `p` (drop `.`, refuse `..`), without touching the disk.
fn normalise(p: &Path) -> Result<PathBuf, ToolError> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                return Err(ToolError::InvalidArgs(format!(
                    "“{}”: `..` is not allowed in paths",
                    p.display()
                )));
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}

/// Case-insensitive "is `path` inside `root`" (Windows paths).
fn inside(path: &Path, root: &Path) -> bool {
    let (p, r) = (
        path.to_string_lossy().to_lowercase().replace('/', "\\"),
        root.to_string_lossy().to_lowercase().replace('/', "\\"),
    );
    let r = r.trim_end_matches('\\');
    p == r || p.starts_with(&format!("{r}\\"))
}

/// Resolve a user / model supplied path under the policy in the module docs.
pub(crate) fn resolve(ctx: &ToolContext, raw: &str) -> Result<PathBuf, ToolError> {
    let raw = raw.trim().trim_matches('"');
    if raw.is_empty() {
        return Err(ToolError::InvalidArgs("the path is empty".into()));
    }
    let expanded = expand_env(raw);
    // "Desktop\\a.docx" is the Desktop's a.docx, not a "Desktop" folder inside it; a guessed home
    // ("C:\\Users\\me\\Desktop") is the user's own (0.1.26).
    let expanded = known_folder_path(
        &expanded,
        &crate::document::desktop(),
        &crate::document::documents(),
        &|p| p.is_dir(),
    )
    .map_or(expanded, |p| p.display().to_string());
    let p = normalise(Path::new(&expanded))?;
    let absolute = if p.is_absolute() {
        p
    } else {
        default_dir(ctx).join(p)
    };
    let roots = allowed_roots(ctx);
    if roots.iter().any(|r| inside(&absolute, r)) {
        return Ok(absolute);
    }
    let list = roots
        .iter()
        .map(|r| r.display().to_string())
        .collect::<Vec<_>>()
        .join("; ");
    Err(ToolError::InvalidArgs(format!(
        "“{}” is outside the folders the agent may use ({list}). The user can add folders under Settings → Privacy → allowed folders",
        absolute.display()
    )))
}

/// What a reading call looks at (`Tool::looks_at`), less a path in the Desktop: that is the
/// agent's own folder in front of the user, as bare names are, so reading back a file it wrote
/// there by its full path does not ask (`oa_agent::focus::unasked`).
pub(crate) fn looks_at(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw.map(|r| r.trim().trim_matches('"')).filter(|r| !r.is_empty()) else {
        return Vec::new();
    };
    let own = normalise(Path::new(&expand_env(raw)))
        .is_ok_and(|p| p.is_absolute() && inside(&p, &crate::document::desktop()));
    if own { Vec::new() } else { vec![raw.to_owned()] }
}

/// `raw` with a leading Desktop or Documents folder put where the user's really are: a relative
/// "Desktop\\…" / "桌面\\…" / "Documents\\…" / "文档\\…", or one under a home that does not exist
/// on this computer ("C:\\Users\\user\\Desktop\\…", a model's guess). `None`: nothing to change.
fn known_folder_path(
    raw: &str,
    desktop: &Path,
    documents: &Path,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let parts: Vec<&str> = raw.split(['\\', '/']).filter(|s| !s.is_empty()).collect();
    let folder = |name: &str| match name.to_lowercase().as_str() {
        "desktop" | "桌面" => Some(desktop),
        "documents" | "my documents" | "文档" | "我的文档" => Some(documents),
        _ => None,
    };
    let drive = |s: &str| s.len() == 2 && s.ends_with(':') && s.as_bytes()[0].is_ascii_alphabetic();
    let first = *parts.first()?;
    let (base, rest) = if drive(first) {
        if parts.len() < 4 || !parts[1].eq_ignore_ascii_case("users") {
            return None;
        }
        let home = format!("{first}\\{}\\{}", parts[1], parts[2]);
        if exists(Path::new(&home)) {
            return None;
        }
        (folder(parts[3])?, &parts[4..])
    } else if raw.starts_with(['\\', '/', '%', '~']) {
        return None;
    } else {
        (folder(first)?, &parts[1..])
    };
    let mut out = base.to_path_buf();
    for part in rest {
        out.push(part);
    }
    Some(out)
}

/// Expand `%NAME%` environment variables (as in `%USERPROFILE%\Documents`).
pub fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(v) if !name.is_empty() => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn out(content: serde_json::Value, summary: String) -> ToolOutput {
    ToolOutput {
        content: content.to_string(),
        summary,
        undo: None,
        snapshot: None,
    }
}

// ---- file.copy / file.move --------------------------------------------------------------------

/// Arguments of `file.copy` and `file.move`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CopyMoveArgs {
    /// Source file (absolute, or relative to the Desktop / output folder).
    pub from: String,
    /// Destination: a full file path, or an existing folder to put the file in (keeping its name).
    /// Renaming is a move within the same folder, e.g. {"from":"report.docx","to":"annual-report.docx"}.
    pub to: String,
    /// Replace an existing destination file (default false: refuse).
    #[serde(default)]
    pub overwrite: bool,
}

/// Where `args.to` really points: into the folder when it names an existing folder.
fn destination(ctx: &ToolContext, from: &Path, to: &str) -> Result<PathBuf, ToolError> {
    let dest = resolve(ctx, to)?;
    if dest.is_dir() {
        let name = from
            .file_name()
            .ok_or_else(|| ToolError::InvalidArgs("the source has no file name".into()))?;
        return resolve(ctx, &dest.join(name).display().to_string());
    }
    Ok(dest)
}

fn existing_file(ctx: &ToolContext, raw: &str) -> Result<PathBuf, ToolError> {
    let p = resolve(ctx, raw)?;
    if !p.is_file() {
        return Err(ToolError::InvalidArgs(format!(
            "“{}” does not exist (or is a folder)",
            p.display()
        )));
    }
    Ok(p)
}

fn copy_move(ctx: &ToolContext, args: &CopyMoveArgs, moving: bool) -> Result<ToolOutput, ToolError> {
    let from = existing_file(ctx, &args.from)?;
    let to = destination(ctx, &from, &args.to)?;
    if to == from {
        return Err(ToolError::InvalidArgs(
            "source and destination are the same file".into(),
        ));
    }
    if to.exists() && !args.overwrite {
        return Err(ToolError::InvalidArgs(format!(
            "“{}” already exists; pass \"overwrite\": true only if the user asked to replace it",
            to.display()
        )));
    }
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| ToolError::Fatal(format!("could not create {}: {e}", dir.display())))?;
    }
    if moving {
        // `rename` fails across volumes; copy + remove is the same move there.
        if std::fs::rename(&from, &to).is_err() {
            std::fs::copy(&from, &to)
                .map_err(|e| ToolError::Fatal(format!("could not move {}: {e}", from.display())))?;
            std::fs::remove_file(&from).map_err(|e| {
                ToolError::Fatal(format!("copied, but could not remove {}: {e}", from.display()))
            })?;
        }
    } else {
        std::fs::copy(&from, &to)
            .map_err(|e| ToolError::Fatal(format!("could not copy {}: {e}", from.display())))?;
    }
    if !to.is_file() {
        return Err(ToolError::Fatal(format!(
            "{} is not there after the operation",
            to.display()
        )));
    }
    let verb = if moving { "moved" } else { "copied" };
    Ok(out(
        serde_json::json!({ verb: true, "from": from.display().to_string(), "to": to.display().to_string() }),
        format!(
            "{} {}",
            if moving {
                oa_i18n::t("Moved to")
            } else {
                oa_i18n::t("Copied to")
            },
            to.display()
        ),
    ))
}

/// `file.copy`.
pub struct FileCopy;
/// `file.move` (also renames).
pub struct FileMove;

impl Tool for FileCopy {
    fn name(&self) -> &'static str {
        "file.copy"
    }
    fn description(&self) -> &'static str {
        "Copy a file. `to` is a file path or an existing folder. Paths are absolute or relative to \
         the Desktop (foreground) / output folder (background) and must be inside the allowed \
         folders. Example: {\"from\":\"report.docx\",\"to\":\"D:\\\\backup\\\\report.docx\"}"
    }
    fn schema(&self) -> serde_json::Value {
        schema_of::<CopyMoveArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<CopyMoveArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, args: &serde_json::Value) -> Risk {
        match decode::<CopyMoveArgs>(args.clone()) {
            Ok(a) if a.overwrite => Risk::Destructive,
            _ => Risk::FileSystem,
        }
    }
    fn title(&self, args: &serde_json::Value) -> String {
        match decode::<CopyMoveArgs>(args.clone()) {
            Ok(a) => oa_i18n::tf("Copying {} → {}", &[&a.from, &a.to]),
            Err(_) => oa_i18n::t("Copying a file"),
        }
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = crate::document::parse_args::<CopyMoveArgs>(args)?;
            copy_move(ctx, &args, false)
        })
    }
}

impl Tool for FileMove {
    fn name(&self) -> &'static str {
        "file.move"
    }
    fn description(&self) -> &'static str {
        "Move or rename a file (rename = move within the same folder; changing only the extension \
         does NOT convert the format; use document.save with a new extension for that). Example: \
         {\"from\":\"draft.docx\",\"to\":\"final.docx\"}"
    }
    fn schema(&self) -> serde_json::Value {
        schema_of::<CopyMoveArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<CopyMoveArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, args: &serde_json::Value) -> Risk {
        match decode::<CopyMoveArgs>(args.clone()) {
            Ok(a) if a.overwrite => Risk::Destructive,
            _ => Risk::FileSystem,
        }
    }
    fn title(&self, args: &serde_json::Value) -> String {
        match decode::<CopyMoveArgs>(args.clone()) {
            Ok(a) => oa_i18n::tf("Moving {} → {}", &[&a.from, &a.to]),
            Err(_) => oa_i18n::t("Moving a file"),
        }
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = crate::document::parse_args::<CopyMoveArgs>(args)?;
            copy_move(ctx, &args, true)
        })
    }
}

// ---- file.delete ------------------------------------------------------------------------------

/// Arguments of `file.delete`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DeleteArgs {
    /// File to move to the Recycle Bin (absolute, or relative to the Desktop / output folder).
    pub path: String,
}

/// `file.delete` — to the Recycle Bin, never permanent.
pub struct FileDelete;

impl Tool for FileDelete {
    fn name(&self) -> &'static str {
        "file.delete"
    }
    fn description(&self) -> &'static str {
        "Move a file to the Recycle Bin (it can be restored; nothing is deleted permanently). Only \
         when the user asked for it; always needs the user's approval. Example: {\"path\":\"old.docx\"}"
    }
    fn schema(&self) -> serde_json::Value {
        schema_of::<DeleteArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<DeleteArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Destructive
    }
    fn title(&self, args: &serde_json::Value) -> String {
        match decode::<DeleteArgs>(args.clone()) {
            Ok(a) => oa_i18n::tf("Moving to the Recycle Bin: {}", &[&a.path]),
            Err(_) => oa_i18n::t("Deleting a file"),
        }
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = crate::document::parse_args::<DeleteArgs>(args)?;
            let path = existing_file(ctx, &args.path)?;
            ctx.services.recycle(&path).map_err(ToolError::Fatal)?;
            if path.exists() {
                return Err(ToolError::Fatal(format!(
                    "{} is still there after moving it to the Recycle Bin",
                    path.display()
                )));
            }
            Ok(out(
                serde_json::json!({ "recycled": true, "path": path.display().to_string() }),
                oa_i18n::tf("Moved to the Recycle Bin: {}", &[&path.display().to_string()]),
            ))
        })
    }
}

// ---- file.list --------------------------------------------------------------------------------

/// Arguments of `file.list`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ListArgs {
    /// Folder to list (absolute, or relative to the Desktop / output folder); empty = that default folder.
    #[serde(default)]
    pub folder: String,
}

/// `file.list` — the files and folders in one folder (not recursive).
pub struct FileList;

impl Tool for FileList {
    fn name(&self) -> &'static str {
        "file.list"
    }
    fn description(&self) -> &'static str {
        "List a folder (files with size and modification time, and sub-folders; not recursive). \
         Example: {\"folder\":\"%USERPROFILE%\\\\Documents\"}"
    }
    fn schema(&self) -> serde_json::Value {
        schema_of::<ListArgs>()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        oa_agent::args::check_as::<ListArgs>(args)
    }
    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }
    fn looks_at(&self, args: &serde_json::Value) -> Vec<String> {
        looks_at(args["folder"].as_str())
    }
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }
    fn title(&self, args: &serde_json::Value) -> String {
        match decode::<ListArgs>(args.clone()) {
            Ok(a) if !a.folder.trim().is_empty() => oa_i18n::tf("Listing the folder {}", &[&a.folder]),
            _ => oa_i18n::t("Listing a folder"),
        }
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = crate::document::parse_args::<ListArgs>(args)?;
            let dir = if args.folder.trim().is_empty() {
                default_dir(ctx)
            } else {
                resolve(ctx, &args.folder)?
            };
            let entries = std::fs::read_dir(&dir)
                .map_err(|e| ToolError::InvalidArgs(format!("cannot list {}: {e}", dir.display())))?;
            let mut files = Vec::new();
            let mut folders = Vec::new();
            for e in entries.flatten().take(500) {
                let name = e.file_name().to_string_lossy().into_owned();
                match e.metadata() {
                    Ok(m) if m.is_dir() => folders.push(name),
                    Ok(m) => files.push(serde_json::json!({ "name": name, "bytes": m.len() })),
                    Err(_) => {}
                }
            }
            let n = files.len() + folders.len();
            Ok(out(
                serde_json::json!({ "folder": dir.display().to_string(), "files": files, "folders": folders }),
                oa_i18n::tf("{} items", &[&n.to_string()]),
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_and_documents_in_a_path_are_the_users_own() {
        let (desk, docs) = (Path::new("/home/FPP/Desktop"), Path::new("/home/FPP/Documents"));
        let none = |_: &Path| false;
        let map = |raw: &str| known_folder_path(raw, desk, docs, &none);
        assert_eq!(map("Desktop"), Some(desk.to_path_buf()), "not Desktop\\Desktop");
        assert_eq!(map("desktop\\报告.docx"), Some(desk.join("报告.docx")));
        assert_eq!(map("桌面/a/b.txt"), Some(desk.join("a").join("b.txt")));
        assert_eq!(map("Documents"), Some(docs.to_path_buf()));
        assert_eq!(map("我的文档\\x.md"), Some(docs.join("x.md")));
        // A guessed home that is not on this computer.
        assert_eq!(map(r"C:\Users\user\Desktop\猫.png"), Some(desk.join("猫.png")));
        assert_eq!(map(r"C:\Users\me\Documents"), Some(docs.to_path_buf()));
        // The real home, other folders, other names: unchanged.
        let real = |p: &Path| p.to_string_lossy().eq_ignore_ascii_case(r"C:\Users\FPP");
        assert_eq!(
            known_folder_path(r"C:\Users\FPP\Desktop\a.txt", desk, docs, &real),
            None
        );
        assert_eq!(map(r"C:\Users\me\Downloads\a.txt"), None);
        assert_eq!(map(r"D:\work\Desktop\a.txt"), None);
        assert_eq!(map("notes.md"), None);
        assert_eq!(map("%USERPROFILE%\\Desktop"), None);
    }

    #[test]
    fn a_look_in_the_desktop_is_the_agents_own() {
        let mine = crate::document::desktop().join("out.md");
        assert!(looks_at(Some(&mine.display().to_string())).is_empty());
        assert!(looks_at(None).is_empty() && looks_at(Some(" ")).is_empty());
        let other = if cfg!(windows) {
            r"D:\elsewhere\a.md"
        } else {
            "/elsewhere/a.md"
        };
        assert_eq!(looks_at(Some(other)), vec![other.to_owned()]);
    }

    #[test]
    fn climbing_out_is_refused_and_env_vars_expand() {
        assert!(normalise(Path::new(r"C:\a\..\b")).is_err());
        assert_eq!(
            normalise(Path::new(r"C:\a\.\b")).ok(),
            Some(PathBuf::from(r"C:\a\b"))
        );
        // SAFETY-free: reading, not setting, the environment.
        if let Ok(home) = std::env::var("USERPROFILE") {
            assert_eq!(
                expand_env(r"%USERPROFILE%\Documents"),
                format!(r"{home}\Documents")
            );
        }
        assert_eq!(
            expand_env("%NO_SUCH_VAR_OA%\\x"),
            "%NO_SUCH_VAR_OA%\\x",
            "unknown variables stay"
        );
    }

    #[test]
    fn inside_is_case_insensitive_and_segment_aware() {
        assert!(inside(
            Path::new(r"C:\Users\A\Desktop\x.docx"),
            Path::new(r"c:\users\a\desktop")
        ));
        assert!(!inside(
            Path::new(r"C:\Users\A\DesktopOld\x.docx"),
            Path::new(r"C:\Users\A\Desktop")
        ));
    }
}
