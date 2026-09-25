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

use oa_office::{EditOp, OfficeError};

use crate::dispatch::{Arg, Dispatch};
use crate::session::Session;

/// `VBComponentType.vbext_ct_StdModule`: a plain standard VBA module.
const VBEXT_CT_STD_MODULE: i32 = 1;

/// Upper bound on macro arguments. `Application.Run` accepts up to 60 in practice; ten is what a
/// request can state sensibly, and a model that wants more should pack them into one argument.
pub(crate) const MAX_MACRO_ARGS: usize = 10;

/// The Trust Center instruction shown when `VBProject` cannot be read (trust setting off).
pub(crate) const TRUST_CENTER_MESSAGE: &str =
    "需要在 Office 信任中心开启\u{201c}信任对 VBA 工程对象模型的访问\u{201d}\u{2014}\u{2014}这是安全设置，请用户自己打开";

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
    let com_args: Vec<Arg<'_>> = args.iter().map(Arg::Json).collect();
    let result = s
        .application
        .call("Run", &[Arg::Str(name)].into_iter().chain(com_args).collect::<Vec<_>>())?
        .value();
    Ok(describe_return(name, &result))
}

/// Add a standard VBA module holding `code`:
/// `Document.VBProject.VBComponents.Add(vbext_ct_StdModule)`, `.Name = module`,
/// `.CodeModule.AddFromString(code)`.
///
/// Reading `VBProject` is the step that fails when the Trust Center setting is off; that failure
/// is reported as `Blocked` with the user-facing instruction, and nothing else is attempted.
pub(crate) fn add_module(document: &Dispatch, module: &str, code: &str) -> Result<String, OfficeError> {
    let module = module.trim();
    if module.is_empty() {
        return Err(OfficeError::InvalidArgument("a macro module needs a name".into()));
    }
    let vb_project = document
        .obj("VBProject")
        .map_err(|_| OfficeError::Blocked(TRUST_CENTER_MESSAGE.into()))?;
    let components = vb_project.obj("VBComponents")?;
    let added = components
        .call("Add", &[Arg::I32(VBEXT_CT_STD_MODULE)])?
        .object("Add")?;
    // A rejected module name (not a valid VBA identifier, or already taken) is the model's
    // mistake; Office's own error would say "not a valid name" without naming the module.
    added.put("Name", Arg::Str(module)).map_err(|_| {
        OfficeError::InvalidArgument(format!(
            "\u{201c}{module}\u{201d} cannot be a VBA module name (letters, digits and underscores, not starting with a digit, and not already in use)"
        ))
    })?;
    added.obj("CodeModule")?.call("AddFromString", &[Arg::Str(code)])?;
    Ok(format!("added the VBA module \u{201c}{module}\u{201d} ({} lines)", code.lines().count()))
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
    fn macro_ops_are_the_two_the_card_defines() {
        assert!(is_macro_op(&EditOp::RunMacro { name: "Module1.Format".into(), args: vec![] }));
        assert!(is_macro_op(&EditOp::AddMacroModule { module: "M".into(), code: "Sub X(): End Sub".into() }));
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
        assert!(check_run("'Book1.xlsm'!Foo", &[]).is_ok(), "workbook prefixes pass through");
    }

    #[test]
    fn a_return_value_is_reported_and_a_null_is_not() {
        assert_eq!(describe_return("Foo", &serde_json::json!(null)), "ran the macro Foo");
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
        assert!(!TRUST_CENTER_MESSAGE.contains("请 agent 修改"), "the driver must never offer to change it itself");
    }

    #[test]
    fn std_module_is_the_component_type_used() {
        assert_eq!(VBEXT_CT_STD_MODULE, 1, "vbext_ct_StdModule");
    }
}
