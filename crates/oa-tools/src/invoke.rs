//! `office.invoke` — one object-model call on the attached document, for what `document.edit` has
//! no operation for (D8): a property of a chart series, an animation's timing, a list template.
//!
//! The driver side (`OfficeRequest::Invoke`) existed before this tool: it walks the object path
//! from the document and refuses, through the deny-list of `oa_office_com::policy`, anything that
//! can run code, open or save files, open a dialog, talk to other programs or change security
//! settings. This tool exposes it as a last resort:
//! * every call may change the document: [`Risk::EditDoc`], and every call asks the user
//!   ([`Tool::always_confirm`]), whatever the approval policy (but full access) and whatever was
//!   allowed for the conversation before. An object-model call cannot be judged as a class: the
//!   same member with other arguments does something else, so an approval of one call says
//!   nothing about the next. For the same reason `approval_scope` stays `None`: no grant is kept;
//! * `get` included: the driver resolves a get the way VBA does (`DISPATCH_METHOD |
//!   DISPATCH_PROPERTYGET`, on the member and on every segment of the path, so that
//!   `Paragraphs(3)` and Word's `Range(0, 5)` work), so a get that names a method runs it —
//!   `{"path":"Content","member":"Delete","kind":"get"}` empties a Word document. Until the
//!   driver can tell a property from a method (from the type library, as `office.describe`
//!   does), a get is not a read and is confirmed like a put;
//! * the deny-list runs in [`Tool::check`] too (on Windows), so a refused member never reaches the
//!   approval card;
//! * what comes back is document content: untrusted, like `document.read`'s.

use std::future::Future;
use std::pin::Pin;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use oa_office::{OfficeRequest, OfficeResponse, OmCall, OmCallKind};
use serde::Deserialize;

use crate::document::{current, submit};

/// Arguments of `office.invoke`.
#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InvokeArgs {
    /// Object path from the attached document, e.g. "Paragraphs(3).Range.ParagraphFormat" or
    /// "Slides(2).Shapes(\"Title 1\")"; empty = the document itself.
    #[serde(default, alias = "object")]
    pub path: String,
    /// Member of that object to get, put or call, e.g. "KeepWithNext" or "Rotation".
    pub member: String,
    /// get (read a property), put (set a property) or call (run a method).
    pub kind: OmCallKind,
    /// Arguments: the new value for put (exactly one); the method's arguments for call.
    #[serde(default)]
    pub args: Vec<serde_json::Value>,
}

impl InvokeArgs {
    fn call(&self) -> OmCall {
        OmCall {
            path: self.path.trim().to_owned(),
            member: self.member.trim().to_owned(),
            kind: self.kind,
            args: self.args.clone(),
        }
    }
}

/// `office.invoke`.
pub struct OfficeInvoke;

/// The arguments, checked as far as possible without Office: they parse, the member is named, a
/// put has exactly one value, and the deny-list allows the path and the member.
fn parse(args: &serde_json::Value) -> Result<OmCall, ToolError> {
    let a = oa_agent::args::parse::<InvokeArgs>(args.clone())?;
    if a.member.trim().is_empty() {
        return Err(ToolError::InvalidArgs(
            "member is empty; name the property or method (office.describe lists them)".into(),
        ));
    }
    if a.kind == OmCallKind::Put && a.args.len() != 1 {
        return Err(ToolError::InvalidArgs(format!(
            "put takes exactly one value in args (got {})",
            a.args.len()
        )));
    }
    let call = a.call();
    allowed(&call)?;
    Ok(call)
}

/// The deny-list of the driver (§14.5), checked before the approval card.
#[cfg(windows)]
fn allowed(call: &OmCall) -> Result<(), ToolError> {
    oa_office_com::policy::check(call).map_err(oa_agent::args::office_error)
}

/// Off Windows there is no driver to call: the driver checks again anyway.
#[cfg(not(windows))]
fn allowed(_call: &OmCall) -> Result<(), ToolError> {
    Ok(())
}

/// What the call reads or changes, for the step card: `Paragraphs(1).Range.Text`.
fn member_path(args: &serde_json::Value) -> String {
    let path = args
        .get("path")
        .or_else(|| args.get("object"))
        .and_then(serde_json::Value::as_str);
    let member = args
        .get("member")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("?");
    match path.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => format!("{p}.{member}"),
        None => member.to_owned(),
    }
}

/// Whether the call only reads.
fn is_get(args: &serde_json::Value) -> bool {
    args.get("kind").and_then(serde_json::Value::as_str) == Some("get")
}

impl Tool for OfficeInvoke {
    fn name(&self) -> &'static str {
        "office.invoke"
    }

    fn description(&self) -> &'static str {
        "Last resort when document.edit has no operation for a change: get, put or call one member \
         of the attached document's object model. Prefer document.edit (and document.read for \
         reading); look the member up with office.describe first. Every call asks the user; \
         files, macros and dialogs are blocked. Example: {\"path\":\
         \"Paragraphs(1).Range.ParagraphFormat\",\"member\":\"KeepWithNext\",\"kind\":\"put\",\
         \"args\":[true]}"
    }

    fn schema(&self) -> serde_json::Value {
        oa_agent::args::schema_of::<InvokeArgs>()
    }

    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        parse(args).map(drop)
    }

    fn apps(&self) -> AppMask {
        AppMask::WORD.or(AppMask::EXCEL).or(AppMask::PPT)
    }

    /// A get too: the driver runs a method named in a get (see the module docs).
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::EditDoc
    }

    fn always_confirm(&self, _args: &serde_json::Value) -> bool {
        true
    }

    fn untrusted(&self) -> bool {
        true
    }

    fn title(&self, args: &serde_json::Value) -> String {
        let what = member_path(args);
        if is_get(args) {
            oa_i18n::tf("Reading {} from the object model", &[&what])
        } else {
            oa_i18n::tf("Object-model call: {}", &[&what])
        }
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let call = parse(&args)?;
            let doc = current(ctx)?;
            let kind = call.kind;
            let reply = submit(
                ctx,
                OfficeRequest::Invoke {
                    session: doc.session,
                    call,
                },
            )
            .await?;
            let OfficeResponse::Invoked(value) = reply else {
                return Err(ToolError::Fatal("unexpected reply from the Office driver".into()));
            };
            let changed = kind != OmCallKind::Get;
            Ok(ToolOutput {
                content: serde_json::json!({ "ok": true, "value": value, "changed": changed }).to_string(),
                summary: if changed {
                    oa_i18n::t("Changed through the object model")
                } else {
                    oa_i18n::t("Read")
                },
                undo: None,
                snapshot: None,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_call_asks_every_time_gets_included() {
        let get = json!({ "path": "Paragraphs(1).Range", "member": "Text", "kind": "get" });
        let put =
            json!({ "path": "Paragraphs(1).Range.Font", "member": "Bold", "kind": "put", "args": [true] });
        let call = json!({ "path": "Content.Find", "member": "Execute", "kind": "call", "args": ["x"] });
        // The driver resolves a get as VBA does (method or property), so a get naming a method
        // runs it: as the member, or as a segment of the path.
        let get_method = json!({ "path": "Content", "member": "Delete", "kind": "get" });
        let get_through_method =
            json!({ "path": "Paragraphs(1).Range.Delete", "member": "Text", "kind": "get" });
        for any in [&get, &put, &call, &get_method, &get_through_method] {
            OfficeInvoke.check(any).unwrap();
            assert_eq!(OfficeInvoke.risk(any), Risk::EditDoc, "{any}");
            assert!(OfficeInvoke.always_confirm(any), "{any}");
            assert_eq!(OfficeInvoke.approval_scope(any), None, "no grant is kept");
        }
        assert!(OfficeInvoke.untrusted());
    }

    #[test]
    fn malformed_calls_are_refused_before_any_approval() {
        let e = OfficeInvoke
            .check(&json!({ "path": "", "member": "Bold", "kind": "put" }))
            .unwrap_err()
            .to_string();
        assert!(e.contains("exactly one value"), "{e}");
        let e = OfficeInvoke
            .check(&json!({ "member": "Bold", "kind": "set", "args": [1] }))
            .unwrap_err()
            .to_string();
        assert!(e.contains("unknown variant `set`"), "{e}");
        assert!(
            OfficeInvoke
                .check(&json!({ "member": " ", "kind": "get" }))
                .is_err()
        );
        assert!(
            OfficeInvoke
                .check(&json!({ "member": "Text", "kind": "get", "target": 1 }))
                .is_err(),
            "unknown fields are refused"
        );
        // `object`, as office.describe calls it, names the path too.
        OfficeInvoke
            .check(&json!({ "object": "Slides(1)", "member": "Name", "kind": "get" }))
            .unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn the_deny_list_refuses_code_files_and_dialogs_before_the_approval() {
        for (path, member, kind) in [
            ("VBProject.VBComponents", "Count", "get"),
            ("", "Run", "call"),
            ("Application", "Shell", "call"),
            ("", "SaveAs2", "call"),
            ("Application.Dialogs(84)", "Show", "call"),
            ("Shapes", "AddOLEObject", "call"),
            ("", "ScreenUpdating", "put"),
        ] {
            let args = json!({ "path": path, "member": member, "kind": kind, "args": [false] });
            let e = OfficeInvoke.check(&args).unwrap_err();
            assert!(matches!(e, ToolError::Fatal(_)), "{path}.{member}: {e:?}");
        }
        let field = json!({ "path": "Fields", "member": "Add", "kind": "call", "args": ["DDEAUTO cmd"] });
        assert!(OfficeInvoke.check(&field).is_err());
        let fine = json!({ "path": "Slides(2).Shapes(\"Title 1\")", "member": "Rotation", "kind": "put", "args": [15] });
        OfficeInvoke.check(&fine).unwrap();
    }

    #[test]
    fn the_title_names_the_member() {
        let t = OfficeInvoke.title(&json!({ "path": "Slides(1)", "member": "Name", "kind": "get" }));
        assert!(t.contains("Slides(1).Name"), "{t}");
    }
}
