//! `.oalang` language packs: a zip with `manifest.toml` + `messages/octoagent.po`.

use std::io::Read;
use std::path::Path;

use serde::Deserialize;

use crate::error::I18nError;
use crate::po::{PoFile, parse_po};
use crate::{LangInfo, normalize_locale};

/// Manifest of a language pack (`manifest.toml` inside the archive).
#[derive(Clone, Debug, Deserialize)]
pub struct PackManifest {
    /// Locale tag, normalised on read (e.g. `de-DE`).
    pub locale: String,
    /// Language name in English.
    pub name: String,
    /// Language name in the language itself.
    pub native_name: String,
    /// Pack version (SemVer).
    pub version: String,
    /// Compatible app versions (a `semver::VersionReq`).
    #[serde(rename = "app_version")]
    pub app_version: String,
    /// Pack authors.
    #[serde(default)]
    pub authors: Vec<String>,
    /// Pack license identifier.
    #[serde(default)]
    pub license: String,
}

/// Largest accepted total uncompressed size of a pack (20 MB).
pub const MAX_PACK_BYTES: u64 = 20 * 1024 * 1024;

const MANIFEST_PATH: &str = "manifest.toml";
const PO_PATH: &str = "messages/octoagent.po";

/// Read and validate a `.oalang` pack without installing it.
pub fn read_pack(path: &Path) -> Result<(PackManifest, PoFile), I18nError> {
    let file = std::fs::File::open(path)?;
    let mut reader = zip::ZipArchive::new(file).map_err(|e| I18nError::Zip(e.to_string()))?;
    let manifest_raw = read_zip_entry(&mut reader, MANIFEST_PATH)?
        .ok_or_else(|| I18nError::InvalidPack("missing manifest.toml".to_string()))?;
    let po_raw = read_zip_entry(&mut reader, PO_PATH)?
        .ok_or_else(|| I18nError::InvalidPack("missing messages/octoagent.po".to_string()))?;
    check_no_zip_slip(&mut reader)?;

    let manifest = validate_manifest(&manifest_raw)?;
    let text = std::str::from_utf8(&po_raw)
        .map_err(|e| I18nError::InvalidPack(format!("messages/octoagent.po is not UTF-8: {e}")))?;
    let po = parse_po(text)?;
    Ok((manifest, po))
}

/// Parse + validate the manifest bytes.
pub(crate) fn validate_manifest(bytes: &[u8]) -> Result<PackManifest, I18nError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| I18nError::InvalidPack(format!("manifest.toml is not UTF-8: {e}")))?;
    let mut manifest: PackManifest =
        toml::from_str(text).map_err(|e| I18nError::InvalidPack(format!("manifest.toml: {e}")))?;
    manifest.locale = normalize_locale(&manifest.locale);
    if manifest.locale.is_empty() {
        return Err(I18nError::InvalidPack("empty locale".to_string()));
    }
    // The locale names the pack's folder under the languages folder: letters, digits and `-` only.
    if !crate::is_plain_locale(&manifest.locale) {
        return Err(I18nError::InvalidPack(format!(
            "locale '{}' is not a language tag",
            manifest.locale
        )));
    }
    semver::Version::parse(&manifest.version)
        .map_err(|e| I18nError::InvalidPack(format!("pack version is not SemVer: {e}")))?;
    let req = semver::VersionReq::parse(&manifest.app_version)
        .map_err(|e| I18nError::InvalidPack(format!("app_version requirement: {e}")))?;
    let actual = semver::Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| I18nError::InvalidPack(format!("built-in app version is invalid: {e}")))?;
    if !req.matches(&actual) {
        return Err(I18nError::Incompatible {
            required: manifest.app_version.clone(),
            actual: env!("CARGO_PKG_VERSION").to_string(),
        });
    }
    Ok(manifest)
}

/// Read one archive entry (rejecting traversal paths) if present.
pub(crate) fn read_zip_entry<R: Read + std::io::Seek>(
    reader: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<Option<Vec<u8>>, I18nError> {
    let mut file = match reader.by_name(name) {
        Ok(f) => f,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(I18nError::Zip(e.to_string())),
    };
    // The sizes `check_no_zip_slip` adds up are the ones the archive declares: read no more than
    // the limit whatever the entry really expands to.
    let mut buf = Vec::new();
    (&mut file).take(MAX_PACK_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_PACK_BYTES {
        return Err(I18nError::InvalidPack(format!(
            "{name} expands beyond {MAX_PACK_BYTES} bytes"
        )));
    }
    Ok(Some(buf))
}

/// Reject zip-slip entries (`..`, absolute paths, drive letters) and oversized
/// archives (total uncompressed size > 20 MB).
pub(crate) fn check_no_zip_slip<R: Read + std::io::Seek>(
    reader: &mut zip::ZipArchive<R>,
) -> Result<(), I18nError> {
    let mut total: u64 = 0;
    for i in 0..reader.len() {
        let entry = reader.by_index(i).map_err(|e| I18nError::Zip(e.to_string()))?;
        let name = entry.name().to_string();
        if is_unsafe_path(&name) {
            return Err(I18nError::InvalidPack(format!("unsafe path in archive: {name}")));
        }
        total = total.saturating_add(entry.size());
        if total > MAX_PACK_BYTES {
            return Err(I18nError::InvalidPack(format!(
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

/// Build a [`LangInfo`] from a manifest plus measured completeness.
pub(crate) fn info_from_manifest(m: &PackManifest, completeness: f32) -> LangInfo {
    LangInfo {
        locale: m.locale.clone(),
        name: m.name.clone(),
        native_name: m.native_name.clone(),
        builtin: false,
        version: Some(m.version.clone()),
        completeness,
    }
}

/// Compute completeness = translated non-fuzzy entries / total non-header entries.
pub(crate) fn completeness_of(po: &PoFile) -> f32 {
    let mut total = 0usize;
    let mut done = 0usize;
    for e in &po.entries {
        if e.msgid.is_empty() {
            continue;
        }
        total += 1;
        let translated = e.msgstr.iter().any(|s| !s.is_empty());
        if translated && !e.fuzzy {
            done += 1;
        }
    }
    if total == 0 {
        1.0
    } else {
        done as f32 / total as f32
    }
}
