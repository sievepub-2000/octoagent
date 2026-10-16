//! Which document programs are installed (tiles are greyed out for the missing ones).
//!
//! Office programs are found the way COM finds them: the ProgID (`Word.Application`) names a
//! CLSID, and the CLSID's `LocalServer32` names the program that starts. A program counts as
//! installed only when that file exists, so an uninstall that left registry keys behind does not
//! light a tile up. Both registry views are read, because 32-bit Office on 64-bit Windows
//! registers its classes in the 32-bit one. Programs without an object model (Notepad, WordPad)
//! and the new Outlook (which has none) are found by their files.
//!
//! Detection reads a few dozen registry values and takes a few milliseconds, so the app simply
//! runs it at every start.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// A program the panel can create documents in or drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Software {
    Word,
    Excel,
    PowerPoint,
    WpsWriter,
    WpsSheets,
    WpsPresentation,
    OneNote,
    /// Classic Outlook (the one with an object model).
    Outlook,
    /// The new Outlook for Windows (`olk.exe`): no object model, so no automation.
    NewOutlook,
    Access,
    Publisher,
    Project,
    Visio,
    Notepad,
    WordPad,
    /// Paint (classic or the Store one through its app alias).
    Paint,
}

impl Software {
    /// Every program, in display order.
    pub const ALL: [Software; 16] = [
        Software::Word,
        Software::Excel,
        Software::PowerPoint,
        Software::WpsWriter,
        Software::WpsSheets,
        Software::WpsPresentation,
        Software::OneNote,
        Software::Outlook,
        Software::NewOutlook,
        Software::Access,
        Software::Publisher,
        Software::Project,
        Software::Visio,
        Software::Notepad,
        Software::WordPad,
        Software::Paint,
    ];

    /// The automation ProgID, for programs that have an object model.
    pub fn prog_id(self) -> Option<&'static str> {
        Some(match self {
            Software::Word => "Word.Application",
            Software::Excel => "Excel.Application",
            Software::PowerPoint => "PowerPoint.Application",
            Software::WpsWriter => "KWPS.Application",
            Software::WpsSheets => "KET.Application",
            Software::WpsPresentation => "KWPP.Application",
            Software::OneNote => "OneNote.Application",
            Software::Outlook => "Outlook.Application",
            Software::Access => "Access.Application",
            Software::Publisher => "Publisher.Application",
            Software::Project => "MSProject.Application",
            Software::Visio => "Visio.Application",
            Software::NewOutlook | Software::Notepad | Software::WordPad | Software::Paint => return None,
        })
    }

    /// Stable lower-case name (logs, tool names, tile ids).
    pub fn key(self) -> &'static str {
        match self {
            Software::Word => "word",
            Software::Excel => "excel",
            Software::PowerPoint => "powerpoint",
            Software::WpsWriter => "wps_writer",
            Software::WpsSheets => "wps_sheets",
            Software::WpsPresentation => "wps_presentation",
            Software::OneNote => "onenote",
            Software::Outlook => "outlook",
            Software::NewOutlook => "new_outlook",
            Software::Access => "access",
            Software::Publisher => "publisher",
            Software::Project => "project",
            Software::Visio => "visio",
            Software::Notepad => "notepad",
            Software::WordPad => "wordpad",
            Software::Paint => "paint",
        }
    }
}

/// The set of installed programs found at start-up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Installed(BTreeSet<Software>);

impl Installed {
    /// A set with exactly these programs (tests, other platforms).
    pub fn of(items: impl IntoIterator<Item = Software>) -> Self {
        Self(items.into_iter().collect())
    }

    /// Everything installed — the assumption when detection is not possible.
    pub fn everything() -> Self {
        Self::of(Software::ALL)
    }

    pub fn has(&self, s: Software) -> bool {
        self.0.contains(&s)
    }

    /// Word processor tile: Word or WPS Writer.
    pub fn any_writer(&self) -> bool {
        self.has(Software::Word) || self.has(Software::WpsWriter)
    }

    /// Spreadsheet tile: Excel or WPS Spreadsheets.
    pub fn any_sheets(&self) -> bool {
        self.has(Software::Excel) || self.has(Software::WpsSheets)
    }

    /// Presentation tile: PowerPoint or WPS Presentation.
    pub fn any_slides(&self) -> bool {
        self.has(Software::PowerPoint) || self.has(Software::WpsPresentation)
    }

    pub fn iter(&self) -> impl Iterator<Item = Software> + '_ {
        self.0.iter().copied()
    }
}

/// The program file in a `LocalServer32` command line: quoted (`"C:\A B\x.exe" /Automation`) or
/// bare up to `.exe` (`C:\PROGRA~1\x.EXE /Automation`); `None` when no `.exe` is named.
pub fn server_exe(command: &str) -> Option<PathBuf> {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        let end = rest.find('"')?;
        let path = rest[..end].trim();
        return (!path.is_empty()).then(|| PathBuf::from(path));
    }
    let lower = command.to_ascii_lowercase();
    let end = lower.find(".exe")? + 4;
    Some(PathBuf::from(&command[..end]))
}

/// Expands `%Name%` references against the environment (REG_EXPAND_SZ values); unknown names stay.
pub fn expand_env(text: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match lookup(name).filter(|_| !name.is_empty()) {
                    Some(value) => out.push_str(&value),
                    None => {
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

/// Detects the installed programs. Off Windows nothing can be detected, so everything is assumed.
pub fn detect() -> Installed {
    #[cfg(windows)]
    {
        let found: Vec<Software> = Software::ALL.into_iter().filter(|s| win::present(*s)).collect();
        tracing::info!(
            installed = ?found.iter().map(|s| s.key()).collect::<Vec<_>>(),
            "installed programs detected"
        );
        Installed::of(found)
    }
    #[cfg(not(windows))]
    {
        Installed::everything()
    }
}

fn exists(path: &Path) -> bool {
    path.is_file()
}

#[cfg(windows)]
mod win {
    use std::path::PathBuf;

    use windows::Win32::System::Registry::{
        HKEY, HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
        RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
    };
    use windows::core::{HSTRING, PCWSTR};

    use super::{Software, exists, expand_env, server_exe};

    /// A string value (`None` = default value), read from one registry view.
    fn read(root: HKEY, subkey: &str, value: Option<&str>, view: REG_ROUTINE_FLAGS) -> Option<String> {
        let subkey = HSTRING::from(subkey);
        let name = value.map(HSTRING::from);
        let name_ptr = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
        // No RRF_NOEXPAND: REG_EXPAND_SZ comes back already expanded.
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | view;
        let mut size = 0u32;
        // SAFETY: with no buffer RegGetValueW only reports the size (bytes) of the value.
        let status = unsafe { RegGetValueW(root, &subkey, name_ptr, flags, None, None, Some(&raw mut size)) };
        if status.is_err() || size < 2 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2) + 1];
        let mut bytes = u32::try_from(buf.len() * 2).ok()?;
        // SAFETY: `buf` holds `bytes` writable bytes and outlives the call.
        let status = unsafe {
            RegGetValueW(
                root,
                &subkey,
                name_ptr,
                flags,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&raw mut bytes),
            )
        };
        if status.is_err() {
            return None;
        }
        let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        let text = String::from_utf16_lossy(&buf[..len]);
        (!text.trim().is_empty()).then_some(text)
    }

    fn read_any(root: HKEY, subkey: &str, value: Option<&str>) -> Option<String> {
        read(root, subkey, value, RRF_SUBKEY_WOW6464KEY)
            .or_else(|| read(root, subkey, value, RRF_SUBKEY_WOW6432KEY))
    }

    fn env(name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    /// The program COM would start for `prog_id`, when it exists on disk.
    fn com_server(prog_id: &str) -> Option<PathBuf> {
        // `X.Application` → CLSID, directly or through its current version (`X.Application.16`).
        let clsid = read_any(HKEY_CLASSES_ROOT, &format!(r"{prog_id}\CLSID"), None).or_else(|| {
            let cur = read_any(HKEY_CLASSES_ROOT, &format!(r"{prog_id}\CurVer"), None)?;
            read_any(HKEY_CLASSES_ROOT, &format!(r"{}\CLSID", cur.trim()), None)
        })?;
        let clsid = clsid.trim();
        let key = format!(r"CLSID\{clsid}\LocalServer32");
        read(HKEY_CLASSES_ROOT, &key, None, RRF_SUBKEY_WOW6464KEY)
            .into_iter()
            .chain(read(HKEY_CLASSES_ROOT, &key, None, RRF_SUBKEY_WOW6432KEY))
            .find_map(|c| server_exe(&expand_env(&c, env)).filter(|p| exists(p)))
    }

    /// `App Paths\<exe>` (where Office's installer records its programs), when the file exists.
    fn app_path(exe: &str) -> Option<PathBuf> {
        let key = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
        let path = read_any(HKEY_LOCAL_MACHINE, &key, None)?;
        let path = PathBuf::from(expand_env(path.trim().trim_matches('"'), env));
        exists(&path).then_some(path)
    }

    fn under(var: &str, rel: &str) -> Option<PathBuf> {
        let path = PathBuf::from(env(var)?).join(rel);
        exists(&path).then_some(path)
    }

    pub(super) fn present(s: Software) -> bool {
        match s {
            // Notepad: the classic one, or the Store one through its app alias (Windows 11).
            Software::Notepad => {
                under("SystemRoot", r"System32\notepad.exe").is_some()
                    || under("LOCALAPPDATA", r"Microsoft\WindowsApps\notepad.exe").is_some()
            }
            // WordPad is started as `write.exe`, which only forwards to wordpad.exe — both must
            // exist (Windows 11 24H2 removed WordPad and left nothing behind).
            Software::WordPad => {
                under("SystemRoot", r"System32\write.exe").is_some()
                    && (under("ProgramFiles", r"Windows NT\Accessories\wordpad.exe").is_some()
                        || app_path("WORDPAD.EXE").is_some())
            }
            Software::Paint => {
                under("SystemRoot", r"System32\mspaint.exe").is_some()
                    || under("LOCALAPPDATA", r"Microsoft\WindowsApps\mspaint.exe").is_some()
            }
            Software::NewOutlook => under("LOCALAPPDATA", r"Microsoft\WindowsApps\olk.exe").is_some(),
            other => other.prog_id().is_some_and(|p| com_server(p).is_some()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_exe_reads_quoted_and_bare_command_lines() {
        assert_eq!(
            server_exe(r#""C:\Program Files\Microsoft Office\root\Office16\WINWORD.EXE" /Automation"#),
            Some(PathBuf::from(
                r"C:\Program Files\Microsoft Office\root\Office16\WINWORD.EXE"
            ))
        );
        assert_eq!(
            server_exe(r"C:\PROGRA~1\MICROS~1\Office16\EXCEL.EXE /automation"),
            Some(PathBuf::from(r"C:\PROGRA~1\MICROS~1\Office16\EXCEL.EXE"))
        );
        assert_eq!(server_exe("rundll32 something"), None);
        assert_eq!(server_exe(r#""""#), None);
    }

    #[test]
    fn env_references_expand_and_unknown_ones_stay() {
        let lookup = |name: &str| (name == "ProgramFiles").then(|| r"C:\Program Files".to_owned());
        assert_eq!(
            expand_env(r"%ProgramFiles%\Office\x.exe", lookup),
            r"C:\Program Files\Office\x.exe"
        );
        assert_eq!(expand_env(r"%Nope%\x.exe", lookup), r"%Nope%\x.exe");
        assert_eq!(expand_env("100% sure", lookup), "100% sure");
    }

    #[test]
    fn a_family_tile_needs_either_suite() {
        let only_wps = Installed::of([Software::WpsWriter]);
        assert!(only_wps.any_writer());
        assert!(!only_wps.any_sheets());
        assert!(Installed::everything().any_slides());
        assert!(!Installed::default().any_writer());
    }

    #[test]
    fn every_program_has_a_distinct_key() {
        let keys: BTreeSet<_> = Software::ALL.iter().map(|s| s.key()).collect();
        assert_eq!(keys.len(), Software::ALL.len());
    }

    /// Runs the real detection on this machine: it must not fail, and what it reports must be
    /// consistent (a program with a ProgID is only reported when COM can resolve that ProgID).
    #[cfg(windows)]
    #[test]
    fn detection_on_this_machine_is_consistent_with_com() {
        let found = detect();
        for s in found.iter() {
            if let Some(prog) = s.prog_id() {
                let name = windows::core::HSTRING::from(prog);
                // SAFETY: `name` is a valid NUL-terminated wide string for the call.
                let clsid = unsafe {
                    windows::Win32::System::Com::CLSIDFromProgID(windows::core::PCWSTR(name.as_ptr()))
                };
                assert!(
                    clsid.is_ok(),
                    "{prog} reported installed but COM cannot resolve it"
                );
            }
        }
    }
}
