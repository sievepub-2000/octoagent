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

/// Where the installed program keeps conversations, settings and the knowledge base, for the
/// installer's window. `data_dir_env` is `OA_DATA_DIR` (it moves everything); `installed` is
/// the current installation's folder. Installed copies use the install layout (`config\` and
/// `data\` next to the program, see `oa_config::Paths`), so without the variable the data is
/// in the install folder.
#[must_use]
pub fn data_note(data_dir_env: Option<&Path>, installed: Option<&Path>) -> String {
    if let Some(root) = data_dir_env.filter(|r| !r.as_os_str().is_empty()) {
        return format!(
            "你的对话、设置和知识库保存在 {}（OA_DATA_DIR 指定），升级不会影响它们。",
            root.display()
        );
    }
    match installed {
        Some(dir) => format!(
            "你的对话、设置和知识库保存在当前安装文件夹 {} 的 config 和 data 子文件夹里，升级时保留。",
            dir.display()
        ),
        None => "你的对话、设置和知识库将保存在安装文件夹的 config 和 data 子文件夹里。".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_data_note_names_where_the_data_really_is() {
        let installed = std::path::Path::new(r"D:\Program Files\octoagent");
        let note = super::data_note(None, Some(installed));
        assert!(note.contains(r"D:\Program Files\octoagent") && note.contains("data"));
        assert!(!note.contains("用户数据目录"));
        assert!(super::data_note(None, None).contains("安装文件夹"));
        let env = std::path::Path::new(r"E:\oa");
        assert!(super::data_note(Some(env), Some(installed)).contains(r"E:\oa"));
        assert!(super::data_note(Some(std::path::Path::new("")), None).contains("安装文件夹"));
    }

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
