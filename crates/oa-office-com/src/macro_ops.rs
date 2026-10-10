//! Macro operations shared by Word, Excel and PowerPoint.
//!
//! Macros are the one thing the generic `office.invoke` path refuses outright (see
//! [`crate::policy`]: `Run` and `VBProject` sit on its deny-list). These two operations are the
//! *explicit* route the task card defines: the model asks for a macro by name, the op is marked
//! destructive so the user always sees an approval card, and only then does the driver call
//! `Application.Run` / touch `VBProject`. The deny-list therefore stays exactly as it is — it
//! guards the untyped path, not these two.
//!
//! `AddMacroModule` needs the user's own "Trust access to the VBA project object model" setting.
//! When that is off, Office raises a COM error on `VBProject`; we answer with
//! [`OfficeError::Blocked`] telling the user to turn it on in the Trust Center. We never touch the
//! `AccessVBOM` registry value: flipping a security setting from automation is exactly what this
//! driver exists not to do.

use oa_core::DocKind;
use oa_office::{EditOp, OfficeError};

use crate::dispatch::{Arg, Dispatch};
use crate::session::Session;

/// `VBComponentType.vbext_ct_StdModule`: a plain standard VBA module.
const VBEXT_CT_STD_MODULE: i32 = 1;

/// Upper bound on macro arguments. `Application.Run` accepts up to 60 in practice; ten is what a
/// request can state sensibly, and a model that wants more should pack them into one argument.
pub(crate) const MAX_MACRO_ARGS: usize = 10;

/// The Trust Center instruction shown when `VBProject` cannot be read (trust setting off).
pub(crate) const TRUST_CENTER_MESSAGE: &str = "需要在 Office 信任中心开启\u{201c}信任对 VBA 工程对象模型的访问\u{201d}\u{2014}\u{2014}这是安全设置，请用户自己打开";

/// What the model is told besides [`TRUST_CENTER_MESSAGE`]: the route that needs no VBA.
pub(crate) const NO_VBA_ROUTE: &str = "nothing was changed. Without VBA, do the same with document.edit operations, loop over them in script.run, or set one object-model property with office.invoke";

/// [`NO_VBA_ROUTE`] with the operations of `kind` that most often replace a macro.
pub(crate) fn no_vba_route(kind: DocKind) -> String {
    let ops = match kind {
        DocKind::Excel => {
            "write_range, set_formula, statistics, create_pivot, create_chart, conditional_format"
        }
        DocKind::Word => "write_text, find_replace, format_text, format_paragraph, insert_table",
        DocKind::PowerPoint => "add_slide, write_text, add_text_box, add_shape, insert_image, set_transition",
    };
    NO_VBA_ROUTE.replacen(
        "document.edit operations",
        &format!("document.edit operations ({ops})"),
        1,
    )
}

/// The message of a macro Excel refuses to run. Excel says the same for a macro that is not there
/// and for macros that are disabled for the file, so the message names both.
pub(crate) const MACROS_DISABLED_MESSAGE: &str = "找不到这个宏，或宏被禁用：请确认宏名（模块名.过程名）存在于这个文档中；宏被禁用时请用户在信任中心启用宏，或在文档的消息栏中点击\u{201c}启用内容\u{201d}。不用宏也可以：用 document.edit 的操作，或在 script.run 里循环调用它们";

/// Validate a macro call before it reaches Office: a name, and at most [`MAX_MACRO_ARGS`] arguments.
///
/// Excel macro names may carry a workbook prefix (`'Book1.xlsm'!Macro`); the name is passed
/// through verbatim because Excel resolves the prefix itself, so validation only trims it.
pub(crate) fn check_run(name: &str, args: &[serde_json::Value]) -> Result<(), OfficeError> {
    if name.trim().is_empty() {
        return Err(OfficeError::InvalidArgument("a macro needs a name".into()));
    }
    if args.len() > MAX_MACRO_ARGS {
        return Err(OfficeError::InvalidArgument(format!(
            "a macro call takes at most {MAX_MACRO_ARGS} arguments; this one has {}",
            args.len()
        )));
    }
    Ok(())
}

/// `Application.Run(Name, args…)`. The return value, if the macro hands one back, is rendered
/// into the affected description so the model and the step card can read it.
pub(crate) fn run(s: &Session, name: &str, args: &[serde_json::Value]) -> Result<String, OfficeError> {
    check_run(name, args)?;
    let name = name.trim();
    // Excel: an unqualified name runs the macro of the agent's own workbook, not one of the same
    // name in another workbook the user has open.
    let qualified = match s.kind {
        oa_core::DocKind::Excel => qualify(name, &s.document.string("Name").unwrap_or_default()),
        _ => name.to_owned(),
    };
    let com_args: Vec<Arg<'_>> = args.iter().map(Arg::Json).collect();
    let result = s
        .application
        .call(
            "Run",
            &[Arg::Str(&qualified)]
                .into_iter()
                .chain(com_args)
                .collect::<Vec<_>>(),
        )
        .map_err(|e| match &e {
            // Retryable, not Fatal: a wrong macro name is the model's to fix, and without macros
            // the work still has a route (document.edit, script.run).
            OfficeError::Com(m) if disabled(m) => OfficeError::Unsupported(MACROS_DISABLED_MESSAGE.into()),
            _ => e,
        })?
        .value();
    Ok(describe_return(name, &result))
}

/// `'Book 1.xlsm'!Module1.Report` for `Module1.Report` (apostrophes doubled); a name that names
/// its workbook already is kept.
pub(crate) fn qualify(name: &str, workbook: &str) -> String {
    if name.contains('!') || workbook.is_empty() {
        return name.to_owned();
    }
    format!("'{}'!{name}", workbook.replace('\'', "''"))
}

/// Excel's words for "macros are disabled" / "the macro may not be available".
fn disabled(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("may not be available")
        || m.contains("macros may be disabled")
        || m.contains("宏可能")
        || m.contains("禁用")
}

/// Add a standard VBA module holding `code`:
/// `Document.VBProject.VBComponents.Add(vbext_ct_StdModule)`, `.Name = module`,
/// `.CodeModule.AddFromString(code)`.
///
/// Reading `VBProject` is the step that fails when the Trust Center setting is off; that failure
/// is reported as `Blocked` with the user-facing instruction, and nothing else is attempted.
pub(crate) fn add_module(
    document: &Dispatch,
    kind: DocKind,
    module: &str,
    code: &str,
    replace: bool,
) -> Result<String, OfficeError> {
    let module = module.trim();
    if module.is_empty() {
        return Err(OfficeError::InvalidArgument("a macro module needs a name".into()));
    }
    if let Some(problem) = structure_problem(code) {
        return Err(OfficeError::InvalidArgument(format!(
            "the macro code would not compile: {problem}. In the visible Office this opens the VBA editor with \
             an error box and the task waits for someone to close it"
        )));
    }
    if let Some(call) = interactive_call(code) {
        return Err(OfficeError::InvalidArgument(format!(
            "the macro code uses {call}, which opens a box nobody answers during automation — Office then \
             waits forever and the task hangs. Remove it: return the result from a Function, or write it \
             into the document; the result is reported in the chat"
        )));
    }
    // The trust check comes first and changes nothing: with the setting off, reading
    // `VBProject` (or its components) fails, and the call is refused before anything is added.
    let components = document
        .obj("VBProject")
        .and_then(|p| p.obj("VBComponents"))
        .map_err(|_| OfficeError::Blocked(format!("{TRUST_CENTER_MESSAGE}; {}", no_vba_route(kind))))?;
    // `ActiveDocument` / `ActiveWorkbook` are whatever the user activated last — maybe another
    // file they opened while the agent works. The module lives in the agent's own document, so
    // `ThisDocument` / `ThisWorkbook` always mean that one.
    let code = bind_to_own_document(code);
    let existing = components
        .call("Item", &[Arg::Str(module)])
        .and_then(|o| o.object("Item"))
        .ok();
    if let Some(existing) = existing {
        if !replace {
            return Err(OfficeError::InvalidArgument(format!(
                "there is a VBA module \u{201c}{module}\u{201d} already; give replace true to replace its code, or another name"
            )));
        }
        let code_module = existing.obj("CodeModule")?;
        let lines = code_module.int("CountOfLines").unwrap_or(0);
        if lines > 0 {
            code_module.call(
                "DeleteLines",
                &[Arg::I32(1), Arg::I32(i32::try_from(lines).unwrap_or(i32::MAX))],
            )?;
        }
        code_module.call("AddFromString", &[Arg::Str(&code)])?;
        return Ok(format!(
            "replaced the code of the VBA module \u{201c}{module}\u{201d} ({} lines)",
            code.lines().count()
        ));
    }
    let added = components
        .call("Add", &[Arg::I32(VBEXT_CT_STD_MODULE)])?
        .object("Add")?;
    // A rejected module name (not a valid VBA identifier) is the model's mistake; Office's own
    // error would say "not a valid name" without naming the module. The empty module goes again,
    // so nothing is left half-done.
    if added.put("Name", Arg::Str(module)).is_err() {
        let _ = components.call("Remove", &[Arg::Obj(&added)]);
        return Err(OfficeError::InvalidArgument(format!(
            "\u{201c}{module}\u{201d} cannot be a VBA module name (letters, digits and underscores, not starting with a digit)"
        )));
    }
    if let Err(e) = added
        .obj("CodeModule")
        .and_then(|m| m.call("AddFromString", &[Arg::Str(&code)]))
    {
        let _ = components.call("Remove", &[Arg::Obj(&added)]);
        return Err(e);
    }
    Ok(format!(
        "added the VBA module \u{201c}{module}\u{201d} ({} lines)",
        code.lines().count()
    ))
}

/// Compile errors that can be seen without VBA itself (2026-09-26: a Sub assigned a result to its
/// own name — "Function or variable expected" — and every run stopped in the VBA editor).
fn structure_problem(code: &str) -> Option<String> {
    let mut open: Vec<(&'static str, String)> = Vec::new(); // (kind, name)
    for raw in code.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('\'') {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let words: Vec<&str> = lower.split_whitespace().collect();
        // Strip leading modifiers ("public", "private", "static", "friend").
        let mut i = 0;
        while i < words.len() && matches!(words[i], "public" | "private" | "static" | "friend") {
            i += 1;
        }
        match words.get(i).copied() {
            Some("sub") | Some("function") if !lower.starts_with("exit ") => {
                let kind = if words[i] == "sub" { "Sub" } else { "Function" };
                let name = line
                    .split_whitespace()
                    .nth(i + 1)
                    .unwrap_or("")
                    .split('(')
                    .next()
                    .unwrap_or("")
                    .to_owned();
                open.push((kind, name));
                continue;
            }
            _ => {}
        }
        if lower.starts_with("end sub") || lower.starts_with("end function") {
            let want = if lower.starts_with("end sub") {
                "Sub"
            } else {
                "Function"
            };
            match open.pop() {
                Some((kind, _)) if kind == want => {}
                Some((kind, name)) => return Some(format!("{kind} {name} is closed with End {want}")),
                None => return Some(format!("End {want} without a matching {want}")),
            }
            continue;
        }
        // Assigning to the enclosing Sub's own name: only a Function can return a value.
        if let Some(("Sub", name)) = open.last().map(|(k, n)| (*k, n.as_str())) {
            let target = line.split('=').next().unwrap_or("").trim();
            if line.contains('=') && !name.is_empty() && target.eq_ignore_ascii_case(name) {
                return Some(format!(
                    "Sub {name} assigns a value to its own name, but a Sub cannot return a value — declare it \
                     `Public Function {name}() As String` … `End Function`"
                ));
            }
        }
    }
    open.pop()
        .map(|(kind, name)| format!("{kind} {name} has no End {kind}"))
}

/// Rewrite `ActiveDocument` → `ThisDocument` and `ActiveWorkbook` → `ThisWorkbook` (whole words,
/// outside string literals and comments), so a macro works on the document it was added to.
fn bind_to_own_document(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    for (n, line) in code.split('\n').enumerate() {
        if n > 0 {
            out.push('\n');
        }
        let mut in_str = false;
        let mut i = 0;
        let bytes = line.as_bytes();
        while i < line.len() {
            let c = bytes[i];
            if c == b'"' {
                in_str = !in_str;
            }
            if !in_str && c == b'\'' {
                out.push_str(&line[i..]); // comment: copied as is
                break;
            }
            let rest = &line[i..];
            let word_start = i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] == b'.');
            let mut replaced = false;
            if !in_str && word_start {
                for (from, to) in [
                    ("activedocument", "ThisDocument"),
                    ("activeworkbook", "ThisWorkbook"),
                ] {
                    // Compared as bytes: slicing the str here panics when a Chinese character straddles the
                    // cut (`x = 报告活动…`).
                    if rest.len() >= from.len()
                        && rest.as_bytes()[..from.len()].eq_ignore_ascii_case(from.as_bytes())
                    {
                        let after = rest.as_bytes().get(from.len()).copied();
                        if after.is_none_or(|a| !(a.is_ascii_alphanumeric() || a == b'_')) {
                            out.push_str(to);
                            i += from.len();
                            replaced = true;
                            break;
                        }
                    }
                }
            }
            if !replaced {
                let ch = rest.chars().next().unwrap_or(' ');
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

/// The first interactive VBA call in `code` (outside comments), if any. MsgBox / InputBox wait
/// for a click inside `Application.Run`, so the agent blocked until someone noticed the box
/// (2026-09-26: a macro ended with MsgBox and the task sat for 15 minutes).
fn interactive_call(code: &str) -> Option<&'static str> {
    for line in code.lines() {
        let line = line.trim_start();
        if line.starts_with('\'') || line.to_ascii_lowercase().starts_with("rem ") {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        // Ignore string literals so "call MsgBox" inside quotes does not count.
        let mut outside = String::with_capacity(lower.len());
        let mut in_str = false;
        for c in lower.chars() {
            if c == '"' {
                in_str = !in_str;
            } else if !in_str {
                outside.push(c);
            }
        }
        for (needle, name) in [
            ("msgbox", "MsgBox"),
            ("inputbox", "InputBox"),
            ("dialogs(", "Application.Dialogs"),
        ] {
            if let Some(i) = outside.find(needle) {
                let before = outside[..i].chars().next_back();
                if before.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_')) {
                    return Some(name);
                }
            }
        }
    }
    None
}

/// Render a macro's return value for the step card / model feedback.
fn describe_return(name: &str, value: &serde_json::Value) -> String {
    if value.is_null() {
        return format!("ran the macro {name}");
    }
    format!("ran the macro {name}, which returned {value}")
}

/// Whether an operation runs or writes VBA code, and therefore always needs the user's approval.
pub(crate) fn is_macro_op(op: &EditOp) -> bool {
    matches!(op, EditOp::RunMacro { .. } | EditOp::AddMacroModule { .. })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_to_the_own_document_survives_chinese_text() {
        let code = "Sub A()
  x = \"报告\" & 季度报告汇总表格 & ActiveDocument.Name
End Sub";
        let out = bind_to_own_document(code);
        assert!(
            out.contains("ThisDocument.Name") && out.contains("季度报告汇总表格"),
            "{out}"
        );
    }

    #[test]
    fn macro_ops_are_the_two_the_card_defines() {
        assert!(is_macro_op(&EditOp::RunMacro {
            name: "Module1.Format".into(),
            args: vec![]
        }));
        assert!(is_macro_op(&EditOp::AddMacroModule {
            module: "M".into(),
            code: "Sub X(): End Sub".into(),
            replace: false,
        }));
    }

    #[test]
    fn macros_are_bound_to_their_own_document() {
        let code = "Set d = ActiveDocument\nFor Each p In activedocument.Paragraphs\nx = \"ActiveDocument\" ' ActiveDocument\nSet b = ActiveWorkbook\nmyActiveDocumentCount = 1";
        let out = bind_to_own_document(code);
        assert_eq!(
            out,
            "Set d = ThisDocument\nFor Each p In ThisDocument.Paragraphs\nx = \"ActiveDocument\" ' ActiveDocument\nSet b = ThisWorkbook\nmyActiveDocumentCount = 1"
        );
    }

    #[test]
    fn compile_errors_visible_in_the_text_are_found() {
        let sub_returns =
            "Public Sub FormatReport()\n  Dim n As Long\n  FormatReport = n & \" done\"\nEnd Sub";
        assert!(structure_problem(sub_returns).is_some_and(|p| p.contains("Function FormatReport")));
        assert!(structure_problem("Sub A()\n  x = 1\n").is_some_and(|p| p.contains("no End Sub")));
        assert!(structure_problem("Function F()\nEnd Sub").is_some());
        let ok = "Option Explicit\nPublic Function FormatReport() As String\n  Dim n As Long\n  If n = 0 Then Exit Function\n  FormatReport = n & \" 段\"\nEnd Function\nSub Helper()\n  Dim x As Long: x = 2\nEnd Sub";
        assert_eq!(structure_problem(ok), None);
    }

    #[test]
    fn macros_that_open_boxes_are_found() {
        assert_eq!(
            interactive_call("Sub A()\n  MsgBox \"done\"\nEnd Sub"),
            Some("MsgBox")
        );
        assert_eq!(interactive_call("x = InputBox(\"n?\")"), Some("InputBox"));
        assert_eq!(
            interactive_call("Application.Dialogs(wdDialogFileOpen).Show"),
            Some("Application.Dialogs")
        );
        assert_eq!(
            interactive_call("' MsgBox in a comment\nr = \"MsgBox in a string\""),
            None
        );
        assert_eq!(
            interactive_call("Sub ShowMsgBoxLike(): myMsgBoxCount = 1: End Sub"),
            None
        );
        assert_eq!(
            interactive_call("Function F() As Long: F = 34: End Function"),
            None
        );
        assert!(!is_macro_op(&EditOp::WriteText {
            target: oa_office::Target::Document,
            at: oa_office::InsertAt::End,
            text: "x".into(),
            style: None,
            format: None,
        }));
    }

    #[test]
    fn argument_limit_is_ten() {
        assert_eq!(MAX_MACRO_ARGS, 10, "the card promises ten");
        assert!(check_run("Foo", &vec![serde_json::json!(1); MAX_MACRO_ARGS]).is_ok());
        let too_many = vec![serde_json::json!(1); MAX_MACRO_ARGS + 1];
        match check_run("Foo", &too_many) {
            Err(OfficeError::InvalidArgument(m)) => {
                assert!(m.contains("at most 10"), "{m}");
                assert!(m.contains("11"), "{m}");
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_macro_name_is_rejected() {
        assert!(check_run("  ", &[]).is_err());
        assert!(
            check_run("'Book1.xlsm'!Foo", &[]).is_ok(),
            "workbook prefixes pass through"
        );
    }

    #[test]
    fn a_return_value_is_reported_and_a_null_is_not() {
        assert_eq!(
            describe_return("Foo", &serde_json::json!(null)),
            "ran the macro Foo"
        );
        let with = describe_return("Foo", &serde_json::json!(42));
        assert!(with.contains("ran the macro Foo"), "{with}");
        assert!(with.contains("42"), "{with}");
    }

    #[test]
    fn the_blocked_message_is_the_trust_center_instruction() {
        // The wording the user has to follow, asserted here so a future edit cannot quietly drop
        // the instruction or turn it into an automated registry fix.
        assert!(TRUST_CENTER_MESSAGE.contains("信任中心"));
        assert!(TRUST_CENTER_MESSAGE.contains("信任对 VBA 工程对象模型的访问"));
        assert!(TRUST_CENTER_MESSAGE.contains("请用户自己打开"));
        assert!(
            !TRUST_CENTER_MESSAGE.contains("请 agent 修改"),
            "the driver must never offer to change it itself"
        );
    }

    #[test]
    fn excel_macro_names_are_qualified_with_the_agent_s_workbook() {
        assert_eq!(
            qualify("Module1.Report", "销售.xlsm"),
            "'销售.xlsm'!Module1.Report"
        );
        assert_eq!(qualify("Report", "O'Neil.xlsm"), "'O''Neil.xlsm'!Report");
        assert_eq!(
            qualify("'Other.xlsm'!Report", "销售.xlsm"),
            "'Other.xlsm'!Report",
            "a name that names its workbook is kept"
        );
        assert_eq!(qualify("Report", ""), "Report");
        assert!(disabled(
            "Cannot run the macro 'X'. The macro may not be available in this workbook or all macros may be disabled."
        ));
        assert!(!disabled("Type mismatch"));
        assert!(NO_VBA_ROUTE.contains("script.run") && NO_VBA_ROUTE.contains("nothing was changed"));
        assert!(MACROS_DISABLED_MESSAGE.contains("启用"));
    }

    #[test]
    fn the_no_vba_route_names_operations_of_the_program_that_refused() {
        for kind in [DocKind::Word, DocKind::Excel, DocKind::PowerPoint] {
            let route = no_vba_route(kind);
            assert!(
                route.contains("nothing was changed") && route.contains("script.run"),
                "{route}"
            );
            let named = route
                .split_once('(')
                .and_then(|(_, rest)| rest.split_once(')'))
                .map(|(ops, _)| ops)
                .unwrap_or_else(|| panic!("{kind:?}: {route}"));
            let carried = oa_office::catalog::ops_for(Some(kind));
            for op in named.split(", ") {
                assert!(carried.contains(&op), "{kind:?} cannot do {op}");
            }
        }
        // Word is never sent to Excel's cell operations.
        assert!(!no_vba_route(DocKind::Word).contains("write_range"));
    }

    #[test]
    fn std_module_is_the_component_type_used() {
        assert_eq!(VBEXT_CT_STD_MODULE, 1, "vbext_ct_StdModule");
    }
}
