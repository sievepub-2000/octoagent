//! Shared helpers for oa-i18n integration tests: PO fixtures and on-the-fly
//! `.oalang` (zip) pack generation.

// Included by every integration test binary; not every binary uses all helpers.
#![allow(dead_code, unreachable_pub)]

use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// Minimal valid PO for a language, with a few translated entries.
pub fn sample_po(locale: &str, send: &str, settings: &str) -> String {
    format!(
        "msgid \"\"\n\
         msgstr \"\"\n\
         \"Content-Type: text/plain; charset=UTF-8\\n\"\n\
         \"Plural-Forms: nplurals=1; plural=0;\\n\"\n\
         \"Language: {locale}\\n\"\n\
         \n\
         msgid \"Send\"\n\
         msgstr \"{send}\"\n\
         \n\
         msgid \"Settings\"\n\
         msgstr \"{settings}\"\n"
    )
}

/// Manifest TOML for a pack; `app_version` is a `VersionReq`.
pub fn manifest_toml(locale: &str, version: &str, app_version: &str) -> String {
    format!(
        "locale = \"{locale}\"\n\
         name = \"Test Language\"\n\
         native_name = \"Testsprache\"\n\
         version = \"{version}\"\n\
         app_version = \"{app_version}\"\n\
         authors = [\"tester\"]\n\
         license = \"CC0-1.0\"\n"
    )
}

type MemZip = ZipWriter<Cursor<Vec<u8>>>;

fn new_zip() -> MemZip {
    ZipWriter::new(Cursor::new(Vec::new()))
}

fn finish(zip: MemZip) -> Vec<u8> {
    zip.finish().expect("zip finish").into_inner()
}

fn add_file(zip: &mut MemZip, name: &str, data: &[u8]) {
    zip.start_file(name, SimpleFileOptions::default())
        .expect("start file");
    zip.write_all(data).expect("write data");
}

fn add_dir(zip: &mut MemZip, name: &str) {
    zip.add_directory(name, SimpleFileOptions::default())
        .expect("add directory");
}

/// Build a well-formed `.oalang` archive in memory.
pub fn build_pack(locale: &str, version: &str, app_version: &str, po: &str) -> Vec<u8> {
    let mut zip = new_zip();
    add_file(
        &mut zip,
        "manifest.toml",
        manifest_toml(locale, version, app_version).as_bytes(),
    );
    add_dir(&mut zip, "messages/");
    add_file(&mut zip, "messages/octoagent.po", po.as_bytes());
    add_dir(&mut zip, "fonts/");
    add_file(&mut zip, "fonts/test.ttf", b"fake-font");
    finish(zip)
}

/// Build an archive whose entries escape the install directory (zip-slip).
pub fn build_zipslip_pack(locale: &str) -> Vec<u8> {
    build_zipslip_pack_named(locale, "../evil.txt")
}

/// Like [`build_zipslip_pack`] with a chosen escaping entry name.
pub fn build_zipslip_pack_named(locale: &str, evil: &str) -> Vec<u8> {
    let mut zip = new_zip();
    add_file(
        &mut zip,
        "manifest.toml",
        manifest_toml(locale, "1.0.0", "*").as_bytes(),
    );
    add_file(
        &mut zip,
        "messages/octoagent.po",
        sample_po(locale, "x", "y").as_bytes(),
    );
    add_file(&mut zip, evil, b"pwned");
    finish(zip)
}

/// Build an archive missing `messages/octoagent.po`.
pub fn build_missing_po_pack(locale: &str) -> Vec<u8> {
    let mut zip = new_zip();
    add_file(
        &mut zip,
        "manifest.toml",
        manifest_toml(locale, "1.0.0", "*").as_bytes(),
    );
    finish(zip)
}

/// Write bytes to `path` and return the path.
pub fn write_file(path: &Path, bytes: &[u8]) -> PathBuf {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent");
    }
    std::fs::write(path, bytes).expect("write file");
    path.to_path_buf()
}

/// Write a `.oalang` pack into `dir` under `name`.
pub fn write_pack(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    write_file(&dir.join(name), bytes)
}
