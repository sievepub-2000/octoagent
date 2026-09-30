//! `.octheme` theme packs: a zip with `theme.toml` (+ optional preview.png,
//! fonts/, LICENSE). Validation: size, zip-slip, id format, SemVer, app
//! version range and the WCAG contrast gate (§6.12.3).

use std::io::Read;
use std::path::Path;

use crate::error::ThemeError;
use crate::tomlfmt::ThemeFile;

/// Largest accepted total uncompressed size of a pack (20 MB).
pub const MAX_PACK_BYTES: u64 = 20 * 1024 * 1024;

/// Archive-internal path of the theme definition.
pub const THEME_TOML_PATH: &str = "theme.toml";

/// id must be reverse-DNS: `^[a-z0-9]+(\.[a-z0-9-]+)+$`
pub fn is_valid_pack_id(id: &str) -> bool {
    let mut parts = id.split('.');
    let first = parts.next().unwrap_or("");
    let ok_first = !first.is_empty()
        && first
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest: Vec<&str> = parts.collect();
    let ok_rest = !rest.is_empty()
        && rest.iter().all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        });
    ok_first && ok_rest
}

/// Read and structurally validate a `.octheme` archive (no install).
pub fn read_pack(path: &Path) -> Result<ThemeFile, ThemeError> {
    let file = std::fs::File::open(path)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| ThemeError::Zip(e.to_string()))?;
    check_no_zip_slip(&mut archive)?;
    let raw = read_zip_entry(&mut archive, THEME_TOML_PATH)?
        .ok_or_else(|| ThemeError::InvalidPack("missing theme.toml".to_string()))?;
    parse_theme_toml(&raw)
}

/// Parse + structurally validate `theme.toml` bytes.
pub fn parse_theme_toml(bytes: &[u8]) -> Result<ThemeFile, ThemeError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| ThemeError::InvalidPack(format!("theme.toml is not UTF-8: {e}")))?;
    let file = ThemeFile::from_toml(text)?;
    validate_structure(&file)?;
    Ok(file)
}

/// Structural checks shared by install and scan: id, SemVer, app_version.
pub fn validate_structure(file: &ThemeFile) -> Result<(), ThemeError> {
    let meta = file
        .meta
        .as_ref()
        .ok_or_else(|| ThemeError::InvalidPack("missing [meta] section".to_string()))?;
    if !is_valid_pack_id(&meta.id) {
        return Err(ThemeError::InvalidPack(format!(
            "theme id '{}' must be reverse-DNS like com.example.ocean",
            meta.id
        )));
    }
    semver::Version::parse(&meta.version)
        .map_err(|e| ThemeError::InvalidPack(format!("theme version is not SemVer: {e}")))?;
    let req_text = if meta.app_version.is_empty() {
        "*"
    } else {
        &meta.app_version
    };
    let req = semver::VersionReq::parse(req_text)
        .map_err(|e| ThemeError::InvalidPack(format!("app_version requirement: {e}")))?;
    let actual = semver::Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| ThemeError::InvalidPack(format!("built-in app version is invalid: {e}")))?;
    if !req.matches(&actual) {
        return Err(ThemeError::Incompatible {
            required: req_text.to_string(),
            actual: env!("CARGO_PKG_VERSION").to_string(),
        });
    }
    Ok(())
}

/// Read one archive entry if present.
pub fn read_zip_entry<R: Read + std::io::Seek>(
    reader: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<Option<Vec<u8>>, ThemeError> {
    let mut file = match reader.by_name(name) {
        Ok(f) => f,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(ThemeError::Zip(e.to_string())),
    };
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    Ok(Some(buf))
}

/// Reject zip-slip entries and oversized archives.
pub(crate) fn check_no_zip_slip<R: Read + std::io::Seek>(
    reader: &mut zip::ZipArchive<R>,
) -> Result<(), ThemeError> {
    let mut total: u64 = 0;
    for i in 0..reader.len() {
        let entry = reader.by_index(i).map_err(|e| ThemeError::Zip(e.to_string()))?;
        let name = entry.name().to_string();
        if is_unsafe_path(&name) {
            return Err(ThemeError::InvalidPack(format!("unsafe path in archive: {name}")));
        }
        total = total.saturating_add(entry.size());
        if total > MAX_PACK_BYTES {
            return Err(ThemeError::InvalidPack(format!(
                "unpacked size {total} exceeds {} bytes",
                MAX_PACK_BYTES
            )));
        }
    }
    Ok(())
}

/// True when an archive entry escapes the installation directory.
pub(crate) fn is_unsafe_path(name: &str) -> bool {
    // Rooted in either separator style (`\evil` joins to the root of the drive on Windows),
    // drive-qualified (`C:x`, a colon never belongs in a file name there), or climbing (`..`).
    name.starts_with(['/', '\\']) || name.contains(':') || name.split(['/', '\\']).any(|seg| seg == "..")
}

/// Extract a validated pack into `dest`.
pub(crate) fn unpack_pack(pack_path: &Path, dest: &Path) -> Result<(), ThemeError> {
    let file = std::fs::File::open(pack_path)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| ThemeError::Zip(e.to_string()))?;
    check_no_zip_slip(&mut archive)?;
    std::fs::create_dir_all(dest)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| ThemeError::Zip(e.to_string()))?;
        let name = entry.name().to_string();
        if is_unsafe_path(&name) {
            return Err(ThemeError::InvalidPack(format!("unsafe path in archive: {name}")));
        }
        if name.starts_with('.') {
            continue; // hidden junk at the archive root
        }
        // Joined through the archive's own check as well: nothing may land outside `dest`.
        let Some(rel) = entry.enclosed_name() else {
            return Err(ThemeError::InvalidPack(format!("unsafe path in archive: {name}")));
        };
        let out = dest.join(rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&out)?;
        } else {
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            std::fs::write(&out, buf)?;
        }
    }
    Ok(())
}

/// Build the `.octheme` archive bytes for a theme file (used by `export`).
pub fn build_pack_bytes(file: &ThemeFile) -> Result<Vec<u8>, ThemeError> {
    use zip::write::SimpleFileOptions;

    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    writer
        .start_file(THEME_TOML_PATH, options)
        .map_err(|e| ThemeError::Zip(e.to_string()))?;
    let toml_text = file.to_toml()?;
    std::io::Write::write_all(&mut writer, toml_text.as_bytes())
        .map_err(|e| ThemeError::Zip(e.to_string()))?;
    let out = writer.finish().map_err(|e| ThemeError::Zip(e.to_string()))?;
    Ok(out.into_inner())
}
