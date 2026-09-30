//! Identify the program behind a window at the moment of docking (§11.7).
//!
//! Three sources, all fast (< 50 ms together):
//! 1. the executable's file-version resource (`GetFileVersionInfo*`) → build number,
//!    product name from the version resource, bitness via `IsWow64Process2`;
//! 2. the Click-to-run registry (`HKLM\SOFTWARE\Microsoft\Office\ClickToRun\Configuration`)
//!    → product release ids, reported version, update channel;
//! 3. an MSI fallback (`HKLM\SOFTWARE\Microsoft\Office\16.0\Common\ProductVersion`).
//!
//! Everything except the raw Win32 calls is a pure function living in this module's
//! lower half, so the mapping tables are unit-testable without a registry.

use oa_core::{AppIdentity, AppKind, WindowRef};
use oa_platform::{PResult, PlatformError};

/// Machine type `IMAGE_FILE_MACHINE_UNKNOWN`: `IsWow64Process2` reports it in
/// `process_machine` when the process is *not* running under WOW64.
pub const IMAGE_FILE_MACHINE_UNKNOWN: u16 = 0x0000;
/// `IMAGE_FILE_MACHINE_I386`.
pub const IMAGE_FILE_MACHINE_I386: u16 = 0x014c;
/// `IMAGE_FILE_MACHINE_AMD64`.
pub const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
/// `IMAGE_FILE_MACHINE_ARM64`.
pub const IMAGE_FILE_MACHINE_ARM64: u16 = 0xaa64;

/// Bitness of a process from the two machine words `IsWow64Process2` returns.
///
/// `process_machine == IMAGE_FILE_MACHINE_UNKNOWN` means the process is not WOW64,
/// so the bitness comes from `native_machine`; otherwise the process is 32-bit.
pub fn bitness_from_machines(process_machine: u16, native_machine: u16) -> u8 {
    if process_machine != IMAGE_FILE_MACHINE_UNKNOWN {
        return 32;
    }
    match native_machine {
        IMAGE_FILE_MACHINE_I386 => 32,
        // AMD64 / ARM64 / anything else modern is 64-bit.
        _ => 64,
    }
}

/// Format a `VS_FIXEDFILEINFO` file version as "major.minor.patch.build".
pub fn format_file_version(ms: u32, ls: u32) -> String {
    format!("{}.{}.{}.{}", ms >> 16, ms & 0xFFFF, ls >> 16, ls & 0xFFFF)
}

/// Pick the first language/code-page pair from the raw `Translation` value returned by
/// `VerQueryValueW("\\VarFileInfo\\Translation")`: two little-endian WORDs (language, code page),
/// as Windows stores them, formatted the way `StringFileInfo` keys expect ("080404b0").
pub fn first_translation(raw: &[u8]) -> Option<String> {
    if raw.len() < 4 {
        return None;
    }
    // Little-endian, like every WORD in a version resource (big-endian read 0x0409 as 0x0904, and
    // no string table matched, so no product name was ever found).
    let lang = u16::from_le_bytes([raw[0], raw[1]]);
    let cp = u16::from_le_bytes([raw[2], raw[3]]);
    Some(format!("{lang:04x}{cp:04x}"))
}

/// Chinese display name of the program, fixed per [`AppKind`] (§11.7).
pub fn program_display_name(app: AppKind) -> &'static str {
    match app {
        AppKind::Word => "Microsoft Word",
        AppKind::Excel => "Microsoft Excel",
        AppKind::PowerPoint => "Microsoft PowerPoint",
        AppKind::Outlook => "Microsoft Outlook",
        AppKind::WpsWriter => "WPS 文字",
        AppKind::WpsSheets => "WPS 表格",
        AppKind::WpsPresentation => "WPS 演示",
        AppKind::Visio => "Microsoft Visio",
        AppKind::OneNote => "Microsoft OneNote",
        AppKind::Publisher => "Microsoft Publisher",
        AppKind::SharePointDesigner => "SharePoint Designer",
        AppKind::Access => "Microsoft Access",
        AppKind::Project => "Microsoft Project",
        AppKind::PdfViewer | AppKind::Browser | AppKind::TextEditor | AppKind::Other => "",
    }
}

/// True for WPS Office processes (§11.7).
pub fn is_wps_process(process: &str) -> bool {
    matches!(
        process.to_ascii_lowercase().as_str(),
        "wps.exe" | "et.exe" | "wpp.exe" | "wpsoffice.exe"
    )
}

/// Chinese name of a Click-to-run update channel from the CDN base-url GUID.
/// Unknown GUIDs return "" — never guess (§11.7).
pub fn channel_name(cdn_guid: &str) -> &'static str {
    let g = cdn_guid.trim().to_ascii_lowercase();
    match g.as_str() {
        "492350f6-3a01-4f97-b9c0-c7c6ddf67d60" => "当前通道",
        "55336b82-a18d-4dd6-b5f6-9e5095c314a6" => "月度企业通道",
        "7ffbc6bf-bc32-4f92-8982-f9dd17fd3114" => "半年企业通道",
        "b8f9b850-328d-4355-9145-c59439a0c4cf" => "半年企业通道（预览）",
        "64256afe-f5d9-4f86-8936-8840a6a4f5be" => "当前通道（预览）",
        "5440fd1f-7ecb-4221-8110-145efaa6372f" => "Beta 通道",
        "f2e724c1-748f-4b47-8fb8-8e0d210e9208" => "长期服务通道（2019）",
        "5030841d-c919-4594-8d2d-84ae4f96e58e" => "长期服务通道（2021）",
        "7983bac0-e531-40cf-be00-fd24fe66619c" => "长期服务通道（2024）",
        _ => "",
    }
}

/// Extract the update-channel GUID from a `CDNBaseUrl` value.
///
/// Typical shape: `http://officecdn.microsoft.com/pr/<guid>/Office/Data/...`.
pub fn channel_guid_from_cdn(cdn_base_url: &str) -> Option<String> {
    let marker = "/pr/";
    let (_, after) = cdn_base_url
        .find(marker)
        .map_or(("", ""), |i| cdn_base_url.split_at(i + marker.len()));
    if after.is_empty() {
        return None;
    }
    let guid = after.split(['/', '?', '#']).next().unwrap_or(after);
    if guid.is_empty() {
        None
    } else {
        Some(guid.to_ascii_lowercase())
    }
}

/// Map one Click-to-run `ProductReleaseId` to (Chinese product name, license kind).
///
/// Rules: suffix `Volume` → 批量, `Retail` → 零售, an `O365` product → 订阅.
/// Unknown ids are returned verbatim with an empty license (§11.7 table).
pub fn map_product_release_id(id: &str) -> (String, String) {
    let id = id.trim();
    if id.is_empty() {
        return (String::new(), String::new());
    }
    let license = |kind: &str| kind.to_string();
    // Microsoft 365 subscriptions.
    match id {
        "O365ProPlusRetail" | "O365BusinessRetail" | "O365HomePremRetail" => {
            let name = match id {
                "O365ProPlusRetail" => "Microsoft 365 企业应用版",
                "O365BusinessRetail" => "Microsoft 365 商业应用版",
                _ => "Microsoft 365 家庭版",
            };
            return (name.to_string(), license("订阅"));
        }
        _ => {}
    }
    if id.starts_with("O365AppsBasic") {
        return ("Microsoft 365 基础版".to_string(), license("订阅"));
    }
    // Perpetual suites: <Suite><Year><License>.
    if let Some((suite, year)) = split_year(id) {
        let year_name = |cn: &str| format!("{cn} {year}");
        let lic = if id.ends_with("Volume") {
            "批量"
        } else {
            "零售"
        };
        let name = match suite {
            "ProPlus" => Some(year_name("Office LTSC 专业增强版")),
            // Legacy naming without "LTSC" (e.g. the 2021 retail ProPlus seen in the field).
            _ => None,
        };
        if let Some(n) = name {
            return (n, license(lic));
        }
        let named: &[(&str, &str)] = match year {
            "2024" | "2021" | "2019" => &[
                ("Standard", "Office LTSC 标准版"),
                ("Professional", "Office 专业版"),
                ("HomeBusiness", "Office 小型企业版"),
                ("HomeStudent", "Office 家庭学生版"),
                ("Home", "Office 家庭版"),
                ("VisioPro", "Visio 专业版"),
                ("VisioStandard", "Visio 标准版"),
                ("ProjectPro", "Project 专业版"),
                ("ProjectStandard", "Project 标准版"),
            ],
            _ => &[],
        };
        for (prefix, cn) in named {
            if suite == *prefix {
                return (format!("{cn} {year}"), license(lic));
            }
        }
    }
    (id.to_string(), String::new())
}

/// Split "<Suite><Year>" out of a release id: `("ProPlus", "2024")`.
fn split_year(id: &str) -> Option<(&str, &'static str)> {
    for year in ["2024", "2021", "2019", "2016"] {
        let stem = id.strip_suffix("Volume").or_else(|| id.strip_suffix("Retail"))?;
        if let Some(s) = stem.strip_suffix(year) {
            return Some((s, year));
        }
    }
    None
}

/// Choose the release id that matches the running program when several are installed
/// (§11.7): a Visio process prefers a `Visio*` id, a Project-style standalone prefers
/// `Project*`, everything else picks a suite id (the first non-standalone entry).
pub fn pick_release_id<'a>(ids: &'a [&'a str], app: AppKind) -> Option<&'a str> {
    let wanted_prefix: &[&str] = match app {
        AppKind::Visio => &["Visio"],
        AppKind::Project => &["Project"],
        _ => &[],
    };
    for p in wanted_prefix {
        if let Some(id) = ids.iter().copied().find(|id| id.starts_with(p)) {
            return Some(id);
        }
    }
    // Suites: anything that is not a Visio/Project standalone.
    ids.iter()
        .copied()
        .find(|id| !id.starts_with("Visio") && !id.starts_with("Project"))
        .or_else(|| ids.first().copied())
}

/// Parse the comma-separated `ProductReleaseIds` value.
pub fn parse_release_ids(raw: &str) -> Vec<&str> {
    raw.split(',').map(str::trim).filter(|s| !s.is_empty()).collect()
}

/// Product name inferred from an MSI `LastProduct` value like "16.0" (§11.7 fallback).
pub fn msi_product_name(last_product: &str) -> String {
    let major = last_product.trim().split('.').next().unwrap_or("");
    match major {
        // Office 2019 and 2016 share the 16.0 vector; without more registry data we
        // report the conservative label.
        "16" => "Office 2016/2019（MSI）".to_string(),
        "15" => "Office 2013（MSI）".to_string(),
        "14" => "Office 2010（MSI）".to_string(),
        _ if !major.is_empty() => format!("Office {major}（MSI）"),
        _ => String::new(),
    }
}

/// WPS product label: version-resource product name plus the major version, e.g.
/// "WPS Office 2023"; falls back to "WPS Office" when the resource has no name.
pub fn wps_product(resource_product: &str, build: &str) -> String {
    let base = if resource_product.trim().is_empty() {
        "WPS Office"
    } else {
        resource_product.trim()
    };
    let major = build.split('.').next().unwrap_or("");
    // WPS numbers its marketing editions after the major version line (11.x → 2023 era);
    // without a reliable mapping we keep the numeric major, which is honest, and never
    // append a second number when the resource name already carries one.
    if major.is_empty() || base.chars().any(|c| c.is_ascii_digit()) {
        base.to_string()
    } else {
        format!("{base} {major}")
    }
}

/// Windows implementation of [`WindowSystem::identify`](oa_platform::WindowSystem::identify).
#[derive(Clone, Copy, Debug, Default)]
pub struct WinIdentity;

impl WinIdentity {
    /// Identify `window`'s process: executable build, Office product, license, channel,
    /// bitness. Windows 10+ only (§11.7).
    pub fn identify(&self, window: &WindowRef) -> PResult<AppIdentity> {
        let exe = image_path(window.pid)?;
        let res = version_resource(&exe)?;
        let bitness = process_bitness(window.pid)?;
        let process = window.process.as_str();
        let app = window.app;

        let program = if program_display_name(app).is_empty() {
            res.product_name.clone()
        } else {
            program_display_name(app).to_string()
        };

        let mut id = AppIdentity {
            app,
            program,
            build: res.file_version.clone(),
            product: String::new(),
            license: String::new(),
            channel: String::new(),
            bitness,
            install: "unknown".into(),
        };

        if is_wps_process(process) {
            id.install = "wps".into();
            id.product = wps_product(&res.product_name, &res.file_version);
            return Ok(id);
        }

        // Office install facts describe Office programs only: a browser or chat app next to an
        // Office install is not "Office 专业版 2021" (seen 2026-09-25 for claude.exe).
        if !is_office_app(app) {
            id.program = if res.product_name.is_empty() {
                process.to_string()
            } else {
                res.product_name.clone()
            };
            return Ok(id);
        }

        // Click-to-run first: the authoritative source on modern Office installs.
        if let Some(c2r) = read_c2r_config() {
            id.install = "click_to_run".into();
            let ids = parse_release_ids(&c2r.product_release_ids);
            if let Some(pick) = pick_release_id(&ids, app) {
                let (name, lic) = map_product_release_id(pick);
                id.product = name;
                id.license = lic;
            }
            if let Some(guid) = c2r.cdn_base_url.as_deref().and_then(channel_guid_from_cdn) {
                id.channel = channel_name(&guid).to_string();
            }
            if id.build.is_empty() && !c2r.version_to_report.is_empty() {
                id.build = c2r.version_to_report;
            }
            return Ok(id);
        }

        // MSI fallback.
        if let Some(last) = read_msi_last_product() {
            id.install = "msi".into();
            id.product = msi_product_name(&last);
        }
        Ok(id)
    }
}

/// Programs whose identity comes from the Office install (click-to-run / MSI registry).
fn is_office_app(app: AppKind) -> bool {
    matches!(
        app,
        AppKind::Word
            | AppKind::Excel
            | AppKind::PowerPoint
            | AppKind::Outlook
            | AppKind::Visio
            | AppKind::OneNote
            | AppKind::Publisher
            | AppKind::SharePointDesigner
            | AppKind::Access
            | AppKind::Project
    )
}

/// What the version resource of an executable tells us.
#[derive(Clone, Debug, Default)]
pub struct VersionResource {
    /// "16.0.20326.20158".
    pub file_version: String,
    /// `ProductName` from the version resource ("Microsoft Word").
    pub product_name: String,
}

/// Click-to-run configuration read from the registry.
#[derive(Clone, Debug, Default)]
pub struct C2rConfig {
    pub product_release_ids: String,
    pub version_to_report: String,
    pub cdn_base_url: Option<String>,
}

#[cfg(windows)]
mod win {
    use super::{C2rConfig, PResult, PlatformError, VersionResource};
    use oa_platform::PlatformError as PE;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };
    use windows::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::Win32::System::SystemInformation::IMAGE_FILE_MACHINE;
    use windows::Win32::System::Threading::{
        IsWow64Process2, OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::core::{HSTRING, PCWSTR};

    /// A NUL-terminated UTF-16 string that converts to `PCWSTR` (windows 0.62 `HSTRING`).
    fn wstr(s: &str) -> HSTRING {
        HSTRING::from(s)
    }

    fn reg_sz(hive: HKEY, sub: &str, value: &str) -> Option<String> {
        let sub_h = HSTRING::from(sub);
        let val_h = HSTRING::from(value);
        let mut size = 0u32;
        // SAFETY: a null buffer with RRF_RT_REG_SZ only reports the required size in bytes.
        let status = unsafe {
            RegGetValueW(
                hive,
                &sub_h,
                &val_h,
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&raw mut size),
            )
        };
        if status.is_err() || size < 2 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize) / 2];
        // SAFETY: RegGetValueW writes at most `size` bytes (the size we just asked for)
        // into our freshly allocated buffer.
        let status = unsafe {
            RegGetValueW(
                hive,
                &sub_h,
                &val_h,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&raw mut size),
            )
        };
        if status.is_err() {
            return None;
        }
        let chars = (size as usize / 2).saturating_sub(1).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..chars]))
    }

    /// Full image path of `pid` (\\??\\ device paths are trimmed to drive paths).
    pub fn image_path(pid: u32) -> PResult<String> {
        // SAFETY: handle is closed below; the buffer is ours and `len` tracks its size.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                .map_err(|e| PE::Os(format!("OpenProcess({pid}): {e}")))?;
            let mut buf = [0u16; 32768];
            let mut len = buf.len() as u32;
            let r = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_FORMAT(0),
                windows::core::PWSTR(buf.as_mut_ptr()),
                &raw mut len,
            );
            let _ = CloseHandle(handle);
            match r {
                Ok(()) => Ok(String::from_utf16_lossy(&buf[..len as usize])),
                Err(e) => Err(PE::Os(format!("QueryFullProcessImageNameW({pid}): {e}"))),
            }
        }
    }

    /// Bitness via `IsWow64Process2` (Windows 10+; the design targets Windows 10+ only).
    pub fn process_bitness(pid: u32) -> PResult<u8> {
        // SAFETY: handle closed below; the two out-params are plain IMAGE_FILE_MACHINE locals.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                .map_err(|e| PE::Os(format!("OpenProcess({pid}): {e}")))?;
            let mut process_machine = IMAGE_FILE_MACHINE::default();
            let mut native_machine = IMAGE_FILE_MACHINE::default();
            let ok = IsWow64Process2(handle, &raw mut process_machine, Some(&raw mut native_machine)).is_ok();
            let _ = CloseHandle(handle);
            if !ok {
                return Err(PE::Os(format!(
                    "IsWow64Process2({pid}): {}",
                    std::io::Error::last_os_error()
                )));
            }
            Ok(super::bitness_from_machines(process_machine.0, native_machine.0))
        }
    }

    /// Read the file-version resource of `exe`.
    pub fn version_resource(exe: &str) -> PResult<VersionResource> {
        let path = HSTRING::from(exe);
        // SAFETY: reads size of a version resource by path; the pointer argument is unused.
        let size = unsafe { GetFileVersionInfoSizeW(&path, None) };
        if size == 0 {
            return Err(PlatformError::Os(format!(
                "GetFileVersionInfoSizeW({exe}): {}",
                std::io::Error::last_os_error()
            )));
        }
        let mut data = vec![0u8; size as usize];
        // SAFETY: GetFileVersionInfoW writes exactly `size` bytes into our buffer.
        unsafe { GetFileVersionInfoW(&path, Some(0), size, data.as_mut_ptr().cast()) }
            .map_err(|e| PlatformError::Os(format!("GetFileVersionInfoW({exe}): {e}")))?;
        let mut out = VersionResource::default();
        // Fixed file info: the four-part file version, queried from the loaded blob.
        // SAFETY: VerQueryValueW hands back a pointer *inside* `data` (alive in this frame)
        // plus the byte length of the block we asked for.
        if let Some(block) = query_block(&data, "\\") {
            if block.len() >= size_of::<VS_FIXEDFILEINFO>() {
                // SAFETY: length checked above; read unaligned because nothing promises the blob's
                // offset is 4-byte aligned for a reference.
                let info = unsafe { std::ptr::read_unaligned(block.as_ptr().cast::<VS_FIXEDFILEINFO>()) };
                out.file_version = super::format_file_version(info.dwFileVersionMS, info.dwFileVersionLS);
            }
        }
        // ProductName, using the first language/codepage pair from VarFileInfo.
        out.product_name = query_string(&data, "\\", "ProductName").unwrap_or_default();
        Ok(out)
    }

    /// `VerQueryValueW` for one string of the block for the first translation.
    fn query_string(data: &[u8], root: &str, name: &str) -> Option<String> {
        // `root` is "\": joined as-is it made "\\VarFileInfo…", which VerQueryValueW refuses, so
        // the product name was never found.
        let root = root.trim_end_matches('\\');
        let raw = query_block(data, &format!("{root}\\VarFileInfo\\Translation"))?;
        let lang = super::first_translation(raw)?;
        let block = query_block(data, &format!("{root}\\StringFileInfo\\{lang}\\{name}"))?;
        // For strings VerQueryValueW reports the length in characters, not bytes: the block
        // above holds only the first half of the string's bytes. Read the whole string (the
        // pointer points into `data`, NUL-terminated there).
        let block = whole_string(data, block);
        let units: Vec<u16> = raw_chunks_u16(block);
        let end = units.iter().position(|c| *c == 0).unwrap_or(units.len());
        let s = String::from_utf16_lossy(&units[..end]);
        if s.is_empty() { None } else { Some(s) }
    }

    /// `block` (a string value found inside `data`, `len` characters reported as bytes) widened
    /// to its full length in bytes, still within `data`.
    fn whole_string<'a>(data: &'a [u8], block: &'a [u8]) -> &'a [u8] {
        let start = (block.as_ptr() as usize).wrapping_sub(data.as_ptr() as usize);
        if start > data.len() {
            return block;
        }
        let end = start.saturating_add(block.len().saturating_mul(2)).min(data.len());
        &data[start..end]
    }

    fn raw_chunks_u16(bytes: &[u8]) -> Vec<u16> {
        bytes
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect()
    }

    /// VerQueryValueW against an in-memory version blob.
    fn query_block<'a>(data: &'a [u8], sub: &str) -> Option<&'a [u8]> {
        let mut len = 0u32;
        let mut ptr: *mut core::ffi::c_void = core::ptr::null_mut();
        let sub_h = wstr(sub);
        // SAFETY: `data` outlives the call; VerQueryValueW validates the blob and hands
        // back a pointer *inside* it plus its byte length.
        let ok = unsafe {
            VerQueryValueW(
                data.as_ptr().cast(),
                PCWSTR(sub_h.as_ptr()),
                &raw mut ptr,
                &raw mut len,
            )
        }
        .as_bool();
        if !ok || ptr.is_null() || len == 0 {
            return None;
        }
        // SAFETY: the pointer/length pair comes from the validated blob above.
        Some(unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len as usize) })
    }

    /// Click-to-run configuration (None when the key does not exist → MSI machine).
    pub fn read_c2r_config() -> Option<C2rConfig> {
        let sub = r"SOFTWARE\Microsoft\Office\ClickToRun\Configuration";
        // SAFETY: HKLM is a static predefined key; reg_sz only reads.
        let ids = reg_sz(HKEY_LOCAL_MACHINE, sub, "ProductReleaseIds")?;
        Some(C2rConfig {
            product_release_ids: ids,
            version_to_report: reg_sz(HKEY_LOCAL_MACHINE, sub, "VersionToReport").unwrap_or_default(),
            cdn_base_url: reg_sz(HKEY_LOCAL_MACHINE, sub, "CDNBaseUrl"),
        })
    }

    /// MSI fallback: `HKLM\SOFTWARE\Microsoft\Office\16.0\Common\ProductVersion\LastProduct`.
    pub fn read_msi_last_product() -> Option<String> {
        // SAFETY: HKLM predefined key, read-only.
        reg_sz(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Office\16.0\Common\ProductVersion",
            "LastProduct",
        )
    }
}

#[cfg(windows)]
pub use win::{image_path, process_bitness, read_c2r_config, read_msi_last_product, version_resource};

/// Non-Windows stub: identification is Windows-only (§11.7); keeps the crate compiling
/// for host-side tests.
#[cfg(not(windows))]
fn image_path(_pid: u32) -> PResult<String> {
    Err(PlatformError::Unsupported("identification is Windows-only"))
}

#[cfg(not(windows))]
fn version_resource(_exe: &str) -> PResult<VersionResource> {
    Err(PlatformError::Unsupported("identification is Windows-only"))
}

#[cfg(not(windows))]
fn process_bitness(_pid: u32) -> PResult<u8> {
    Err(PlatformError::Unsupported("identification is Windows-only"))
}

#[cfg(not(windows))]
fn read_c2r_config() -> Option<C2rConfig> {
    None
}

#[cfg(not(windows))]
fn read_msi_last_product() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- bitness ----

    #[test]
    fn wow64_is_always_32() {
        assert_eq!(
            bitness_from_machines(IMAGE_FILE_MACHINE_I386, IMAGE_FILE_MACHINE_AMD64),
            32
        );
        assert_eq!(bitness_from_machines(0x01c4, IMAGE_FILE_MACHINE_ARM64), 32);
    }

    #[test]
    fn native_machines_decide_when_not_wow64() {
        assert_eq!(
            bitness_from_machines(IMAGE_FILE_MACHINE_UNKNOWN, IMAGE_FILE_MACHINE_AMD64),
            64
        );
        assert_eq!(
            bitness_from_machines(IMAGE_FILE_MACHINE_UNKNOWN, IMAGE_FILE_MACHINE_ARM64),
            64
        );
        assert_eq!(
            bitness_from_machines(IMAGE_FILE_MACHINE_UNKNOWN, IMAGE_FILE_MACHINE_I386),
            32
        );
    }

    // ---- version formatting ----

    #[test]
    fn file_version_four_parts() {
        assert_eq!(format_file_version(0x0010_0000, 0x4F66_4EFE), "16.0.20326.20222");
        assert_eq!(format_file_version(0, 0), "0.0.0.0");
        assert_eq!(format_file_version(0x000B_0002, 0x0000_0005), "11.2.0.5");
    }

    #[test]
    fn translation_first_pair() {
        // 0x0804 0x04b0 → "080404b0": little-endian WORDs on disk.
        assert_eq!(
            first_translation(&[0x04, 0x08, 0xb0, 0x04]).as_deref(),
            Some("080404b0")
        );
        assert_eq!(
            first_translation(&[0x09, 0x04, 0xe4, 0x04]).as_deref(),
            Some("040904e4")
        );
        assert_eq!(first_translation(&[0x04, 0x09]), None);
        assert_eq!(first_translation(&[]), None);
    }

    // ---- channel mapping ----

    #[test]
    fn known_channel_guids() {
        assert_eq!(channel_name("492350f6-3a01-4f97-b9c0-c7c6ddf67d60"), "当前通道");
        assert_eq!(
            channel_name("55336b82-a18d-4dd6-b5f6-9e5095c314a6"),
            "月度企业通道"
        );
        assert_eq!(
            channel_name("7ffbc6bf-bc32-4f92-8982-f9dd17fd3114"),
            "半年企业通道"
        );
        assert_eq!(
            channel_name("b8f9b850-328d-4355-9145-c59439a0c4cf"),
            "半年企业通道（预览）"
        );
        assert_eq!(
            channel_name("64256afe-f5d9-4f86-8936-8840a6a4f5be"),
            "当前通道（预览）"
        );
        assert_eq!(channel_name("5440fd1f-7ecb-4221-8110-145efaa6372f"), "Beta 通道");
        assert_eq!(
            channel_name("f2e724c1-748f-4b47-8fb8-8e0d210e9208"),
            "长期服务通道（2019）"
        );
        assert_eq!(
            channel_name("5030841d-c919-4594-8d2d-84ae4f96e58e"),
            "长期服务通道（2021）"
        );
        assert_eq!(
            channel_name("7983bac0-e531-40cf-be00-fd24fe66619c"),
            "长期服务通道（2024）"
        );
    }

    #[test]
    fn unknown_channel_guid_is_empty_never_guessed() {
        assert_eq!(channel_name("11111111-2222-3333-4444-555555555555"), "");
        assert_eq!(channel_name(""), "");
        assert_eq!(channel_name("not-a-guid"), "");
    }

    #[test]
    fn channel_guid_extracted_from_cdn_url() {
        let url =
            "http://officecdn.microsoft.com/pr/492350f6-3a01-4f97-b9c0-c7c6ddf67d60/Office/Data/V16Test.cab";
        assert_eq!(
            channel_guid_from_cdn(url).as_deref(),
            Some("492350f6-3a01-4f97-b9c0-c7c6ddf67d60")
        );
        assert_eq!(channel_guid_from_cdn("http://officecdn.microsoft.com/pr/"), None);
        assert_eq!(channel_guid_from_cdn("http://example.com/nothing"), None);
        // Case-insensitive lookup still maps.
        assert_eq!(channel_name("492350F6-3A01-4F97-B9C0-C7C6DDF67D60"), "当前通道");
    }

    // ---- product release id mapping (design §11.7 table, every row) ----

    #[test]
    fn m365_subscriptions() {
        assert_eq!(
            map_product_release_id("O365ProPlusRetail"),
            ("Microsoft 365 企业应用版".into(), "订阅".into())
        );
        assert_eq!(
            map_product_release_id("O365BusinessRetail"),
            ("Microsoft 365 商业应用版".into(), "订阅".into())
        );
        assert_eq!(
            map_product_release_id("O365HomePremRetail"),
            ("Microsoft 365 家庭版".into(), "订阅".into())
        );
        assert_eq!(
            map_product_release_id("O365AppsBasicRetail"),
            ("Microsoft 365 基础版".into(), "订阅".into())
        );
    }

    #[test]
    fn office_2024_editions() {
        assert_eq!(
            map_product_release_id("ProPlus2024Volume"),
            ("Office LTSC 专业增强版 2024".into(), "批量".into())
        );
        assert_eq!(
            map_product_release_id("ProPlus2024Retail"),
            ("Office LTSC 专业增强版 2024".into(), "零售".into())
        );
        assert_eq!(
            map_product_release_id("Standard2024Volume"),
            ("Office LTSC 标准版 2024".into(), "批量".into())
        );
        assert_eq!(
            map_product_release_id("Home2024Retail"),
            ("Office 家庭版 2024".into(), "零售".into())
        );
    }

    #[test]
    fn office_2021_editions() {
        assert_eq!(
            map_product_release_id("ProPlus2021Volume"),
            ("Office LTSC 专业增强版 2021".into(), "批量".into())
        );
        assert_eq!(
            map_product_release_id("ProPlus2021Retail"),
            ("Office LTSC 专业增强版 2021".into(), "零售".into())
        );
        assert_eq!(
            map_product_release_id("Professional2021Retail"),
            ("Office 专业版 2021".into(), "零售".into())
        );
        assert_eq!(
            map_product_release_id("HomeBusiness2021Retail"),
            ("Office 小型企业版 2021".into(), "零售".into())
        );
        assert_eq!(
            map_product_release_id("HomeStudent2021Retail"),
            ("Office 家庭学生版 2021".into(), "零售".into())
        );
        assert_eq!(
            map_product_release_id("Standard2021Volume"),
            ("Office LTSC 标准版 2021".into(), "批量".into())
        );
    }

    #[test]
    fn office_2019_editions() {
        assert_eq!(
            map_product_release_id("ProPlus2019Volume"),
            ("Office LTSC 专业增强版 2019".into(), "批量".into())
        );
        assert_eq!(
            map_product_release_id("Professional2019Retail"),
            ("Office 专业版 2019".into(), "零售".into())
        );
        assert_eq!(
            map_product_release_id("HomeBusiness2019Retail"),
            ("Office 小型企业版 2019".into(), "零售".into())
        );
        assert_eq!(
            map_product_release_id("HomeStudent2019Retail"),
            ("Office 家庭学生版 2019".into(), "零售".into())
        );
    }

    #[test]
    fn visio_and_project_standalone_editions() {
        assert_eq!(
            map_product_release_id("VisioPro2021Retail"),
            ("Visio 专业版 2021".into(), "零售".into())
        );
        assert_eq!(
            map_product_release_id("VisioStandard2024Volume"),
            ("Visio 标准版 2024".into(), "批量".into())
        );
        assert_eq!(
            map_product_release_id("ProjectPro2019Volume"),
            ("Project 专业版 2019".into(), "批量".into())
        );
        assert_eq!(
            map_product_release_id("ProjectStandard2021Retail"),
            ("Project 标准版 2021".into(), "零售".into())
        );
    }

    #[test]
    fn unknown_release_id_passes_through() {
        assert_eq!(
            map_product_release_id("SomethingWeird123"),
            ("SomethingWeird123".into(), String::new())
        );
        assert_eq!(map_product_release_id(""), (String::new(), String::new()));
        assert_eq!(
            map_product_release_id("  ProPlus2021Volume  "),
            ("Office LTSC 专业增强版 2021".into(), "批量".into())
        );
    }

    // ---- multi-id selection ----

    #[test]
    fn parse_release_ids_splits_and_trims() {
        assert_eq!(
            parse_release_ids("ProPlus2021Volume, VisioPro2021Retail "),
            vec!["ProPlus2021Volume", "VisioPro2021Retail"]
        );
        assert_eq!(parse_release_ids(""), Vec::<&str>::new());
        assert_eq!(parse_release_ids(" , ,, "), Vec::<&str>::new());
    }

    #[test]
    fn visio_process_prefers_visio_id() {
        let ids = parse_release_ids("ProPlus2021Volume,VisioPro2021Retail");
        assert_eq!(pick_release_id(&ids, AppKind::Visio), Some("VisioPro2021Retail"));
    }

    #[test]
    fn suite_apps_pick_the_suite_id() {
        let ids = parse_release_ids("VisioPro2021Retail,ProPlus2021Volume");
        for app in [
            AppKind::Word,
            AppKind::Excel,
            AppKind::PowerPoint,
            AppKind::OneNote,
            AppKind::Publisher,
            AppKind::Outlook,
        ] {
            assert_eq!(pick_release_id(&ids, app), Some("ProPlus2021Volume"), "{app:?}");
        }
    }

    #[test]
    fn pick_release_id_edge_cases() {
        assert_eq!(pick_release_id(&[], AppKind::Word), None);
        let only_visio = parse_release_ids("VisioPro2021Retail");
        assert_eq!(
            pick_release_id(&only_visio, AppKind::Word),
            Some("VisioPro2021Retail"),
            "falls back to the only id"
        );
        assert_eq!(
            pick_release_id(&only_visio, AppKind::Visio),
            Some("VisioPro2021Retail")
        );
    }

    // ---- MSI / WPS ----

    #[test]
    fn msi_product_by_major() {
        assert_eq!(msi_product_name("16.0"), "Office 2016/2019（MSI）");
    }

    /// Version strings used to come back half as long: VerQueryValueW reports string lengths in
    /// characters and they were read as bytes. Checked against a program every Windows has.
    #[cfg(windows)]
    #[test]
    fn version_strings_are_read_whole() {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let exe = format!(r"{root}\System32\notepad.exe");
        let res = win::version_resource(&exe).unwrap_or_else(|e| panic!("{e}"));
        // "Microsoft® Windows® Operating System" in every language edition.
        assert!(res.product_name.contains("Windows"), "{:?}", res.product_name);
        assert!(res.product_name.chars().count() > 20, "{:?}", res.product_name);
        assert_eq!(msi_product_name("15.0"), "Office 2013（MSI）");
        assert_eq!(msi_product_name(""), "");
    }

    #[test]
    fn wps_product_label() {
        assert_eq!(wps_product("WPS Office", "12.1.0.16388"), "WPS Office 12");
        assert_eq!(wps_product("", "11.1.0.0"), "WPS Office 11");
        assert_eq!(wps_product("WPS Office 2019", "11.1.0.0"), "WPS Office 2019");
    }

    #[test]
    fn wps_process_names() {
        assert!(is_wps_process("wps.exe"));
        assert!(is_wps_process("ET.exe"));
        assert!(is_wps_process("wpp.exe"));
        assert!(is_wps_process("wpsoffice.exe"));
        assert!(!is_wps_process("winword.exe"));
    }

    // ---- program display names ----

    #[test]
    fn program_names_are_fixed_chinese() {
        assert_eq!(program_display_name(AppKind::Word), "Microsoft Word");
        assert_eq!(program_display_name(AppKind::Visio), "Microsoft Visio");
        assert_eq!(program_display_name(AppKind::OneNote), "Microsoft OneNote");
        assert_eq!(program_display_name(AppKind::Publisher), "Microsoft Publisher");
        assert_eq!(
            program_display_name(AppKind::SharePointDesigner),
            "SharePoint Designer"
        );
        assert_eq!(program_display_name(AppKind::WpsWriter), "WPS 文字");
        assert_eq!(program_display_name(AppKind::WpsSheets), "WPS 表格");
        assert_eq!(program_display_name(AppKind::WpsPresentation), "WPS 演示");
    }

    // ---- short_label ----

    fn ident(app: AppKind, product: &str, build: &str, bitness: u8) -> AppIdentity {
        AppIdentity {
            app,
            program: program_display_name(app).to_string(),
            build: build.into(),
            product: product.into(),
            license: String::new(),
            channel: String::new(),
            bitness,
            install: "click_to_run".into(),
        }
    }

    #[test]
    fn short_label_full() {
        let id = ident(AppKind::Word, "Office 专业版 2021", "16.0.20326.20158", 64);
        assert_eq!(
            id.short_label(),
            "Word · Office 专业版 2021 · 16.0.20326.20158 · 64 位"
        );
    }

    #[test]
    fn short_label_skips_empty_fields() {
        let id = ident(AppKind::Visio, "", "", 32);
        assert_eq!(id.short_label(), "Visio · 32 位");
        let id = ident(AppKind::Excel, "", "16.0.1.1", 64);
        assert_eq!(id.short_label(), "Excel · 16.0.1.1 · 64 位");
    }

    /// Real machine: identifying our own test-runner process must succeed and report
    /// a sane bitness (the pure mapping is covered above; this covers the Win32 path).
    #[test]
    #[ignore = "needs Windows + a readable own-process version resource"]
    fn identify_own_process() {
        let pid = std::process::id();
        let exe = image_path(pid).expect("own image path");
        let res = version_resource(&exe).expect("own version resource");
        assert!(
            !res.file_version.is_empty(),
            "cargo test binary has a file version"
        );
        let bits = process_bitness(pid).expect("bitness");
        assert!(bits == 32 || bits == 64);
    }
}
