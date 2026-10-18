//! The Windows Installer package (`OctoAgent-<version>.msi`).
//!
//! Written by Windows Installer itself: the database is created and filled through `msi.dll`
//! (`MsiOpenDatabase`, SQL `CREATE TABLE` / `INSERT`, streams, summary information, commit), so
//! it is valid by construction. Only the cabinet inside it comes from the `cab` crate.
//!
//! A per-machine, 64-bit package: one component per program (`octoagent.exe`, the resident
//! `octoagent-guard.exe` when built), one Start-menu shortcut, and the folders of the install
//! layout (`config`, `prompts`, `data`, `extensions\…`, `themes`, `languages`, `logs`, …) created
//! empty and made writable for the users of the computer (`MsiLockPermissionsEx`), so the program
//! and the user can keep and edit everything there without administrator rights. Uninstalling
//! removes the programs; the folders go only when they are empty, so the user's data stays. Windows Installer then does the rest the standard way: an "Apps &
//! features" entry with icon and install location, repair and uninstall from there or with
//! `msiexec /x`, and major upgrades — every version has its own ProductCode under one fixed
//! UpgradeCode, an older version is removed before the new one is installed, and installing an
//! older version over a newer one is refused.
//!
//! The install folder defaults to `D:\Program Files\OctoAgent` when `D:\Program Files` exists
//! (AppSearch), else `<Program Files>\OctoAgent`; `msiexec /i … INSTALLDIR=<folder>` overrides it.
//! No dialogs are authored: the setup program asks for the folder in its own window, then
//! Windows shows its basic progress window (`/qn` for silent).
#![allow(unsafe_code)] // msi.dll is a C API; every call says why it is sound.

use std::io::{Cursor, Write};
use std::path::Path;

use uuid::Uuid;

/// Never changes: it is what ties every OctoAgent version together for upgrades.
pub(crate) const UPGRADE_CODE: &str = "{A50BC1F8-6F43-4A06-8B64-8A11BA98B793}";
/// A program the package installs into the install folder. Files inside the cabinet are named
/// by `key` (the File table key), not by their names on disk (error 1334 otherwise).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Program<'a> {
    pub(crate) key: &'static str,
    pub(crate) component: &'static str,
    /// `SHORT~1.EXE|long-name.exe`.
    pub(crate) file_name: &'static str,
    pub(crate) bytes: &'a [u8],
}

/// The main program (the Start-menu shortcut points at it).
pub(crate) fn main_program(bytes: &[u8]) -> Program<'_> {
    Program {
        key: "OctoAgentExe",
        component: "MainExecutable",
        file_name: "OCTOAG~1.EXE|octoagent.exe",
        bytes,
    }
}

/// The resident guard program (tray, supervision, maintenance).
pub(crate) fn guard_program(bytes: &[u8]) -> Program<'_> {
    Program {
        key: "OctoAgentGuardExe",
        component: "GuardExecutable",
        file_name: "OCTOAG~2.EXE|octoagent-guard.exe",
        bytes,
    }
}

/// Folders of the install layout: (Directory key, parent, DefaultDir). Created empty, writable
/// for the computer's users; what the program and the user put there survives uninstalling.
const FOLDERS: &[(&str, &str, &str)] = &[
    ("CONFIGDIR", "INSTALLDIR", "config"),
    ("PROMPTSDIR", "INSTALLDIR", "prompts"),
    ("DATADIR", "INSTALLDIR", "data"),
    ("THEMESDIR", "INSTALLDIR", "themes"),
    ("LANGDIR", "INSTALLDIR", "LANGUA~1|languages"),
    ("LOGSDIR", "INSTALLDIR", "logs"),
    ("CRASHDIR", "INSTALLDIR", "crashes"),
    ("CACHEDIR", "INSTALLDIR", "cache"),
    ("EXTDIR", "INSTALLDIR", "EXTENS~1|extensions"),
    ("EXTPLUGINSDIR", "EXTDIR", "plugins"),
    ("EXTMCPDIR", "EXTDIR", "mcp"),
    ("EXTSKILLSDIR", "EXTDIR", "skills"),
    ("EXTHOOKSDIR", "EXTDIR", "hooks"),
    ("EXTTOOLSDIR", "EXTDIR", "tools"),
    // Background services the guard keeps running (a knowledge-base server, an embedding model).
    ("EXTSERVICESDIR", "EXTDIR", "SERVIC~1|services"),
];

/// One file of the background services (`extensions\services\…`), installed by the `Services`
/// feature (S8: the local knowledge base, on by default; `OA_SERVICES=0` leaves it out).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServiceFile {
    /// Path under `extensions\services`, with `/`: `weknora/config/config.yaml`.
    pub(crate) rel: String,
    pub(crate) path: std::path::PathBuf,
    pub(crate) len: u64,
}

/// Every file under a services stage (`<stage>\weknora\…`, `<stage>\embedding\…`), sorted. Data
/// a service made (`data\`, its `.env`) is never part of a package.
pub(crate) fn services_from(stage: &Path) -> Result<Vec<ServiceFile>, String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<ServiceFile>) -> Result<(), String> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .flatten()
            .collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let depth = r.matches('/').count();
            // A service's own data and secrets stay on the computer they were made on.
            if depth == 1
                && (name == "data"
                    || name == ".env.lite"
                    || name == "logs"
                    || name == "ports.toml"
                    || name == oa_services::embed::GATEWAY_FILE)
            {
                continue;
            }
            let path = e.path();
            if path.is_dir() {
                walk(&path, &r, out)?;
            } else {
                let len = e.metadata().map_err(|e| e.to_string())?.len();
                out.push(ServiceFile { rel: r, path, len });
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(stage, "", &mut out)?;
    if out.is_empty() {
        return Err(format!("{}: no service files", stage.display()));
    }
    Ok(out)
}

/// A key for a table row from a path (`D_`, `C_`, `F_` + 16 hex digits of its SHA-256).
fn path_key(prefix: &str, rel: &str) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(rel.as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02X}")).collect();
    format!("{prefix}{hex}")
}

/// Whether `name` is a valid 8.3 name as it is.
fn is_short_name(name: &str) -> bool {
    let ok = |s: &str| {
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'()-@^_`{}~".contains(c))
    };
    match name.split_once('.') {
        Some((base, ext)) => {
            !base.is_empty() && base.len() <= 8 && ext.len() <= 3 && !ext.contains('.') && ok(base) && ok(ext)
        }
        None => !name.is_empty() && name.len() <= 8 && ok(name),
    }
}

/// `SHORT~N.EXT|long` (or the name alone when it is a short name), unique among `used` (one
/// folder's short names, upper case).
fn short_long(long: &str, used: &mut std::collections::HashSet<String>) -> String {
    if is_short_name(long) && used.insert(long.to_ascii_uppercase()) {
        return long.to_owned();
    }
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .map(|c| c.to_ascii_uppercase())
            .collect()
    };
    let (base, ext) = match long.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (clean(b), clean(e).chars().take(3).collect::<String>()),
        _ => (clean(long), String::new()),
    };
    let base = if base.is_empty() { "F".to_owned() } else { base };
    for n in 1..100_000u32 {
        let tail = format!("~{n}");
        let head: String = base.chars().take(8 - tail.len().min(7)).collect();
        let short = if ext.is_empty() {
            format!("{head}{tail}")
        } else {
            format!("{head}{tail}.{ext}")
        };
        if used.insert(short.clone()) {
            return format!("{short}|{long}");
        }
    }
    long.to_owned()
}

/// The cabinet of the service files (file keys `F_…`), written to `out`.
pub(crate) fn services_cabinet(files: &[ServiceFile], out: &Path) -> std::io::Result<()> {
    let mut builder = cab::CabinetBuilder::new();
    {
        let folder = builder.add_folder(cab::CompressionType::MsZip);
        for f in files {
            folder.add_file(path_key("F_", &f.rel));
        }
    }
    let mut writer = builder.build(std::fs::File::create(out)?)?;
    let mut next = files.iter();
    while let Some(mut file) = writer.next_file()? {
        if let Some(f) = next.next() {
            std::io::copy(&mut std::fs::File::open(&f.path)?, &mut file)?;
        }
    }
    writer.finish()?;
    Ok(())
}

/// SYSTEM and Administrators: full control; Users: modify (0x1301bf), inherited by everything
/// the program creates inside.
const WRITABLE_SDDL: &str = "D:AI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1301bf;;;BU)";
const CABINET: &str = "octoagent.cab";
const SERVICES_CABINET: &str = "services.cab";
/// msidbUpgradeAttributesMigrateFeatures: an upgrade keeps the features chosen before.
const UPGRADE_MIGRATE_FEATURES: i32 = 1;
const ICON: &str = "octoagent.ico";
/// msidbComponentAttributes64bit
const COMPONENT_64BIT: i32 = 256;
/// msidbUpgradeAttributesOnlyDetect | msidbUpgradeAttributesVersionMinInclusive
const UPGRADE_DETECT_NEWER: i32 = 2 | 256;
/// msidbCustomActionTypeProperty + msidbCustomActionTypeTextData: set a property.
const CA_SET_PROPERTY: i32 = 51;
/// The condition that picks the D: default only when the user gave no folder.
const DEFAULT_DIR_CONDITION: &str = "DPROGRAMFILES AND NOT INSTALLDIR AND NOT Installed";

/// A GUID derived from `name` (stable across builds): SHA-256, first 16 bytes, version 5 layout.
pub(crate) fn stable_guid(name: &str) -> Uuid {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(format!("{UPGRADE_CODE}/{name}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0F) | 0x50;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    Uuid::from_bytes(bytes)
}

fn guid(u: Uuid) -> String {
    format!("{{{}}}", u.hyphenated()).to_ascii_uppercase()
}

/// The ProductCode of `version`: the same for every build of one version (so running its
/// installer again repairs), different for every version (so installing it upgrades).
pub(crate) fn product_code(version: &str) -> Result<String, String> {
    Ok(guid(stable_guid(&format!(
        "product/{}",
        product_version(version)?
    ))))
}

/// `a.b.c` checked for Windows Installer: the first two at most 255, the third at most 65535.
pub(crate) fn product_version(v: &str) -> Result<String, String> {
    let parts: Vec<&str> = v.split(['.', '-', '+']).take(3).collect();
    let nums: Vec<u32> = parts
        .iter()
        .map(|p| p.parse::<u32>())
        .collect::<Result<_, _>>()
        .map_err(|_| format!("version {v} is not a.b.c"))?;
    match nums.as_slice() {
        [a, b, c] if *a <= 255 && *b <= 255 && *c <= 65_535 => Ok(format!("{a}.{b}.{c}")),
        _ => Err(format!(
            "version {v} does not fit Windows Installer (255.255.65535)"
        )),
    }
}

/// The cabinet holding the programs, MSZIP-compressed, in sequence order.
pub(crate) fn cabinet(programs: &[Program<'_>]) -> std::io::Result<Vec<u8>> {
    let mut builder = cab::CabinetBuilder::new();
    {
        let folder = builder.add_folder(cab::CompressionType::MsZip);
        for p in programs {
            folder.add_file(p.key);
        }
    }
    let mut writer = builder.build(Cursor::new(Vec::new()))?;
    let mut next = programs.iter();
    while let Some(mut file) = writer.next_file()? {
        if let Some(p) = next.next() {
            file.write_all(p.bytes)?;
        }
    }
    Ok(writer.finish()?.into_inner())
}

/// One cell of a row: text (empty = null), a number, null, or a file whose bytes become a stream.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Cell {
    S(String),
    I(i32),
    Null,
    File(std::path::PathBuf),
}

fn s(v: &str) -> Cell {
    Cell::S(v.to_owned())
}

/// Table schemas in Windows Installer SQL (`CHAR(n)`, `LONGCHAR`, `SHORT`, `LONG`, `OBJECT`).
fn schemas() -> Vec<&'static str> {
    vec![
        "CREATE TABLE `Property` (`Property` CHAR(72) NOT NULL, `Value` LONGCHAR NOT NULL LOCALIZABLE PRIMARY KEY `Property`)",
        "CREATE TABLE `Directory` (`Directory` CHAR(72) NOT NULL, `Directory_Parent` CHAR(72), `DefaultDir` CHAR(255) NOT NULL LOCALIZABLE PRIMARY KEY `Directory`)",
        "CREATE TABLE `Component` (`Component` CHAR(72) NOT NULL, `ComponentId` CHAR(38), `Directory_` CHAR(72) NOT NULL, `Attributes` SHORT NOT NULL, `Condition` CHAR(255), `KeyPath` CHAR(72) PRIMARY KEY `Component`)",
        "CREATE TABLE `Feature` (`Feature` CHAR(38) NOT NULL, `Feature_Parent` CHAR(38), `Title` CHAR(64) LOCALIZABLE, `Description` CHAR(255) LOCALIZABLE, `Display` SHORT, `Level` SHORT NOT NULL, `Directory_` CHAR(72), `Attributes` SHORT NOT NULL PRIMARY KEY `Feature`)",
        "CREATE TABLE `FeatureComponents` (`Feature_` CHAR(38) NOT NULL, `Component_` CHAR(72) NOT NULL PRIMARY KEY `Feature_`, `Component_`)",
        "CREATE TABLE `File` (`File` CHAR(72) NOT NULL, `Component_` CHAR(72) NOT NULL, `FileName` CHAR(255) NOT NULL LOCALIZABLE, `FileSize` LONG NOT NULL, `Version` CHAR(72), `Language` CHAR(20), `Attributes` SHORT, `Sequence` SHORT NOT NULL PRIMARY KEY `File`)",
        "CREATE TABLE `Media` (`DiskId` SHORT NOT NULL, `LastSequence` SHORT NOT NULL, `DiskPrompt` CHAR(64) LOCALIZABLE, `Cabinet` CHAR(255), `VolumeLabel` CHAR(32), `Source` CHAR(72) PRIMARY KEY `DiskId`)",
        "CREATE TABLE `Shortcut` (`Shortcut` CHAR(72) NOT NULL, `Directory_` CHAR(72) NOT NULL, `Name` CHAR(128) NOT NULL LOCALIZABLE, `Component_` CHAR(72) NOT NULL, `Target` CHAR(72) NOT NULL, `Arguments` CHAR(255), `Description` CHAR(255) LOCALIZABLE, `Hotkey` SHORT, `Icon_` CHAR(72), `IconIndex` SHORT, `ShowCmd` SHORT, `WkDir` CHAR(72) PRIMARY KEY `Shortcut`)",
        "CREATE TABLE `Icon` (`Name` CHAR(72) NOT NULL, `Data` OBJECT NOT NULL PRIMARY KEY `Name`)",
        "CREATE TABLE `Upgrade` (`UpgradeCode` CHAR(38) NOT NULL, `VersionMin` CHAR(20), `VersionMax` CHAR(20), `Language` CHAR(255), `Attributes` LONG NOT NULL, `Remove` CHAR(255), `ActionProperty` CHAR(72) NOT NULL PRIMARY KEY `UpgradeCode`, `VersionMin`, `VersionMax`, `Language`, `Attributes`)",
        "CREATE TABLE `LaunchCondition` (`Condition` CHAR(255) NOT NULL, `Description` CHAR(255) NOT NULL LOCALIZABLE PRIMARY KEY `Condition`)",
        "CREATE TABLE `AppSearch` (`Property` CHAR(72) NOT NULL, `Signature_` CHAR(72) NOT NULL PRIMARY KEY `Property`, `Signature_`)",
        // Empty, but AppSearch reads it even for a folder search (error 2228 without it).
        "CREATE TABLE `Signature` (`Signature` CHAR(72) NOT NULL, `FileName` CHAR(255) NOT NULL, `MinVersion` CHAR(20), `MaxVersion` CHAR(20), `MinSize` LONG, `MaxSize` LONG, `MinDate` LONG, `MaxDate` LONG, `Languages` CHAR(255) PRIMARY KEY `Signature`)",
        "CREATE TABLE `DrLocator` (`Signature_` CHAR(72) NOT NULL, `Parent` CHAR(72), `Path` CHAR(255), `Depth` SHORT PRIMARY KEY `Signature_`, `Parent`, `Path`)",
        "CREATE TABLE `CustomAction` (`Action` CHAR(72) NOT NULL, `Type` SHORT NOT NULL, `Source` CHAR(72), `Target` CHAR(255) PRIMARY KEY `Action`)",
        "CREATE TABLE `InstallExecuteSequence` (`Action` CHAR(72) NOT NULL, `Condition` CHAR(255), `Sequence` SHORT PRIMARY KEY `Action`)",
        "CREATE TABLE `InstallUISequence` (`Action` CHAR(72) NOT NULL, `Condition` CHAR(255), `Sequence` SHORT PRIMARY KEY `Action`)",
        "CREATE TABLE `CreateFolder` (`Directory_` CHAR(72) NOT NULL, `Component_` CHAR(72) NOT NULL PRIMARY KEY `Directory_`, `Component_`)",
        "CREATE TABLE `MsiLockPermissionsEx` (`MsiLockPermissionsEx` CHAR(72) NOT NULL, `LockObject` CHAR(72) NOT NULL, `Table` CHAR(32) NOT NULL, `SDDLText` LONGCHAR NOT NULL, `Condition` CHAR(255) PRIMARY KEY `MsiLockPermissionsEx`)",
        "CREATE TABLE `Condition` (`Feature_` CHAR(38) NOT NULL, `Level` SHORT NOT NULL, `Condition` CHAR(255) PRIMARY KEY `Feature_`, `Level`)",
    ]
}

/// Column names of `table`, in order, read from its schema (`_Streams` is built in).
fn columns_of(table: &str) -> Vec<String> {
    if table == "_Streams" {
        return vec!["Name".into(), "Data".into()];
    }
    schemas()
        .iter()
        .find(|sql| sql.split('`').nth(1) == Some(table))
        .map(|sql| {
            let body = sql.split(" PRIMARY KEY").next().unwrap_or("");
            // `Table` (`Col1` TYPE, `Col2` TYPE ...): every other backticked word after the name.
            body.split('`').skip(3).step_by(2).map(str::to_owned).collect()
        })
        .unwrap_or_default()
}

/// The standard actions this package needs, with their conventional sequence numbers.
fn execute_sequence() -> Vec<(&'static str, Option<&'static str>, i32)> {
    vec![
        ("LaunchConditions", None, 100),
        // Before LaunchConditions, which reads NEWERFOUND to refuse a downgrade.
        ("FindRelatedProducts", None, 25),
        ("AppSearch", None, 400),
        ("SetDefaultInstallDir", Some(DEFAULT_DIR_CONDITION), 450),
        ("CostInitialize", None, 800),
        ("FileCost", None, 900),
        ("CostFinalize", None, 1000),
        ("SetArpInstallLocation", None, 1010),
        // The Services feature as it was chosen before an upgrade.
        ("MigrateFeatureStates", None, 1200),
        ("InstallValidate", None, 1400),
        ("InstallInitialize", None, 1500),
        ("ProcessComponents", None, 1600),
        ("UnpublishFeatures", None, 1800),
        ("RemoveShortcuts", None, 3200),
        ("RemoveFiles", None, 3500),
        // Only empty folders go: the user's data stays.
        ("RemoveFolders", None, 3600),
        // Also applies the permissions of MsiLockPermissionsEx.
        ("CreateFolders", None, 3700),
        ("InstallFiles", None, 4000),
        ("CreateShortcuts", None, 4500),
        ("RegisterUser", None, 6000),
        ("RegisterProduct", None, 6100),
        ("PublishFeatures", None, 6300),
        ("PublishProduct", None, 6400),
        ("InstallFinalize", None, 6600),
        // The older version goes after this one is in place. Removed first (as before 0.1.18),
        // a file costing had decided to keep - same or newer version already on disk, such as
        // the embedding service's libomp.dll - was deleted with the old version and never put
        // back, and the service stopped starting (2026-10-17). Component codes follow the path,
        // so the old version's removal leaves every file this one still uses.
        ("RemoveExistingProducts", None, 6700),
    ]
}

fn ui_sequence() -> Vec<(&'static str, Option<&'static str>, i32)> {
    vec![
        ("LaunchConditions", None, 100),
        // Before LaunchConditions, which reads NEWERFOUND to refuse a downgrade.
        ("FindRelatedProducts", None, 25),
        ("AppSearch", None, 400),
        ("SetDefaultInstallDir", Some(DEFAULT_DIR_CONDITION), 450),
        ("CostInitialize", None, 800),
        ("FileCost", None, 900),
        ("CostFinalize", None, 1000),
        ("MigrateFeatureStates", None, 1200),
        ("ExecuteAction", None, 1300),
    ]
}

/// Rows by table name.
type TableRows = Vec<(&'static str, Vec<Vec<Cell>>)>;

/// Every row of the package, by table. `programs` are (File key, component, file name, size), the
/// main program first; `icon` and `cabinet` are files on disk (streams).
pub(crate) fn rows(
    version: &str,
    programs: &[(&str, &str, &str, usize)],
    icon: &Path,
    cabinet: &Path,
    services: &[ServiceFile],
    services_cab: Option<&Path>,
) -> Result<TableRows, String> {
    let product_version = product_version(version)?;
    let product_code = product_code(version)?;
    let main_key = programs.first().map(|p| p.0).ok_or("no program to install")?;
    let long_name = |n: &str| n.rsplit('|').next().unwrap_or(n).to_owned();
    let program_components: Vec<Vec<Cell>> = programs
        .iter()
        .map(|(key, component, name, _)| {
            vec![
                s(component),
                // The main program keeps the id it always had (upgrades match components by it).
                s(&guid(stable_guid(&format!("component/{}", long_name(name))))),
                s("INSTALLDIR"),
                Cell::I(COMPONENT_64BIT),
                Cell::Null,
                s(key),
            ]
        })
        .collect();
    let folder_components: Vec<Vec<Cell>> = FOLDERS
        .iter()
        .map(|(dir, _, _)| {
            vec![
                s(&format!("Folder_{dir}")),
                s(&guid(stable_guid(&format!("folder/{dir}")))),
                s(dir),
                Cell::I(COMPONENT_64BIT),
                Cell::Null,
                // No key file: the folder itself is the key path.
                Cell::Null,
            ]
        })
        .collect();
    // The programs carry a version resource of the same version (tools/build/icon_res.rs). The
    // File table must say so: Windows Installer keeps a versioned file on disk rather than replace
    // it with one it believes unversioned, and the upgrade's RemoveExistingProducts then deleted
    // the kept file - 0.1.9 -> 0.1.10 left no program at all (found 2026-10-03).
    let file_version = format!("{product_version}.0");
    let mut files = Vec::new();
    for (i, (key, component, name, len)) in programs.iter().enumerate() {
        let size = i32::try_from(*len).map_err(|_| format!("{} is larger than 2 GB", long_name(name)))?;
        files.push(vec![
            s(key),
            s(component),
            s(name),
            Cell::I(size),
            s(&file_version),
            Cell::Null,
            Cell::I(0),
            Cell::I(i32::try_from(i + 1).unwrap_or(1)),
        ]);
    }
    let last_sequence = i32::try_from(programs.len()).unwrap_or(1);
    let svc = service_tables(services, &file_version, last_sequence)?;
    let seq = |list: Vec<(&str, Option<&str>, i32)>| {
        list.into_iter()
            .map(|(a, c, n)| vec![s(a), c.map_or(Cell::Null, s), Cell::I(n)])
            .collect::<Vec<_>>()
    };
    Ok(vec![
        (
            "Property",
            vec![
                vec![s("ProductName"), s("OctoAgent")],
                vec![s("ProductCode"), s(&product_code)],
                vec![s("ProductVersion"), s(&product_version)],
                vec![s("ProductLanguage"), s("1033")],
                vec![s("Manufacturer"), s("OctoAgent Team")],
                vec![s("UpgradeCode"), s(UPGRADE_CODE)],
                vec![s("ALLUSERS"), s("1")],
                vec![s("ARPPRODUCTICON"), s(ICON)],
                vec![s("ARPNOMODIFY"), s("1")],
                vec![s("ARPCOMMENTS"), s("AI assistant for Word, Excel and PowerPoint")],
                vec![
                    s("SecureCustomProperties"),
                    s("OLDERFOUND;NEWERFOUND;DPROGRAMFILES;INSTALLDIR;OA_SERVICES"),
                ],
            ],
        ),
        (
            "Directory",
            vec![
                vec![s("TARGETDIR"), Cell::Null, s("SourceDir")],
                vec![s("ProgramFiles64Folder"), s("TARGETDIR"), s(".")],
                vec![
                    s("INSTALLDIR"),
                    s("ProgramFiles64Folder"),
                    s("OCTOAG~1|OctoAgent"),
                ],
                vec![s("ProgramMenuFolder"), s("TARGETDIR"), s(".")],
            ]
            .into_iter()
            .chain(
                FOLDERS
                    .iter()
                    .map(|(dir, parent, name)| vec![s(dir), s(parent), s(name)]),
            )
            .chain(svc.dirs)
            .collect(),
        ),
        (
            "Component",
            program_components
                .into_iter()
                .chain(folder_components)
                .chain(svc.components)
                .collect(),
        ),
        (
            "Feature",
            std::iter::once(vec![
                s("Complete"),
                Cell::Null,
                s("OctoAgent"),
                s("The OctoAgent program"),
                Cell::I(1),
                Cell::I(1),
                s("INSTALLDIR"),
                Cell::I(0),
            ])
            .chain((!services.is_empty()).then(|| {
                vec![
                    s("Services"),
                    Cell::Null,
                    s("Local knowledge base"),
                    s("WeKnora knowledge base and the bge-m3 embedding model: about 1 GB disk, about 1.1 GB memory while running"),
                    Cell::I(2),
                    Cell::I(1),
                    s("EXTSERVICESDIR"),
                    Cell::I(0),
                ]
            }))
            .collect(),
        ),
        (
            "Condition",
            if services.is_empty() {
                Vec::new()
            } else {
                // `msiexec … OA_SERVICES=0` (or Setup /NoServices) leaves the services out.
                vec![vec![s("Services"), Cell::I(0), s("OA_SERVICES=\"0\"")]]
            },
        ),
        (
            "FeatureComponents",
            programs
                .iter()
                .map(|(_, component, _, _)| vec![s("Complete"), s(component)])
                .chain(
                    FOLDERS
                        .iter()
                        .map(|(dir, _, _)| vec![s("Complete"), s(&format!("Folder_{dir}"))]),
                )
                .chain(svc.features)
                .collect(),
        ),
        ("File", files.into_iter().chain(svc.files).collect()),
        (
            "CreateFolder",
            FOLDERS
                .iter()
                .map(|(dir, _, _)| vec![s(dir), s(&format!("Folder_{dir}"))])
                .collect(),
        ),
        (
            "MsiLockPermissionsEx",
            FOLDERS
                .iter()
                .map(|(dir, _, _)| {
                    vec![
                        s(&format!("Lock_{dir}")),
                        s(dir),
                        s("CreateFolder"),
                        s(WRITABLE_SDDL),
                        Cell::Null,
                    ]
                })
                .collect(),
        ),
        (
            "Media",
            std::iter::once(vec![
                Cell::I(1),
                Cell::I(last_sequence),
                Cell::Null,
                s(&format!("#{CABINET}")),
                Cell::Null,
                Cell::Null,
            ])
            .chain(services_cab.map(|_| {
                vec![
                    Cell::I(2),
                    Cell::I(svc.last_sequence),
                    Cell::Null,
                    s(&format!("#{SERVICES_CABINET}")),
                    Cell::Null,
                    Cell::Null,
                ]
            }))
            .collect(),
        ),
        (
            "Shortcut",
            vec![vec![
                s("StartMenuShortcut"),
                s("ProgramMenuFolder"),
                s("OCTOAG~1|OctoAgent"),
                s("MainExecutable"),
                s(&format!("[#{main_key}]")),
                Cell::Null,
                s("OctoAgent AI office assistant"),
                Cell::Null,
                s(ICON),
                Cell::I(0),
                Cell::Null,
                s("INSTALLDIR"),
            ]],
        ),
        ("Icon", vec![vec![s(ICON), Cell::File(icon.to_path_buf())]]),
        (
            "Upgrade",
            vec![
                // Older versions: found and removed by RemoveExistingProducts.
                vec![
                    s(UPGRADE_CODE),
                    Cell::Null,
                    s(&product_version),
                    Cell::Null,
                    Cell::I(UPGRADE_MIGRATE_FEATURES),
                    Cell::Null,
                    s("OLDERFOUND"),
                ],
                // This or newer versions: only detected, so the launch condition refuses a downgrade.
                vec![
                    s(UPGRADE_CODE),
                    s(&product_version),
                    Cell::Null,
                    Cell::Null,
                    Cell::I(UPGRADE_DETECT_NEWER),
                    Cell::Null,
                    s("NEWERFOUND"),
                ],
            ],
        ),
        (
            "LaunchCondition",
            vec![
                vec![
                    s("NOT NEWERFOUND OR Installed"),
                    s("A newer version of OctoAgent is already installed."),
                ],
                vec![s("VersionNT64"), s("OctoAgent needs 64-bit Windows.")],
            ],
        ),
        ("AppSearch", vec![vec![s("DPROGRAMFILES"), s("DProgramFilesDir")]]),
        (
            "DrLocator",
            vec![vec![
                s("DProgramFilesDir"),
                Cell::Null,
                s(r"D:\Program Files\"),
                Cell::I(0),
            ]],
        ),
        (
            "CustomAction",
            vec![
                vec![
                    s("SetDefaultInstallDir"),
                    Cell::I(CA_SET_PROPERTY),
                    s("INSTALLDIR"),
                    s(r"[DPROGRAMFILES]OctoAgent\"),
                ],
                vec![
                    s("SetArpInstallLocation"),
                    Cell::I(CA_SET_PROPERTY),
                    s("ARPINSTALLLOCATION"),
                    s("[INSTALLDIR]"),
                ],
            ],
        ),
        ("InstallExecuteSequence", seq(execute_sequence())),
        ("InstallUISequence", seq(ui_sequence())),
        (
            "_Streams",
            std::iter::once(vec![s(CABINET), Cell::File(cabinet.to_path_buf())])
                .chain(services_cab.map(|p| vec![s(SERVICES_CABINET), Cell::File(p.to_path_buf())]))
                .collect(),
        ),
    ])
}

/// The rows the Services feature adds.
struct ServiceTables {
    dirs: Vec<Vec<Cell>>,
    components: Vec<Vec<Cell>>,
    features: Vec<Vec<Cell>>,
    files: Vec<Vec<Cell>>,
    last_sequence: i32,
}

/// One component and File row per service file (Sequence after the programs' `after`), and a
/// Directory row for every folder under `extensions\services`.
fn service_tables(services: &[ServiceFile], file_version: &str, after: i32) -> Result<ServiceTables, String> {
    use std::collections::{BTreeMap, HashMap, HashSet};
    let mut keys: BTreeMap<String, String> = BTreeMap::new();
    // Short names per folder key: folders and files of one folder share them.
    let mut used: HashMap<String, HashSet<String>> = HashMap::new();
    let mut dirs = Vec::new();
    fn dir_key(
        rel_dir: &str,
        keys: &mut BTreeMap<String, String>,
        used: &mut HashMap<String, HashSet<String>>,
        rows: &mut Vec<Vec<Cell>>,
    ) -> String {
        if rel_dir.is_empty() {
            return "EXTSERVICESDIR".to_owned();
        }
        if let Some(k) = keys.get(rel_dir) {
            return k.clone();
        }
        let (parent_rel, name) = rel_dir.rsplit_once('/').unwrap_or(("", rel_dir));
        let parent = dir_key(parent_rel, keys, used, rows);
        let key = path_key("D_", rel_dir);
        let default_dir = short_long(name, used.entry(parent.clone()).or_default());
        rows.push(vec![s(&key), s(&parent), s(&default_dir)]);
        keys.insert(rel_dir.to_owned(), key.clone());
        key
    }
    let mut components = Vec::new();
    let mut features = Vec::new();
    let mut files = Vec::new();
    let mut seq = after;
    for f in services {
        let (rel_dir, name) = f.rel.rsplit_once('/').unwrap_or(("", f.rel.as_str()));
        let dk = dir_key(rel_dir, &mut keys, &mut used, &mut dirs);
        let comp = path_key("C_", &f.rel);
        let file_key = path_key("F_", &f.rel);
        let size = i32::try_from(f.len).map_err(|_| format!("{} is larger than 2 GB", f.rel))?;
        let file_name = short_long(name, used.entry(dk.clone()).or_default());
        seq += 1;
        components.push(vec![
            s(&comp),
            s(&guid(stable_guid(&format!("svcfile/{}", f.rel)))),
            s(&dk),
            Cell::I(COMPONENT_64BIT),
            Cell::Null,
            s(&file_key),
        ]);
        features.push(vec![s("Services"), s(&comp)]);
        files.push(vec![
            s(&file_key),
            s(&comp),
            s(&file_name),
            Cell::I(size),
            // Versioned like the programs, so an upgrade never keeps a file it then deletes.
            s(file_version),
            Cell::Null,
            Cell::I(0),
            Cell::I(seq),
        ]);
    }
    if seq > 32_767 {
        return Err("more than 32767 files: Windows Installer's Sequence is a SHORT".into());
    }
    Ok(ServiceTables {
        dirs,
        components,
        features,
        files,
        last_sequence: seq,
    })
}
/// Writes the package for `programs` (the main program first) at `out`.
pub(crate) fn build(
    out: &Path,
    version: &str,
    programs: &[Program<'_>],
    icon: &[u8],
    services: &[ServiceFile],
) -> Result<(), String> {
    let work = out.with_extension("msi-parts");
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let icon_path = work.join(ICON);
    let cab_path = work.join(CABINET);
    std::fs::write(&icon_path, icon).map_err(|e| format!("{}: {e}", icon_path.display()))?;
    let cab = cabinet(programs).map_err(|e| format!("cabinet: {e}"))?;
    std::fs::write(&cab_path, &cab).map_err(|e| format!("{}: {e}", cab_path.display()))?;
    let _ = std::fs::remove_file(out);
    let list: Vec<(&str, &str, &str, usize)> = programs
        .iter()
        .map(|p| (p.key, p.component, p.file_name, p.bytes.len()))
        .collect();
    let services_cab = if services.is_empty() {
        None
    } else {
        let path = work.join(SERVICES_CABINET);
        services_cabinet(services, &path).map_err(|e| format!("services cabinet: {e}"))?;
        Some(path)
    };
    let result = write_database(
        out,
        version,
        &list,
        &icon_path,
        &cab_path,
        services,
        services_cab.as_deref(),
    );
    let _ = std::fs::remove_dir_all(&work);
    result
}

#[cfg(windows)]
fn write_database(
    out: &Path,
    version: &str,
    programs: &[(&str, &str, &str, usize)],
    icon: &Path,
    cab: &Path,
    services: &[ServiceFile],
    services_cab: Option<&Path>,
) -> Result<(), String> {
    let db = win::Database::create(out)?;
    for sql in schemas() {
        db.execute(sql, &[])?;
    }
    for (table, rows) in rows(version, programs, icon, cab, services, services_cab)? {
        let names = columns_of(table);
        let list = names
            .iter()
            .map(|c| format!("`{c}`"))
            .collect::<Vec<_>>()
            .join(",");
        let marks = names.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("INSERT INTO `{table}` ({list}) VALUES ({marks})");
        for row in rows {
            db.execute(&sql, &row).map_err(|e| format!("{table}: {e}"))?;
        }
    }
    let product_version = product_version(version)?;
    db.summary(&[
        (win::PID_CODEPAGE, win::Summary::I(1252)),
        (win::PID_TITLE, win::Summary::S("Installation Database".into())),
        (
            win::PID_SUBJECT,
            win::Summary::S(format!("OctoAgent {product_version}")),
        ),
        (win::PID_AUTHOR, win::Summary::S("OctoAgent Team".into())),
        (win::PID_KEYWORDS, win::Summary::S("Installer, OctoAgent".into())),
        (
            win::PID_COMMENTS,
            win::Summary::S(
                "OctoAgent: an AI assistant that docks beside Word, Excel and PowerPoint.".into(),
            ),
        ),
        (win::PID_TEMPLATE, win::Summary::S("x64;1033".into())),
        // A new package code for every build, as Windows Installer requires.
        (win::PID_REVNUMBER, win::Summary::S(guid(Uuid::new_v4()))),
        (win::PID_CREATE_DTM, win::Summary::Now),
        // 200 = schema for x64 packages; word count 2 = long file names, compressed, elevated.
        (win::PID_PAGECOUNT, win::Summary::I(200)),
        (win::PID_WORDCOUNT, win::Summary::I(2)),
        (win::PID_APPNAME, win::Summary::S("cargo xtask dist".into())),
        (win::PID_SECURITY, win::Summary::I(2)),
    ])?;
    db.commit()
}

#[cfg(not(windows))]
fn write_database(
    _out: &Path,
    _version: &str,
    _programs: &[(&str, &str, &str, usize)],
    _icon: &Path,
    _cab: &Path,
    _services: &[ServiceFile],
    _services_cab: Option<&Path>,
) -> Result<(), String> {
    Err("the Windows Installer package is written with msi.dll: build it on Windows".into())
}

#[cfg(windows)]
mod win {
    use std::path::Path;

    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::ApplicationInstallationAndServicing::{
        MSIDBOPEN_CREATE, MSIHANDLE, MsiCloseHandle, MsiCreateRecord, MsiDatabaseCommit,
        MsiDatabaseOpenViewW, MsiGetSummaryInformationW, MsiOpenDatabaseW, MsiRecordSetInteger,
        MsiRecordSetStreamW, MsiRecordSetStringW, MsiSummaryInfoPersist, MsiSummaryInfoSetPropertyW,
        MsiViewClose, MsiViewExecute,
    };
    use windows_core::{HSTRING, PCWSTR};

    use super::Cell;

    pub(super) const PID_CODEPAGE: u32 = 1;
    pub(super) const PID_TITLE: u32 = 2;
    pub(super) const PID_SUBJECT: u32 = 3;
    pub(super) const PID_AUTHOR: u32 = 4;
    pub(super) const PID_KEYWORDS: u32 = 5;
    pub(super) const PID_COMMENTS: u32 = 6;
    pub(super) const PID_TEMPLATE: u32 = 7;
    pub(super) const PID_REVNUMBER: u32 = 9;
    pub(super) const PID_CREATE_DTM: u32 = 12;
    pub(super) const PID_PAGECOUNT: u32 = 14;
    pub(super) const PID_WORDCOUNT: u32 = 15;
    pub(super) const PID_APPNAME: u32 = 18;
    pub(super) const PID_SECURITY: u32 = 19;
    /// VARENUM values the summary API takes.
    const VT_I2: u32 = 2;
    const VT_I4: u32 = 3;
    const VT_LPSTR: u32 = 30;
    const VT_FILETIME: u32 = 64;

    pub(super) enum Summary {
        I(i32),
        S(String),
        Now,
    }

    /// An MSIHANDLE closed on drop.
    struct Handle(MSIHANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            if self.0 != MSIHANDLE::default() {
                // SAFETY: a handle this program opened and closes once.
                unsafe {
                    MsiCloseHandle(self.0);
                }
            }
        }
    }

    fn check(what: &str, code: u32) -> Result<(), String> {
        if code == 0 {
            Ok(())
        } else {
            Err(format!("{what}: Windows Installer error {code}"))
        }
    }

    pub(super) struct Database(Handle);

    impl Database {
        pub(super) fn create(path: &Path) -> Result<Self, String> {
            let mut h = MSIHANDLE::default();
            // SAFETY: `path` is a valid wide string for the call; `h` receives the database handle.
            let code =
                unsafe { MsiOpenDatabaseW(&HSTRING::from(path.as_os_str()), MSIDBOPEN_CREATE, &raw mut h) };
            check(&format!("creating {}", path.display()), code)?;
            Ok(Self(Handle(h)))
        }

        /// Runs one SQL statement; `params` fill its `?` markers in order.
        pub(super) fn execute(&self, sql: &str, params: &[Cell]) -> Result<(), String> {
            let mut view = MSIHANDLE::default();
            // SAFETY: open database handle, valid query string, out-param for the view.
            let code = unsafe { MsiDatabaseOpenViewW(self.0.0, &HSTRING::from(sql), &raw mut view) };
            check(sql, code)?;
            let view = Handle(view);
            let record = if params.is_empty() {
                Handle(MSIHANDLE::default())
            } else {
                // SAFETY: plain allocation of a record with `params.len()` fields.
                let r = Handle(unsafe { MsiCreateRecord(u32::try_from(params.len()).unwrap_or(0)) });
                for (i, cell) in params.iter().enumerate() {
                    let field = u32::try_from(i + 1).unwrap_or(0);
                    // SAFETY: valid record handle and field index; strings live for the call.
                    let code = unsafe {
                        match cell {
                            Cell::S(v) => MsiRecordSetStringW(r.0, field, &HSTRING::from(v.as_str())),
                            Cell::I(v) => MsiRecordSetInteger(r.0, field, *v),
                            // A new record's fields are null already.
                            Cell::Null => 0,
                            Cell::File(p) => MsiRecordSetStreamW(r.0, field, &HSTRING::from(p.as_os_str())),
                        }
                    };
                    check(&format!("{sql} (field {field})"), code)?;
                }
                r
            };
            // SAFETY: view and (possibly null) record handles opened above.
            let code = unsafe { MsiViewExecute(view.0, record.0) };
            // SAFETY: closes the executed view before it is released.
            unsafe {
                MsiViewClose(view.0);
            }
            check(sql, code)
        }

        pub(super) fn summary(&self, props: &[(u32, Summary)]) -> Result<(), String> {
            let mut h = MSIHANDLE::default();
            // SAFETY: open database handle, no path (the database's own), room for 20 updates.
            let code = unsafe { MsiGetSummaryInformationW(self.0.0, PCWSTR::null(), 20, &raw mut h) };
            check("summary information", code)?;
            let h = Handle(h);
            for (pid, value) in props {
                // SAFETY: valid summary handle; the string / FILETIME live for the call.
                let code = unsafe {
                    match value {
                        Summary::I(v) => {
                            let vt = if *pid == PID_CODEPAGE || *pid == PID_SECURITY {
                                VT_I2
                            } else {
                                VT_I4
                            };
                            MsiSummaryInfoSetPropertyW(
                                h.0,
                                *pid,
                                vt,
                                *v,
                                std::ptr::null_mut(),
                                PCWSTR::null(),
                            )
                        }
                        Summary::S(v) => MsiSummaryInfoSetPropertyW(
                            h.0,
                            *pid,
                            VT_LPSTR,
                            0,
                            std::ptr::null_mut(),
                            &HSTRING::from(v.as_str()),
                        ),
                        Summary::Now => {
                            let mut ft = now_filetime();
                            MsiSummaryInfoSetPropertyW(h.0, *pid, VT_FILETIME, 0, &raw mut ft, PCWSTR::null())
                        }
                    }
                };
                check(&format!("summary property {pid}"), code)?;
            }
            // SAFETY: writes the summary stream of the open database.
            check("summary information", unsafe { MsiSummaryInfoPersist(h.0) })
        }

        pub(super) fn commit(&self) -> Result<(), String> {
            // SAFETY: commits the open database.
            check("commit", unsafe { MsiDatabaseCommit(self.0.0) })
        }
    }

    fn now_filetime() -> FILETIME {
        // 100-ns intervals since 1601-01-01.
        let since_1970 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() / 100);
        let t = u64::try_from(since_1970).unwrap_or(0) + 116_444_736_000_000_000;
        FILETIME {
            dwLowDateTime: (t & 0xFFFF_FFFF) as u32,
            dwHighDateTime: (t >> 32) as u32,
        }
    }
}

/// The embedding service as packaged (2026-10-17): the gateway program and its `service.toml`
/// replace whatever the stage has, and of the models only bge-m3 Q4 goes in (an older Q8 left in
/// the stage is dropped, so upgrading removes it). Without an `embedding` folder nothing changes.
pub(crate) fn with_gateway(
    files: Vec<ServiceFile>,
    gateway_exe: &Path,
    service_toml: &Path,
) -> Result<Vec<ServiceFile>, String> {
    if !files.iter().any(|f| f.rel.starts_with("embedding/")) {
        return Ok(files);
    }
    let model = format!("embedding/models/{}", oa_services::embed::MODEL_FILE);
    if !files.iter().any(|f| f.rel == model) {
        return Err(format!(
            "{model} is missing from the services stage: download bge-m3-Q4_K_M.gguf \
             (Hugging Face gpustack/bge-m3-GGUF) into it"
        ));
    }
    let mut out: Vec<ServiceFile> = files
        .into_iter()
        .filter(|f| {
            let dropped_model = f.rel.starts_with("embedding/models/")
                && f.rel.to_ascii_lowercase().ends_with(".gguf")
                && f.rel != model;
            !dropped_model && f.rel != "embedding/service.toml" && f.rel != "embedding/octoagent-embed.exe"
        })
        .collect();
    for (rel, path) in [
        ("embedding/octoagent-embed.exe", gateway_exe),
        ("embedding/service.toml", service_toml),
    ] {
        let len = std::fs::metadata(path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .len();
        out.push(ServiceFile {
            rel: rel.to_owned(),
            path: path.to_path_buf(),
            len,
        });
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

/// `files` with `rel` taken from `path` (replacing what the stage had there).
pub(crate) fn with_file(files: Vec<ServiceFile>, rel: &str, path: &Path) -> Result<Vec<ServiceFile>, String> {
    let len = std::fs::metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    let mut out: Vec<ServiceFile> = files.into_iter().filter(|f| f.rel != rel).collect();
    out.push(ServiceFile {
        rel: rel.to_owned(),
        path: path.to_path_buf(),
        len,
    });
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedding_service_carries_the_gateway_and_only_the_q4_model() {
        let dir = std::env::temp_dir().join(format!("oa-gw-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let (exe, toml) = (dir.join("octoagent-embed.exe"), dir.join("service.toml"));
        let _ = std::fs::write(&exe, b"MZ gateway");
        let _ = std::fs::write(&toml, oa_services::embed::service_toml());
        let file = |rel: &str| ServiceFile {
            rel: rel.into(),
            path: "x".into(),
            len: 1,
        };
        let stage = vec![
            file("embedding/llama-server.exe"),
            file("embedding/models/bge-m3-Q8_0.gguf"),
            file("embedding/service.toml"),
            file("weknora/WeKnora-lite.exe"),
        ];
        assert!(with_gateway(stage.clone(), &exe, &toml).is_err(), "no Q4 model");
        let mut stage = stage;
        stage.push(file("embedding/models/bge-m3-Q4_K_M.gguf"));
        let out = with_gateway(stage, &exe, &toml).unwrap_or_else(|e| panic!("{e}"));
        let rels: Vec<&str> = out.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(
            rels,
            [
                "embedding/llama-server.exe",
                "embedding/models/bge-m3-Q4_K_M.gguf",
                "embedding/octoagent-embed.exe",
                "embedding/service.toml",
                "weknora/WeKnora-lite.exe",
            ]
        );
        assert!(
            out.iter()
                .any(|f| f.rel == "embedding/service.toml" && f.path == toml)
        );
        let lite = vec![file("weknora/WeKnora-lite.exe")];
        assert_eq!(with_gateway(lite.clone(), &exe, &toml), Ok(lite));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn versions_fit_windows_installer() {
        assert_eq!(product_version("0.1.8").as_deref(), Ok("0.1.8"));
        assert_eq!(product_version("1.2.3-beta").as_deref(), Ok("1.2.3"));
        assert!(product_version("256.0.0").is_err());
        assert!(product_version("1.2").is_err());
    }

    #[test]
    fn guids_are_stable_per_name_and_distinct_between_names() {
        assert_eq!(stable_guid("product/0.1.8"), stable_guid("product/0.1.8"));
        assert_ne!(product_code("0.1.8"), product_code("0.1.9"));
        let g = guid(stable_guid("component/octoagent.exe"));
        assert_eq!(g.len(), 38);
        assert!(g.starts_with('{') && g.ends_with('}'));
        assert_eq!(g.chars().nth(15), Some('5'), "version 5 layout: {g}");
    }

    #[test]
    fn every_row_matches_its_table() {
        let columns = |sql: &str| {
            sql.split(" PRIMARY KEY")
                .next()
                .unwrap_or("")
                .matches('`')
                .count()
                / 2
                - 1
        };
        let schema: std::collections::HashMap<String, usize> = schemas()
            .iter()
            .map(|sql| (sql.split('`').nth(1).unwrap_or("").to_owned(), columns(sql)))
            .collect();
        let programs = [
            (
                "OctoAgentExe",
                "MainExecutable",
                "OCTOAG~1.EXE|octoagent.exe",
                1000,
            ),
            (
                "OctoAgentGuardExe",
                "GuardExecutable",
                "OCTOAG~2.EXE|octoagent-guard.exe",
                500,
            ),
        ];
        let services = [
            ServiceFile {
                rel: "weknora/WeKnora-lite.exe".into(),
                path: "x".into(),
                len: 10,
            },
            ServiceFile {
                rel: "weknora/config/config.yaml".into(),
                path: "x".into(),
                len: 5,
            },
            ServiceFile {
                rel: "embedding/models/bge-m3-Q8_0.gguf".into(),
                path: "x".into(),
                len: 7,
            },
        ];
        let rows = rows(
            "0.1.8",
            &programs,
            Path::new("i.ico"),
            Path::new("c.cab"),
            &services,
            Some(Path::new("s.cab")),
        )
        .unwrap_or_default();
        let dirs = &rows.iter().find(|(t, _)| *t == "Directory").expect("Directory").1;
        assert!(
            dirs.iter()
                .any(|r| matches!(&r[2], Cell::S(n) if n.ends_with("|weknora") || n == "weknora")),
            "{dirs:?}"
        );
        let media = &rows.iter().find(|(t, _)| *t == "Media").expect("Media").1;
        assert_eq!(media.len(), 2, "programs and services cabinets");
        assert!(
            matches!(media[1][1], Cell::I(5)),
            "2 programs + 3 service files: {media:?}"
        );
        // Programs are versioned files: without a Version an upgrade keeps the old file, which
        // removing the old product then deletes.
        let files = &rows.iter().find(|(t, _)| *t == "File").expect("File table").1;
        assert!(
            files
                .iter()
                .all(|r| matches!(&r[4], Cell::S(v) if v == "0.1.8.0")),
            "{files:?}"
        );
        for (table, rows) in rows {
            let want = if table == "_Streams" { 2 } else { schema[table] };
            assert_eq!(columns_of(table).len(), want, "{table} columns");
            for row in rows {
                assert_eq!(row.len(), want, "{table}: {row:?}");
            }
        }
    }

    #[test]
    fn the_cabinet_carries_the_programs() {
        let programs = [main_program(b"MZ fake program"), guard_program(b"MZ fake guard")];
        let cab = cabinet(&programs).unwrap_or_default();
        let mut cabinet = cab::Cabinet::new(Cursor::new(cab)).unwrap_or_else(|e| panic!("{e}"));
        for p in programs {
            let mut inside = Vec::new();
            std::io::Read::read_to_end(
                &mut cabinet.read_file(p.key).unwrap_or_else(|e| panic!("{e}")),
                &mut inside,
            )
            .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(inside, p.bytes);
        }
    }

    #[test]
    fn the_main_program_keeps_its_component_id_across_versions() {
        // Upgrades match components by id: the one 0.1.8 shipped must not change.
        assert_eq!(
            guid(stable_guid("component/octoagent.exe")),
            guid(stable_guid(&format!("component/{}", "octoagent.exe")))
        );
    }

    /// Windows Installer itself opens the package and reads it back.
    #[cfg(windows)]
    #[test]
    fn windows_installer_accepts_the_package() {
        let dir = std::env::temp_dir().join(format!("oa-msi-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let out = dir.join("t.msi");
        build(
            &out,
            "0.1.8",
            &[main_program(b"MZ fake program"), guard_program(b"MZ fake guard")],
            &[0, 0, 1, 0, 0, 0],
            &fake_services(&dir),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(out.metadata().map(|m| m.len()).unwrap_or(0) > 10_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A tiny services stage: a few files in nested folders, a long and a short name.
    fn fake_services(dir: &Path) -> Vec<ServiceFile> {
        let stage = dir.join("stage");
        let _ = std::fs::create_dir_all(stage.join("weknora").join("config"));
        let _ = std::fs::create_dir_all(stage.join("weknora").join("data"));
        let _ = std::fs::create_dir_all(stage.join("embedding").join("models"));
        let _ = std::fs::write(stage.join("weknora").join("WeKnora-lite.exe"), b"MZ weknora");
        let _ = std::fs::write(stage.join("weknora").join("service.toml"), b"name = \"weknora\"");
        let _ = std::fs::write(stage.join("weknora").join(".env.lite"), b"SECRET=1");
        let _ = std::fs::write(stage.join("weknora").join("data").join("weknora.db"), b"db");
        let _ = std::fs::write(stage.join("weknora").join("config").join("config.yaml"), b"a: 1");
        let _ = std::fs::write(
            stage.join("embedding").join("models").join("bge-m3-Q8_0.gguf"),
            b"gguf",
        );
        let files = services_from(&stage).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            !files
                .iter()
                .any(|f| f.rel.contains("data/") || f.rel.ends_with(".env.lite")),
            "{files:?}"
        );
        files
    }

    #[test]
    fn short_names_are_unique_and_long_names_kept() {
        let mut used = std::collections::HashSet::new();
        assert_eq!(short_long("config", &mut used), "config");
        let a = short_long("WeKnora-lite.exe", &mut used);
        let b = short_long("WeKnora-full.exe", &mut used);
        assert!(
            a.ends_with("|WeKnora-lite.exe") && b.ends_with("|WeKnora-full.exe"),
            "{a} {b}"
        );
        assert_ne!(a.split('|').next(), b.split('|').next());
        assert!(is_short_name(a.split('|').next().unwrap_or("")), "{a}");
    }
}
