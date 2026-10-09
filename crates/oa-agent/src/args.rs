//! The argument toolkit every tool shares (D10): one way to describe arguments to the model
//! ([`schema_of`]), one way to read them back ([`decode`], [`parse`]) and one mapping of driver
//! errors onto what the agent may do about them ([`office_error`]).
//!
//! Before this module the same three helpers existed in about a dozen copies, two of which fell
//! back to a `null` schema, and the document tools and the program tools (`publisher.*`,
//! `visio.*`, …) mapped the same `OfficeError` differently (a hung Office was fatal on one path
//! and retryable on the other).
//!
//! * [`schema_of`] normalizes what schemars generates: no `$schema` or root `title` (noise in
//!   every request), and always an object schema, even when generation fails.
//! * [`parse`] reads strictly first and only then retries with nested objects that a model sent
//!   as JSON strings decoded ([`unstringify`]); the error names the place in the arguments where
//!   it was found (`at ops[1]`), so a model fixes the right field.
//! * [`compact_schema`] is the terse form of a schema for the per-request tool list: first
//!   paragraphs of the descriptions only, no examples, no redundant `null` alternatives.

use oa_office::OfficeError;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::ToolError;

/// The JSON Schema of an arguments type, normalized for the model: no `$schema`, no root
/// `title`, and always `{"type":"object","properties":{…}}` at the root (a generation that
/// fails yields an empty object schema instead of `null`).
pub fn schema_of<T: schemars::JsonSchema>() -> Value {
    normalize_schema(serde_json::to_value(schemars::schema_for!(T)).unwrap_or(Value::Null))
}

/// [`schema_of`]'s normalization of an existing schema.
pub fn normalize_schema(schema: Value) -> Value {
    let mut map = match schema {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    map.remove("$schema");
    map.remove("title");
    let is_object = map.get("type").and_then(Value::as_str) == Some("object");
    if !is_object {
        map.insert("type".into(), Value::String("object".into()));
    }
    map.entry("properties")
        .or_insert_with(|| Value::Object(Map::new()));
    Value::Object(map)
}

/// Deserialize tool arguments, tolerating one habit of real models: sending a nested object or
/// array as a JSON-encoded *string* (`"query": "{\"query\": \"summary\"}"`; measured with qwen38
/// on 2026-09-25). Strict parsing is tried first; only if it fails are such strings decoded and
/// the parse retried. The error is the strict parse's. `risk`, `title` and `run` all read through
/// here, so the risk of a call is judged on exactly what will run.
pub fn decode<T: DeserializeOwned>(args: Value) -> Result<T, serde_json::Error> {
    match serde_json::from_value::<T>(args.clone()) {
        Ok(v) => Ok(v),
        Err(first) => serde_json::from_value::<T>(unstringify(args)).map_err(|_| first),
    }
}

/// [`decode`] with the error as [`ToolError::InvalidArgs`]: serde's message ("unknown field `x`,
/// expected one of …", "missing field `y`") and, when it can be found, where in the arguments it
/// was raised (`at ops[1]`).
pub fn parse<T: DeserializeOwned>(args: Value) -> Result<T, ToolError> {
    match serde_json::from_value::<T>(args.clone()) {
        Ok(v) => Ok(v),
        Err(first) => match serde_json::from_value::<T>(unstringify(args.clone())) {
            Ok(v) => Ok(v),
            Err(_) => Err(ToolError::InvalidArgs(describe_error::<T>(&args, &first))),
        },
    }
}

/// Whether `args` parse as `T` ([`parse`]'s error otherwise): the body of most tools'
/// [`crate::Tool::check`].
pub fn check_as<T: DeserializeOwned>(args: &serde_json::Value) -> Result<(), ToolError> {
    parse::<T>(args.clone()).map(drop)
}

/// Replace string values that hold a JSON object or array with the decoded value, recursively.
/// Text that merely looks like JSON but does not parse stays text.
pub fn unstringify(v: Value) -> Value {
    match v {
        Value::String(s) => {
            let t = s.trim();
            if (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']')) {
                match serde_json::from_str::<Value>(t) {
                    Ok(inner @ (Value::Object(_) | Value::Array(_))) => unstringify(inner),
                    _ => Value::String(s),
                }
            } else {
                Value::String(s)
            }
        }
        Value::Array(a) => Value::Array(a.into_iter().map(unstringify).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, unstringify(v))).collect()),
        other => other,
    }
}

/// serde's message for `error`, followed by where in `args` it was raised when that can be told.
fn describe_error<T: DeserializeOwned>(args: &Value, error: &serde_json::Error) -> String {
    let message = error.to_string();
    match error_path::<T>(args) {
        Some(path) if !path.is_empty() => format!("{message} (at {path})"),
        _ => message,
    }
}

/// Where parsing `args` as `T` fails, as a path like `ops[1].target`.
///
/// `serde_json::from_value` reports no position, so the arguments are printed one value per line
/// and parsed again from that text, whose errors carry a line and column; the path is then read
/// off the text up to that place. Errors inside internally tagged enums (`EditOp`, `Target`,
/// `ReadQuery`) are raised when the whole object has been read, so they point at the object (the
/// operation), not at its field: the message itself names the field.
fn error_path<T: DeserializeOwned>(args: &Value) -> Option<String> {
    let text = serde_json::to_string_pretty(args).ok()?;
    let error = serde_json::from_str::<T>(&text).err()?;
    if error.line() == 0 {
        return None;
    }
    let mut offset = 0usize;
    for (i, line) in text.split('\n').enumerate() {
        if i + 1 == error.line() {
            offset += error.column().min(line.len());
            break;
        }
        offset += line.len() + 1;
    }
    Some(path_at(&text, offset.min(text.len())))
}

/// One level of [`path_at`]'s walk.
enum Frame {
    /// Inside an object: the key whose value is being read, if any.
    Object {
        key: Option<String>,
        expecting_key: bool,
    },
    /// Inside an array: the index of the element being read, and whether it has started.
    Array { index: usize, started: bool },
}

/// The path the frames of `stack` stand for (`ops[1].format`).
fn render(stack: &[Frame]) -> String {
    let mut path = String::new();
    for frame in stack {
        match frame {
            Frame::Object { key: Some(k), .. } => {
                if !path.is_empty() {
                    path.push('.');
                }
                path.push_str(k);
            }
            Frame::Object { key: None, .. } => {}
            Frame::Array { index, started } => {
                if *started {
                    path.push_str(&format!("[{index}]"));
                }
            }
        }
    }
    path
}

/// The path of the value being read at byte `end` of the JSON `text`.
///
/// serde reports an object it rejected as a whole (a missing field, an internally tagged enum)
/// once it has read the closing bracket, and a sequence finishes reading its separator or its
/// closing bracket before passing the error on. So a walk that ends right after a closing bracket
/// names the container just closed (for an array, its last element), and one that ends between
/// two elements of an array names the element before the separator.
fn path_at(text: &str, end: usize) -> String {
    let bytes = text.as_bytes();
    let mut stack: Vec<Frame> = Vec::new();
    // The container closed last, while nothing but blanks followed it.
    let mut just_closed: Option<String> = None;
    let mut i = 0;
    let start_value = |stack: &mut Vec<Frame>| {
        if let Some(Frame::Array { started, .. }) = stack.last_mut() {
            *started = true;
        }
    };
    while i < end {
        if !bytes[i].is_ascii_whitespace() {
            just_closed = None;
        }
        match bytes[i] {
            b'{' => {
                start_value(&mut stack);
                stack.push(Frame::Object {
                    key: None,
                    expecting_key: true,
                });
            }
            b'[' => {
                start_value(&mut stack);
                stack.push(Frame::Array {
                    index: 0,
                    started: false,
                });
            }
            b'}' | b']' => {
                let closed = stack.pop();
                let mut path = render(&stack);
                if let Some(Frame::Array { index, started: true }) = closed {
                    path.push_str(&format!("[{index}]"));
                }
                just_closed = Some(path);
            }
            b',' => match stack.last_mut() {
                Some(Frame::Object { key, expecting_key }) => {
                    *key = None;
                    *expecting_key = true;
                }
                Some(Frame::Array { index, started }) => {
                    *index += 1;
                    *started = false;
                }
                None => {}
            },
            b'"' => {
                let from = i + 1;
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                let s = text.get(from..i.min(text.len())).unwrap_or_default();
                match stack.last_mut() {
                    Some(Frame::Object { key, expecting_key }) if *expecting_key => {
                        *key = Some(
                            serde_json::from_str::<String>(&format!("\"{s}\""))
                                .unwrap_or_else(|_| s.to_owned()),
                        );
                        *expecting_key = false;
                    }
                    _ => start_value(&mut stack),
                }
            }
            b if b.is_ascii_whitespace() || b == b':' => {}
            _ => start_value(&mut stack),
        }
        i += 1;
    }
    if let Some(path) = just_closed {
        return path;
    }
    let mut path = render(&stack);
    // Between two elements of the deepest array: the element before the separator.
    if let Some(Frame::Array {
        index,
        started: false,
    }) = stack.last()
        && *index > 0
    {
        path.push_str(&format!("[{}]", index - 1));
    }
    path
}

/// The one mapping of a driver error onto what the agent may do about it (§10.5), used by the
/// document tools and by the program tools alike.
///
/// * An argument the driver refused is [`ToolError::InvalidArgs`]: the model fixes the call.
/// * Something the program lacks or failed at (`UnknownMember`, `Unsupported`, `Com`) and a busy
///   program are [`ToolError::Retryable`], with a hint what to try instead.
/// * Anything only the user can fix (a hung window, a read-only or blocked document, a closed
///   window) is [`ToolError::Fatal`]: retrying would only burn steps.
pub fn office_error(e: OfficeError) -> ToolError {
    match e {
        OfficeError::InvalidArgument(t) => ToolError::InvalidArgs(t),
        OfficeError::UnknownMember(t) => ToolError::Retryable(format!(
            "not available in this Office version: {t}. Choose another operation or member \
             (office.describe lists the members that exist)."
        )),
        OfficeError::Unsupported(t) => ToolError::Retryable(format!(
            "{t}. Choose another operation (document.capabilities lists what each program supports)."
        )),
        OfficeError::Com(t) => ToolError::Retryable(format!(
            "{t}. Check the arguments against the document (read it first) or choose another operation."
        )),
        OfficeError::Busy(ms) => ToolError::Retryable(format!(
            "Office is busy (a dialog is open or the user is editing a cell). Wait a moment and \
             retry the same call. (busy for {ms} ms)"
        )),
        OfficeError::NotResponding => ToolError::Fatal(
            "The Office window is not responding (Windows reports it hung: it is busy with a long \
             operation or stuck). Do not retry. Stop and tell the user the Office window is not \
             responding and to wait until it responds again (or save their work and restart it)."
                .into(),
        ),
        OfficeError::ReadOnly(_) | OfficeError::ProtectedView => ToolError::Fatal(
            "The document is read-only (or in Protected View). Tell the user to enable editing, or \
             save a copy with document.save {where: as}."
                .into(),
        ),
        OfficeError::Blocked(t) => ToolError::Fatal(t),
        OfficeError::Disconnected | OfficeError::UnknownSession | OfficeError::NotAttachable => {
            ToolError::Fatal("The document window was closed or is no longer reachable.".into())
        }
    }
}

/// The terse form of a tool schema for the per-request tool list (the prompt budget): every
/// description cut to its first paragraph and before any "Example", no `examples`, no `format`
/// or `minimum: 0` on integers, no `additionalProperties: false` (unknown fields are still
/// refused, by name), no `type` beside a string `const`, `Option` written as the type itself
/// (leaving a field out is how "none" is said), and closed sets of documented constants as a
/// plain `enum`.
///
/// The full schema stays what arguments are checked and repaired against; this only shortens
/// what the model reads. Long prose, recipes and examples belong in the description's later
/// paragraphs, where `document.capabilities` shows them.
///
/// The keys of `properties`, `$defs` and `patternProperties` are names, not keywords: a field
/// called `format`, `title` or `description` is kept (only its schema is compacted).
pub fn compact_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = Map::new();
            // `Option<T>`: `anyOf: [T, {"type":"null"}]` becomes T itself.
            if let Some(Value::Array(alts)) = map.get("anyOf")
                && alts.len() == 2
                && let Some(other) = alts.iter().find(|a| !is_null_schema(a))
                && alts.iter().any(is_null_schema)
                && let Value::Object(inner) = compact_schema(other)
            {
                out.extend(inner);
            }
            for (k, v) in map {
                match k.as_str() {
                    // Maps from a name to a schema: every name stays, whatever it is.
                    "properties" | "$defs" | "definitions" | "patternProperties" if v.is_object() => {
                        let named: Map<String, Value> = v
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|(name, s)| (name.clone(), compact_schema(s)))
                            .collect();
                        out.insert(k.clone(), Value::Object(named));
                    }
                    "examples" | "format" | "$schema" | "title" => {}
                    // Unknown fields are refused with the list of the real ones anyway.
                    "additionalProperties" if *v == Value::Bool(false) => {}
                    "anyOf" if !out.is_empty() => {}
                    "description" => {
                        if let Some(d) = v.as_str().map(terse).filter(|d| !d.is_empty()) {
                            out.insert(k.clone(), Value::String(d));
                        }
                    }
                    "minimum" if v.as_f64() == Some(0.0) && is_integer_schema(map) => {}
                    // A string constant (an enum's tag) says its type itself.
                    "type" if map.get("const").is_some_and(Value::is_string) => {}
                    "type" => {
                        out.insert(k.clone(), without_null(v));
                    }
                    "oneOf" if all_string_consts(v) => {
                        let values: Vec<Value> = v
                            .as_array()
                            .map(|a| a.iter().filter_map(|c| c.get("const").cloned()).collect())
                            .unwrap_or_default();
                        out.insert("type".into(), Value::String("string".into()));
                        out.insert("enum".into(), Value::Array(values));
                    }
                    "default" if v.is_null() => {}
                    _ => {
                        out.insert(k.clone(), compact_schema(v));
                    }
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(compact_schema).collect()),
        other => other.clone(),
    }
}

/// `{"type":"null"}`.
fn is_null_schema(v: &Value) -> bool {
    v.get("type").and_then(Value::as_str) == Some("null")
}

/// A schema whose type is (or includes) integer.
fn is_integer_schema(map: &Map<String, Value>) -> bool {
    match map.get("type") {
        Some(Value::String(t)) => t == "integer",
        Some(Value::Array(ts)) => ts.iter().any(|t| t.as_str() == Some("integer")),
        _ => false,
    }
}

/// `["string","null"]` → `"string"`; anything else as it is.
fn without_null(v: &Value) -> Value {
    match v {
        Value::Array(ts) => {
            let rest: Vec<&Value> = ts.iter().filter(|t| t.as_str() != Some("null")).collect();
            match rest.as_slice() {
                [one] => (*one).clone(),
                _ => Value::Array(rest.into_iter().cloned().collect()),
            }
        }
        other => other.clone(),
    }
}

/// A `oneOf` made only of documented string constants (how schemars writes a unit enum with doc
/// comments on its variants).
fn all_string_consts(v: &Value) -> bool {
    v.as_array().is_some_and(|alts| {
        !alts.is_empty() && alts.iter().all(|a| a.get("const").is_some_and(Value::is_string))
    })
}

/// The first paragraph of a description, on one line, without a trailing example (the same
/// rule `document.capabilities` summarizes with).
pub fn terse(description: &str) -> String {
    oa_office::catalog::terse(description)
}

/// Remove the descriptions of the fields below the root (those inside `$defs`), keeping the
/// descriptions of the root's own fields and of the definitions themselves: the smallest form of
/// a wide vocabulary, where the field names say enough and a reference tool has the details.
pub fn strip_field_descriptions(schema: &mut Value) {
    fn strip(v: &mut Value) {
        match v {
            Value::Object(map) => {
                if let Some(Value::Object(props)) = map.get_mut("properties") {
                    for prop in props.values_mut() {
                        if let Value::Object(p) = prop {
                            p.remove("description");
                        }
                    }
                }
                map.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    if let Some(defs) = schema.get_mut("$defs") {
        strip(defs);
    }
}

/// Remove the `$defs` entries nothing refers to any more (after a schema was filtered), until
/// none is left over.
pub fn prune_defs(schema: &mut Value) {
    loop {
        let Some(defs) = schema.get("$defs").and_then(Value::as_object) else {
            return;
        };
        let names: Vec<String> = defs.keys().cloned().collect();
        let text = serde_json::to_string(schema).unwrap_or_default();
        let unused: Vec<String> = names
            .into_iter()
            .filter(|n| !text.contains(&format!("\"#/$defs/{n}\"")))
            .collect();
        if unused.is_empty() {
            return;
        }
        if let Some(defs) = schema.get_mut("$defs").and_then(Value::as_object_mut) {
            for n in &unused {
                defs.remove(n);
            }
            if defs.is_empty() {
                if let Some(root) = schema.as_object_mut() {
                    root.remove("$defs");
                }
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Args {
        /// What to do.
        ops: Vec<Op>,
        /// A label.
        label: String,
    }

    #[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
    #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
    #[allow(dead_code)]
    enum Op {
        /// Write.
        Write {
            /// The text.
            text: String,
        },
        /// Count.
        Count {
            /// How many.
            n: u32,
        },
    }

    #[test]
    fn a_schema_has_no_schema_keyword_or_title_and_is_always_an_object() {
        let s = schema_of::<Args>();
        assert!(s.get("$schema").is_none() && s.get("title").is_none(), "{s}");
        assert_eq!(s["type"], "object");
        assert!(s["properties"]["ops"].is_object());
        assert_eq!(
            normalize_schema(Value::Null),
            json!({ "type": "object", "properties": {} })
        );
        let odd = normalize_schema(json!({ "title": "x", "oneOf": [] }));
        assert_eq!(odd["type"], "object");
        assert!(odd["properties"].is_object());
    }

    #[test]
    fn nested_objects_sent_as_strings_are_decoded_after_a_strict_try() {
        let raw = json!({ "label": "x", "ops": "[{\"op\":\"count\",\"n\":3}]" });
        let a: Args = decode(raw).expect("decodes");
        assert!(matches!(a.ops[0], Op::Count { n: 3 }));
        let text = json!({ "label": "{not json}", "ops": [] });
        let a: Args = decode(text).expect("plain text stays text");
        assert_eq!(a.label, "{not json}");
    }

    #[test]
    fn a_refused_argument_names_the_operation_it_is_in() {
        let raw = json!({
            "label": "x",
            "ops": [{ "op": "write", "text": "a" }, { "op": "count", "n": 1, "colour": "red" }]
        });
        let e = parse::<Args>(raw).unwrap_err();
        let m = match &e {
            ToolError::InvalidArgs(m) => m.clone(),
            other => panic!("{other:?}"),
        };
        assert!(m.contains("unknown field `colour`"), "{m}");
        assert!(m.contains("at ops[1]"), "{m}");
        let e = parse::<Args>(json!({ "label": "x", "ops": [{ "op": "count", "n": -1 }] })).unwrap_err();
        assert!(e.to_string().contains("ops[0]"), "{e}");
        let e = parse::<Args>(json!({ "ops": [] })).unwrap_err();
        assert!(e.to_string().contains("missing field `label`"), "{e}");
        let e = parse::<Args>(json!({ "ops": [], "label": "x", "extra": 1 })).unwrap_err();
        assert!(e.to_string().contains("unknown field `extra`"), "{e}");
        assert!(check_as::<Args>(&json!({ "ops": [], "label": "x" })).is_ok());
    }

    #[test]
    fn the_path_walk_follows_keys_and_indices() {
        let text = "{\n  \"a\": [\n    1,\n    {\n      \"b\": \"x\"";
        assert_eq!(path_at(text, text.len()), "a[1].b");
        let text = "{\n  \"a\": [\n    1,\n    ";
        assert_eq!(
            path_at(text, text.len()),
            "a[0]",
            "between two elements: the one before"
        );
        assert_eq!(path_at("{\"k\\\"q\": 1", 10), "k\"q");
    }

    #[test]
    fn every_office_error_has_one_meaning_for_every_tool() {
        let kind = |e: OfficeError| match office_error(e) {
            ToolError::InvalidArgs(_) => "invalid",
            ToolError::Retryable(_) => "retry",
            ToolError::Fatal(_) => "fatal",
            ToolError::Denied | ToolError::Cancelled => "other",
        };
        assert_eq!(kind(OfficeError::InvalidArgument("x".into())), "invalid");
        for e in [
            OfficeError::UnknownMember("x".into()),
            OfficeError::Unsupported("x".into()),
            OfficeError::Com("x".into()),
            OfficeError::Busy(10),
        ] {
            assert_eq!(kind(e), "retry");
        }
        for e in [
            OfficeError::NotResponding,
            OfficeError::ReadOnly("x".into()),
            OfficeError::ProtectedView,
            OfficeError::Blocked("x".into()),
            OfficeError::Disconnected,
            OfficeError::UnknownSession,
            OfficeError::NotAttachable,
        ] {
            assert_eq!(kind(e), "fatal");
        }
        let hint = office_error(OfficeError::Unsupported("Excel cannot set: highlight".into())).to_string();
        assert!(
            hint.contains("Excel cannot set: highlight") && hint.contains("another"),
            "{hint}"
        );
        let blocked = office_error(OfficeError::Blocked("`Run` is not allowed".into())).to_string();
        assert!(blocked.contains("`Run` is not allowed"), "{blocked}");
    }

    #[test]
    fn the_compact_schema_keeps_the_shape_and_drops_the_prose() {
        let full = json!({
            "type": "object",
            "additionalProperties": false,
            "description": "One line.\n\nMore prose. Example: {\"a\":1}",
            "properties": {
                "n": { "type": "integer", "format": "uint32", "minimum": 0, "description": "Count\nof things. Example: 3" },
                "m": { "type": ["integer", "null"], "minimum": 1 },
                "c": { "anyOf": [{ "$ref": "#/$defs/C" }, { "type": "null" }], "description": "A colour." },
                "k": { "oneOf": [
                    { "const": "page", "type": "string", "description": "Page." },
                    { "const": "column", "type": "string", "description": "Column." }
                ] },
                "x": { "type": "string", "examples": ["a"], "default": null }
            },
            "$defs": { "C": { "type": "string" } }
        });
        let c = compact_schema(&full);
        assert_eq!(c["description"], "One line.");
        assert!(c.get("additionalProperties").is_none());
        assert_eq!(
            c["properties"]["n"],
            json!({ "type": "integer", "description": "Count of things." })
        );
        assert_eq!(c["properties"]["m"], json!({ "type": "integer", "minimum": 1 }));
        assert_eq!(
            c["properties"]["c"],
            json!({ "$ref": "#/$defs/C", "description": "A colour." })
        );
        assert_eq!(
            c["properties"]["k"],
            json!({ "type": "string", "enum": ["page", "column"] })
        );
        assert_eq!(c["properties"]["x"], json!({ "type": "string" }));
        let tag = compact_schema(&json!({ "const": "write_text", "type": "string" }));
        assert_eq!(tag, json!({ "const": "write_text" }));
    }

    #[test]
    fn fields_named_like_schema_keywords_survive_compaction() {
        // document.edit has fields called `format` and `title`; a field may be called
        // `description`, `type` or `examples` too. They are names, not keywords.
        let full = json!({
            "type": "object",
            "properties": {
                "format": { "$ref": "#/$defs/TextFormat", "description": "Formatting.\n\nMore." },
                "title": { "type": ["string", "null"], "description": "The title." },
                "description": { "type": "string" },
                "type": { "type": "string", "examples": ["x"] },
                "examples": { "type": "integer" },
                "default": { "type": "boolean", "default": null }
            },
            "required": ["format"],
            "$defs": {
                "TextFormat": { "type": "object", "properties": { "title": { "type": "boolean" } } }
            }
        });
        let c = compact_schema(&full);
        let mut names: Vec<&String> = c["properties"].as_object().unwrap().keys().collect();
        names.sort();
        assert_eq!(
            names,
            vec!["default", "description", "examples", "format", "title", "type"],
            "{c}"
        );
        assert_eq!(
            c["properties"]["format"],
            json!({ "$ref": "#/$defs/TextFormat", "description": "Formatting." })
        );
        assert_eq!(
            c["properties"]["title"],
            json!({ "type": "string", "description": "The title." })
        );
        assert_eq!(c["properties"]["description"], json!({ "type": "string" }));
        assert_eq!(c["properties"]["type"], json!({ "type": "string" }));
        assert_eq!(c["properties"]["default"], json!({ "type": "boolean" }));
        assert_eq!(
            c["$defs"]["TextFormat"]["properties"]["title"],
            json!({ "type": "boolean" })
        );
    }

    #[test]
    fn field_descriptions_can_be_left_out_below_the_root() {
        let mut s = json!({
            "properties": {
                "ops": { "description": "Kept.", "items": { "$ref": "#/$defs/Op" } }
            },
            "$defs": { "Op": { "description": "Kept too.", "properties": { "n": { "description": "Dropped.", "type": "integer" } } } }
        });
        strip_field_descriptions(&mut s);
        assert_eq!(s["properties"]["ops"]["description"], "Kept.");
        assert_eq!(s["$defs"]["Op"]["description"], "Kept too.");
        assert_eq!(s["$defs"]["Op"]["properties"]["n"], json!({ "type": "integer" }));
    }

    #[test]
    fn unused_definitions_are_pruned() {
        let mut s = json!({
            "properties": { "a": { "$ref": "#/$defs/A" } },
            "$defs": { "A": { "$ref": "#/$defs/B" }, "B": {}, "C": { "$ref": "#/$defs/D" }, "D": {} }
        });
        prune_defs(&mut s);
        let defs: Vec<&String> = s["$defs"].as_object().unwrap().keys().collect();
        assert_eq!(defs, vec!["A", "B"]);
    }
}
