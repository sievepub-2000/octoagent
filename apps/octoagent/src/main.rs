//! OctoAgent entry point.
#![windows_subsystem = "windows"]

fn main() -> std::process::ExitCode {
    match octoagent::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            report_start_failure(&e);
            std::process::ExitCode::FAILURE
        }
    }
}

/// A GUI program has no console, so an error returned from `main` would vanish: write it next
/// to the logs and show it. Start-up can fail before logging is up (settings unreadable, data
/// folder not writable), which is exactly when the user needs to see why.
fn report_start_failure(e: &anyhow::Error) {
    let text = format!("{e:#}");
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(|d| std::path::PathBuf::from(d).join("OctoAgent"))
        .unwrap_or_else(std::env::temp_dir);
    let file = dir.join("startup-error.txt");
    let saved = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&file, &text))
        .is_ok();
    #[cfg(windows)]
    oa_platform_windows::dialogs::error_box(
        "OctoAgent",
        &if saved {
            format!("OctoAgent could not start.\n\n{text}\n\n({})", file.display())
        } else {
            format!("OctoAgent could not start.\n\n{text}")
        },
    );
    #[cfg(not(windows))]
    {
        let _ = saved;
        #[allow(clippy::print_stderr)]
        {
            eprintln!("OctoAgent could not start: {text}");
        }
    }
}
