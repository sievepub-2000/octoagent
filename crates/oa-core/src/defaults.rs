//! Built-in files the user may edit (prompts, language catalogs, themes; layout decision
//! 2026-10-01).
//!
//! The program writes its built-in text into a folder of the install layout so it can be seen and
//! changed there. A record (`.octoagent-defaults`) keeps a hash of what was written: a file the
//! user never touched is replaced when a new version ships a new text, a file the user edited is
//! left exactly as it is, and a file the user deleted is written again only when the built-in
//! text changes (deleting is how one gets the default back).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const RECORD: &str = ".octoagent-defaults";

/// FNV-1a 64 of `bytes` as 16 hex digits (stable across versions and platforms).
fn hash(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Record `rel` as written with `content`, unless the record already has it: for files an
/// older version put there without a record. A later [`sync`] then treats a file still equal to
/// `content` as unedited, and a missing one as deleted on purpose.
pub fn adopt(dir: &Path, rel: &str, content: &str) -> std::io::Result<()> {
    let record_path = dir.join(RECORD);
    let mut text = std::fs::read_to_string(&record_path).unwrap_or_default();
    if text
        .lines()
        .any(|l| l.split_once('\t').is_some_and(|(p, _)| p == rel))
    {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!("{rel}\t{}\n", hash(content.as_bytes())));
    std::fs::create_dir_all(dir)?;
    std::fs::write(&record_path, text)
}

/// What happened to each file in one [`sync`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Written because missing (first run) or replaced because unedited and changed.
    pub written: Vec<PathBuf>,
    /// Left alone because the user edited them.
    pub kept: Vec<PathBuf>,
}

/// Bring `dir` up to date with `files` (path relative to `dir` with `/`, built-in content).
pub fn sync(dir: &Path, files: &[(String, String)]) -> std::io::Result<SyncReport> {
    let record_path = dir.join(RECORD);
    let mut record: BTreeMap<String, String> = std::fs::read_to_string(&record_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(p, h)| (p.to_owned(), h.to_owned()))
        .collect();
    let mut report = SyncReport::default();
    // Every built-in text is the one last written or noted: nothing can need writing, so the
    // files themselves are not read (this runs before the first window, 0.1.22 S1).
    if files
        .iter()
        .all(|(rel, content)| record.get(rel).is_some_and(|h| *h == hash(content.as_bytes())))
    {
        return Ok(report);
    }
    for (rel, content) in files {
        let mut path = dir.to_path_buf();
        for part in rel.split('/') {
            path.push(part);
        }
        let new_hash = hash(content.as_bytes());
        let written_hash = record.get(rel).cloned();
        let on_disk = std::fs::read(&path).ok();
        let write = match (&on_disk, &written_hash) {
            // Never written, or deleted by the user and the built-in text changed since.
            (None, None) => true,
            (None, Some(old)) => *old != new_hash,
            // Unedited (still what we wrote) and the built-in text changed.
            (Some(bytes), Some(old)) => hash(bytes) == *old && *old != new_hash,
            // There before any record (written by hand or by an older version): the user's.
            (Some(_), None) => false,
        };
        if write {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, content.as_bytes())?;
            record.insert(rel.clone(), new_hash);
            report.written.push(path);
        } else if on_disk
            .as_ref()
            .is_some_and(|b| written_hash.as_deref() != Some(hash(b).as_str()))
        {
            report.kept.push(path);
        } else if on_disk.is_none() && written_hash.is_some() {
            // Deleted on purpose: remember the current default so a later version can bring
            // a changed text back.
            record.insert(rel.clone(), new_hash);
        }
    }
    std::fs::create_dir_all(dir)?;
    let text: String = record.iter().map(|(p, h)| format!("{p}\t{h}\n")).collect();
    std::fs::write(&record_path, text)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unchanged_version_leaves_the_folder_alone() {
        let tmp = std::env::temp_dir().join(format!("oa-defaults-same-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let v1 = vec![("a.md".to_owned(), "one".to_owned())];
        assert_eq!(sync(&tmp, &v1).expect("first").written.len(), 1);
        std::fs::write(tmp.join("a.md"), "mine").expect("edit");
        assert_eq!(sync(&tmp, &v1).expect("again"), SyncReport::default());
        assert_eq!(std::fs::read_to_string(tmp.join("a.md")).expect("a"), "mine");
        std::fs::remove_file(tmp.join("a.md")).expect("delete");
        assert_eq!(sync(&tmp, &v1).expect("deleted"), SyncReport::default());
        assert!(!tmp.join("a.md").exists(), "deleted on purpose stays deleted");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn unedited_files_follow_new_versions_and_edited_ones_stay() {
        let tmp = std::env::temp_dir().join(format!("oa-defaults-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let v1 = vec![
            ("a.md".to_owned(), "one".to_owned()),
            ("sub/b.md".to_owned(), "two".to_owned()),
        ];
        let r = sync(&tmp, &v1).expect("first");
        assert_eq!(r.written.len(), 2);
        assert_eq!(
            std::fs::read_to_string(tmp.join("sub").join("b.md")).expect("b"),
            "two"
        );
        // The user edits a.md; a new version changes both texts.
        std::fs::write(tmp.join("a.md"), "mine").expect("edit");
        let v2 = vec![
            ("a.md".to_owned(), "one v2".to_owned()),
            ("sub/b.md".to_owned(), "two v2".to_owned()),
        ];
        let r = sync(&tmp, &v2).expect("second");
        assert_eq!(
            std::fs::read_to_string(tmp.join("a.md")).expect("a"),
            "mine",
            "edited: kept"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.join("sub").join("b.md")).expect("b"),
            "two v2"
        );
        assert_eq!(r.kept.len(), 1);
        // Deleted by the user: stays deleted until the default changes again.
        std::fs::remove_file(tmp.join("sub").join("b.md")).expect("rm");
        sync(&tmp, &v2).expect("third");
        assert!(!tmp.join("sub").join("b.md").exists());
        let v3 = vec![("sub/b.md".to_owned(), "two v3".to_owned())];
        sync(&tmp, &v3).expect("fourth");
        assert_eq!(
            std::fs::read_to_string(tmp.join("sub").join("b.md")).expect("b"),
            "two v3"
        );
        // A file that was there before any record is the user's.
        std::fs::write(tmp.join("c.md"), "hand made").expect("c");
        sync(&tmp, &[("c.md".to_owned(), "built-in".to_owned())]).expect("fifth");
        assert_eq!(std::fs::read_to_string(tmp.join("c.md")).expect("c"), "hand made");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
