// Shared by the build scripts of the program and the installer: embed `assets/brand/octoagent.ico`
// as the executable's icon. The `.ico` is turned into a compiled resource file (`.res`) here, in
// plain Rust — no resource compiler — and handed to the MSVC linker, which accepts `.res` inputs.
//
// A `.res` file is a sequence of entries (header + data, each aligned to 4 bytes) after one empty
// entry: every image of the icon becomes an `RT_ICON` (3), and one `RT_GROUP_ICON` (14) lists them.

use std::path::Path;

/// Writes `<out_dir>/octoagent-icon.res` from `ico`, with a version resource naming the program
/// (`description`, shown by Windows notifications and Task Manager instead of the file name), and
/// links it into the binaries (MSVC only).
pub(crate) fn embed(ico: &Path, description: &str) {
    println!("cargo:rerun-if-changed={}", ico.display());
    let windows = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc");
    if !(windows && msvc) {
        return;
    }
    let Ok(bytes) = std::fs::read(ico) else {
        println!("cargo:warning=no program icon at {}", ico.display());
        return;
    };
    let Some(mut res) = res_from_ico(&bytes) else {
        println!("cargo:warning={} is not a valid .ico", ico.display());
        return;
    };
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    entry(&mut res, 16, 1, 0x0030, &version_info(&version, description)); // RT_VERSION
    let Some(out_dir) = std::env::var_os("OUT_DIR") else {
        return;
    };
    let out = Path::new(&out_dir).join("octoagent-icon.res");
    if std::fs::write(&out, res).is_ok() {
        println!("cargo:rustc-link-arg-bins={}", out.display());
    }
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// One `.res` entry with a numeric type and name.
fn entry(out: &mut Vec<u8>, kind: u16, name: u16, flags: u16, data: &[u8]) {
    out.extend_from_slice(&u32::try_from(data.len()).unwrap_or(0).to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    out.extend_from_slice(&[0xFF, 0xFF]);
    out.extend_from_slice(&kind.to_le_bytes()); // TYPE
    out.extend_from_slice(&[0xFF, 0xFF]);
    out.extend_from_slice(&name.to_le_bytes()); // NAME
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&flags.to_le_bytes()); // MemoryFlags
    out.extend_from_slice(&0x0409u16.to_le_bytes()); // LanguageId: en-US (neutral enough for icons)
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

fn pad4(b: &mut Vec<u8>) {
    while b.len() % 4 != 0 {
        b.push(0);
    }
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// One node of a version resource: length, value length, type, key, value, children (each on a
/// 4-byte boundary). `value_len` is in bytes for binary values and in characters for text.
fn version_node(key: &str, text: bool, value: &[u8], value_len: u16, children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0, 0];
    b.extend_from_slice(&value_len.to_le_bytes());
    b.extend_from_slice(&u16::from(text).to_le_bytes());
    b.extend_from_slice(&utf16z(key));
    pad4(&mut b);
    b.extend_from_slice(value);
    for child in children {
        pad4(&mut b);
        b.extend_from_slice(child);
    }
    let len = u16::try_from(b.len()).unwrap_or(u16::MAX);
    b[..2].copy_from_slice(&len.to_le_bytes());
    b
}

/// `VS_VERSIONINFO` for `version` (`a.b.c`): file and product version, product name, file
/// description, in US English / Unicode.
fn version_info(version: &str, description: &str) -> Vec<u8> {
    let n: Vec<u32> = version
        .split(['.', '-', '+'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .chain([0, 0, 0])
        .take(3)
        .collect();
    let (ms, ls) = ((n[0] << 16) | (n[1] & 0xFFFF), (n[2] << 16));
    let mut fixed = Vec::new();
    for v in [
        0xFEEF_04BD, // signature
        0x0001_0000, // structure version
        ms,
        ls, // file version
        ms,
        ls,          // product version
        0x3F,        // flags mask
        0,           // flags
        0x0004_0004, // VOS_NT_WINDOWS32
        1,           // VFT_APP
        0,
        0,
        0,
    ] {
        fixed.extend_from_slice(&u32::to_le_bytes(v));
    }
    let text = |key: &str, value: &str| {
        let v = utf16z(value);
        version_node(key, true, &v, u16::try_from(v.len() / 2).unwrap_or(0), &[])
    };
    let short = format!("{}.{}.{}", n[0], n[1], n[2]);
    let table = version_node(
        "040904B0",
        true,
        &[],
        0,
        &[
            text("CompanyName", "OctoAgent"),
            text("FileDescription", description),
            text("FileVersion", &short),
            text("ProductName", "OctoAgent"),
            text("ProductVersion", &short),
            text("LegalCopyright", "OctoAgent Team"),
        ],
    );
    let strings = version_node("StringFileInfo", true, &[], 0, &[table]);
    let translation = version_node("Translation", false, &[0x09, 0x04, 0xB0, 0x04], 4, &[]);
    let vars = version_node("VarFileInfo", true, &[], 0, &[translation]);
    version_node("VS_VERSION_INFO", false, &fixed, 52, &[strings, vars])
}

/// The `.res` bytes for an `.ico` file, or `None` when it is not one.
pub(crate) fn res_from_ico(ico: &[u8]) -> Option<Vec<u8>> {
    if u16_at(ico, 0)? != 0 || u16_at(ico, 2)? != 1 {
        return None;
    }
    let count = u16_at(ico, 4)?;
    let mut out = Vec::new();
    entry(&mut out, 0, 0, 0, &[]); // the empty first entry every .res starts with
    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&count.to_le_bytes());
    for i in 0..count {
        let at = 6 + 16 * usize::from(i);
        let header = ico.get(at..at + 16)?;
        let len = u32_at(ico, at + 8)? as usize;
        let offset = u32_at(ico, at + 12)? as usize;
        let image = ico.get(offset..offset + len)?;
        let id = i + 1;
        entry(&mut out, 3, id, 0x1010, image); // RT_ICON, MOVEABLE | DISCARDABLE
        group.extend_from_slice(&header[..12]); // width … bytes in resource, as in the .ico
        group.extend_from_slice(&id.to_le_bytes()); // nID replaces the file offset
    }
    entry(&mut out, 14, 1, 0x1030, &group); // RT_GROUP_ICON, the one Explorer shows
    Some(out)
}
