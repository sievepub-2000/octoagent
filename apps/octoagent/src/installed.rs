//! Programs installed on this computer, detected once at every start of the app.
//!
//! The tiles grey out what is missing (a click would only fail), the Word / Excel / PowerPoint
//! tiles fall back to WPS (and the other way round) when the preferred suite is not there, and
//! the agent is offered the tools of the other Office programs that are installed. A program
//! installed from its tile (see [`crate::provision`]) is detected again right away.

use std::sync::{Arc, OnceLock, RwLock};

use oa_office_com::apps::{AppHost, ExtApp};
use oa_platform_windows::installed::{Installed, Software};

/// The programs found at start-up (detected on first use, then kept until [`redetect`]).
pub fn installed() -> Arc<Installed> {
    let found = found().read().unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(&found)
}

/// Look again, after a program was installed from a tile.
pub fn redetect() -> Arc<Installed> {
    let fresh = Arc::new(oa_platform_windows::installed::detect());
    *found().write().unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::clone(&fresh);
    fresh
}

fn found() -> &'static RwLock<Arc<Installed>> {
    static FOUND: OnceLock<RwLock<Arc<Installed>>> = OnceLock::new();
    FOUND.get_or_init(|| RwLock::new(Arc::new(oa_platform_windows::installed::detect())))
}

/// The STA host shared by the app tools and the app tiles. Created on first use with that
/// `timeout_ms` (the COM timeout at start-up) and shared for the whole run, like the Office
/// driver; later calls reuse it whatever they pass.
pub fn app_host(timeout_ms: u32) -> Arc<AppHost> {
    static HOST: OnceLock<Arc<AppHost>> = OnceLock::new();
    Arc::clone(HOST.get_or_init(|| AppHost::new(timeout_ms)))
}

/// The detector's name for a program with its own tool set.
pub fn software_of(app: ExtApp) -> Software {
    match app {
        ExtApp::OneNote => Software::OneNote,
        ExtApp::Outlook => Software::Outlook,
        ExtApp::Access => Software::Access,
        ExtApp::Publisher => Software::Publisher,
        ExtApp::Project => Software::Project,
        ExtApp::Visio => Software::Visio,
    }
}

/// Programs with a tool set that are installed.
pub fn ext_apps(found: &Installed) -> Vec<ExtApp> {
    ExtApp::ALL
        .into_iter()
        .filter(|a| found.has(software_of(*a)))
        .collect()
}

/// Whether to drive WPS for `kind`: the user's choice when that suite has the program, otherwise
/// whichever suite does.
pub fn use_wps(kind: oa_core::DocKind, prefer_wps: bool, found: &Installed) -> bool {
    use oa_core::DocKind;
    let (ms, wps) = match kind {
        DocKind::Word => (Software::Word, Software::WpsWriter),
        DocKind::Excel => (Software::Excel, Software::WpsSheets),
        DocKind::PowerPoint => (Software::PowerPoint, Software::WpsPresentation),
    };
    match (found.has(ms), found.has(wps)) {
        (true, true) => prefer_wps,
        (false, true) => true,
        (true, false) => false,
        // Neither: keep the choice; the start then fails with "not installed".
        (false, false) => prefer_wps,
    }
}

/// Tools for the agent, with the skill-index lines that introduce them.
pub type ToolSet = (Vec<Arc<dyn oa_agent::Tool>>, Vec<(String, String)>);

/// The app tools and skill-index lines for the agent.
pub fn agent_tools(timeout_ms: u32, disabled: &[String]) -> ToolSet {
    let apps: Vec<ExtApp> = ext_apps(&installed())
        .into_iter()
        .filter(|a| !disabled.iter().any(|d| d.eq_ignore_ascii_case(a.key())))
        .collect();
    if apps.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let tools = oa_office_com::apps::tools(&app_host(timeout_ms), &apps);
    let skills = apps
        .iter()
        .map(|a| (a.key().to_owned(), a.skill_line()))
        .collect();
    (tools, skills)
}

/// Whether the tile `id` stands for a program that is not installed.
pub fn tile_missing(id: &str, found: &Installed) -> bool {
    match id {
        "word" => !found.any_writer(),
        "excel" => !found.any_sheets(),
        "ppt" => !found.any_slides(),
        "notepad" => !found.has(Software::Notepad),
        "wordpad" => !found.has(Software::WordPad),
        // A Markdown file opens in Notepad.
        "markdown" => !found.has(Software::Notepad),
        "paint" => !found.has(Software::Paint),
        other => ExtApp::from_key(other).is_some_and(|a| !found.has(software_of(a))),
    }
}

/// The tile row: `(id, label, glyph)` in order, each marked missing or not.
pub fn tiles(found: &Installed) -> Vec<oa_ui::Tile> {
    const ROW: [(&str, &str, &str); 14] = [
        ("word", "Word", "W"),
        ("excel", "Excel", "X"),
        ("ppt", "PPT", "P"),
        ("pdf", "PDF", "PDF"),
        ("notepad", "Notepad", "N"),
        ("wordpad", "WordPad", "WP"),
        ("markdown", "Markdown", "MD"),
        ("paint", "Paint", "Pa"),
        ("onenote", "OneNote", "On"),
        ("outlook", "Outlook", "Ol"),
        ("access", "Access", "A"),
        ("publisher", "Publisher", "Pb"),
        ("project", "Project", "Pj"),
        ("visio", "Visio", "V"),
    ];
    ROW.iter()
        .map(|(id, label, glyph)| oa_ui::Tile {
            id: (*id).into(),
            label: (*label).into(),
            glyph: (*glyph).into(),
            windows: 0,
            active: false,
            visible: true,
            missing: tile_missing(id, found),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_programs_grey_their_tiles_and_suites_stand_in_for_each_other() {
        let found = Installed::of([
            Software::WpsWriter,
            Software::Excel,
            Software::Access,
            Software::Notepad,
        ]);
        let row = tiles(&found);
        let missing: Vec<&str> = row.iter().filter(|t| t.missing).map(|t| t.id.as_str()).collect();
        assert_eq!(
            missing,
            [
                "ppt",
                "wordpad",
                "paint",
                "onenote",
                "outlook",
                "publisher",
                "project",
                "visio"
            ]
        );
        assert!(!tile_missing("word", &found), "WPS Writer stands in for Word");
        assert!(!tile_missing("pdf", &found), "the PDF tile needs no program");
        assert_eq!(ext_apps(&found), [ExtApp::Access]);
    }

    #[test]
    fn the_suite_that_is_there_is_the_one_used() {
        use oa_core::DocKind;
        let ms_only = Installed::of([Software::Word]);
        assert!(
            !use_wps(DocKind::Word, true, &ms_only),
            "WPS preferred but missing"
        );
        let wps_only = Installed::of([Software::WpsSheets]);
        assert!(use_wps(DocKind::Excel, false, &wps_only));
        let both = Installed::everything();
        assert!(use_wps(DocKind::PowerPoint, true, &both));
        assert!(!use_wps(DocKind::PowerPoint, false, &both));
    }

    /// Step-card titles of the app tools live in tables, so the literal scan of `oa-i18n` cannot see
    /// them: check them here in every built-in language.
    #[test]
    fn every_app_tool_title_is_translated() {
        let titles = oa_office_com::apps::title_msgids();
        assert!(titles.len() >= 40);
        for (locale, _, _, text) in oa_i18n::BUILTINS {
            let po = oa_i18n::po::parse_po(text).unwrap_or_else(|e| panic!("{locale}: {e}"));
            let lang = oa_i18n::Catalog::from_po(&po);
            let missing: Vec<&str> = titles
                .iter()
                .copied()
                .filter(|t| lang.get(None, t).is_none())
                .collect();
            assert!(missing.is_empty(), "{locale} lacks: {missing:?}");
        }
    }

    #[test]
    fn every_ext_app_has_a_tile() {
        let ids: Vec<String> = tiles(&Installed::everything())
            .into_iter()
            .map(|t| t.id.to_string())
            .collect();
        for app in ExtApp::ALL {
            assert!(ids.iter().any(|id| id == app.key()), "{} has no tile", app.key());
        }
        assert!(tiles(&Installed::everything()).iter().all(|t| !t.missing));
    }
}
