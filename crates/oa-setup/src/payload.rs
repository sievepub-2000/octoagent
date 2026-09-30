//! The program's files, as a zip appended to the installer, and the list of what was installed
//! (so uninstalling removes exactly that and nothing else).

use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

/// File in the install folder listing the installed files (one relative path per line).
pub const MANIFEST: &str = "install-manifest.txt";
/// Entry of the payload holding the version.
pub const VERSION_ENTRY: &str = "version.txt";

/// Builds the payload: `files` are (name in the install folder, contents).
pub fn build(files: &[(String, Vec<u8>)], version: &str) -> Result<Vec<u8>, String> {
    let mut out = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut out);
        let options =
            zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, bytes) in files {
            zip.start_file(name.replace('\\', "/"), options)
                .map_err(|e| e.to_string())?;
            zip.write_all(bytes).map_err(|e| e.to_string())?;
        }
        zip.start_file(VERSION_ENTRY, options)
            .map_err(|e| e.to_string())?;
        zip.write_all(version.as_bytes()).map_err(|e| e.to_string())?;
        zip.finish().map_err(|e| e.to_string())?;
    }
    Ok(out.into_inner())
}

/// Entry holding the Windows Installer ProductCode of the MSI in the payload.
pub const PRODUCT_CODE_ENTRY: &str = "product-code.txt";

/// Name of the Windows Installer package in the payload, when it carries one (0.1.8 and later:
/// the setup program is then only a bootstrapper for `msiexec`).
pub fn msi_entry<R: Read + Seek>(archive: &zip::ZipArchive<R>) -> Option<String> {
    archive
        .file_names()
        .find(|n| n.to_ascii_lowercase().ends_with(".msi") && !n.contains('/'))
        .map(str::to_owned)
}

/// The bytes of one payload entry.
pub fn read_entry<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, name: &str) -> Option<Vec<u8>> {
    let mut entry = archive.by_name(name).ok()?;
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// The installer: the setup program with the payload appended.
#[must_use]
pub fn installer(stub: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(stub.len() + payload.len());
    out.extend_from_slice(stub);
    out.extend_from_slice(payload);
    out
}

/// The payload inside an installer file (the zip reader skips the program in front of it).
pub fn open(path: &Path) -> Result<zip::ZipArchive<std::fs::File>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    zip::ZipArchive::new(file).map_err(|_| {
        "this setup program carries no OctoAgent files (build it with cargo xtask dist)".to_owned()
    })
}

/// Version recorded in the payload.
pub fn version<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> Option<String> {
    let mut entry = archive.by_name(VERSION_ENTRY).ok()?;
    let mut s = String::new();
    entry.read_to_string(&mut s).ok()?;
    Some(s.trim().to_owned())
}

/// Length of the program in front of the payload (the uninstaller is that part alone).
#[must_use]
pub fn stub_len<R: Read + Seek>(archive: &zip::ZipArchive<R>) -> u64 {
    archive.offset()
}

/// Writes every file of the payload into `dir`, replacing older versions, and records them in
/// the manifest. A file in use (the running program) is renamed out of the way first: Windows
/// allows renaming a running executable, and the old copy is deleted when possible.
pub fn install<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, dir: &Path) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut installed = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        if entry.is_dir() || entry.name() == VERSION_ENTRY {
            continue;
        }
        let rel = entry
            .enclosed_name()
            .ok_or_else(|| format!("unsafe path in the payload: {}", entry.name()))?;
        let target = dir.join(&rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        let fresh = target.with_extension("oa-new");
        std::fs::write(&fresh, &bytes).map_err(|e| format!("{}: {e}", fresh.display()))?;
        if target.exists() && std::fs::rename(&fresh, &target).is_err() {
            let old = target.with_extension("oa-old");
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&target, &old).map_err(|e| format!("{} is in use: {e}", target.display()))?;
            let _ = std::fs::remove_file(&old);
        }
        if fresh.exists() {
            std::fs::rename(&fresh, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        }
        installed.push(rel);
    }
    Ok(installed)
}

/// Records the installed files (relative to `dir`), adding `extra` (e.g. the uninstaller).
pub fn write_manifest(dir: &Path, files: &[PathBuf], extra: &[&str]) -> Result<(), String> {
    let mut lines: Vec<String> = files
        .iter()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect();
    lines.extend(extra.iter().map(|s| (*s).to_owned()));
    lines.push(MANIFEST.to_owned());
    lines.sort();
    lines.dedup();
    std::fs::write(dir.join(MANIFEST), lines.join("\n") + "\n").map_err(|e| e.to_string())
}

/// Whether `root` may be deleted wholesale as OctoAgent's own data: only a folder named
/// `OctoAgent`. With `OA_DATA_DIR` set, the data root is whatever folder the user pointed at
/// (a project folder, a drive), and deleting it recursively would take their files with it.
pub fn is_own_data_root(root: &Path) -> bool {
    root.file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("OctoAgent"))
        && root.parent().is_some_and(|p| p.parent().is_some())
}

/// Removes what the manifest lists, then empty folders, then `dir` if nothing else is in it.
/// Files the user put there are left alone. Returns the files that could not be removed.
pub fn uninstall(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let manifest = std::fs::read_to_string(dir.join(MANIFEST))
        .map_err(|_| format!("{} has no installation record ({MANIFEST})", dir.display()))?;
    let mut left = Vec::new();
    let mut folders = Vec::new();
    for line in manifest.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.contains("..") || Path::new(line).is_absolute() {
            continue;
        }
        let path = dir.join(line);
        if path.exists() && std::fs::remove_file(&path).is_err() {
            left.push(path.clone());
        }
        let mut parent = path.parent();
        while let Some(p) = parent.filter(|p| *p != dir && p.starts_with(dir)) {
            folders.push(p.to_path_buf());
            parent = p.parent();
        }
    }
    folders.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for f in folders {
        let _ = std::fs::remove_dir(f);
    }
    let _ = std::fs::remove_dir(dir);
    Ok(left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_folders_named_octoagent_are_deleted_as_user_data() {
        let p = |s: &str| std::path::PathBuf::from(s.replace('/', std::path::MAIN_SEPARATOR_STR));
        assert!(is_own_data_root(&p("/Users/a/AppData/Local/OctoAgent")));
        assert!(is_own_data_root(&p("/Users/a/AppData/Roaming/octoagent")));
        // OA_DATA_DIR pointing at a project folder or a drive: never deleted wholesale.
        assert!(!is_own_data_root(&p("/cc-workspace")));
        assert!(!is_own_data_root(&p("/Users/a/AppData/Local")));
        assert!(!is_own_data_root(&p("/")));
        assert!(
            !is_own_data_root(&p("/OctoAgent")),
            "a folder right under the root"
        );
    }

    #[test]
    fn an_installer_installs_upgrades_and_uninstalls_only_its_files() {
        let work = tempfile::tempdir().unwrap();
        let payload = build(
            &[
                ("octoagent.exe".into(), b"program v1".to_vec()),
                ("docs/readme.txt".into(), b"hello".to_vec()),
            ],
            "1.0.0",
        )
        .unwrap();
        let setup = work.path().join("OctoAgent-Setup.exe");
        std::fs::write(&setup, installer(b"MZ this is the setup program", &payload)).unwrap();

        let mut archive = open(&setup).unwrap();
        assert_eq!(version(&mut archive).as_deref(), Some("1.0.0"));
        assert_eq!(stub_len(&archive), 28, "the program in front of the zip");
        let dir = work.path().join("octoagent");
        let files = install(&mut archive, &dir).unwrap();
        write_manifest(&dir, &files, &[crate::UNINSTALL_EXE]).unwrap();
        assert_eq!(std::fs::read(dir.join("octoagent.exe")).unwrap(), b"program v1");
        assert_eq!(
            std::fs::read_to_string(dir.join("docs/readme.txt")).unwrap(),
            "hello"
        );

        // Upgrade in place.
        let v2 = build(&[("octoagent.exe".into(), b"program v2".to_vec())], "1.1.0").unwrap();
        std::fs::write(&setup, installer(b"MZ", &v2)).unwrap();
        let mut archive = open(&setup).unwrap();
        let files = install(&mut archive, &dir).unwrap();
        write_manifest(&dir, &files, &[crate::UNINSTALL_EXE]).unwrap();
        assert_eq!(std::fs::read(dir.join("octoagent.exe")).unwrap(), b"program v2");

        // Uninstall leaves what the user added.
        std::fs::write(dir.join("my-notes.txt"), "mine").unwrap();
        std::fs::write(dir.join(crate::UNINSTALL_EXE), "stub").unwrap();
        let left = uninstall(&dir).unwrap();
        assert!(left.is_empty(), "{left:?}");
        assert!(!dir.join("octoagent.exe").exists() && !dir.join(MANIFEST).exists());
        assert!(dir.join("my-notes.txt").exists(), "not ours: kept");
    }

    #[test]
    fn a_setup_without_payload_says_so() {
        let work = tempfile::tempdir().unwrap();
        let bare = work.path().join("oa-setup.exe");
        std::fs::write(&bare, b"MZ just the program").unwrap();
        assert!(open(&bare).unwrap_err().contains("cargo xtask dist"));
        assert!(uninstall(work.path()).is_err(), "no record: nothing is deleted");
    }
}
