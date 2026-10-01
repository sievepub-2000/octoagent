//! OctoAgent runtime i18n: gettext PO catalogs, fallback chain, third-party
//! language packs (`.oalang`). See ADR-0001.

pub mod pack;
pub mod po;

mod error;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use oa_core::error::HasErrorCode as _;
use tracing::{debug, info, warn};

pub use error::I18nError;
use pack::{PackManifest, completeness_of, info_from_manifest, read_pack};
use po::{PoFile, parse_po};

/// Metadata about one available language.
#[derive(Clone, Debug, PartialEq)]
pub struct LangInfo {
    /// Normalised BCP47 tag, e.g. `zh-CN`.
    pub locale: String,
    /// Language name in English.
    pub name: String,
    /// Language name in the language itself.
    pub native_name: String,
    /// Built-in languages ship with the binary and cannot be uninstalled.
    pub builtin: bool,
    /// Pack version for installed packs; `None` for built-ins.
    pub version: Option<String>,
    /// Fraction of non-fuzzy translated entries (0.0..=1.0).
    pub completeness: f32,
}

/// Key of a catalog entry: (optional context, msgid).
type Key = (String, String);

fn key(ctx: Option<&str>, msgid: &str) -> Key {
    (ctx.unwrap_or("").to_string(), msgid.to_string())
}

/// Immutable translation catalog built from one PO file.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    map: BTreeMap<Key, Vec<String>>,
}

/// The built-in Simplified Chinese catalog, compiled into the binary.
pub const BUILTIN_ZH_PO: &str = include_str!("../locales/zh-CN.po");
/// Built-in Japanese catalog.
pub const BUILTIN_JA_PO: &str = include_str!("../locales/ja-JP.po");
/// Built-in Korean catalog.
pub const BUILTIN_KO_PO: &str = include_str!("../locales/ko-KR.po");

/// Catalogs shipped with the program: `(locale, English name, native name, PO text)`. English is
/// the source language and needs none.
pub const BUILTINS: &[(&str, &str, &str, &str)] = &[
    ("zh-CN", "Chinese (Simplified)", "简体中文", BUILTIN_ZH_PO),
    ("ja-JP", "Japanese", "日本語", BUILTIN_JA_PO),
    ("ko-KR", "Korean", "한국어", BUILTIN_KO_PO),
];

impl Catalog {
    /// Build a catalog; fuzzy and empty-translation entries are dropped.
    /// Put `other`'s translations over this catalog's (an edited copy of a built-in catalog: what
    /// it translates wins, what it lacks keeps the built-in text).
    pub fn overlay(&mut self, other: Catalog) {
        self.map.extend(other.map);
    }

    pub fn from_po(po: &PoFile) -> Catalog {
        let mut map = BTreeMap::new();
        for e in &po.entries {
            if e.msgid.is_empty() || e.fuzzy {
                continue;
            }
            if e.msgstr.iter().all(|s| s.is_empty()) {
                continue;
            }
            map.insert(key(e.msgctxt.as_deref(), &e.msgid), e.msgstr.clone());
        }
        Catalog { map }
    }

    /// Singular translation.
    pub fn get(&self, ctx: Option<&str>, msgid: &str) -> Option<&str> {
        self.map
            .get(&key(ctx, msgid))
            .and_then(|v| v.first())
            .map(String::as_str)
    }

    /// Plural translation for count `n` using the language's plural rule.
    pub fn get_plural(&self, ctx: Option<&str>, msgid: &str, n: u64) -> Option<&str> {
        let forms = self.map.get(&key(ctx, msgid))?;
        let index = plural_index(forms.len(), n);
        forms.get(index).map(String::as_str)
    }

    /// Number of translation units.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// True when the catalog has no entries.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Pick the plural form index for a language with `nplurals` forms.
///
/// zh/ja/ko always use form 0; languages with two forms (en, de, ...) use
/// `n == 1 ? 0 : 1`; other languages fall back to the simplest `n != 1` rule
/// clamped to the available forms (per the PO header's `Plural-Forms`).
fn plural_index(nplurals: usize, n: u64) -> usize {
    if nplurals <= 1 {
        return 0;
    }
    let idx = if n == 1 { 0 } else { 1 };
    idx.min(nplurals - 1)
}

/// The built-in catalogs as files for the languages folder (`builtin/<locale>.po`), to be written
/// with `oa_core::defaults::sync` so the user can edit them.
#[must_use]
pub fn builtin_sources() -> Vec<(String, String)> {
    BUILTINS
        .iter()
        .map(|(locale, _, _, text)| (format!("builtin/{locale}.po"), (*text).to_owned()))
        .collect()
}

/// Internal mutable state behind the [`I18n`] lock.
struct State {
    locale: String,
    revision: u32,
    /// locale -> catalog (built-ins + installed packs).
    catalogs: BTreeMap<String, Catalog>,
    /// locale -> metadata.
    infos: BTreeMap<String, LangInfo>,
    /// Installed (non-builtin) packs, keyed by locale.
    installed: BTreeMap<String, PackManifest>,
    languages_dir: PathBuf,
}

/// Thread-safe translator used by the UI callbacks.
pub struct I18n {
    state: RwLock<State>,
}

impl I18n {
    /// Load built-in languages and scan `languages_dir` for installed packs.
    pub fn new(languages_dir: PathBuf) -> I18n {
        let mut catalogs: BTreeMap<String, Catalog> = BTreeMap::new();
        let mut infos: BTreeMap<String, LangInfo> = BTreeMap::new();

        for (locale, name, native_name, po_text) in BUILTINS {
            match parse_po(po_text) {
                Ok(po) => {
                    let completeness = completeness_of(&po);
                    let mut catalog = Catalog::from_po(&po);
                    debug!(locale, entries = catalog.len(), "builtin catalog loaded");
                    // The editable copy in languages\builtin (layout decision 2026-10-01).
                    let edited = languages_dir.join("builtin").join(format!("{locale}.po"));
                    if let Ok(text) = std::fs::read_to_string(&edited) {
                        match parse_po(text.trim_start_matches('\u{feff}')) {
                            Ok(user) => catalog.overlay(Catalog::from_po(&user)),
                            Err(e) => warn!(file = %edited.display(), error = %e, "ignoring a broken copy of a built-in catalog"),
                        }
                    }
                    catalogs.insert((*locale).to_string(), catalog);
                    infos.insert(
                        (*locale).to_string(),
                        LangInfo {
                            locale: (*locale).to_string(),
                            name: (*name).to_string(),
                            native_name: (*native_name).to_string(),
                            builtin: true,
                            version: None,
                            completeness,
                        },
                    );
                }
                Err(e) => {
                    // Should never happen: the files ship with the binary.
                    error_log(&format!("builtin {locale}.po is broken: {e}"));
                }
            }
        }
        // en-US is the identity fallback: an empty catalog plus metadata.
        infos.insert(
            "en-US".to_string(),
            LangInfo {
                locale: "en-US".to_string(),
                name: "English (United States)".to_string(),
                native_name: "English".to_string(),
                builtin: true,
                version: None,
                completeness: 1.0,
            },
        );

        let mut state = State {
            locale: "en-US".to_string(),
            revision: 0,
            catalogs,
            infos,
            installed: BTreeMap::new(),
            languages_dir,
        };
        scan_installed(&mut state);
        I18n {
            state: RwLock::new(state),
        }
    }

    /// Available languages: built-ins (zh-CN, en-US, ja-JP, ko-KR) first, then installed
    /// packs sorted by locale.
    pub fn available(&self) -> Vec<LangInfo> {
        let st = self.read();
        let mut out: Vec<LangInfo> = Vec::with_capacity(st.infos.len());
        for locale in ["zh-CN", "en-US", "ja-JP", "ko-KR"] {
            if let Some(info) = st.infos.get(locale) {
                out.push(info.clone());
            }
        }
        for info in st.infos.values() {
            if !info.builtin {
                out.push(info.clone());
            }
        }
        out
    }

    /// Current locale tag.
    pub fn locale(&self) -> String {
        self.read().locale.clone()
    }

    /// Current revision; bumped on every locale change / install / uninstall.
    pub fn revision(&self) -> u32 {
        self.read().revision
    }

    /// Switch the active language. `"system"` detects the OS locale.
    pub fn set_locale(&self, locale: &str) -> Result<(), I18nError> {
        let target = if locale == "system" {
            detect_system_locale()
        } else {
            normalize_locale(locale)
        };
        let mut st = self.write();
        if !st.infos.contains_key(&target) {
            return Err(I18nError::UnknownLocale(target));
        }
        if st.locale != target {
            st.locale = target;
            st.revision = st.revision.wrapping_add(1);
            info!(locale = %st.locale, rev = st.revision, "locale switched");
        }
        Ok(())
    }

    /// Translate without context: current language → en-US → msgid.
    pub fn tr(&self, msgid: &str) -> String {
        self.trc_inner(None, msgid, None)
    }

    /// Translate with a message context.
    pub fn trc(&self, ctx: &str, msgid: &str) -> String {
        self.trc_inner(Some(ctx), msgid, None)
    }

    /// Translate a plural string for count `n`.
    pub fn trn(&self, msgid: &str, plural: &str, n: u64) -> String {
        self.trc_inner(None, msgid, Some((plural, n)))
    }

    fn trc_inner(&self, ctx: Option<&str>, msgid: &str, plural: Option<(&str, u64)>) -> String {
        let st = self.read();
        let locale = st.locale.clone();
        debug!(locale = %locale, msgid, rev = st.revision, "translate lookup");
        // Language fallback: current locale -> en-US; within each, a missing context falls back to
        // the context-free entry (UI strings are rarely duplicated per context).
        for candidate in [locale.as_str(), "en-US"] {
            if let Some(cat) = st.catalogs.get(candidate) {
                for c in [ctx, None] {
                    let found = match plural {
                        Some((_, n)) => cat.get_plural(c, msgid, n),
                        None => cat.get(c, msgid),
                    };
                    if let Some(t) = found {
                        if !t.is_empty() {
                            return t.to_string();
                        }
                    }
                    if c.is_none() {
                        break;
                    }
                }
            }
        }
        // Identity fallback: en-US has no entry, so use the source text.
        match plural {
            Some((plural_form, n)) => {
                if n == 1 {
                    msgid.to_string()
                } else {
                    plural_form.to_string()
                }
            }
            None => msgid.to_string(),
        }
    }

    /// Validate and install a `.oalang` pack; returns its metadata.
    pub fn install_pack(&self, pack_path: &Path) -> Result<LangInfo, I18nError> {
        let (manifest, po) = read_pack(pack_path)?;
        let locale = manifest.locale.clone();
        let mut st = self.write();
        if st.infos.get(&locale).is_some_and(|i| i.builtin) {
            return Err(I18nError::BuiltinLocked(locale));
        }
        // Same locale already installed: only a strictly newer version may overwrite.
        if let Some(existing) = st.installed.get(&locale) {
            let old = semver::Version::parse(&existing.version)
                .map_err(|e| I18nError::InvalidPack(format!("stored version: {e}")))?;
            let new = semver::Version::parse(&manifest.version)
                .map_err(|e| I18nError::InvalidPack(format!("pack version: {e}")))?;
            if new <= old {
                return Err(I18nError::AlreadyInstalled(locale));
            }
        }
        let dest = st.languages_dir.join(&locale);
        unpack_pack(pack_path, &dest)?;
        let completeness = completeness_of(&po);
        st.catalogs.insert(locale.clone(), Catalog::from_po(&po));
        let info = info_from_manifest(&manifest, completeness);
        st.infos.insert(locale.clone(), info.clone());
        st.installed.insert(locale.clone(), manifest);
        st.revision = st.revision.wrapping_add(1);
        info!(locale = %locale, version = %info.version.clone().unwrap_or_default(), "language pack installed");
        Ok(info)
    }

    /// Remove an installed pack. Built-in languages cannot be uninstalled.
    pub fn uninstall(&self, locale: &str) -> Result<(), I18nError> {
        let locale = normalize_locale(locale);
        let mut st = self.write();
        if st.infos.get(&locale).is_some_and(|i| i.builtin) {
            return Err(I18nError::BuiltinLocked(locale));
        }
        if st.installed.remove(&locale).is_none() {
            return Err(I18nError::UnknownLocale(locale));
        }
        st.catalogs.remove(&locale);
        st.infos.remove(&locale);
        let dest = st.languages_dir.join(&locale);
        // Only ever a folder directly inside the languages folder.
        if is_plain_locale(&locale) && dest.exists() {
            if let Err(e) = std::fs::remove_dir_all(&dest) {
                warn!(locale = %locale, error = %e, "could not remove pack directory");
            }
        }
        if st.locale == locale {
            st.locale = "en-US".to_string();
        }
        st.revision = st.revision.wrapping_add(1);
        info!(locale = %locale, "language pack uninstalled");
        Ok(())
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        match self.state.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        match self.state.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// Log a startup-time problem without pulling in a logger dependency here.
fn error_log(msg: &str) {
    // tracing is initialised by the host app; before that the message is lost,
    // which is acceptable for a can-never-happen builtin asset corruption.
    tracing::error!(target: "oa_i18n", "{msg}");
}

/// Scan `languages_dir/<locale>/` directories and load valid packs.
fn scan_installed(state: &mut State) {
    let entries = match std::fs::read_dir(&state.languages_dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest_path = dir.join("manifest.toml");
        let po_path = dir.join("messages").join("octoagent.po");
        if !manifest_path.is_file() || !po_path.is_file() {
            debug!(dir = %dir.display(), "skipping non-pack directory");
            continue;
        }
        match load_installed_pack(&manifest_path, &po_path) {
            Ok((manifest, po)) => {
                let locale = manifest.locale.clone();
                if state.infos.get(&locale).is_some_and(|i| i.builtin) {
                    warn!(locale = %locale, "ignoring pack that shadows a builtin language");
                    continue;
                }
                let completeness = completeness_of(&po);
                let info = info_from_manifest(&manifest, completeness);
                state.catalogs.insert(locale.clone(), Catalog::from_po(&po));
                state.infos.insert(locale.clone(), info);
                state.installed.insert(locale, manifest);
            }
            Err(e) => {
                warn!(dir = %dir.display(), error = %e, code = %e.code(), "ignoring broken language pack");
            }
        }
    }
}

fn load_installed_pack(manifest_path: &Path, po_path: &Path) -> Result<(PackManifest, PoFile), I18nError> {
    let manifest_bytes = std::fs::read(manifest_path)?;
    let manifest = pack::validate_manifest(&manifest_bytes)?;
    let po_text = std::fs::read_to_string(po_path)?;
    let po = parse_po(&po_text)?;
    Ok((manifest, po))
}

/// Extract a validated pack into `dest` (manifest.toml, messages/*.po, fonts/).
fn unpack_pack(pack_path: &Path, dest: &Path) -> Result<(), I18nError> {
    let file = std::fs::File::open(pack_path)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| I18nError::Zip(e.to_string()))?;
    pack::check_no_zip_slip(&mut archive)?;
    std::fs::create_dir_all(dest)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| I18nError::Zip(e.to_string()))?;
        let name = entry.name().to_string();
        if pack::is_unsafe_path(&name) {
            return Err(I18nError::InvalidPack(format!("unsafe path in archive: {name}")));
        }
        if name.starts_with('.') {
            continue; // hidden junk at the archive root
        }
        // Joined through the archive's own check as well: nothing may land outside `dest`.
        let Some(rel) = entry.enclosed_name() else {
            return Err(I18nError::InvalidPack(format!("unsafe path in archive: {name}")));
        };
        let out = dest.join(rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&out)?;
        } else {
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut buf)?;
            std::fs::write(&out, buf)?;
        }
    }
    Ok(())
}

/// Detect the operating-system locale, normalised to BCP47; `en-US` on failure.
pub fn detect_system_locale() -> String {
    for candidate in sys_locale::get_locales() {
        let normalized = normalize_locale(&candidate);
        if !normalized.is_empty() {
            return normalized;
        }
    }
    "en-US".to_string()
}

/// A locale usable as a folder name: letters, digits and `-`, not empty.
pub(crate) fn is_plain_locale(locale: &str) -> bool {
    !locale.is_empty() && locale.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Normalise loose locale tags to BCP47: `zh_CN.UTF-8` → `zh-CN`,
/// `en` → `en-US`, `zh-hans` → `zh-CN`. Unrecognised input is returned
/// lowercased-with-dashes as best effort.
pub fn normalize_locale(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        return String::new();
    }
    // Strip codeset / modifiers: zh_CN.UTF-8, en_US.iso88591, C.UTF-8.
    let base = s.split(['.', '@']).next().unwrap_or("");
    if base.is_empty() || base == "C" || base == "POSIX" {
        return "en-US".to_string();
    }
    let parts: Vec<String> = base
        .split(['-', '_'])
        .map(|p| match p {
            "" => String::new(),
            // Region subtags are uppercase, script/language lowercase.
            p if p.len() == 2 => p.to_ascii_uppercase(),
            p if p.len() == 4 => {
                // By characters, not bytes: a pack's locale may be anything, and `p[1..]` on
                // "éé" (four bytes) would cut a character in half and panic.
                let mut c = p.chars();
                let first = c.next().map(|x| x.to_ascii_uppercase().to_string());
                let first = first.unwrap_or_default();
                format!("{first}{}", c.as_str().to_ascii_lowercase())
            }
            p => p.to_ascii_lowercase(),
        })
        .collect();
    let lang = parts.first().cloned().unwrap_or_default().to_ascii_lowercase();
    let region = parts.get(1).cloned().unwrap_or_default();
    // Chinese special cases.
    if lang == "zh" {
        let is_hans = region.is_empty()
            || region == "CN"
            || region == "SG"
            || parts.get(1).is_some_and(|p| p.eq_ignore_ascii_case("hans"));
        let script_hans = base.to_ascii_lowercase().contains("hans");
        if script_hans || is_hans {
            return "zh-CN".to_string();
        }
        return "zh-TW".to_string();
    }
    if region.is_empty() {
        // Language-only tags get a default region for the common cases.
        return match lang.as_str() {
            "en" => "en-US".to_string(),
            "ja" => "ja-JP".to_string(),
            "ko" => "ko-KR".to_string(),
            "fr" => "fr-FR".to_string(),
            "de" => "de-DE".to_string(),
            "es" => "es-ES".to_string(),
            "ru" => "ru-RU".to_string(),
            other => format!("{other}-XX"),
        };
    }
    // Drop a script subtag if present (zh-Hans-CN style): parts may be 3 long.
    let region = if parts.len() >= 3 && parts[1].len() == 4 {
        parts[2].clone()
    } else {
        region
    };
    format!("{lang}-{region}")
}

/// The program's translator, for code that has no handle to it (tool step titles, library
/// messages). Set once at start-up; before that, and in tests, [`t`] returns the English source.
static GLOBAL: std::sync::OnceLock<std::sync::Arc<I18n>> = std::sync::OnceLock::new();

/// Makes `i18n` the translator [`t`] uses. Later calls are ignored.
pub fn set_global(i18n: std::sync::Arc<I18n>) {
    let _ = GLOBAL.set(i18n);
}

/// Translates `msgid` into the current language with the global translator (English when none).
pub fn t(msgid: &str) -> String {
    GLOBAL
        .get()
        .map_or_else(|| msgid.to_owned(), |i18n| i18n.tr(msgid))
}

/// Translates `template` with [`t`], then fills its `{}` placeholders with `args` in order
/// (`tf("Reading the document: {}", &[&part])`). Extra placeholders stay empty.
pub fn tf(template: &str, args: &[&str]) -> String {
    let translated = t(template);
    let mut out = String::with_capacity(translated.len() + args.iter().map(|a| a.len()).sum::<usize>());
    let mut args = args.iter();
    let mut rest = translated.as_str();
    while let Some(at) = rest.find("{}") {
        out.push_str(&rest[..at]);
        out.push_str(args.next().copied().unwrap_or(""));
        rest = &rest[at + 2..];
    }
    out.push_str(rest);
    out
}

/// Makes a built-in language the global translator's (tests of code that translates through
/// [`t`]; the program sets its own at start-up). The first call in a process decides.
pub fn use_builtin_globally(locale: &str) {
    let i18n = I18n::new(std::env::temp_dir().join("oa-i18n-no-packs"));
    if let Err(e) = i18n.set_locale(locale) {
        tracing::warn!(locale, error = %e, "unknown built-in language");
    }
    set_global(std::sync::Arc::new(i18n));
}
