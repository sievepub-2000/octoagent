//! Installing a program the user asked for from a tile when this computer does not have it.
//!
//! Only official sources are used: the Windows Package Manager's own `winget` and Microsoft Store
//! (`msstore`) sources, and Windows' optional features (DISM). Programs that need a Microsoft
//! licence (Access, Publisher, Project, Visio, classic Outlook) are not installed automatically:
//! the user gets the official page instead.

/// One way to install a program, tried in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// `winget install --id <id> --source winget`.
    Winget(&'static str),
    /// `winget install --id <id> --source msstore` (the Store product id).
    Store(&'static str),
    /// A Windows optional feature (`DISM /Add-Capability`); asks for administrator rights.
    Capability(&'static str),
}

/// What clicking the tile of a missing program does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Install `name` from the first source that works, then open the tile as usual.
    Install {
        name: &'static str,
        sources: Vec<Source>,
        /// The official page, for when every source fails (`None`: there is none to offer).
        page: Option<&'static str>,
    },
    /// Needs a licence: point to the official page.
    Licensed { name: &'static str, page: &'static str },
    /// Free, but with no official package to install it from: point to the official page.
    Manual { name: &'static str, page: &'static str },
}

/// Where the Windows Package Manager comes from, for computers without `winget`.
pub const WINGET_PAGE: &str = "https://aka.ms/getwinget";

const M365_PAGE: &str = "https://www.microsoft.com/microsoft-365";

/// The plan for the tile `id`, or `None` for a tile that needs no program.
pub fn plan_for(id: &str) -> Option<Plan> {
    use Source::{Capability, Store, Winget};
    Some(match id {
        // Neither Microsoft Office nor WPS: WPS Office is free, and stands in for all three.
        "word" | "excel" | "ppt" => Plan::Install {
            name: "WPS Office",
            sources: vec![Winget("Kingsoft.WPSOffice.CN"), Winget("Kingsoft.WPSOffice")],
            page: Some("https://www.wps.cn/"),
        },
        // A Markdown file opens in Notepad.
        "notepad" | "markdown" => Plan::Install {
            name: "Notepad",
            sources: vec![
                Store("9MSMLRH6LZF3"),
                Capability("Microsoft.Windows.Notepad~~~~0.0.1.0"),
            ],
            page: Some("https://apps.microsoft.com/detail/9MSMLRH6LZF3"),
        },
        "paint" => Plan::Install {
            name: "Paint",
            sources: vec![
                Store("9PCFS5B6T72H"),
                Capability("Microsoft.Windows.MSPaint~~~~0.0.1.0"),
            ],
            page: Some("https://apps.microsoft.com/detail/9PCFS5B6T72H"),
        },
        // Removed from Windows 11 24H2 on: the feature is simply not offered there.
        "wordpad" => Plan::Install {
            name: "WordPad",
            sources: vec![Capability("Microsoft.Windows.WordPad~~~~0.0.1.0")],
            page: None,
        },
        // The desktop OneNote is free, but neither winget nor the Store carries it (the Store's
        // OneNote is the app without an object model; checked 2026-10-18).
        "onenote" => Plan::Manual {
            name: "OneNote",
            page: "https://www.onenote.com/download",
        },
        "outlook" => Plan::Licensed {
            name: "Outlook",
            page: "https://www.microsoft.com/microsoft-365/outlook",
        },
        "access" => Plan::Licensed {
            name: "Access",
            page: M365_PAGE,
        },
        "publisher" => Plan::Licensed {
            name: "Publisher",
            page: M365_PAGE,
        },
        "project" => Plan::Licensed {
            name: "Project",
            page: "https://www.microsoft.com/microsoft-365/project",
        },
        "visio" => Plan::Licensed {
            name: "Visio",
            page: "https://www.microsoft.com/microsoft-365/visio",
        },
        _ => return None,
    })
}

/// The command line for one source: program and arguments.
pub fn command(source: Source) -> (&'static str, Vec<String>) {
    let winget = |id: &str, from: &str| {
        (
            "winget",
            [
                "install",
                "--id",
                id,
                "--exact",
                "--source",
                from,
                "--silent",
                "--accept-package-agreements",
                "--accept-source-agreements",
                "--disable-interactivity",
            ]
            .map(str::to_owned)
            .to_vec(),
        )
    };
    match source {
        Source::Winget(id) => winget(id, "winget"),
        Source::Store(id) => winget(id, "msstore"),
        // DISM needs administrator rights: PowerShell asks for them (the user sees one
        // confirmation) and passes DISM's exit code back.
        Source::Capability(name) => (
            "powershell.exe",
            [
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!(
                    "$p = Start-Process -FilePath dism.exe -ArgumentList '/Online','/Add-Capability',\
                     '/CapabilityName:{name}','/NoRestart','/Quiet' -Verb RunAs -Wait -PassThru -WindowStyle Hidden; \
                     exit $p.ExitCode"
                ),
            ]
            .map(str::to_owned)
            .to_vec(),
        ),
    }
}

/// Whether an installer's exit code means success (DISM: 3010 = done, restart pending).
pub fn succeeded(source: Source, code: Option<i32>) -> bool {
    match (source, code) {
        (_, Some(0)) => true,
        (Source::Capability(_), Some(3010)) => true,
        _ => false,
    }
}

/// Install with each source in turn until `present()` says the program is there.
///
/// `run` runs one command and returns its exit code (`Err` when it could not start); `present`
/// re-detects the program. Returns the last error when no source worked.
pub fn install_with(
    sources: &[Source],
    mut run: impl FnMut(&str, &[String]) -> std::io::Result<Option<i32>>,
    present: impl Fn() -> bool,
) -> Result<(), String> {
    let mut last = String::from("no source");
    for &source in sources {
        let (program, args) = command(source);
        match run(program, &args) {
            Ok(code) if succeeded(source, code) && present() => return Ok(()),
            Ok(code) => {
                tracing::warn!(?source, ?code, "installing did not work");
                last = match code {
                    Some(c) => format!("{program} exit code {c}"),
                    None => format!("{program} was stopped"),
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && program == "winget" => {
                tracing::warn!(?source, "winget is not available");
                last = format!("winget not found ({WINGET_PAGE})");
            }
            Err(e) => {
                tracing::warn!(?source, error = %e, "the installer did not start");
                last = format!("{program}: {e}");
            }
        }
    }
    Err(last)
}

/// Run one install command without a console window, waiting for it to end.
#[cfg(windows)]
pub fn run_hidden(program: &str, args: &[String]) -> std::io::Result<Option<i32>> {
    use std::os::windows::process::CommandExt as _;
    let status = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .status()?;
    Ok(status.code())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TILES: [&str; 14] = [
        "word",
        "excel",
        "ppt",
        "pdf",
        "notepad",
        "wordpad",
        "markdown",
        "paint",
        "onenote",
        "outlook",
        "access",
        "publisher",
        "project",
        "visio",
    ];

    #[test]
    fn every_tile_that_needs_a_program_has_a_plan_with_an_official_page() {
        for id in TILES {
            let Some(plan) = plan_for(id) else {
                assert_eq!(id, "pdf", "only the PDF tile needs no program");
                continue;
            };
            let page = match &plan {
                Plan::Install { sources, page, .. } => {
                    assert!(!sources.is_empty(), "{id}");
                    match page {
                        Some(p) => p,
                        None => {
                            assert_eq!(id, "wordpad", "only WordPad has no download page");
                            continue;
                        }
                    }
                }
                Plan::Licensed { page, .. } | Plan::Manual { page, .. } => page,
            };
            assert!(page.starts_with("https://"), "{id}: {page}");
        }
    }

    #[test]
    fn licensed_programs_are_never_installed_automatically() {
        for id in ["outlook", "access", "publisher", "project", "visio"] {
            assert!(matches!(plan_for(id), Some(Plan::Licensed { .. })), "{id}");
        }
    }

    #[test]
    fn winget_uses_the_official_sources_without_prompts() {
        let (program, args) = command(Source::Winget("Kingsoft.WPSOffice.CN"));
        assert_eq!(program, "winget");
        let line = args.join(" ");
        assert!(line.starts_with("install --id Kingsoft.WPSOffice.CN --exact --source winget"));
        assert!(line.contains("--accept-package-agreements"));
        assert!(line.contains("--disable-interactivity"));
        let (_, args) = command(Source::Store("9PCFS5B6T72H"));
        assert!(args.join(" ").contains("--source msstore"));
        let (program, args) = command(Source::Capability("Microsoft.Windows.WordPad~~~~0.0.1.0"));
        assert_eq!(program, "powershell.exe");
        assert!(args[3].contains("/CapabilityName:Microsoft.Windows.WordPad~~~~0.0.1.0"));
        assert!(args[3].contains("-Verb RunAs"));
    }

    #[test]
    fn the_next_source_is_tried_until_the_program_is_there() {
        use Source::{Capability, Store, Winget};
        use std::cell::{Cell, RefCell};
        let calls = RefCell::new(Vec::new());
        let installed = Cell::new(false);
        let sources = [Winget("Bad.Id"), Store("9X"), Capability("Cap")];
        let result = install_with(
            &sources,
            |program, args| {
                calls.borrow_mut().push(format!("{program} {}", args.join(" ")));
                Ok(match calls.borrow().len() {
                    1 => Some(-1978335212), // winget: no package found
                    _ => {
                        installed.set(true);
                        Some(0)
                    }
                })
            },
            || installed.get(),
        );
        assert_eq!(result, Ok(()));
        assert_eq!(calls.borrow().len(), 2, "stops at the first that works");
    }

    #[test]
    fn exit_zero_without_the_program_is_not_success() {
        let result = install_with(&[Source::Winget("X")], |_, _| Ok(Some(0)), || false);
        assert!(result.is_err());
    }

    #[test]
    fn a_missing_winget_says_where_to_get_it() {
        let result = install_with(
            &[Source::Winget("X")],
            |_, _| Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
            || false,
        );
        assert!(result.unwrap_err().contains(WINGET_PAGE));
        assert!(succeeded(Source::Capability("c"), Some(3010)));
        assert!(!succeeded(Source::Winget("w"), Some(3010)));
    }
}
