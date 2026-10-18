//! `oa-setup.exe` (the installer, with the program appended by `cargo xtask dist`) and
//! `uninstall.exe` (the same program without the payload, written into the install folder).
//!
//! Switches: `/S` silent, `/D=<folder>` install folder, `/NoServices` without the local knowledge base. The uninstaller copies itself to the temp
//! folder and continues from there (`/stage2=<folder>`), so it can remove the install folder;
//! either part restarts itself as administrator (`/elevated`) when the folder needs it.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
#[allow(clippy::print_stderr)]
fn main() {
    eprintln!("oa-setup installs OctoAgent on Windows.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    let opts = setup::Options::parse(std::env::args().skip(1));
    oa_setup::win::init_com();
    if let Err(e) = setup::run(&opts) {
        if !opts.silent {
            oa_setup::win::error(&e);
        }
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod setup {
    use std::path::{Path, PathBuf};

    use oa_setup::win::{self, Answer};
    use oa_setup::{MAIN_EXE, UNINSTALL_EXE, layout, payload};

    #[derive(Clone, Debug, Default)]
    pub(crate) struct Options {
        pub(crate) silent: bool,
        dir: Option<PathBuf>,
        elevated: bool,
        uninstall: bool,
        stage2: Option<PathBuf>,
        /// Leave the local knowledge base (WeKnora and the embedding model) out.
        no_services: bool,
    }

    impl Options {
        pub(crate) fn parse(args: impl Iterator<Item = String>) -> Options {
            let mut o = Options::default();
            for a in args {
                let lower = a.to_ascii_lowercase();
                let value = |prefix: &str| PathBuf::from(a[prefix.len()..].trim_matches('"'));
                if lower == "/s" {
                    o.silent = true;
                } else if lower == "/elevated" {
                    o.elevated = true;
                } else if lower == "/uninstall" {
                    o.uninstall = true;
                } else if lower == "/noservices" {
                    o.no_services = true;
                } else if lower.starts_with("/d=") {
                    o.dir = Some(value("/d="));
                } else if lower.starts_with("/stage2=") {
                    o.stage2 = Some(value("/stage2="));
                }
            }
            o
        }

        /// ` /D="<folder>"` for a restarted copy. A trailing backslash is doubled: in `"D:\"` it
        /// would escape the closing quote and swallow the switches after it.
        fn dir_arg(dir: &Path) -> String {
            let d = dir.display().to_string();
            let trailing = d.len() - d.trim_end_matches('\\').len();
            format!(" /D=\"{d}{}\"", "\\".repeat(trailing))
        }

        fn passthrough(&self) -> String {
            let mut s = String::new();
            if self.silent {
                s.push_str(" /S");
            }
            if self.no_services {
                s.push_str(" /NoServices");
            }
            s
        }
    }

    pub(crate) fn run(o: &Options) -> Result<(), String> {
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        let named_uninstall = me
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(UNINSTALL_EXE));
        if let Some(dir) = &o.stage2 {
            return uninstall(o, &me, dir);
        }
        if o.uninstall || named_uninstall {
            // Continue from a copy in the temp folder, so the install folder can be removed.
            let dir = me.parent().map(Path::to_path_buf).ok_or("no install folder")?;
            let copy = std::env::temp_dir().join(format!("oa-uninstall-{}.exe", std::process::id()));
            std::fs::copy(&me, &copy).map_err(|e| format!("preparing the uninstaller: {e}"))?;
            std::process::Command::new(&copy)
                .arg(format!("/stage2={}", dir.display()))
                .args(o.silent.then_some("/S"))
                .spawn()
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
        install(o, &me)
    }

    fn install(o: &Options, me: &Path) -> Result<(), String> {
        let mut archive = payload::open(me)?;
        let version = payload::version(&mut archive).unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
        if let Some(msi) = payload::msi_entry(&archive) {
            return install_msi(o, me, &mut archive, &msi, &version);
        }
        let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
        let mut dir = o
            .dir
            .clone()
            .unwrap_or_else(|| layout::default_dir(Path::new(r"D:\").exists(), program_files.as_deref()));
        if !o.silent && !o.elevated {
            loop {
                let question = format!(
                    "将 OctoAgent {version} 安装到：\n{}\n\n是：开始安装\n否：选择其他位置\n取消：退出\n\n你的对话、设置和知识库保存在用户数据目录里，升级不会影响它们。",
                    dir.display()
                );
                match win::ask3(&question) {
                    Answer::Yes => break,
                    Answer::No => {
                        if let Some(picked) = win::pick_folder() {
                            let non_empty = std::fs::read_dir(&picked).is_ok_and(|mut d| d.next().is_some());
                            dir = layout::chosen_dir(&picked, non_empty);
                        }
                    }
                    Answer::Cancel => return Ok(()),
                }
            }
        }
        if !win::can_write(&dir) {
            if o.elevated {
                return Err(format!(
                    "无法写入 {}，即使以管理员身份运行也不行。",
                    dir.display()
                ));
            }
            let args = format!("/elevated{}{}", Options::dir_arg(&dir), o.passthrough());
            return if win::run_elevated(me, &args) {
                Ok(())
            } else {
                Err(format!("安装到 {} 需要管理员权限。", dir.display()))
            };
        }

        let files = payload::install(&mut archive, &dir)?;
        // The uninstaller is this program without the payload.
        let stub = usize::try_from(payload::stub_len(&archive)).unwrap_or(0);
        let bytes = std::fs::read(me).map_err(|e| e.to_string())?;
        std::fs::write(dir.join(UNINSTALL_EXE), &bytes[..stub.min(bytes.len())])
            .map_err(|e| format!("writing the uninstaller: {e}"))?;
        payload::write_manifest(&dir, &files, &[UNINSTALL_EXE])?;

        let all_users = win::is_admin();
        let main = dir.join(MAIN_EXE);
        if let Some(menu) = win::start_menu(all_users) {
            // A missing shortcut does not undo the installation.
            let _ = win::create_shortcut(&menu.join("OctoAgent.lnk"), &main, "OctoAgent 智能办公助手");
        }
        let size_kb = files
            .iter()
            .filter_map(|f| std::fs::metadata(dir.join(f)).ok())
            .map(|m| m.len())
            .sum::<u64>()
            / 1024;
        let entry = win::UninstallEntry {
            version: &version,
            dir: &dir,
            uninstaller: &dir.join(UNINSTALL_EXE),
            main_exe: &main,
            size_kb: u32::try_from(size_kb).unwrap_or(u32::MAX),
        };
        if win::write_uninstall_entry(all_users, &entry).is_err() && all_users {
            let _ = win::write_uninstall_entry(false, &entry);
        }
        if !o.silent && win::ask("OctoAgent 已安装。现在启动吗？") {
            win::run(&main);
        }
        Ok(())
    }

    /// 0.1.8 and later: the payload is a Windows Installer package, and Windows Installer does the
    /// installing, repairing, upgrading and uninstalling. This program only unpacks it, removes an
    /// OctoAgent the old setup program installed (a different mechanism, so the MSI cannot), and
    /// runs `msiexec` with a log.
    fn install_msi(
        o: &Options,
        me: &Path,
        archive: &mut zip::ZipArchive<std::fs::File>,
        msi_name: &str,
        version: &str,
    ) -> Result<(), String> {
        if let Some(old) = win::legacy_install_dir() {
            if !win::can_write(&old) && !o.elevated {
                let dir = o.dir.as_ref().map(|d| Options::dir_arg(d)).unwrap_or_default();
                let args = format!("/elevated{dir}{}", o.passthrough());
                return if win::run_elevated(me, &args) {
                    Ok(())
                } else {
                    Err("移除旧版 OctoAgent 需要管理员权限。".into())
                };
            }
            remove_legacy(&old);
        }
        // The package installs for all users. With its window, Windows Installer asks for
        // administrator rights itself; a silent install cannot ask and fails with 1625. Ask here
        // and wait, so a script calling `/S` gets the real result.
        if o.silent && !o.elevated && !win::is_admin() {
            let dir = o.dir.as_ref().map(|d| Options::dir_arg(d)).unwrap_or_default();
            return match win::run_elevated_wait(me, &format!("/elevated{dir}{}", o.passthrough())) {
                Some(0) => Ok(()),
                Some(code) => Err(format!("安装未完成（退出代码 {code}）。")),
                None => Err("为所有用户安装 OctoAgent 需要管理员权限。".into()),
            };
        }
        let bytes = payload::read_entry(archive, msi_name).ok_or("the setup program's package is damaged")?;
        let product_code = payload::read_entry(archive, payload::PRODUCT_CODE_ENTRY)
            .map(|b| String::from_utf8_lossy(&b).trim().to_owned())
            .unwrap_or_default();
        let temp = std::env::temp_dir().join(format!("OctoAgent-Setup-{version}-{}", std::process::id()));
        std::fs::create_dir_all(&temp).map_err(|e| format!("{}: {e}", temp.display()))?;
        let msi = temp.join(msi_name);
        std::fs::write(&msi, &bytes).map_err(|e| format!("{}: {e}", msi.display()))?;
        let log = std::env::temp_dir().join(format!("OctoAgent-install-{version}.log"));
        // The install folder, chosen in the installer's window (the first, unelevated run): the
        // current installation's, else the given or default one (2026-10-18).
        let mut dir = o.dir.clone();
        if !o.silent && !o.elevated {
            let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
            let initial = o
                .dir
                .clone()
                .or_else(oa_setup::folder_page::installed_dir)
                .unwrap_or_else(|| layout::default_dir(Path::new(r"D:\").exists(), program_files.as_deref()));
            match oa_setup::folder_page::choose_install_dir(version, &initial) {
                Some(chosen) => dir = Some(chosen),
                None => {
                    let _ = std::fs::remove_dir_all(&temp);
                    return Ok(());
                }
            }
        }
        let o = &Options { dir, ..o.clone() };
        // A running OctoAgent, its guard and the services the guard runs hold their files open:
        // ask them to quit first (the guard stops its services as it goes).
        stop_running(o);

        let system =
            std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let mut cmd = std::process::Command::new(system.join("System32").join("msiexec.exe"));
        {
            use std::os::windows::process::CommandExt as _;
            cmd.raw_arg(format!("/i \"{}\" /l*v \"{}\"", msi.display(), log.display()));
            if o.silent {
                cmd.raw_arg("/qn");
            }
            if let Some(dir) = &o.dir {
                // No trailing backslash before the closing quote: msiexec would read it as an escape.
                let dir = dir.display().to_string();
                cmd.raw_arg(format!("INSTALLDIR=\"{}\"", dir.trim_end_matches('\\')));
            }
            // The same version again: reinstall every file (a repair), not an empty "configure".
            let installed =
                !product_code.is_empty() && win::uninstall_value(&product_code, "DisplayVersion").is_some();
            if installed {
                cmd.raw_arg("REINSTALL=ALL REINSTALLMODE=vamus");
            }
            if o.no_services {
                cmd.raw_arg("OA_SERVICES=0");
            }
            // `stop_running` closed OctoAgent already. Restart Manager would otherwise close it
            // again and start it from the elevated installer, so it ran as administrator
            // (2026-10-18).
            cmd.raw_arg("MSIRESTARTMANAGERCONTROL=Disable");
        }
        let status = cmd
            .status()
            .map_err(|e| format!("cannot start Windows Installer: {e}"));
        let _ = std::fs::remove_dir_all(&temp);
        let code = status?.code().unwrap_or(-1);
        match code {
            // 3010: done, a restart finishes replacing files in use.
            0 | 3010 => {}
            // The user cancelled in the progress window.
            1602 => return Ok(()),
            1638 => {
                return Err(
                    "已经安装了另一个版本的 OctoAgent。请先在“设置 → 应用”中卸载它，再运行本安装程序。"
                        .into(),
                );
            }
            other => {
                return Err(format!(
                    "Windows Installer 未能完成安装（错误 {other}）。\n详细日志：{}",
                    log.display()
                ));
            }
        }
        if !o.silent {
            let location = win::uninstall_value(&product_code, "InstallLocation").map(PathBuf::from);
            if let Some(main) = location.map(|d| d.join(MAIN_EXE)).filter(|p| p.exists()) {
                if win::ask("OctoAgent 已安装。现在启动吗？") {
                    win::run(&main);
                }
            }
        }
        Ok(())
    }

    /// Ask a running OctoAgent and its guard to quit and wait (at most 20 s) until they did;
    /// whatever is still running then is ended, with administrator rights when it needs them.
    fn stop_running(o: &Options) {
        let images = running_images(o);
        let running = |image: &str| {
            use std::os::windows::process::CommandExt as _;
            // CREATE_NO_WINDOW: this program has no console, so each call would flash one.
            std::process::Command::new("tasklist")
                .args(["/FI", &format!("IMAGENAME eq {image}"), "/NH"])
                .creation_flags(0x0800_0000)
                .output()
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .to_ascii_lowercase()
                        .contains(&image.to_ascii_lowercase())
                })
                .unwrap_or(false)
        };
        let left = || images.iter().filter(|i| running(i)).cloned().collect::<Vec<_>>();
        if left().is_empty() {
            return;
        }
        let _ = oa_ipc::send(&oa_ipc::guard_app_id("OctoAgent"), &oa_ipc::IpcRequest::Quit);
        let _ = oa_ipc::send("OctoAgent", &oa_ipc::IpcRequest::Quit);
        let wait = |secs: u64| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            while std::time::Instant::now() < deadline && !left().is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        };
        // The guard stops its services as it quits; their files are in use until they are gone.
        wait(20);
        // Still running: an older guard that left a service behind, or one that did not answer.
        // Windows Installer cannot replace their files ("Error writing to file", 2026-10-18), so
        // end them with their child processes (a model runner a gateway started).
        let still = left();
        if still.is_empty() {
            return;
        }
        let args = std::iter::once("/F /T".to_owned())
            .chain(still.iter().map(|i| format!("/IM \"{i}\"")))
            .collect::<Vec<_>>()
            .join(" ");
        let system =
            std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let taskkill = system.join("System32").join("taskkill.exe");
        {
            use std::os::windows::process::CommandExt as _;
            let _ = std::process::Command::new(&taskkill)
                .raw_arg(&args)
                .creation_flags(0x0800_0000)
                .status();
        }
        wait(5);
        // A program started as administrator (0.1.20 ran elevated) can only be ended as one; the
        // window-mode install runs this program without those rights.
        if !left().is_empty() && !win::is_admin() {
            let _ = win::run_elevated_wait(&taskkill, &args);
            wait(5);
        }
    }

    /// Program names other software uses too: never ended by name.
    const SHARED_NAMES: [&str; 8] = [
        "llama-server.exe",
        "node.exe",
        "python.exe",
        "pythonw.exe",
        "java.exe",
        "javaw.exe",
        "cmd.exe",
        "powershell.exe",
    ];

    /// The programs an installation runs: OctoAgent, its guard, and each service's program
    /// (`extensions\services\<name>\*.exe` of the target and the default folder). One whose name
    /// other software uses too ([`SHARED_NAMES`], a model runner) ends with the service that
    /// started it.
    fn running_images(o: &Options) -> Vec<String> {
        let mut images: Vec<String> = [
            "octoagent.exe",
            "octoagent-guard.exe",
            "octoagent-embed.exe",
            "WeKnora-lite.exe",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
        let default = layout::default_dir(Path::new(r"D:\").exists(), program_files.as_deref());
        for dir in o.dir.iter().chain(std::iter::once(&default)) {
            let Ok(services) = std::fs::read_dir(dir.join("extensions").join("services")) else {
                continue;
            };
            for service in services.flatten() {
                let Ok(files) = std::fs::read_dir(service.path()) else {
                    continue;
                };
                for file in files.flatten() {
                    let name = file.file_name().to_string_lossy().into_owned();
                    let exe = Path::new(&name)
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
                    if exe
                        && !SHARED_NAMES.iter().any(|n| n.eq_ignore_ascii_case(&name))
                        && !images.iter().any(|i| i.eq_ignore_ascii_case(&name))
                    {
                        images.push(name);
                    }
                }
            }
        }
        images
    }

    /// Removes an installation made by the old setup program: exactly the files its record
    /// lists, its Start-menu shortcut and its "Apps & features" entry. User data stays.
    fn remove_legacy(dir: &Path) {
        // Without its record nothing can be deleted safely; the entry and shortcut still go.
        let _ = payload::uninstall(dir);
        for all_users in [true, false] {
            if let Some(menu) = win::start_menu(all_users) {
                let _ = std::fs::remove_file(menu.join("OctoAgent.lnk"));
            }
        }
        win::delete_uninstall_entry();
    }

    fn uninstall(o: &Options, me: &Path, dir: &Path) -> Result<(), String> {
        if !o.silent && !o.elevated && !win::ask("确定要卸载 OctoAgent 吗？") {
            return Ok(());
        }
        if !win::can_write(dir) && !o.elevated {
            let args = format!("/elevated /stage2=\"{}\"{}", dir.display(), o.passthrough());
            return if win::run_elevated(me, &args) {
                Ok(())
            } else {
                Err("卸载需要管理员权限。".into())
            };
        }
        // Let the copy that started us exit.
        std::thread::sleep(std::time::Duration::from_millis(800));
        let mut left = payload::uninstall(dir)?;
        for _ in 0..5 {
            if left.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(600));
            left.retain(|p| p.exists() && std::fs::remove_file(p).is_err());
        }
        for all_users in [true, false] {
            if let Some(menu) = win::start_menu(all_users) {
                let _ = std::fs::remove_file(menu.join("OctoAgent.lnk"));
            }
        }
        win::delete_uninstall_entry();
        if !left.is_empty() && !o.silent {
            win::info(
                "有些文件正在使用，没能删除（OctoAgent 可能还在运行）。退出它之后可以手动删除安装目录。",
            );
        }
        if !o.silent
            && win::ask(
                "是否同时删除你的数据？\n\n包括对话记录、设置、长期记忆和知识库（在 %APPDATA%\\OctoAgent 和 %LOCALAPPDATA%\\OctoAgent）。\n删除后无法恢复。",
            )
        {
            if let Ok(paths) = oa_config::Paths::resolve() {
                let mut roots = vec![paths.config_dir.clone(), paths.cache_dir.clone()];
                roots.extend(paths.data_dir.parent().map(Path::to_path_buf));
                for root in roots.into_iter().filter(|r| payload::is_own_data_root(r)) {
                    let _ = std::fs::remove_dir_all(root);
                }
            }
        }
        if !o.silent {
            win::info("OctoAgent 已卸载。");
        }
        win::delete_at_reboot(me);
        Ok(())
    }
}
