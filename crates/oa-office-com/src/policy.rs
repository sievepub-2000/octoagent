//! Deny-list for the generic object-model call (§14.5). Anything that can run code, change
//! security settings, open arbitrary files or talk to other processes is refused outright.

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
];

/// Properties that may be read but never written.
const READ_ONLY: &[&str] = &[
    "displayalerts",
    "enableevents",
    "screenupdating",
    "visible",
    "interactive",
];

/// Validate a generic call before it reaches Office.
pub(crate) fn check(call: &OmCall) -> Result<(), OfficeError> {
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
