//! Maps a process name + window class onto [`AppKind`] (§7.6).

use oa_core::AppKind;

/// Classify a top-level window. Process names are matched case-insensitively; the window class
/// only refines the result (WPS reuses one process name for several apps in some builds).
pub fn classify_app(process: &str, class: &str) -> AppKind {
    let p = process.to_ascii_lowercase();
    let c = class.to_ascii_lowercase();
    match p.as_str() {
        "winword.exe" => AppKind::Word,
        "excel.exe" => AppKind::Excel,
        "powerpnt.exe" => AppKind::PowerPoint,
        "outlook.exe" => AppKind::Outlook,
        // Reserved-plug-in Office apps: recognized and dockable, editing awaits the plugin (§11.7).
        "visio.exe" => AppKind::Visio,
        "onenote.exe" => AppKind::OneNote,
        "mspub.exe" => AppKind::Publisher,
        "spdesign.exe" => AppKind::SharePointDesigner,
        "msaccess.exe" => AppKind::Access,
        "winproj.exe" => AppKind::Project,
        "wps.exe" | "wpsoffice.exe" => match c.as_str() {
            "xlmain" | "et" => AppKind::WpsSheets,
            "pptframeclass" | "wpp" => AppKind::WpsPresentation,
            _ => AppKind::WpsWriter,
        },
        "et.exe" => AppKind::WpsSheets,
        "wpp.exe" => AppKind::WpsPresentation,
        "acrord32.exe" | "acrobat.exe" | "sumatrapdf.exe" | "foxitreader.exe" | "pdfgear.exe" => {
            AppKind::PdfViewer
        }
        "chrome.exe" | "msedge.exe" | "firefox.exe" | "brave.exe" | "opera.exe" => AppKind::Browser,
        // Plain-text and Markdown editors the panel may dock to (§7.6).
        "notepad.exe" | "notepad++.exe" | "wordpad.exe" | "write.exe" | "code.exe" | "sublime_text.exe"
        | "typora.exe" | "obsidian.exe" | "marktext.exe" | "zettlr.exe" | "joplin.exe" | "notable.exe"
        | "ghostwriter.exe" => AppKind::TextEditor,
        // Picture editors (file.show opens pictures in Paint).
        "mspaint.exe" | "paintdotnet.exe" | "krita.exe" | "gimp-2.10.exe" | "gimp-3.0.exe" => {
            AppKind::ImageEditor
        }
        _ => AppKind::Other,
    }
}

/// Windows the panel may dock to by default (§7.6): every Office / WPS document window, PDF
/// readers, and plain-text or Markdown editors. Anything else needs an entry in `dock.custom_apps`.
pub fn is_dockable(app: AppKind) -> bool {
    app.is_dockable()
}

/// Switches that make `exe` (the file name of the program Windows opens PDFs with) show a file in
/// a window of its own, put before the file: a browser would otherwise open it as a tab in a
/// window that is already there, and no new window would appear for the panel to dock to
/// (0.1.25: the PDF tile opened in a Chrome tab and the panel never docked).
#[must_use]
pub fn pdf_open_switches(exe: &str) -> &'static [&'static str] {
    match exe.to_ascii_lowercase().as_str() {
        "chrome.exe" | "msedge.exe" | "brave.exe" | "opera.exe" | "vivaldi.exe" => &["--new-window"],
        "firefox.exe" => &["-new-window"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pdf_opened_in_a_browser_gets_a_window_of_its_own() {
        assert_eq!(pdf_open_switches("chrome.exe"), ["--new-window"]);
        assert_eq!(pdf_open_switches("MSEDGE.EXE"), ["--new-window"]);
        assert_eq!(pdf_open_switches("firefox.exe"), ["-new-window"]);
        assert!(pdf_open_switches("AcroRd32.exe").is_empty());
        assert!(pdf_open_switches("SumatraPDF.exe").is_empty());
    }

    #[test]
    fn office_processes() {
        assert_eq!(classify_app("WINWORD.EXE", "OpusApp"), AppKind::Word);
        assert_eq!(classify_app("excel.exe", "XLMAIN"), AppKind::Excel);
        assert_eq!(classify_app("POWERPNT.EXE", "PPTFrameClass"), AppKind::PowerPoint);
        assert_eq!(classify_app("outlook.exe", "rctrl_renwnd32"), AppKind::Outlook);
    }

    #[test]
    fn wps_uses_the_window_class() {
        assert_eq!(classify_app("wps.exe", "OpusApp"), AppKind::WpsWriter);
        assert_eq!(classify_app("wps.exe", "XLMAIN"), AppKind::WpsSheets);
        assert_eq!(classify_app("wps.exe", "PPTFrameClass"), AppKind::WpsPresentation);
        assert_eq!(classify_app("et.exe", ""), AppKind::WpsSheets);
        assert_eq!(classify_app("wpp.exe", ""), AppKind::WpsPresentation);
    }

    #[test]
    fn readers_browsers_editors_and_unknown() {
        assert_eq!(classify_app("AcroRd32.exe", ""), AppKind::PdfViewer);
        assert_eq!(classify_app("chrome.exe", "Chrome_WidgetWin_1"), AppKind::Browser);
        assert_eq!(classify_app("notepad.exe", "Notepad"), AppKind::TextEditor);
        assert_eq!(classify_app("some-tool.exe", "Weird"), AppKind::Other);
    }

    #[test]
    fn markdown_and_plain_text_editors_are_dockable() {
        for exe in [
            "notepad.exe",
            "wordpad.exe",
            "typora.exe",
            "obsidian.exe",
            "marktext.exe",
        ] {
            assert_eq!(classify_app(exe, ""), AppKind::TextEditor, "{exe}");
            assert!(is_dockable(classify_app(exe, "")), "{exe} should be dockable");
        }
        assert!(is_dockable(classify_app("AcroRd32.exe", "")));
        assert_eq!(classify_app("mspaint.exe", "MSPaintApp"), AppKind::ImageEditor);
        assert!(is_dockable(classify_app("mspaint.exe", "")));
        assert!(is_dockable(classify_app("winword.exe", "OpusApp")));
        assert!(
            !is_dockable(classify_app("chrome.exe", "")),
            "browsers need an explicit entry"
        );
    }

    #[test]
    fn object_model_families() {
        assert!(classify_app("winword.exe", "OpusApp").has_object_model());
        assert!(!classify_app("notepad.exe", "Notepad").has_object_model());
        assert_eq!(classify_app("et.exe", "").family(), Some(oa_core::DocKind::Excel));
    }

    #[test]
    fn reserved_plugin_apps_are_classified() {
        assert_eq!(classify_app("VISIO.EXE", "VisioDrawingWnd"), AppKind::Visio);
        assert_eq!(classify_app("onenote.exe", "NoteWindowClass"), AppKind::OneNote);
        assert_eq!(classify_app("mspub.exe", "PubFrame"), AppKind::Publisher);
        assert_eq!(classify_app("spdesign.exe", ""), AppKind::SharePointDesigner);
        assert_eq!(classify_app("MSACCESS.EXE", "OMain"), AppKind::Access);
        assert_eq!(
            classify_app("WINPROJ.EXE", "JWinproj-WhimperMainClass"),
            AppKind::Project
        );
    }

    #[test]
    fn reserved_plugin_apps_have_no_object_model_or_family() {
        for app in [
            AppKind::Visio,
            AppKind::OneNote,
            AppKind::Publisher,
            AppKind::SharePointDesigner,
        ] {
            assert!(!app.has_object_model(), "{app:?} must not be driven in 1.0");
            assert_eq!(app.family(), None, "{app:?} has no tool family");
        }
    }

    #[test]
    fn reserved_plugin_apps_are_dockable() {
        for exe in [
            "visio.exe",
            "onenote.exe",
            "mspub.exe",
            "spdesign.exe",
            "msaccess.exe",
            "winproj.exe",
        ] {
            assert!(is_dockable(classify_app(exe, "")), "{exe} should be dockable");
        }
    }
}
