//! The setup program's switches, and how they travel through the administrator restart.
//!
//! `/S` silent, `/D=<folder>` install folder, `/NoServices` without the local knowledge base,
//! `/uninstall`; internal: `/elevated` (restarted as administrator), `/stage2=<folder>` (the
//! uninstaller's temp copy). Callers quote folders in many ways, so parsing is forgiving:
//! `/D="C:\a b\"` (whose `\"` swallows the rest of the line), NSIS's unquoted `/D=C:\a b` as
//! the last switch, and switches in any order and case.

use std::path::{Path, PathBuf};

/// The parsed switches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// No window and no question, ever.
    pub silent: bool,
    pub dir: Option<PathBuf>,
    /// This copy was restarted as administrator.
    pub elevated: bool,
    pub uninstall: bool,
    pub stage2: Option<PathBuf>,
    /// Leave the local knowledge base (WeKnora and the embedding model) out.
    pub no_services: bool,
}

impl Options {
    #[must_use]
    pub fn parse(args: impl Iterator<Item = String>) -> Options {
        // A folder written `"C:\a b\"` makes Windows read `\"` as a quote character, so the rest
        // of the line arrives inside that one argument: split it off and read it as switches.
        // Only a quote followed by more switches is split there; a quote that opens the value
        // (`/D="C:\a b"` passed on unsplit) stays and is trimmed below.
        let mut words: Vec<String> = Vec::new();
        for a in args {
            let cut = a.match_indices('"').map(|(i, _)| i).find(|&i| {
                a[i + 1..].trim_start().starts_with('/') && a[i + 1..].starts_with(char::is_whitespace)
            });
            match cut {
                Some(i) => {
                    words.push(a[..i].to_owned());
                    words.extend(a[i + 1..].split_whitespace().map(str::to_owned));
                }
                None => words.push(a),
            }
        }
        let mut o = Options::default();
        let mut i = 0;
        while i < words.len() {
            let a = &words[i];
            let lower = a.to_ascii_lowercase();
            let value = |prefix: &str| a[prefix.len()..].trim_matches('"').to_owned();
            if lower == "/s" {
                o.silent = true;
            } else if lower == "/elevated" {
                o.elevated = true;
            } else if lower == "/uninstall" {
                o.uninstall = true;
            } else if lower == "/noservices" {
                o.no_services = true;
            } else if lower.starts_with("/d=") {
                let mut dir = value("/d=");
                // NSIS style: unquoted, the rest of the line up to the next switch.
                while let Some(next) = words.get(i + 1).filter(|w| !w.starts_with('/')) {
                    dir.push(' ');
                    dir.push_str(next.trim_matches('"'));
                    i += 1;
                }
                if let Some(dir) = clean_dir(&dir) {
                    o.dir = Some(dir);
                }
            } else if lower.starts_with("/stage2=") {
                o.stage2 = Some(PathBuf::from(value("/stage2=")));
            }
            i += 1;
        }
        o
    }

    /// ` /D="<folder>"` for a restarted copy. A trailing backslash is doubled: in `"D:\"` it
    /// would escape the closing quote and swallow the switches after it.
    #[must_use]
    pub fn dir_arg(dir: &Path) -> String {
        let d = dir.display().to_string();
        let trailing = d.len() - d.trim_end_matches('\\').len();
        format!(" /D=\"{d}{}\"", "\\".repeat(trailing))
    }

    /// The switches every restarted copy keeps.
    #[must_use]
    pub fn passthrough(&self) -> String {
        let mut s = String::new();
        if self.silent {
            s.push_str(" /S");
        }
        if self.no_services {
            s.push_str(" /NoServices");
        }
        s
    }

    /// The command line of the copy restarted as administrator to install. `/S` comes first, so
    /// no quoting of the folder can lose it.
    #[must_use]
    pub fn elevated_install_args(&self) -> String {
        let silent = if self.silent { " /S" } else { "" };
        let services = if self.no_services { " /NoServices" } else { "" };
        let dir = self.dir.as_deref().map(Self::dir_arg).unwrap_or_default();
        format!("/elevated{silent}{services}{dir}")
    }
}

/// A folder as callers quote it: no surrounding quotes or blanks, and no trailing backslash
/// (except a drive root's), so `"D:\a\"`, `D:\a\"` and `D:\a` are the same folder.
fn clean_dir(raw: &str) -> Option<PathBuf> {
    let d = raw.trim().trim_matches('"').trim();
    let d = d.replace('"', "");
    let trimmed = d.trim_end_matches(['\\', '/']);
    let d = if trimmed.len() == 2 && trimmed.ends_with(':') {
        format!("{trimmed}\\")
    } else {
        trimmed.to_owned()
    };
    (!d.is_empty()).then(|| PathBuf::from(d))
}

#[cfg(test)]
mod tests {
    use super::Options;
    use std::path::PathBuf;

    fn parse(args: &[&str]) -> Options {
        Options::parse(args.iter().map(|a| (*a).to_owned()))
    }

    /// Splits a command line the way the Windows C runtime (and Rust's `std::env::args`) does.
    fn split_like_windows(line: &str) -> Vec<String> {
        let (mut out, mut cur, mut quoted, mut slashes, mut any) =
            (Vec::new(), String::new(), false, 0, false);
        for c in line.chars() {
            match c {
                '\\' => {
                    slashes += 1;
                    any = true;
                }
                '"' => {
                    cur.push_str(&"\\".repeat(slashes / 2));
                    if slashes % 2 == 1 {
                        cur.push('"');
                    } else {
                        quoted = !quoted;
                    }
                    slashes = 0;
                    any = true;
                }
                c if c.is_whitespace() && !quoted => {
                    cur.push_str(&"\\".repeat(slashes));
                    slashes = 0;
                    if any {
                        out.push(std::mem::take(&mut cur));
                    }
                    any = false;
                }
                c => {
                    cur.push_str(&"\\".repeat(slashes));
                    slashes = 0;
                    cur.push(c);
                    any = true;
                }
            }
        }
        cur.push_str(&"\\".repeat(slashes));
        if any {
            out.push(cur);
        }
        out
    }

    fn parse_line(line: &str) -> Options {
        Options::parse(split_like_windows(line).into_iter())
    }

    #[test]
    fn silent_survives_the_administrator_restart() {
        // 2026-10-18: `/S /D="D:\Program Files\octoagent\"` from a normal user; the restarted
        // copy must still be silent and never ask to start the program.
        let first = parse_line(r#"/S /D="D:\Program Files\octoagent\""#);
        assert!(first.silent);
        assert_eq!(first.dir, Some(PathBuf::from(r"D:\Program Files\octoagent")));
        let second = parse_line(&first.elevated_install_args());
        assert!(second.silent && second.elevated);
        assert_eq!(second.dir, first.dir);
        // And once more (the legacy-removal restart takes the same path).
        let third = parse_line(&second.elevated_install_args());
        assert_eq!(third, second);
    }

    #[test]
    fn a_swallowed_quote_does_not_lose_the_switches_after_it() {
        let o = parse_line(r#"/D="D:\Program Files\octoagent\" /S /NoServices"#);
        assert!(o.silent && o.no_services);
        assert_eq!(o.dir, Some(PathBuf::from(r"D:\Program Files\octoagent")));
    }

    #[test]
    fn a_drive_root_and_switches_after_it_travel_intact() {
        let o = Options {
            silent: true,
            no_services: true,
            dir: Some(PathBuf::from(r"D:\")),
            ..Options::default()
        };
        let back = parse_line(&o.elevated_install_args());
        assert!(back.silent && back.no_services && back.elevated);
        assert_eq!(back.dir, Some(PathBuf::from(r"D:\")));
    }

    #[test]
    fn nsis_style_unquoted_folder_with_spaces() {
        let o = parse_line(r"/S /D=D:\Program Files\octoagent");
        assert!(o.silent);
        assert_eq!(o.dir, Some(PathBuf::from(r"D:\Program Files\octoagent")));
        let o = parse(&["/s", "/noservices"]);
        assert!(o.silent && o.no_services && o.dir.is_none());
    }

    #[test]
    fn trailing_quotes_and_backslashes_are_normalised() {
        // 0.1.23 setup.log: the first copy kept `D:\Program Files\octoagent\"`.
        let want = Some(PathBuf::from(r"D:\Program Files\octoagent"));
        for raw in [
            r#"/D=D:\Program Files\octoagent\""#,
            r#"/D="D:\Program Files\octoagent\""#,
            r#"/D="D:\Program Files\octoagent""#,
            r"/D=D:\Program Files\octoagent\",
        ] {
            assert_eq!(parse(&[raw, "/S"]).dir, want, "{raw}");
            assert!(parse(&[raw, "/S"]).silent, "{raw}");
        }
        // Split by the C runtime as Windows does, quotes inside the value included.
        assert_eq!(parse_line(r#"/S /D="D:\Program Files\octoagent\"""#).dir, want);
        assert_eq!(parse_line(r#"/D="D:\""#).dir, Some(PathBuf::from(r"D:\")));
    }

    #[test]
    fn stage2_and_uninstall() {
        let o = parse_line(r#"/stage2=C:\OA /S"#);
        assert_eq!(o.stage2, Some(PathBuf::from(r"C:\OA")));
        assert!(o.silent);
        assert!(parse(&["/UNINSTALL"]).uninstall);
    }
}
