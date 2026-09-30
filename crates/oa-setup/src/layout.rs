//! Where OctoAgent is installed.

use std::path::{Path, PathBuf};

/// The default folder: `D:\Program Files\OctoAgent` when there is a D: drive (the 1.0
/// requirement), else `<ProgramFiles>\OctoAgent`, else `C:\Program Files\OctoAgent`.
#[must_use]
pub fn default_dir(d_drive: bool, program_files: Option<&Path>) -> PathBuf {
    if d_drive {
        return PathBuf::from(r"D:\Program Files\OctoAgent");
    }
    program_files.map_or_else(
        || PathBuf::from(r"C:\Program Files\OctoAgent"),
        |p| p.join("OctoAgent"),
    )
}

/// Whether `dir` is under a Program Files folder (writing there needs administrator rights).
#[must_use]
pub fn under_program_files(dir: &Path) -> bool {
    dir.components().any(|c| {
        let s = c.as_os_str().to_string_lossy().to_ascii_lowercase();
        s == "program files" || s == "program files (x86)"
    })
}

/// A folder a user picked is used as it is, unless it is a drive root or an existing folder with
/// other things in it: then `octoagent` is added below it, so uninstalling never empties
/// someone's folder.
#[must_use]
pub fn chosen_dir(picked: &Path, non_empty: bool) -> PathBuf {
    let is_root = picked.parent().is_none()
        || picked.components().count() <= 2 && picked.to_string_lossy().ends_with(['\\', '/']);
    let already_ours =
        picked.join(crate::MAIN_EXE).exists() || picked.join(crate::payload::MANIFEST).exists();
    if (is_root || non_empty) && !already_ours {
        picked.join("octoagent")
    } else {
        picked.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_d_drive_is_preferred() {
        assert_eq!(
            default_dir(true, None),
            PathBuf::from(r"D:\Program Files\OctoAgent")
        );
        assert_eq!(
            default_dir(false, Some(Path::new(r"C:\Program Files"))),
            PathBuf::from(r"C:\Program Files").join("OctoAgent")
        );
        assert!(under_program_files(Path::new(r"D:\Program Files\OctoAgent")) || cfg!(not(windows)));
    }

    #[test]
    fn a_busy_folder_gets_a_subfolder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), "x").unwrap();
        assert_eq!(chosen_dir(dir.path(), true), dir.path().join("octoagent"));
        assert_eq!(chosen_dir(dir.path(), false), dir.path());
        std::fs::write(dir.path().join(crate::MAIN_EXE), "x").unwrap();
        assert_eq!(
            chosen_dir(dir.path(), true),
            dir.path(),
            "an existing installation is upgraded in place"
        );
    }
}
