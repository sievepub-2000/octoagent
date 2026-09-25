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
        "visio.exe" => AppKind::Visio,
        "outlook.exe" => AppKind::Outlook,
        "wps.exe" | "wpsoffice.exe" => match c.as_str() {
            "xlmain" | "et" => AppKind::WpsSheets,
            "pptframeclass" | "wpp" => AppKind::WpsPresentation,
            _ => AppKind::WpsWriter,
        },
        "et.exe" => AppKind::WpsSheets,
        "wpp.exe" => AppKind::WpsPresentation,
        "acrord32.exe" | "acrobat.exe" | "sumatrapdf.exe" | "foxitreader.exe" | "pdfgear.exe" => AppKind::PdfViewer,
        "chrome.exe" | "msedge.exe" | "firefox.exe" | "brave.exe" | "opera.exe" => AppKind::Browser,
        // Plain-text and Markdown editors the panel may dock to (§7.6).
        "notepad.exe" | "notepad++.exe" | "wordpad.exe" | "write.exe" | "code.exe" | "sublime_text.exe" | "typora.exe"
        | "obsidian.exe" | "marktext.exe" | "zettlr.exe" | "joplin.exe" | "notable.exe" | "ghostwriter.exe" => AppKind::TextEditor,
        _ => AppKind::Other,
    }
}

/// Windows the panel may dock to by default (§7.6): every Office / WPS document window, PDF
/// readers, and plain-text or Markdown editors. Anything else needs an entry in `dock.custom_apps`.
pub fn is_dockable(app: AppKind) -> bool {
    app.has_object_model() || matches!(app, AppKind::PdfViewer | AppKind::TextEditor | AppKind::Outlook)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for exe in ["notepad.exe", "wordpad.exe", "typora.exe", "obsidian.exe", "marktext.exe"] {
            assert_eq!(classify_app(exe, ""), AppKind::TextEditor, "{exe}");
            assert!(is_dockable(classify_app(exe, "")), "{exe} should be dockable");
        }
        assert!(is_dockable(classify_app("AcroRd32.exe", "")));
        assert!(is_dockable(classify_app("winword.exe", "OpusApp")));
        assert!(!is_dockable(classify_app("chrome.exe", "")), "browsers need an explicit entry");
    }

    #[test]
    fn object_model_families() {
        assert!(classify_app("winword.exe", "OpusApp").has_object_model());
        assert!(!classify_app("notepad.exe", "Notepad").has_object_model());
        assert_eq!(classify_app("et.exe", "").family(), Some(oa_core::DocKind::Excel));
    }

    #[test]
    fn visio_is_an_object_model_app_and_dockable() {
        assert_eq!(classify_app("visio.exe", "Visio窗口"), AppKind::Visio);
        assert_eq!(classify_app("VISIO.EXE", ""), AppKind::Visio, "process names match case-insensitively");
        assert!(AppKind::Visio.has_object_model());
        assert!(is_dockable(AppKind::Visio), "a Visio window is dockable through its object model");
        assert_eq!(classify_app("visio.exe", "").family(), Some(oa_core::DocKind::Visio));
    }
}
