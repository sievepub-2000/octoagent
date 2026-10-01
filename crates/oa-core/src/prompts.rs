//! Prompts the user may edit (layout decision 2026-10-01).
//!
//! Every prompt the program sends to a model has a name and a built-in text. When the prompts
//! folder (`<install>\prompts`) holds `<name>.md`, that file is used instead; a file that is
//! missing, empty, unreadable, not UTF-8 or larger than [`MAX_BYTES`] falls back to the built-in
//! text, so a slip while editing never stops the program. Files are re-read when they change.
//!
//! The protections themselves (approvals, path allow-list, untrusted-content envelope) are code:
//! editing a prompt changes what the model is told, never what it is allowed to do.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

/// Larger files are ignored (a prompt is a page or two of text).
pub const MAX_BYTES: u64 = 256 * 1024;

/// One editable prompt.
#[derive(Debug)]
pub struct Prompt {
    /// File name without `.md`, may contain one folder: `agent/system`, `memory/extract`.
    pub name: &'static str,
    /// What it is for (written into the folder's README).
    pub about: &'static str,
    /// The built-in text.
    pub default: &'static str,
}

static DIR: OnceLock<PathBuf> = OnceLock::new();
type Cache = HashMap<&'static str, (SystemTime, u64, String)>;
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

/// Use `dir` for prompt files from now on (once, at start-up). Without it every prompt is the
/// built-in text (tests, tools).
pub fn set_dir(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The folder prompt files are read from, if one was set.
pub fn dir() -> Option<&'static Path> {
    DIR.get().map(PathBuf::as_path)
}

/// Where `prompt` lives in `dir`.
#[must_use]
pub fn file_of(dir: &Path, prompt: &Prompt) -> PathBuf {
    let mut path = dir.to_path_buf();
    for part in prompt.name.split('/') {
        path.push(part);
    }
    path.set_extension("md");
    path
}

/// The text of `prompt`: the user's file when it is usable, else the built-in text.
pub fn text(prompt: &'static Prompt) -> Cow<'static, str> {
    let Some(dir) = dir() else {
        return Cow::Borrowed(prompt.default);
    };
    read_file(&file_of(dir, prompt), prompt).map_or(Cow::Borrowed(prompt.default), Cow::Owned)
}

fn read_file(path: &Path, prompt: &'static Prompt) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_BYTES {
        return None;
    }
    let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((when, len, text)) = cache.lock().unwrap_or_else(PoisonError::into_inner).get(prompt.name)
        && *when == modified
        && *len == meta.len()
    {
        return Some(text.clone());
    }
    let raw = std::fs::read_to_string(path).ok()?;
    // Notepad saves UTF-8 with a byte-order mark.
    let text = raw.trim_start_matches('\u{feff}').trim().to_owned();
    if text.is_empty() {
        return None;
    }
    cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(prompt.name, (modified, meta.len(), text.clone()));
    Some(text)
}

/// Write the built-in text of every prompt into `dir` (see [`crate::defaults::sync`]: an
/// unedited file follows new versions, an edited one is never touched), plus a README that lists
/// them. Returns the files written.
pub fn write_defaults(dir: &Path, prompts: &[&'static Prompt]) -> std::io::Result<Vec<PathBuf>> {
    let files: Vec<(String, String)> = prompts
        .iter()
        .map(|p| (format!("{}.md", p.name), format!("{}\n", p.default)))
        .collect();
    let written = crate::defaults::sync(dir, &files)?.written;
    let mut readme = String::from(
        "OctoAgent 提示词 / prompts\r\n\r\n\
         这里的每个 .md 文件都是程序发给模型的一段提示词，可以直接修改，保存后下一次调用就生效。\r\n\
         文件被删除、清空或写坏时，程序自动改用内置版本；想恢复默认，删除对应文件后重启程序即可。\r\n\
         修改提示词只改变对模型说的话，不改变权限：审批、路径白名单、不可信内容隔离由程序本身保证。\r\n\r\n\
         Each .md file is a prompt the program sends to a model. Edit it and the next call uses it;\r\n\
         a deleted, empty or broken file falls back to the built-in text (delete a file and restart\r\n\
         to get the default back). Prompts change what the model is told, never what it may do.\r\n\r\n",
    );
    for prompt in prompts {
        readme.push_str(&format!("{}.md\t{}\r\n", prompt.name, prompt.about));
    }
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("README.txt"), readme)?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    static SAMPLE: Prompt = Prompt {
        name: "test/sample",
        about: "a test prompt",
        default: "built-in text",
    };

    #[test]
    fn files_win_and_bad_files_fall_back() {
        let tmp = std::env::temp_dir().join(format!("oa-prompts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let path = file_of(&tmp, &SAMPLE);
        assert!(path.ends_with(Path::new("test").join("sample.md")));
        // No file: built-in.
        assert!(read_file(&path, &SAMPLE).is_none());
        let written = write_defaults(&tmp, &[&SAMPLE]).expect("defaults");
        assert_eq!(written, vec![path.clone()]);
        assert!(tmp.join("README.txt").is_file());
        assert_eq!(read_file(&path, &SAMPLE).as_deref(), Some("built-in text"));
        // Edited (with a byte-order mark, as Notepad writes it): the file wins.
        std::fs::write(&path, "\u{feff}my own words\n").expect("edit");
        assert_eq!(read_file(&path, &SAMPLE).as_deref(), Some("my own words"));
        // Defaults never overwrite an edited file.
        assert!(write_defaults(&tmp, &[&SAMPLE]).expect("again").is_empty());
        // Emptied: built-in again.
        std::fs::write(&path, "  \n").expect("empty");
        assert!(read_file(&path, &SAMPLE).is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
