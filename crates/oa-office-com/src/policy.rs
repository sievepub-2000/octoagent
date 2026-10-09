//! Deny-list for the generic object-model call (§14.5). The members known to run code, change
//! security settings, read or write files at a path of the caller's choosing, open dialogs or
//! talk to other processes are refused outright.
//!
//! A deny-list of names is only as complete as the names on it: the object models are large and
//! grow with every Office version. It is one layer; `office.invoke` also asks the user before
//! every call it makes (`Tool::always_confirm`).

use oa_office::{OfficeError, OmCall, OmCallKind};

/// Member names that are never reachable through `office.invoke` (compared case-insensitively,
/// on every path segment and on the final member).
const DENIED: &[&str] = &[
    "vbproject",
    "vbe",
    "run",
    "ontime",
    "onkey",
    "executeexcel4macro",
    "macrooptions",
    "shell",
    "automationsecurity",
    "addins",
    "addins2",
    "comaddins",
    "ddeinitiate",
    "ddeexecute",
    "ddepoke",
    "dderequest",
    "ddeterminate",
    "followhyperlink",
    "sendmail",
    "sendfaxoverinternet",
    "quit",
    "kill",
    "savecopyas",
    "saveas",
    "saveas2",
    "exportasfixedformat",
    "open",
    "openxml",
    "insertfile",
    "openfrom",
    "opentext",
    "addfromfile",
    "registerxll",
    "setoption",
    "fileconverters",
    "wordbasic",
    "macrocontainer",
    "keybindings",
    "customizationcontext",
    "filedialog",
    "getopenfilename",
    "getsavefilename",
    "printout",
    "sendforreview",
    "mailmerge",
    "callbyname",
    "evaluate",
    // Embedded objects start other programs; data connections and links pull in (or send out)
    // data from elsewhere without the user seeing where.
    "oleobjects",
    "addoleobject",
    "addoleobject2",
    "querytables",
    "connections",
    "odbcconnection",
    "oledbconnection",
    "textconnection",
    "webconnection",
    "xmlimport",
    "xmlimportxml",
    "updatelink",
    "changelink",
    "breaklink",
    "openlinks",
    "actionsettings",
    // Anything that opens an interactive dialog or runs a UI command. In a hidden background
    // instance nobody can answer a dialog, and the automation thread blocks until someone does
    // (2026-09-25: a hidden Word sat in "Save As – Web Page" for an hour). Saving goes through
    // `document.save`, which never opens a dialog.
    "dialogs",
    "show",
    "display",
    "executemso",
    "commandbars",
    "webpagepreview",
    "printpreview",
    "save",
    "checkin",
    "checkinwithversion",
    "checkout",
    "post",
    "route",
    "compare",
    "sendfax",
    "presentit",
    "savepreviewpicture",
    // Members that read or write a file at a path the caller chooses. `document.save`,
    // `document.create` and the file tools check such paths against the allowed folders (and the
    // output folder in background mode); office.invoke has no path policy of its own, so these
    // are refused instead.
    "export",
    "exportasfixedformat2",
    "exportasfixedformat3",
    "exportfragment",
    "importfragment",
    "saveasxmldata",
    "savecopyas2",
    "saveasquickstyleset",
    "savecharttemplate",
    "applycharttemplate",
    "insertfromfile",
    "insertdatabase",
    "createvideo",
    "publishslides",
    "addpicture",
    "addpicture2",
    "addmediaobject",
    "addmediaobject2",
    "addmediaobjectfromembedtag",
    "add3dmodel",
    "addolecontrol",
    "pictures",
    "userpicture",
    "usertextured",
    "applytemplate",
    "applytheme",
    "applydocumenttheme",
    "attachedtemplate",
    "copystylesfromtemplate",
    "organizercopy",
    "organizerdelete",
    "organizerrename",
    "transformdocument",
    "openasdocument",
    "createnewdocument",
    "follow",
    "load",
    "linkformat",
    "xmlmaps",
    // The program's collections of open files: `Documents.Add(template)`,
    // `Workbooks.Add(path)` and the like open files, and the agent works on its own document only.
    "documents",
    "workbooks",
    "presentations",
];

/// Members that only touch a file when given a path: Word's `Document.Merge(FileName)` and
/// PowerPoint's `Presentation.Merge(Path)` merge another file in, while Excel's `Range.Merge` and
/// Word's `Cells.Merge` merge cells. Refused when any argument is a string.
const FILE_WITH_A_NAME: &[&str] = &["merge"];

/// Properties that may be read but never written.
const READ_ONLY: &[&str] = &[
    "displayalerts",
    "enableevents",
    "screenupdating",
    "visible",
    "interactive",
];

/// Validate a generic call before it reaches Office. The driver runs it on every `Invoke`, and
/// `office.invoke` runs it before the approval card, so a refused call never asks the user.
pub fn check(call: &OmCall) -> Result<(), OfficeError> {
    let segments = crate::path::parse(&call.path).map_err(OfficeError::InvalidArgument)?;
    for name in segments
        .iter()
        .map(|s| s.name.as_str())
        .chain(std::iter::once(call.member.as_str()))
    {
        let lower = name.to_ascii_lowercase();
        if DENIED.contains(&lower.as_str()) {
            return Err(OfficeError::Blocked(format!(
                "`{name}` is not allowed through office.invoke"
            )));
        }
    }
    for (name, args) in segments
        .iter()
        .map(|s| (s.name.as_str(), s.args.as_slice()))
        .chain(std::iter::once((call.member.as_str(), call.args.as_slice())))
    {
        if FILE_WITH_A_NAME.contains(&name.to_ascii_lowercase().as_str())
            && args.iter().any(serde_json::Value::is_string)
        {
            return Err(OfficeError::Blocked(format!(
                "`{name}` with a file name is not allowed through office.invoke"
            )));
        }
    }
    if call.kind == OmCallKind::Put && READ_ONLY.contains(&call.member.to_ascii_lowercase().as_str()) {
        return Err(OfficeError::Blocked(format!(
            "`{}` cannot be changed through office.invoke",
            call.member
        )));
    }
    // Field codes such as DDEAUTO execute on update: refuse to write them (§14.4).
    for a in &call.args {
        if let Some(s) = a.as_str() {
            let u = s.to_ascii_uppercase();
            // `LINK` and `DATABASE` fields pull in external files; `MACROBUTTON` runs a macro on a
            // double-click. `HYPERLINK` (an everyday link) contains "LINK" but does not start with it.
            let code = u.trim_start_matches(|c: char| c.is_whitespace() || c == '{');
            if u.contains("DDEAUTO")
                || u.contains("DDE ")
                || u.contains("INCLUDETEXT")
                || u.contains("INCLUDEPICTURE")
                || code.starts_with("LINK ")
                || code.starts_with("DATABASE")
                || code.starts_with("MACROBUTTON")
            {
                return Err(OfficeError::Blocked(
                    "field codes that load external content are not allowed".into(),
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(path: &str, member: &str, kind: OmCallKind, args: Vec<serde_json::Value>) -> OmCall {
        OmCall {
            path: path.into(),
            member: member.into(),
            kind,
            args,
        }
    }

    #[test]
    fn nothing_that_opens_a_dialog_gets_through() {
        for (path, member) in [
            ("Application.Dialogs(84)", "Show"),
            ("Application.Dialogs(84)", "Display"),
            ("Application.CommandBars", "ExecuteMso"),
            ("", "WebPagePreview"),
            ("", "PrintPreview"),
            ("", "Save"),
            ("", "SendForReview"),
            ("", "Compare"),
            ("", "CheckIn"),
        ] {
            assert!(
                check(&call(path, member, OmCallKind::Call, vec![])).is_err(),
                "{path}.{member}"
            );
        }
        // Ordinary editing stays available: find/replace and merging cells are everyday calls.
        assert!(
            check(&call(
                "Content.Find",
                "Execute",
                OmCallKind::Call,
                vec![json!("a")]
            ))
            .is_ok()
        );
        assert!(check(&call("Range(\"A1:B1\")", "Merge", OmCallKind::Call, vec![])).is_ok());
        assert!(
            check(&call(
                "Paragraphs(1).Range",
                "InsertAfter",
                OmCallKind::Call,
                vec![json!("x")]
            ))
            .is_ok()
        );
        assert!(check(&call("Range(\"A1\")", "Value", OmCallKind::Put, vec![json!(1)])).is_ok());
    }

    #[test]
    fn macros_and_vba_are_blocked() {
        assert!(check(&call("", "Run", OmCallKind::Call, vec![json!("Macro1")])).is_err());
        assert!(check(&call("VBProject.VBComponents", "Count", OmCallKind::Get, vec![])).is_err());
        assert!(check(&call("Application", "vbe", OmCallKind::Get, vec![])).is_err());
    }

    #[test]
    fn file_and_security_members_are_blocked() {
        assert!(
            check(&call(
                "Documents",
                "Open",
                OmCallKind::Call,
                vec![json!("C:\\x.docm")]
            ))
            .is_err()
        );
        assert!(check(&call("", "SaveAs2", OmCallKind::Call, vec![])).is_err());
        assert!(
            check(&call(
                "Application",
                "AutomationSecurity",
                OmCallKind::Put,
                vec![json!(1)]
            ))
            .is_err()
        );
    }

    #[test]
    fn members_that_read_or_write_a_file_at_a_chosen_path_are_blocked() {
        // office.invoke has no path policy of its own (document.save and the file tools check
        // paths against the allowed folders), so anything that takes a file name is refused.
        for (path, member, kind, args) in [
            (
                "Slides(1)",
                "Export",
                OmCallKind::Call,
                vec![json!("C:\\Windows\\Temp\\x.png"), json!("PNG")],
            ),
            ("", "Export", OmCallKind::Call, vec![json!("C:\\x"), json!("png")]),
            (
                "ChartObjects(1).Chart",
                "Export",
                OmCallKind::Call,
                vec![json!("C:\\x.png")],
            ),
            (
                "",
                "ExportAsFixedFormat2",
                OmCallKind::Call,
                vec![json!("C:\\x.pdf"), json!(17)],
            ),
            (
                "",
                "ExportAsFixedFormat3",
                OmCallKind::Call,
                vec![json!("C:\\x.pdf"), json!(17)],
            ),
            ("", "SaveAsXMLData", OmCallKind::Call, vec![json!("C:\\x.xml")]),
            ("", "SaveCopyAs2", OmCallKind::Call, vec![json!("C:\\x.pptx")]),
            (
                "Content",
                "ExportFragment",
                OmCallKind::Call,
                vec![json!("C:\\x.docx")],
            ),
            (
                "Content",
                "ImportFragment",
                OmCallKind::Call,
                vec![json!("C:\\x.docx")],
            ),
            (
                "Slides",
                "InsertFromFile",
                OmCallKind::Call,
                vec![json!("C:\\x.pptx"), json!(0)],
            ),
            ("", "CreateVideo", OmCallKind::Call, vec![json!("C:\\x.mp4")]),
            (
                "",
                "PublishSlides",
                OmCallKind::Call,
                vec![json!("\\\\server\\lib")],
            ),
            (
                "Slides(1).Shapes",
                "AddPicture",
                OmCallKind::Call,
                vec![json!("C:\\x.png")],
            ),
            (
                "InlineShapes",
                "AddPicture",
                OmCallKind::Call,
                vec![json!("C:\\x.png")],
            ),
            (
                "Slides(1).Shapes",
                "AddMediaObject2",
                OmCallKind::Call,
                vec![json!("C:\\x.mp4")],
            ),
            (
                "ActiveSheet.Pictures",
                "Insert",
                OmCallKind::Call,
                vec![json!("C:\\x.png")],
            ),
            (
                "Slides(1).Shapes(1).Fill",
                "UserPicture",
                OmCallKind::Call,
                vec![json!("C:\\x.png")],
            ),
            ("", "ApplyTemplate", OmCallKind::Call, vec![json!("C:\\x.potx")]),
            ("", "ApplyTheme", OmCallKind::Call, vec![json!("C:\\x.thmx")]),
            (
                "",
                "CopyStylesFromTemplate",
                OmCallKind::Call,
                vec![json!("C:\\x.dotx")],
            ),
            ("", "AttachedTemplate", OmCallKind::Put, vec![json!("C:\\x.dotm")]),
            ("Hyperlinks(1)", "Follow", OmCallKind::Call, vec![]),
            (
                "Theme.ThemeColorScheme",
                "Load",
                OmCallKind::Call,
                vec![json!("C:\\x.xml")],
            ),
            (
                "Application.Documents",
                "Add",
                OmCallKind::Call,
                vec![json!("C:\\x.dotm")],
            ),
            (
                "Application.Workbooks",
                "Add",
                OmCallKind::Call,
                vec![json!("C:\\x.xltm")],
            ),
            ("Application.Presentations", "Count", OmCallKind::Get, vec![]),
            ("", "Merge", OmCallKind::Call, vec![json!("C:\\other.docx")]),
            ("Merge(\"C:\\other.pptx\")", "Count", OmCallKind::Get, vec![]),
        ] {
            let e = check(&call(path, member, kind, args));
            assert!(
                matches!(e, Err(OfficeError::Blocked(_))),
                "{path}.{member}: {e:?}"
            );
        }
        // Merging cells takes no file name and stays available.
        assert!(check(&call("Range(\"A1:B1\")", "Merge", OmCallKind::Call, vec![])).is_ok());
        assert!(
            check(&call(
                "Range(\"A1:B2\")",
                "Merge",
                OmCallKind::Call,
                vec![json!(true)]
            ))
            .is_ok()
        );
        assert!(check(&call("Tables(1).Cell(1,1)", "Merge", OmCallKind::Call, vec![])).is_ok());
    }

    #[test]
    fn dde_field_codes_are_blocked() {
        assert!(
            check(&call(
                "Fields",
                "Add",
                OmCallKind::Call,
                vec![json!("DDEAUTO c:\\\\windows\\\\system32\\\\cmd.exe")]
            ))
            .is_err()
        );
    }

    #[test]
    fn embedded_objects_and_external_links_are_blocked_but_hyperlinks_are_not() {
        assert!(check(&call("Shapes", "AddOLEObject", OmCallKind::Call, vec![])).is_err());
        assert!(check(&call("Sheets(1).QueryTables", "Add", OmCallKind::Call, vec![])).is_err());
        assert!(
            check(&call(
                "Fields",
                "Add",
                OmCallKind::Call,
                vec![json!("MACROBUTTON Run x")]
            ))
            .is_err()
        );
        assert!(
            check(&call(
                "Fields",
                "Add",
                OmCallKind::Call,
                vec![json!("LINK Excel.Sheet.12 c:\\a.xlsx")]
            ))
            .is_err()
        );
        assert!(
            check(&call(
                "Fields",
                "Add",
                OmCallKind::Call,
                vec![json!("HYPERLINK \"https://example.com\"")]
            ))
            .is_ok()
        );
    }

    #[test]
    fn ordinary_calls_pass() {
        assert!(
            check(&call(
                "Paragraphs(3).Range.Font",
                "Bold",
                OmCallKind::Put,
                vec![json!(true)]
            ))
            .is_ok()
        );
        assert!(
            check(&call(
                "ActiveSheet.Range(\"A1:B2\")",
                "Value2",
                OmCallKind::Get,
                vec![]
            ))
            .is_ok()
        );
        assert!(check(&call("", "ScreenUpdating", OmCallKind::Get, vec![])).is_ok());
        assert!(check(&call("", "ScreenUpdating", OmCallKind::Put, vec![json!(false)])).is_err());
    }
}
