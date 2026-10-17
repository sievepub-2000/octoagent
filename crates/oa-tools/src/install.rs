//! Installing an extension (skill, plugin, MCP server, command-line tool) from a folder or a
//! .zip (S7): staged, size-limited, checked, then moved into place in one rename.
//!
//! 1. The source is copied (or unpacked) into `<root>\.staging\<unique>`, under limits: at most
//!    200 MB unpacked, 10 000 files, 16 levels, no entry that expands more than 100-fold; zip
//!    entries that climb out, name a stream (`a:b`), a device (`CON`, `LPT1.txt`), end in a dot or
//!    a space, are links, or collide case-insensitively are refused, not skipped.
//! 2. A single top folder (a GitHub zip) is unwrapped; `__MACOSX` and `.DS_Store` are dropped.
//! 3. The caller's check runs on the staged folder.
//! 4. Only then the folder takes its place under `<root>\<key>`. An extension already there under
//!    that key is replaced (an update) and handed back, so the caller can send it to the Recycle
//!    Bin; nothing is ever installed twice as `name-2`.
//!
//! Any failure removes the staged copy; the installed one is never touched before step 4.

use std::path::{Component, Path, PathBuf};

/// Most bytes an extension may unpack to.
pub const MAX_BYTES: u64 = 200 * 1024 * 1024;
/// Most files.
pub const MAX_FILES: usize = 10_000;
/// Deepest folder nesting.
pub const MAX_DEPTH: usize = 16;
/// Largest expansion of one zip entry (uncompressed / compressed).
pub const MAX_RATIO: u64 = 100;
/// The folder the installer stages in (the guard's watcher skips it).
pub const STAGING: &str = ".staging";

/// What an install did.
#[derive(Debug)]
pub struct Installed {
    /// The extension's folder now.
    pub dir: PathBuf,
    /// The folder it replaced (moved aside; the caller recycles it), for an update.
    pub replaced: Option<PathBuf>,
}

/// A folder name from an extension's name: lower case letters, digits, `.`, `_`, `-`.
#[must_use]
pub fn key_of(name: &str) -> String {
    let mut key: String = name
        .trim()
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else if c.is_alphanumeric() {
                // Chinese and other letters stay readable in the folder name.
                c
            } else {
                '-'
            }
        })
        .collect();
    key = key.trim_matches(['-', '.']).to_owned();
    // Cut first, then trim again: Windows drops a folder name's trailing dot.
    let key: String = key
        .chars()
        .take(64)
        .collect::<String>()
        .trim_end_matches(['-', '.'])
        .to_owned();
    if key.is_empty() {
        "extension".to_owned()
    } else if reserved(&key) {
        // `con` (or `con.x`) would name the console, not a folder.
        format!("extension-{key}")
    } else {
        key
    }
}

/// Device names Windows reserves whatever the extension (`CON.txt` is `CON`).
fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
}

/// Why a path inside an extension is refused, if it is.
fn bad_component(part: &str) -> Option<String> {
    if part.contains(':') {
        return Some(format!("“{part}” names a stream or a drive"));
    }
    if part.ends_with('.') || part.ends_with(' ') {
        return Some(format!("“{part}” ends in a dot or a space"));
    }
    if reserved(part) {
        return Some(format!("“{part}” is a device name"));
    }
    None
}

/// Files that carry nothing (macOS archives add them).
fn junk(part: &str) -> bool {
    part == "__MACOSX" || part == ".DS_Store" || part == "Thumbs.db"
}

/// A staging folder of its own under `root`.
fn new_stage(root: &Path) -> Result<PathBuf, String> {
    let base = root.join(STAGING);
    std::fs::create_dir_all(&base).map_err(|e| format!("{}: {e}", base.display()))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = base.join(format!("{}-{nanos}", std::process::id()));
    std::fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// Removes the staging folder when the install does not get as far as moving it into place.
struct StageGuard(Option<PathBuf>);

impl Drop for StageGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Counts what is copied in, against the limits.
#[derive(Default)]
struct Budget {
    files: usize,
    bytes: u64,
}

impl Budget {
    fn add(&mut self, bytes: u64) -> Result<(), String> {
        self.files += 1;
        self.bytes += bytes;
        if self.files > MAX_FILES {
            return Err(format!(
                "more than {MAX_FILES} files: pick the extension's own folder"
            ));
        }
        if self.bytes > MAX_BYTES {
            return Err(format!(
                "more than {} MB: pick the extension's own folder",
                MAX_BYTES / 1024 / 1024
            ));
        }
        Ok(())
    }
}

fn copy_folder(from: &Path, to: &Path, depth: usize, budget: &mut Budget) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!(
            "{}: folders nested deeper than {MAX_DEPTH} levels",
            from.display()
        ));
    }
    for e in std::fs::read_dir(from)
        .map_err(|e| format!("{}: {e}", from.display()))?
        .flatten()
    {
        let name = e.file_name().to_string_lossy().into_owned();
        if junk(&name) || name == ".git" {
            continue;
        }
        if let Some(why) = bad_component(&name) {
            return Err(why);
        }
        let kind = e.file_type().map_err(|e| e.to_string())?;
        // A link could point anywhere on the computer.
        if kind.is_symlink() {
            return Err(format!(
                "{} is a link; extensions cannot contain links",
                e.path().display()
            ));
        }
        let target = to.join(&name);
        if kind.is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
            copy_folder(&e.path(), &target, depth + 1, budget)?;
        } else {
            budget.add(e.metadata().map_or(0, |m| m.len()))?;
            std::fs::copy(e.path(), &target).map_err(|e| format!("{}: {e}", target.display()))?;
        }
    }
    Ok(())
}

fn unzip(src: &Path, to: &Path) -> Result<(), String> {
    let file = std::fs::File::open(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("{}: {e}", src.display()))?;
    if zip.len() > MAX_FILES {
        return Err(format!("the archive holds more than {MAX_FILES} entries"));
    }
    let mut budget = Budget::default();
    let mut seen = std::collections::HashSet::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let raw = entry.name().to_owned();
        // The raw name first: Windows path parsing would read `b:stream` as a drive prefix.
        if let Some(why) = raw
            .split(['/', '\\'])
            .filter(|p| !p.is_empty())
            .find_map(bad_component)
        {
            return Err(why);
        }
        let Some(rel) = entry.enclosed_name() else {
            return Err(format!("“{raw}” would land outside the extension's folder"));
        };
        let parts: Vec<String> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(p) => Some(p.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        if parts.iter().any(|p| junk(p)) || parts.is_empty() {
            continue;
        }
        if parts.len() > MAX_DEPTH {
            return Err(format!("“{raw}” is nested deeper than {MAX_DEPTH} levels"));
        }
        if let Some(why) = parts.iter().find_map(|p| bad_component(p)) {
            return Err(why);
        }
        if entry.unix_mode().is_some_and(|m| m & 0o170_000 == 0o120_000) {
            return Err(format!("“{raw}” is a link; extensions cannot contain links"));
        }
        if !seen.insert(parts.join("/").to_lowercase()) {
            return Err(format!(
                "“{raw}” is in the archive twice (names differ only in case)"
            ));
        }
        let out = parts.iter().fold(to.to_path_buf(), |p, part| p.join(part));
        if entry.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            continue;
        }
        let size = entry.size();
        let packed = entry.compressed_size().max(1);
        if size / packed > MAX_RATIO && size > 1024 * 1024 {
            return Err(format!(
                "“{raw}” expands {}-fold; the archive looks malformed",
                size / packed
            ));
        }
        budget.add(size)?;
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut f = std::fs::File::create(&out).map_err(|e| format!("{}: {e}", out.display()))?;
        // Never more than the entry claims: a lying header cannot fill the disk.
        let mut limited = std::io::Read::take(&mut entry, size);
        std::io::copy(&mut limited, &mut f).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A staged folder that holds only one folder (and nothing that matters next to it) is that folder.
fn unwrap_single_folder(stage: &Path) -> Result<PathBuf, String> {
    let entries: Vec<_> = std::fs::read_dir(stage)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter(|e| !junk(&e.file_name().to_string_lossy()))
        .collect();
    if entries.len() == 1 && entries[0].path().is_dir() {
        return Ok(entries[0].path());
    }
    Ok(stage.to_path_buf())
}

/// Copy or unpack `src` (a folder or a .zip) into a staging folder under `root`; the folder that
/// holds the extension there, and the guard that removes the staging folder unless kept.
fn stage(src: &Path, root: &Path) -> Result<(PathBuf, PathBuf), String> {
    let stage = new_stage(root)?;
    let result = (|| {
        if src.is_dir() {
            if src.parent().is_none() {
                return Err(format!(
                    "{} is a whole drive, not an extension folder",
                    src.display()
                ));
            }
            let mut budget = Budget::default();
            copy_folder(src, &stage, 0, &mut budget)?;
        } else if src.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")) {
            unzip(src, &stage)?;
        } else {
            return Err(format!(
                "{}: choose the extension's folder, its manifest, or a .zip",
                src.display()
            ));
        }
        unwrap_single_folder(&stage)
    })();
    match result {
        Ok(content) => Ok((stage, content)),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&stage);
            Err(e)
        }
    }
}

/// Install `src` under `root`. `check` reads the staged folder and returns the extension's name
/// (its folder key comes from it) or why it is not one.
pub fn install(
    src: &Path,
    root: &Path,
    check: impl FnOnce(&Path) -> Result<String, String>,
) -> Result<Installed, String> {
    std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let (stage, content) = stage(src, root)?;
    let mut guard = StageGuard(Some(stage.clone()));
    let name = check(&content)?;
    let key = key_of(&name);
    let dest = root.join(&key);
    let mut replaced = None;
    if dest.exists() {
        // An update: the old folder steps aside first (one rename), then the new one moves in.
        let aside = stage.with_file_name(format!(
            "{}-old",
            stage
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        ));
        std::fs::rename(&dest, &aside)
            .map_err(|e| format!("{} is in use and cannot be updated now: {e}", dest.display()))?;
        if let Err(e) = std::fs::rename(&content, &dest) {
            // Put the old one back: the install changes nothing when it fails.
            let _ = std::fs::rename(&aside, &dest);
            return Err(format!("{}: {e}", dest.display()));
        }
        replaced = Some(aside);
    } else {
        std::fs::rename(&content, &dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    }
    // The staging folder is empty now (or only held the unwrapped folder's parent).
    let _ = std::fs::remove_dir_all(&stage);
    guard.0 = None;
    Ok(Installed { dir: dest, replaced })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_with(path: &Path, entries: &[(&str, &[u8])]) {
        let f = std::fs::File::create(path).expect("zip");
        let mut z = zip::ZipWriter::new(f);
        for (name, body) in entries {
            z.start_file(*name, zip::write::SimpleFileOptions::default())
                .expect("entry");
            z.write_all(body).expect("write");
        }
        z.finish().expect("finish");
    }

    fn skill_check(dir: &Path) -> Result<String, String> {
        let text = std::fs::read_to_string(dir.join("SKILL.md")).map_err(|_| "no SKILL.md".to_owned())?;
        Ok(text
            .lines()
            .next()
            .unwrap_or("x")
            .trim_start_matches("# ")
            .to_owned())
    }

    #[test]
    fn a_zip_with_one_top_folder_is_unwrapped_and_an_update_replaces_the_old_version() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("skills");
        let v1 = tmp.path().join("v1.zip");
        zip_with(
            &v1,
            &[
                ("my-skill/SKILL.md", b"# My Skill\nv1"),
                ("__MACOSX/x", b""),
                ("my-skill/.DS_Store", b""),
            ],
        );
        let a = install(&v1, &root, skill_check).expect("v1");
        assert_eq!(a.dir, root.join("my-skill"));
        assert!(a.replaced.is_none());
        assert!(!a.dir.join(".DS_Store").exists());
        let v2 = tmp.path().join("v2.zip");
        zip_with(&v2, &[("SKILL.md", b"# My Skill\nv2")]);
        let b = install(&v2, &root, skill_check).expect("v2");
        assert_eq!(b.dir, a.dir, "updated in place, not installed twice");
        assert!(
            std::fs::read_to_string(b.dir.join("SKILL.md"))
                .expect("read")
                .contains("v2")
        );
        let old = b.replaced.expect("the old version");
        assert!(
            std::fs::read_to_string(old.join("SKILL.md"))
                .expect("old")
                .contains("v1")
        );
        let staged: Vec<_> = std::fs::read_dir(root.join(STAGING))
            .expect("staging")
            .flatten()
            .collect();
        assert_eq!(
            staged.len(),
            1,
            "only the old version waits there for the Recycle Bin"
        );
    }

    #[test]
    fn unsafe_archives_are_refused_and_leave_nothing_behind() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("skills");
        for (i, bad) in [
            "../evil/SKILL.md",
            "a/b:stream",
            "CON.txt",
            "LPT1",
            "name. /SKILL.md",
            "SKILL.md",
        ]
        .iter()
        .enumerate()
        {
            let z = tmp.path().join(format!("bad{i}.zip"));
            if *bad == "SKILL.md" {
                // Two entries that differ only in case.
                zip_with(&z, &[("SKILL.md", b"# a"), ("skill.md", b"# b")]);
            } else {
                zip_with(&z, &[(bad, b"x"), ("SKILL.md", b"# ok")]);
            }
            assert!(install(&z, &root, skill_check).is_err(), "{bad} must be refused");
        }
        let left: Vec<_> = std::fs::read_dir(&root)
            .expect("root")
            .flatten()
            .filter(|e| e.file_name() != STAGING)
            .collect();
        assert!(left.is_empty(), "nothing installed: {left:?}");
        let staged = std::fs::read_dir(root.join(STAGING))
            .map(|r| r.count())
            .unwrap_or(0);
        assert_eq!(staged, 0, "no staging folder left");
    }

    #[test]
    fn a_zip_bomb_is_refused() {
        let tmp = tempfile::tempdir().expect("tmp");
        let z = tmp.path().join("bomb.zip");
        let f = std::fs::File::create(&z).expect("zip");
        let mut w = zip::ZipWriter::new(f);
        w.start_file("SKILL.md", zip::write::SimpleFileOptions::default())
            .expect("entry");
        let zeros = vec![0u8; 8 * 1024 * 1024];
        w.write_all(&zeros).expect("write");
        w.finish().expect("finish");
        let e = install(&z, &tmp.path().join("skills"), skill_check).unwrap_err();
        assert!(e.contains("expands"), "{e}");
    }

    #[test]
    fn a_failed_check_installs_nothing_and_keeps_the_old_version() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("skills");
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).expect("src");
        std::fs::write(src.join("SKILL.md"), "# Keep\nv1").expect("write");
        install(&src, &root, skill_check).expect("v1");
        std::fs::remove_file(src.join("SKILL.md")).expect("rm");
        std::fs::write(src.join("README.md"), "no skill").expect("write");
        assert!(install(&src, &root, skill_check).is_err());
        assert!(
            std::fs::read_to_string(root.join("keep").join("SKILL.md"))
                .expect("kept")
                .contains("v1")
        );
    }

    #[test]
    fn keys_are_folder_safe_and_device_names_are_known() {
        assert_eq!(key_of("My Skill!"), "my-skill");
        assert_eq!(key_of("论文写作"), "论文写作");
        assert_eq!(key_of("..."), "extension");
        assert_eq!(key_of("CON"), "extension-con");
        assert_eq!(key_of("nul.tool"), "extension-nul.tool");
        assert_eq!(key_of(&format!("{}.x", "a".repeat(63))), "a".repeat(63));
        assert!(reserved("CON") && reserved("com1.txt") && reserved("nul"));
        assert!(!reserved("COM0") && !reserved("console"));
    }
}
