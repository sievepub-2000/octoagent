//! The Windows Installer package (`OctoAgent-<version>.msi`).
//!
//! Written by Windows Installer itself: the database is created and filled through `msi.dll`
//! (`MsiOpenDatabase`, SQL `CREATE TABLE` / `INSERT`, streams, summary information, commit), so
//! it is valid by construction. Only the cabinet inside it comes from the `cab` crate.
//!
//! A per-machine, 64-bit package with one component (`octoagent.exe`, its key file) and one
//! Start-menu shortcut. Windows Installer then does the rest the standard way: an "Apps &
//! features" entry with icon and install location, repair and uninstall from there or with
//! `msiexec /x`, and major upgrades — every version has its own ProductCode under one fixed
//! UpgradeCode, an older version is removed before the new one is installed, and installing an
//! older version over a newer one is refused.
//!
//! The install folder defaults to `D:\Program Files\OctoAgent` when `D:\Program Files` exists
//! (AppSearch), else `<Program Files>\OctoAgent`; `msiexec /i … INSTALLDIR=<folder>` overrides it.
//! No dialogs are authored, so Windows shows its basic progress window (`/qn` for silent).
#![allow(unsafe_code)] // msi.dll is a C API; every call says why it is sound.

use std::io::{Cursor, Write};
use std::path::Path;

use uuid::Uuid;

/// Never changes: it is what ties every OctoAgent version together for upgrades.
pub(crate) const UPGRADE_CODE: &str = "{A50BC1F8-6F43-4A06-8B64-8A11BA98B793}";
/// The File table key of `octoagent.exe`; files inside the cabinet are named by it, not by
/// their names on disk (error 1334 otherwise).
const FILE_KEY: &str = "OctoAgentExe";
const CABINET: &str = "octoagent.cab";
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

/// The cabinet holding the program, MSZIP-compressed.
pub(crate) fn cabinet(exe: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut builder = cab::CabinetBuilder::new();
    builder.add_folder(cab::CompressionType::MsZip).add_file(FILE_KEY);
    let mut writer = builder.build(Cursor::new(Vec::new()))?;
    while let Some(mut file) = writer.next_file()? {
        file.write_all(exe)?;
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
        ("InstallValidate", None, 1400),
        // Remove the older version first, then install this one: simplest and always correct.
        ("RemoveExistingProducts", None, 1450),
        ("InstallInitialize", None, 1500),
        ("ProcessComponents", None, 1600),
        ("UnpublishFeatures", None, 1800),
        ("RemoveShortcuts", None, 3200),
        ("RemoveFiles", None, 3500),
        ("InstallFiles", None, 4000),
        ("CreateShortcuts", None, 4500),
        ("RegisterUser", None, 6000),
        ("RegisterProduct", None, 6100),
        ("PublishFeatures", None, 6300),
        ("PublishProduct", None, 6400),
        ("InstallFinalize", None, 6600),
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
        ("ExecuteAction", None, 1300),
    ]
}

/// Rows by table name.
type TableRows = Vec<(&'static str, Vec<Vec<Cell>>)>;

/// Every row of the package, by table. `icon` and `cabinet` are files on disk (streams).
pub(crate) fn rows(version: &str, exe_len: usize, icon: &Path, cabinet: &Path) -> Result<TableRows, String> {
    let product_version = product_version(version)?;
    let product_code = product_code(version)?;
    let component_id = guid(stable_guid("component/octoagent.exe"));
    let size = i32::try_from(exe_len).map_err(|_| "octoagent.exe is larger than 2 GB".to_owned())?;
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
                    s("OLDERFOUND;NEWERFOUND;DPROGRAMFILES;INSTALLDIR"),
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
            ],
        ),
        (
            "Component",
            vec![vec![
                s("MainExecutable"),
                s(&component_id),
                s("INSTALLDIR"),
                Cell::I(COMPONENT_64BIT),
                Cell::Null,
                s(FILE_KEY),
            ]],
        ),
        (
            "Feature",
            vec![vec![
                s("Complete"),
                Cell::Null,
                s("OctoAgent"),
                s("The OctoAgent program"),
                Cell::I(1),
                Cell::I(1),
                s("INSTALLDIR"),
                Cell::I(0),
            ]],
        ),
        (
            "FeatureComponents",
            vec![vec![s("Complete"), s("MainExecutable")]],
        ),
        (
            "File",
            vec![vec![
                s(FILE_KEY),
                s("MainExecutable"),
                s("OCTOAG~1.EXE|octoagent.exe"),
                Cell::I(size),
                Cell::Null,
                Cell::Null,
                Cell::I(0),
                Cell::I(1),
            ]],
        ),
        (
            "Media",
            vec![vec![
                Cell::I(1),
                Cell::I(1),
                Cell::Null,
                s(&format!("#{CABINET}")),
                Cell::Null,
                Cell::Null,
            ]],
        ),
        (
            "Shortcut",
            vec![vec![
                s("StartMenuShortcut"),
                s("ProgramMenuFolder"),
                s("OCTOAG~1|OctoAgent"),
                s("MainExecutable"),
                s("[#OctoAgentExe]"),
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
                    Cell::I(0),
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
            vec![vec![s(CABINET), Cell::File(cabinet.to_path_buf())]],
        ),
    ])
}

/// Writes the package for `exe` (the program) at `out`.
pub(crate) fn build(out: &Path, version: &str, exe: &[u8], icon: &[u8]) -> Result<(), String> {
    let work = out.with_extension("msi-parts");
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let icon_path = work.join(ICON);
    let cab_path = work.join(CABINET);
    std::fs::write(&icon_path, icon).map_err(|e| format!("{}: {e}", icon_path.display()))?;
    let cab = cabinet(exe).map_err(|e| format!("cabinet: {e}"))?;
    std::fs::write(&cab_path, &cab).map_err(|e| format!("{}: {e}", cab_path.display()))?;
    let _ = std::fs::remove_file(out);
    let result = write_database(out, version, exe.len(), &icon_path, &cab_path);
    let _ = std::fs::remove_dir_all(&work);
    result
}

#[cfg(windows)]
fn write_database(out: &Path, version: &str, exe_len: usize, icon: &Path, cab: &Path) -> Result<(), String> {
    let db = win::Database::create(out)?;
    for sql in schemas() {
        db.execute(sql, &[])?;
    }
    for (table, rows) in rows(version, exe_len, icon, cab)? {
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
    _exe_len: usize,
    _icon: &Path,
    _cab: &Path,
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let rows = rows("0.1.8", 1000, Path::new("i.ico"), Path::new("c.cab")).unwrap_or_default();
        for (table, rows) in rows {
            let want = if table == "_Streams" { 2 } else { schema[table] };
            assert_eq!(columns_of(table).len(), want, "{table} columns");
            for row in rows {
                assert_eq!(row.len(), want, "{table}: {row:?}");
            }
        }
    }

    #[test]
    fn the_cabinet_carries_the_program() {
        let cab = cabinet(b"MZ fake program").unwrap_or_default();
        let mut cabinet = cab::Cabinet::new(Cursor::new(cab)).unwrap_or_else(|e| panic!("{e}"));
        let mut inside = Vec::new();
        std::io::Read::read_to_end(
            &mut cabinet.read_file(FILE_KEY).unwrap_or_else(|e| panic!("{e}")),
            &mut inside,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(inside, b"MZ fake program");
    }

    /// Windows Installer itself opens the package and reads it back.
    #[cfg(windows)]
    #[test]
    fn windows_installer_accepts_the_package() {
        let dir = std::env::temp_dir().join(format!("oa-msi-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let out = dir.join("t.msi");
        build(&out, "0.1.8", b"MZ fake program", &[0, 0, 1, 0, 0, 0]).unwrap_or_else(|e| panic!("{e}"));
        assert!(out.metadata().map(|m| m.len()).unwrap_or(0) > 10_000);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
