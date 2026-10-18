//! Command line of the desktop program (§18: file associations and autostart pass these).

use std::path::PathBuf;

/// Parsed command line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Args {
    /// `--autostart`: started by the OS at logon (hidden when `general.start_hidden` says so).
    pub autostart: bool,
    /// `--start-hidden` / `--show`: whether to start hidden, whatever `general.start_hidden` says.
    pub start_hidden: Option<bool>,
    /// `--install-theme <file>` (also used when a `.octheme` file is opened).
    pub install_theme: Option<PathBuf>,
    /// `--install-language <file>` (also used when a `.oalang` file is opened).
    pub install_language: Option<PathBuf>,
    /// `--new-panel`: ask the running instance for another panel.
    pub new_panel: bool,
    /// `--dock`: dock to the current foreground window.
    pub dock_foreground: bool,
    /// `--quit`: ask the running instance to quit.
    pub quit: bool,
    /// Files passed on the command line (attachments / documents to open).
    pub files: Vec<PathBuf>,
    /// `--data-dir <dir>`: portable mode / tests (same effect as `OA_DATA_DIR`).
    pub data_dir: Option<PathBuf>,
    /// `--renderer <auto|software|opengl>`: overrides `advanced.renderer` for this run.
    pub renderer: Option<String>,
    /// `--set-key <profile>`: store the API key read from stdin for a model profile in the OS
    /// credential store, then exit. Keys never go into `settings.toml`.
    pub set_key: Option<String>,
    /// `--resume`: started again by the guard after a crash, a hang or running out of memory;
    /// continue the task in the journal.
    pub resume: bool,
    /// `--no-guard`: do not start the resident guard (tests, portable runs).
    pub no_guard: bool,
    /// `--maintain <jobs>`: run the upkeep jobs (`memory`, `kb`, `summaries` or `all`, comma
    /// separated) without a window and exit; the resident guard starts this while OctoAgent is
    /// idle.
    pub maintain: Option<String>,
    /// `--help` / `--version` were handled by the caller.
    pub print: Option<Print>,
}

/// What to print instead of starting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Print {
    Help,
    Version,
}

impl Args {
    /// Whether the panel starts hidden (tray only). `--show` / `--start-hidden` decide; else a
    /// start at logon follows `general.start_hidden` (`setting`); any other start (setup's
    /// "launch now" or its relaunch after an upgrade, the Start menu, Explorer) shows the panel.
    #[must_use]
    pub fn starts_hidden(&self, setting: bool) -> bool {
        self.start_hidden.unwrap_or(self.autostart && setting)
    }
}

/// Usage text (English; the CLI is not translated).
pub const USAGE: &str = "\
octoagent [options] [files…]

  --autostart                started by Windows at logon (hidden if general.start_hidden)
  --start-hidden             start with only the tray icon
  --show                     start with the panel visible
  --new-panel                open another panel in the running instance
  --dock                     dock to the current foreground window
  --install-theme <file>     install an .octheme theme pack
  --install-language <file>  install an .oalang language pack
  --data-dir <dir>           use <dir> for all data (portable mode)
  --renderer <auto|software|opengl>
  --quit                     quit the running instance
  --set-key <profile>        store the API key read from stdin for a model profile
  --resume                   continue the task that was running before a restart
  --no-guard                 do not start the resident guard (octoagent-guard)
  --maintain <jobs>          run upkeep jobs without a window and exit: memory, kb, summaries, all
  -h, --help                print this help
  -V, --version              print the version
";

/// Parse arguments (without the program name). Unknown options are reported as an error.
pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Args, String> {
    let mut out = Args::default();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| -> Result<PathBuf, String> {
            match it.next() {
                // `--data-dir --show` is a forgotten value, not a folder named "--show".
                Some(v) if v.starts_with("--") => Err(format!("{name} needs a value (got the option {v})")),
                Some(v) if v.trim().is_empty() => Err(format!("{name} needs a value")),
                Some(v) => Ok(PathBuf::from(v)),
                None => Err(format!("{name} needs a value")),
            }
        };
        match a.as_str() {
            "--autostart" => out.autostart = true,
            "--start-hidden" => out.start_hidden = Some(true),
            "--show" => out.start_hidden = Some(false),
            "--new-panel" => out.new_panel = true,
            "--dock" => out.dock_foreground = true,
            "--quit" => out.quit = true,
            "--install-theme" => out.install_theme = Some(value("--install-theme")?),
            "--install-language" => out.install_language = Some(value("--install-language")?),
            "--data-dir" => out.data_dir = Some(value("--data-dir")?),
            "--renderer" => {
                let v = value("--renderer")?.to_string_lossy().to_lowercase();
                if !matches!(v.as_str(), "auto" | "software" | "opengl") {
                    return Err(format!("--renderer must be auto, software or opengl (got {v})"));
                }
                out.renderer = Some(v);
            }
            "--set-key" => out.set_key = Some(value("--set-key")?.to_string_lossy().into_owned()),
            "--resume" => out.resume = true,
            "--no-guard" => out.no_guard = true,
            "--maintain" => out.maintain = Some(value("--maintain")?.to_string_lossy().into_owned()),
            "-h" | "--help" => out.print = Some(Print::Help),
            "-V" | "--version" => out.print = Some(Print::Version),
            other if other.starts_with("--") => return Err(format!("unknown option: {other}")),
            other => {
                let path = PathBuf::from(other);
                match path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_lowercase)
                    .as_deref()
                {
                    Some("octheme") => out.install_theme = Some(path),
                    Some("oalang") => out.install_language = Some(path),
                    _ => out.files.push(path),
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_str(s: &str) -> Args {
        parse(s.split_whitespace().map(str::to_owned)).expect("parses")
    }

    #[test]
    fn a_forgotten_value_is_an_error_not_the_next_option() {
        let e = parse(["--data-dir", "--show"].map(str::to_owned));
        assert!(e.is_err_and(|m| m.contains("--data-dir needs a value")));
        assert!(parse(["--set-key".to_owned()]).is_err());
    }

    #[test]
    fn flags_and_values() {
        let a = parse_str("--autostart --install-theme C:\\a.octheme --renderer software");
        assert!(a.autostart);
        assert_eq!(a.start_hidden, None);
        assert_eq!(a.install_theme, Some(PathBuf::from("C:\\a.octheme")));
        assert_eq!(a.renderer.as_deref(), Some("software"));
    }

    #[test]
    fn only_a_start_at_logon_follows_the_start_hidden_setting() {
        for setting in [true, false] {
            // Setup's relaunch, the Start menu, Explorer: no flag.
            assert!(!parse_str("").starts_hidden(setting));
            assert_eq!(parse_str("--autostart").starts_hidden(setting), setting);
            assert!(parse_str("--start-hidden").starts_hidden(setting));
            assert!(!parse_str("--show").starts_hidden(setting));
            assert!(!parse_str("--autostart --show").starts_hidden(setting));
            assert!(parse_str("--autostart --start-hidden").starts_hidden(setting));
        }
    }

    #[test]
    fn show_overrides_hidden_and_files_are_classified() {
        let a = parse_str("--show report.docx theme.octheme ja.oalang");
        assert_eq!(a.start_hidden, Some(false));
        assert_eq!(a.files, vec![PathBuf::from("report.docx")]);
        assert!(a.install_theme.is_some() && a.install_language.is_some());
    }

    #[test]
    fn errors_are_reported() {
        assert!(parse(["--nope".to_owned()]).is_err());
        assert!(parse(["--install-theme".to_owned()]).is_err());
        assert!(parse(["--renderer".to_owned(), "vulkan".to_owned()]).is_err());
    }

    #[test]
    fn help_and_version() {
        assert_eq!(parse_str("--help").print, Some(Print::Help));
        assert_eq!(parse_str("-V").print, Some(Print::Version));
        assert!(USAGE.contains("--install-language"));
    }

    #[test]
    fn set_key_takes_the_profile_id() {
        assert_eq!(
            parse_str("--set-key local-qwen").set_key.as_deref(),
            Some("local-qwen")
        );
        assert!(parse(["--set-key".to_owned()]).is_err());
    }
}
