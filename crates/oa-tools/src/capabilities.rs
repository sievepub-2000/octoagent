//! `document.capabilities` — the on-demand reference for `document.edit` and `document.read`
//! (D8, callpaths "document.capabilities").
//!
//! The tool schemas the model gets with every request are kept short (only the docked program's
//! operations, one line per field: the prompt budget of small local models). Everything else —
//! the long descriptions, every allowed value, defaults, which program supports what, and valid
//! examples — is generated from one catalog ([`oa_office::catalog`]) and handed out here when the
//! model asks for it, so nothing has to stay in the system prompt.

use std::future::Future;
use std::pin::Pin;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use oa_core::DocKind;
use oa_office::catalog;
use serde::Deserialize;

/// Arguments of `document.capabilities`.
#[derive(Clone, Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CapabilitiesArgs {
    /// Program: word, excel or powerpoint. Left out: the program of the attached document (all
    /// programs when none is attached).
    #[serde(default)]
    pub app: Option<String>,
    /// An edit operation of document.edit, e.g. "create_pivot": its fields and examples.
    #[serde(default)]
    pub op: Option<String>,
    /// A read query of document.read, e.g. "range".
    #[serde(default)]
    pub query: Option<String>,
    /// A target kind, e.g. "paragraphs" or "shape".
    #[serde(default)]
    pub target: Option<String>,
    /// A formatting object: text, paragraph or cell.
    #[serde(default)]
    pub format: Option<String>,
}

/// `document.capabilities`.
pub struct DocumentCapabilities;

/// The program `args.app` names: `Ok(None)` when it is left out.
fn program(args: &CapabilitiesArgs) -> Result<Option<DocKind>, ToolError> {
    match args.app.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        None => Ok(None),
        Some(name) => catalog::program_of(name).map(Some).ok_or_else(|| {
            ToolError::InvalidArgs(format!(
                "app “{name}” is not a document program; use word, excel or powerpoint (Publisher, \
                 Visio, OneNote, Outlook, Access and Project have their own tools, e.g. publisher.read)"
            ))
        }),
    }
}

/// The arguments, checked: they parse, `app` is a document program, and at most one of `op`,
/// `query`, `target` and `format` is given.
fn parse(args: &serde_json::Value) -> Result<(CapabilitiesArgs, Option<DocKind>), ToolError> {
    let a = oa_agent::args::parse::<CapabilitiesArgs>(args.clone())?;
    let kind = program(&a)?;
    let asked: Vec<&str> = [
        (a.op.is_some(), "op"),
        (a.query.is_some(), "query"),
        (a.target.is_some(), "target"),
        (a.format.is_some(), "format"),
    ]
    .iter()
    .filter(|(set, _)| *set)
    .map(|(_, n)| *n)
    .collect();
    if asked.len() > 1 {
        return Err(ToolError::InvalidArgs(format!(
            "give one of op, query, target and format per call (got {})",
            asked.join(" and ")
        )));
    }
    Ok((a, kind))
}

/// The card asked for (or the program's overview).
pub fn answer(args: &CapabilitiesArgs, kind: Option<DocKind>) -> Result<serde_json::Value, ToolError> {
    let name = |s: &Option<String>| s.as_deref().map(str::trim).map(str::to_owned);
    let card = if let Some(op) = name(&args.op) {
        catalog::op_card(&op, kind)
    } else if let Some(q) = name(&args.query) {
        catalog::query_card(&q, kind)
    } else if let Some(t) = name(&args.target) {
        catalog::target_card(&t, kind)
    } else if let Some(f) = name(&args.format) {
        catalog::format_card(&f, kind)
    } else {
        Ok(catalog::overview(kind))
    };
    card.map_err(ToolError::InvalidArgs)
}

impl Tool for DocumentCapabilities {
    fn name(&self) -> &'static str {
        "document.capabilities"
    }

    fn description(&self) -> &'static str {
        "Reference for document.edit and document.read: the operations, targets, read queries and \
         formatting fields each program supports, and for one of them every field's type, unit, \
         allowed values, default and a valid example. Call it before an operation whose fields you \
         are unsure of. Example: {\"app\":\"excel\",\"op\":\"create_pivot\"}"
    }

    fn schema(&self) -> serde_json::Value {
        oa_agent::args::schema_of::<CapabilitiesArgs>()
    }

    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        let (a, kind) = parse(args)?;
        answer(&a, kind).map(drop)
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }

    fn title(&self, args: &serde_json::Value) -> String {
        let a: CapabilitiesArgs = oa_agent::args::decode(args.clone()).unwrap_or_default();
        match a.op.or(a.query).or(a.target).or(a.format) {
            Some(what) => oa_i18n::tf("Looking up how to use {}", &[&what]),
            None => oa_i18n::t("Looking up what the program can do"),
        }
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let (a, asked) = parse(&args)?;
            // Not named: the program the task works on, if any.
            let kind = asked.or_else(|| ctx.doc.get().map(|d| d.kind));
            let data = answer(&a, kind)?;
            Ok(ToolOutput {
                content: serde_json::json!({ "truncated": false, "data": data }).to_string(),
                summary: oa_i18n::t("Looked up"),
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

    fn data(args: serde_json::Value) -> Result<serde_json::Value, ToolError> {
        let (a, kind) = parse(&args)?;
        answer(&a, kind)
    }

    #[test]
    fn an_operation_card_has_fields_programs_and_an_example() {
        let card = data(json!({ "app": "excel", "op": "create_pivot" })).unwrap();
        assert_eq!(card["op"], "create_pivot");
        assert_eq!(card["programs"], json!(["excel"]));
        assert!(card["fields"].as_array().is_some_and(|f| !f.is_empty()));
        let example: oa_office::EditOp = serde_json::from_value(card["examples"][0].clone()).unwrap();
        assert_eq!(example.tag(), "create_pivot");
    }

    #[test]
    fn unknown_names_and_programs_are_refused_with_the_choices() {
        let e = data(json!({ "app": "word", "op": "insert_chart" }))
            .unwrap_err()
            .to_string();
        assert!(e.contains("insert_toc"), "{e}");
        let e = data(json!({ "app": "visio" })).unwrap_err().to_string();
        assert!(e.contains("word, excel or powerpoint"), "{e}");
        let e = data(json!({ "op": "sort", "query": "range" }))
            .unwrap_err()
            .to_string();
        assert!(e.contains("one of op, query, target and format"), "{e}");
        let e = data(json!({ "operation": "sort" })).unwrap_err().to_string();
        assert!(e.contains("unknown field `operation`"), "{e}");
    }

    #[test]
    fn without_a_name_it_lists_what_the_program_can_do() {
        let all = data(json!({ "app": "ppt" })).unwrap();
        assert_eq!(all["program"], "powerpoint");
        let ops: Vec<&str> = all["ops"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["op"].as_str())
            .collect();
        assert!(ops.contains(&"add_animation") && !ops.contains(&"insert_toc"));
        assert!(data(json!({ "format": "paragraph" })).is_ok());
        assert!(data(json!({ "target": "text" })).is_ok());
        assert!(data(json!({ "query": "sheets" })).is_ok());
    }

    #[test]
    fn the_example_of_the_description_passes_the_check() {
        let example = oa_agent::contract::examples_of(DocumentCapabilities.description()).unwrap();
        for e in example {
            DocumentCapabilities.check(&e).unwrap();
        }
    }
}
