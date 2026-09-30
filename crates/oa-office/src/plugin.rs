//! Office application plugin registry (§11.7).
//!
//! Every Office-family program is one [`OfficeAppPlugin`] entry: what processes it
//! shows up as, which ProgID drives it, which document extensions belong to it, and
//! whether OctoAgent implements full editing for it yet. Word / Excel / PowerPoint
//! and the three WPS counterparts ship as `Implemented`; Visio, OneNote, Publisher, Outlook,
//! Access and Project are `AppTools` — driven by their own tool set (`visio.*`, `outlook.*` …)
//! in `oa-office-com::apps`, not by `document.*`; SharePoint Designer stays `Planned`.

use oa_core::AppKind;

/// What an Office program supports in OctoAgent (design §11.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OfficeAppPlugin {
    pub app: AppKind,
    pub display_name: &'static str,
    pub process_names: &'static [&'static str],
    pub prog_id: Option<&'static str>,
    pub extensions: &'static [&'static str],
    /// Implemented = full tools; Planned = recognized/dockable, editing arrives with its plugin.
    pub status: PluginStatus,
}

/// Implementation state of a plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginStatus {
    /// Full `document.*` tool support through the object model.
    Implemented,
    /// Its own tool set through the object model (`oa-office-com::apps`), registered only when
    /// the program is installed. Built without the program at hand: not yet verified on a real
    /// install.
    AppTools,
    /// Recognized and dockable; editing needs the plugin that has not shipped yet.
    Planned,
}

/// The registry, in display order. Exactly one entry per [`AppKind`] that belongs to
/// the Office family; non-Office kinds (browser, text editor, …) have no plugin.
pub fn plugins() -> &'static [OfficeAppPlugin] {
    use PluginStatus::{AppTools, Implemented, Planned};
    &[
        OfficeAppPlugin {
            app: AppKind::Word,
            display_name: "Microsoft Word",
            process_names: &["winword.exe"],
            prog_id: Some("Word.Application"),
            extensions: &["docx", "doc", "dotx", "rtf"],
            status: Implemented,
        },
        OfficeAppPlugin {
            app: AppKind::Excel,
            display_name: "Microsoft Excel",
            process_names: &["excel.exe"],
            prog_id: Some("Excel.Application"),
            extensions: &["xlsx", "xls", "xltx", "csv"],
            status: Implemented,
        },
        OfficeAppPlugin {
            app: AppKind::PowerPoint,
            display_name: "Microsoft PowerPoint",
            process_names: &["powerpnt.exe"],
            prog_id: Some("PowerPoint.Application"),
            extensions: &["pptx", "ppt", "potx"],
            status: Implemented,
        },
        OfficeAppPlugin {
            app: AppKind::WpsWriter,
            display_name: "WPS 文字",
            process_names: &["wps.exe", "wpsoffice.exe"],
            prog_id: Some("Kwps.Application"),
            extensions: &["docx", "doc", "wps", "rtf"],
            status: Implemented,
        },
        OfficeAppPlugin {
            app: AppKind::WpsSheets,
            display_name: "WPS 表格",
            process_names: &["et.exe", "wps.exe"],
            prog_id: Some("KET.Application"),
            extensions: &["xlsx", "xls", "et", "csv"],
            status: Implemented,
        },
        OfficeAppPlugin {
            app: AppKind::WpsPresentation,
            display_name: "WPS 演示",
            process_names: &["wpp.exe", "wps.exe"],
            prog_id: Some("KWPP.Application"),
            extensions: &["pptx", "ppt", "dps"],
            status: Implemented,
        },
        // ---- AppTools: own tool set per program (oa-office-com::apps). ----
        OfficeAppPlugin {
            app: AppKind::Visio,
            display_name: "Microsoft Visio",
            process_names: &["visio.exe"],
            prog_id: Some("Visio.Application"),
            extensions: &["vsdx", "vsd", "vstx"],
            status: AppTools,
        },
        OfficeAppPlugin {
            app: AppKind::OneNote,
            display_name: "Microsoft OneNote",
            process_names: &["onenote.exe"],
            prog_id: Some("OneNote.Application"),
            extensions: &["one"],
            status: AppTools,
        },
        OfficeAppPlugin {
            app: AppKind::Publisher,
            display_name: "Microsoft Publisher",
            process_names: &["mspub.exe"],
            prog_id: Some("Publisher.Application"),
            extensions: &["pub"],
            status: AppTools,
        },
        OfficeAppPlugin {
            app: AppKind::SharePointDesigner,
            display_name: "SharePoint Designer",
            process_names: &["spdesign.exe"],
            prog_id: Some("SharePoint.Designer"),
            extensions: &["xsn", "master", "xsl"],
            status: Planned,
        },
        OfficeAppPlugin {
            app: AppKind::Outlook,
            display_name: "Microsoft Outlook",
            process_names: &["outlook.exe"],
            prog_id: Some("Outlook.Application"),
            extensions: &["msg", "eml"],
            status: AppTools,
        },
        OfficeAppPlugin {
            app: AppKind::Access,
            display_name: "Microsoft Access",
            process_names: &["msaccess.exe"],
            prog_id: Some("Access.Application"),
            extensions: &["accdb", "mdb"],
            status: AppTools,
        },
        OfficeAppPlugin {
            app: AppKind::Project,
            display_name: "Microsoft Project",
            process_names: &["winproj.exe"],
            prog_id: Some("MSProject.Application"),
            extensions: &["mpp", "mpt", "xml"],
            status: AppTools,
        },
    ]
}

/// The plugin registered for `app`, if this program belongs to the Office family.
pub fn plugin_for(app: AppKind) -> Option<&'static OfficeAppPlugin> {
    plugins().iter().find(|p| p.app == app)
}

/// The error a tool returns for a program whose plugin is not there yet (§11.7).
pub fn not_yet(app: AppKind) -> crate::OfficeError {
    let name = plugin_for(app).map_or_else(|| format!("{app:?}"), |p| p.display_name.to_string());
    crate::OfficeError::Unsupported(format!("编辑 {name} 需要尚未安装的插件（计划中）"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_every_office_family_app_once() {
        let list = plugins();
        let mut seen: Vec<AppKind> = list.iter().map(|p| p.app).collect();
        assert_eq!(seen.len(), list.len(), "duplicate app entries");
        seen.sort_by_key(|a| format!("{a:?}"));
        assert_eq!(seen.len(), list.len());
    }

    #[test]
    fn implemented_plugins_have_a_prog_id() {
        for p in plugins() {
            if p.status == PluginStatus::Implemented {
                assert!(p.prog_id.is_some(), "{} needs a ProgID", p.display_name);
                assert!(!p.process_names.is_empty());
                assert!(!p.extensions.is_empty());
            }
        }
    }

    #[test]
    fn plugin_lookup_round_trips() {
        assert_eq!(
            plugin_for(AppKind::Word).map(|p| p.display_name),
            Some("Microsoft Word")
        );
        assert_eq!(
            plugin_for(AppKind::WpsSheets).map(|p| p.display_name),
            Some("WPS 表格")
        );
        assert_eq!(
            plugin_for(AppKind::Visio).map(|p| p.status),
            Some(PluginStatus::AppTools)
        );
        assert_eq!(
            plugin_for(AppKind::SharePointDesigner).map(|p| p.display_name),
            Some("SharePoint Designer")
        );
        assert!(
            plugin_for(AppKind::Browser).is_none(),
            "non-Office kinds have no plugin"
        );
        assert!(plugin_for(AppKind::Other).is_none());
    }

    #[test]
    fn planned_set_matches_design_11_7() {
        let planned: Vec<AppKind> = plugins()
            .iter()
            .filter(|p| p.status == PluginStatus::Planned)
            .map(|p| p.app)
            .collect();
        assert_eq!(planned, vec![AppKind::SharePointDesigner]);
    }

    #[test]
    fn app_tool_programs_have_a_prog_id_and_no_document_tools() {
        let with_tools: Vec<AppKind> = plugins()
            .iter()
            .filter(|p| p.status == PluginStatus::AppTools)
            .map(|p| p.app)
            .collect();
        assert_eq!(
            with_tools,
            vec![
                AppKind::Visio,
                AppKind::OneNote,
                AppKind::Publisher,
                AppKind::Outlook,
                AppKind::Access,
                AppKind::Project
            ]
        );
        for p in plugins().iter().filter(|p| p.status == PluginStatus::AppTools) {
            assert!(p.prog_id.is_some(), "{} needs a ProgID", p.display_name);
            assert_eq!(
                p.app.family(),
                None,
                "{} is not a document.* family",
                p.display_name
            );
            assert!(p.app.is_dockable(), "{} should be dockable", p.display_name);
        }
    }

    #[test]
    fn implemented_set_matches_design_11_7() {
        let implemented: Vec<AppKind> = plugins()
            .iter()
            .filter(|p| p.status == PluginStatus::Implemented)
            .map(|p| p.app)
            .collect();
        assert_eq!(
            implemented,
            vec![
                AppKind::Word,
                AppKind::Excel,
                AppKind::PowerPoint,
                AppKind::WpsWriter,
                AppKind::WpsSheets,
                AppKind::WpsPresentation
            ]
        );
    }

    #[test]
    fn not_yet_message_names_the_program() {
        let e = not_yet(AppKind::Visio);
        assert!(
            e.to_string()
                .contains("编辑 Microsoft Visio 需要尚未安装的插件（计划中）")
        );
        match e {
            crate::OfficeError::Unsupported(s) => assert!(s.contains("计划中")),
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn not_yet_falls_back_for_unregistered_kinds() {
        let e = not_yet(AppKind::PdfViewer);
        assert!(e.to_string().contains("PdfViewer"));
    }

    #[test]
    fn implemented_plugins_all_declare_an_object_model_app() {
        for p in plugins() {
            if p.status == PluginStatus::Implemented {
                assert!(
                    p.app.has_object_model(),
                    "{} claims implemented without an object model",
                    p.display_name
                );
            } else {
                assert!(
                    !p.app.has_object_model(),
                    "{} is planned but has_object_model is true",
                    p.display_name
                );
            }
        }
    }
}
