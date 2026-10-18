//! Build tasks. `cargo xtask dist [--target <triple>]` builds OctoAgent and its installer in
//! release mode and writes `dist/OctoAgent-Setup-<version>.exe`: the setup program with the
//! program's files appended as a zip (see `oa-setup`). Pure Rust; no WiX, no Inno Setup.
//! The program goes in `dist/OctoAgent-<version>.msi` (Windows Installer, see `msipkg`), and the
//! setup program carries that package and runs `msiexec` (see `oa-setup`).
//! `cargo xtask icon` renders `assets/brand/octoagent.svg` into `assets/brand/octoagent.ico`.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

mod icon;
mod msipkg;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("dist") => dist(&args[1..]),
        Some("icon") => icon::generate(&workspace_root()),
        // Package an existing program without a release build (installer tests, upgrade tests).
        Some("msi") => msi_only(&args[1..]),
        _ => {
            eprintln!(
                "usage: cargo xtask dist [--target <triple>] | cargo xtask icon | \
                 cargo xtask msi --exe <octoagent.exe> --out <file.msi> [--version a.b.c]"
            );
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

fn msi_only(args: &[String]) -> Result<(), String> {
    let arg = |name: &str| args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone());
    let exe = arg("--exe").ok_or("--exe <octoagent.exe> is required")?;
    let out = arg("--out").ok_or("--out <file.msi> is required")?;
    let version = arg("--version").unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
    let bytes = std::fs::read(&exe).map_err(|e| format!("{exe}: {e}"))?;
    let icon = std::fs::read(workspace_root().join("assets/brand/octoagent.ico"))
        .map_err(|e| format!("icon: {e}"))?;
    // --guard <octoagent-guard.exe>: the resident program goes into the package too.
    let guard = arg("--guard")
        .map(|g| std::fs::read(&g).map_err(|e| format!("{g}: {e}")))
        .transpose()?;
    let mut programs = vec![msipkg::main_program(&bytes)];
    if let Some(g) = &guard {
        programs.push(msipkg::guard_program(g));
    }
    // --embed <octoagent-embed.exe>: the embedding gateway; by default next to --exe.
    let gateway = arg("--embed").map_or_else(
        || Path::new(&exe).with_file_name("octoagent-embed.exe"),
        PathBuf::from,
    );
    let services = with_gateway(services_of(args)?, &gateway)?;
    msipkg::build(Path::new(&out), &version, &programs, &icon, &services)?;
    println!(
        "{out} (version {version}, ProductCode {})",
        msipkg::product_code(&version)?
    );
    // --setup <file.exe>: also wrap it in a setup program (the oa-setup binary next to xtask).
    if let Some(setup) = arg("--setup") {
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        let stub_path = me.with_file_name("oa-setup.exe");
        let stub = std::fs::read(&stub_path)
            .map_err(|e| format!("{} (cargo build -p oa-setup): {e}", stub_path.display()))?;
        let msi_name = format!("OctoAgent-{version}.msi");
        let msi_bytes = std::fs::read(&out).map_err(|e| format!("{out}: {e}"))?;
        write_setup(Path::new(&setup), &stub, &version, msi_name, msi_bytes)?;
    }
    Ok(())
}

/// The setup program: `stub` (oa-setup) with the package and its ProductCode appended.
fn write_setup(
    file: &Path,
    stub: &[u8],
    version: &str,
    msi_name: String,
    msi_bytes: Vec<u8>,
) -> Result<(), String> {
    let product_code = msipkg::product_code(version)?;
    let payload = oa_setup::payload::build(
        &[
            (msi_name, msi_bytes),
            (
                oa_setup::payload::PRODUCT_CODE_ENTRY.to_owned(),
                product_code.into_bytes(),
            ),
        ],
        version,
    )?;
    let installer = oa_setup::payload::installer(stub, &payload);
    std::fs::write(file, &installer).map_err(|e| format!("{}: {e}", file.display()))?;
    println!(
        "{} ({:.1} MB)",
        file.display(),
        installer.len() as f64 / 1_048_576.0
    );
    Ok(())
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
    if root.join("apps").join("octoagent-guard").is_dir() {
        build.args(["-p", "octoagent-guard"]);
    }
    // The embedding gateway, packaged with the embedding service.
    build.args(["-p", "octoagent-embed"]);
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
    let out = root.join("dist");
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    // The Windows Installer package, then the setup program that carries and runs it.
    let msi_name = format!("OctoAgent-{version}.msi");
    let msi_path = out.join(&msi_name);
    let icon = std::fs::read(root.join("assets/brand/octoagent.ico")).map_err(|e| format!("icon: {e}"))?;
    let main = read("octoagent")?;
    // The resident guard program, once its crate exists in the workspace.
    let guard = if root.join("apps").join("octoagent-guard").is_dir() {
        Some(read("octoagent-guard")?)
    } else {
        None
    };
    let mut programs = vec![msipkg::main_program(&main)];
    if let Some(g) = &guard {
        programs.push(msipkg::guard_program(g));
    }
    let services = with_gateway(services_of(args)?, &release.join(format!("octoagent-embed{exe}")))?;
    msipkg::build(&msi_path, version, &programs, &icon, &services)?;
    let msi_bytes = std::fs::read(&msi_path).map_err(|e| format!("{}: {e}", msi_path.display()))?;
    println!(
        "{} ({:.1} MB)",
        msi_path.display(),
        msi_bytes.len() as f64 / 1_048_576.0
    );
    let file = out.join(format!("OctoAgent-Setup-{version}.exe"));
    write_setup(&file, &read("oa-setup")?, version, msi_name, msi_bytes)
}

/// The services with the embedding gateway `exe` and its `service.toml` (written next to it).
fn with_gateway(services: Vec<msipkg::ServiceFile>, exe: &Path) -> Result<Vec<msipkg::ServiceFile>, String> {
    let service_toml = exe.with_file_name("embedding-service.toml");
    std::fs::write(&service_toml, oa_services::embed::service_toml())
        .map_err(|e| format!("{}: {e}", service_toml.display()))?;
    let services = msipkg::with_gateway(services, exe, &service_toml)?;
    // WeKnora starts when the agent first uses it and stops when idle.
    if !services.iter().any(|f| f.rel.starts_with("weknora/")) {
        return Ok(services);
    }
    let weknora_toml = exe.with_file_name("weknora-service.toml");
    std::fs::write(&weknora_toml, oa_services::weknora::service_toml())
        .map_err(|e| format!("{}: {e}", weknora_toml.display()))?;
    msipkg::with_file(services, "weknora/service.toml", &weknora_toml)
}

/// The background services to package (S8): `--services <stage>`, `OA_SERVICES_DIR`, or
/// `research\build\services-stage`; none with `--lite` or when no stage exists (a lite package).
fn services_of(args: &[String]) -> Result<Vec<msipkg::ServiceFile>, String> {
    if args.iter().any(|a| a == "--lite") {
        println!("services: left out (--lite)");
        return Ok(Vec::new());
    }
    let given = args
        .windows(2)
        .find(|w| w[0] == "--services")
        .map(|w| PathBuf::from(&w[1]))
        .or_else(|| std::env::var_os("OA_SERVICES_DIR").map(PathBuf::from));
    let stage = match given {
        Some(p) => p,
        None => {
            let default = workspace_root()
                .join("research")
                .join("build")
                .join("services-stage");
            if !default.is_dir() {
                println!("services: no stage found (a lite package)");
                return Ok(Vec::new());
            }
            default
        }
    };
    let files = msipkg::services_from(&stage)?;
    // WeKnora panics at start without gojieba's dictionaries next to it (2026-10-18).
    let weknora = files.iter().any(|f| f.rel.starts_with("weknora/"));
    if weknora
        && !files
            .iter()
            .any(|f| f.rel == "weknora/dict/jieba/jieba.dict.utf8")
    {
        return Err(format!(
            "{}: weknora\\dict\\jieba\\jieba.dict.utf8 is missing (tools/weknora/patch_jieba.py, setup.py --jieba-dict)",
            stage.display()
        ));
    }
    let bytes: u64 = files.iter().map(|f| f.len).sum();
    println!(
        "services: {} files, {:.0} MB from {}",
        files.len(),
        bytes as f64 / 1_048_576.0,
        stage.display()
    );
    Ok(files)
}
