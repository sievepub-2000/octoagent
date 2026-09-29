//! Build tasks. `cargo xtask dist [--target <triple>]` builds OctoAgent and its installer in
//! release mode and writes `dist/OctoAgent-Setup-<version>.exe`: the setup program with the
//! program's files appended as a zip (see `oa-setup`). Pure Rust; no WiX, no Inno Setup.
//! `cargo xtask icon` renders `assets/brand/octoagent.svg` into `assets/brand/octoagent.ico`.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

mod icon;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("dist") => dist(&args[1..]),
        Some("icon") => icon::generate(&workspace_root()),
        _ => {
            eprintln!("usage: cargo xtask dist [--target <triple>] | cargo xtask icon");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn dist(args: &[String]) -> Result<(), String> {
    let target = args.windows(2).find(|w| w[0] == "--target").map(|w| w[1].clone());
    let root = workspace_root();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut build = Command::new(cargo);
    build.current_dir(&root).args([
        "build",
        "--release",
        "--locked",
        "-p",
        "octoagent",
        "-p",
        "oa-setup",
    ]);
    if let Some(t) = &target {
        build.args(["--target", t]);
    }
    let status = build.status().map_err(|e| format!("running cargo: {e}"))?;
    if !status.success() {
        return Err("the release build failed".into());
    }
    let target_dir = std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    let release = match &target {
        Some(t) => target_dir.join(t).join("release"),
        None => target_dir.join("release"),
    };
    let windows = target.as_deref().map_or(cfg!(windows), |t| t.contains("windows"));
    let exe = if windows { ".exe" } else { "" };
    let read = |name: &str| {
        let path = release.join(format!("{name}{exe}"));
        std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
    };
    let version = env!("CARGO_PKG_VERSION");
    let payload = oa_setup::payload::build(&[(oa_setup::MAIN_EXE.to_owned(), read("octoagent")?)], version)?;
    let out = root.join("dist");
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let file = out.join(format!("OctoAgent-Setup-{version}.exe"));
    let installer = oa_setup::payload::installer(&read("oa-setup")?, &payload);
    std::fs::write(&file, &installer).map_err(|e| format!("{}: {e}", file.display()))?;
    println!(
        "{} ({:.1} MB)",
        file.display(),
        installer.len() as f64 / 1_048_576.0
    );
    Ok(())
}
