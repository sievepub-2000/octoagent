// Shared by the build scripts of the program and the installer: embed `assets/brand/octoagent.ico`
// as the executable's icon. The `.ico` is turned into a compiled resource file (`.res`) here, in
// plain Rust — no resource compiler — and handed to the MSVC linker, which accepts `.res` inputs.
//
// A `.res` file is a sequence of entries (header + data, each aligned to 4 bytes) after one empty
// entry: every image of the icon becomes an `RT_ICON` (3), and one `RT_GROUP_ICON` (14) lists them.

use std::path::Path;

/// Writes `<out_dir>/octoagent-icon.res` from `ico` and links it into the binaries (MSVC only).
pub(crate) fn embed(ico: &Path) {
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
    let Some(res) = res_from_ico(&bytes) else {
        println!("cargo:warning={} is not a valid .ico", ico.display());
        return;
    };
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
