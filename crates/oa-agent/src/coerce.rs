//! Tool arguments brought to the types the tool's schema asks for (2026-10-04).
//!
//! Real models regularly send a value in the right shape but the wrong JSON type: an object or a
//! list written out as a string (`"arguments": "{\"query\": …}"`, qwen38 on 2026-09-25 and again on
//! 2026-10-03 against WeKnora), a number or a flag in quotes (`"count": "5"`, `"bold": "true"`).
//! `oa_tools::document::decode` already repairs nested strings for the tools that parse through
//! it; this does it once for every tool, before the approval check and the run, so the risk is
//! judged on exactly what runs. Only a string is ever converted, and only when the schema rules a
//! string out and the text parses as one of the types it allows.

use serde_json::{Map, Number, Value};

/// How many `$ref` hops are followed before giving up (a schema may refer to itself).
const MAX_REF_HOPS: usize = 8;

/// `args` with every value the schema types as object, array, integer, number or boolean
/// converted from a string when it was sent as one.
pub(crate) fn to_schema(schema: &Value, args: Value) -> Value {
    coerce(schema, schema, args, 0)
}

fn resolve<'a>(root: &'a Value, mut schema: &'a Value) -> &'a Value {
    for _ in 0..MAX_REF_HOPS {
        let Some(path) = schema.get("$ref").and_then(Value::as_str) else {
            break;
        };
        let Some(pointer) = path.strip_prefix('#') else {
            break;
        };
        match root.pointer(pointer) {
            Some(target) => schema = target,
            None => break,
        }
    }
    schema
}

fn types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(t)) => vec![t.as_str()],
        Some(Value::Array(ts)) => ts.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn type_of(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn allowed(types: &[&str], v: &Value) -> bool {
    let t = type_of(v);
    types.contains(&t) || (t == "integer" && types.contains(&"number"))
}

/// A string read as one of `types` (not "string"), or `None`.
fn from_string(s: &str, types: &[&str]) -> Option<Value> {
    let t = s.trim();
    if (types.contains(&"object") || types.contains(&"array"))
        && let Ok(v @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str::<Value>(t)
        && allowed(types, &v)
    {
        return Some(v);
    }
    if types.contains(&"integer")
        && let Ok(n) = t.parse::<i64>()
    {
        return Some(Value::Number(n.into()));
    }
    if types.contains(&"number")
        && let Ok(f) = t.parse::<f64>()
        && let Some(n) = Number::from_f64(f)
    {
        return Some(Value::Number(n));
    }
    if types.contains(&"boolean") {
        match t.to_ascii_lowercase().as_str() {
            "true" => return Some(Value::Bool(true)),
            "false" => return Some(Value::Bool(false)),
            _ => {}
        }
    }
    None
}

fn coerce(root: &Value, schema: &Value, v: Value, depth: usize) -> Value {
    if depth > 32 {
        return v;
    }
    let schema = resolve(root, schema);
    // `Option<T>` and enums of shapes: the first alternative that changes the value wins.
    for key in ["anyOf", "oneOf"] {
        if let Some(alts) = schema.get(key).and_then(Value::as_array) {
            if alts.iter().any(|a| allowed(&types(resolve(root, a)), &v)) {
                // Already fits one alternative as it is; still look inside objects and lists.
                let fitting = alts.iter().find(|a| allowed(&types(resolve(root, a)), &v));
                return fitting.map_or(v.clone(), |a| coerce(root, a, v.clone(), depth + 1));
            }
            for alt in alts {
                let c = coerce(root, alt, v.clone(), depth + 1);
                if c != v {
                    return c;
                }
            }
            return v;
        }
    }
    let ts = types(schema);
    match v {
        Value::String(s) if !ts.is_empty() && !ts.contains(&"string") => match from_string(&s, &ts) {
            Some(parsed) => coerce(root, schema, parsed, depth + 1),
            None => Value::String(s),
        },
        Value::Object(map) => {
            let props = schema.get("properties").and_then(Value::as_object);
            let extra = schema.get("additionalProperties").filter(|a| a.is_object());
            let out: Map<String, Value> = map
                .into_iter()
                .map(|(k, v)| {
                    let sub = props.and_then(|p| p.get(&k)).or(extra);
                    let v = match sub {
                        Some(sub) => coerce(root, sub, v, depth + 1),
                        None => v,
                    };
                    (k, v)
                })
                .collect();
            Value::Object(out)
        }
        Value::Array(items) => match schema.get("items").filter(|i| i.is_object()) {
            Some(item) => Value::Array(
                items
                    .into_iter()
                    .map(|v| coerce(root, item, v, depth + 1))
                    .collect(),
            ),
            None => Value::Array(items),
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::to_schema;

    fn schema() -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "server": { "type": "string" },
                "arguments": { "type": "object" },
                "count": { "type": "integer" },
                "scale": { "type": ["number", "null"] },
                "bold": { "type": "boolean" },
                "cells": { "type": "array", "items": { "$ref": "#/$defs/Cell" } },
                "range": { "anyOf": [{ "$ref": "#/$defs/Cell" }, { "type": "null" }] },
                "text": { "type": "string" }
            },
            "$defs": {
                "Cell": {
                    "type": "object",
                    "properties": { "row": { "type": "integer" }, "col": { "type": "integer" } }
                }
            }
        })
    }

    #[test]
    fn values_sent_as_strings_take_the_schema_types() {
        let args = json!({
            "server": "weknora",
            "arguments": "{\"query\": \"睡眠\"}",
            "count": " 5 ",
            "scale": "1.5",
            "bold": "TRUE",
            "cells": "[{\"row\": \"2\", \"col\": 3}]",
            "range": "{\"row\": 1, \"col\": \"4\"}",
            "text": "{\"stays\": \"a string\"}"
        });
        assert_eq!(
            to_schema(&schema(), args),
            json!({
                "server": "weknora",
                "arguments": { "query": "睡眠" },
                "count": 5,
                "scale": 1.5,
                "bold": true,
                "cells": [{ "row": 2, "col": 3 }],
                "range": { "row": 1, "col": 4 },
                "text": "{\"stays\": \"a string\"}"
            })
        );
    }

    #[test]
    fn what_cannot_be_read_is_left_for_the_tool_to_report() {
        let args = json!({ "count": "five", "bold": "yes", "arguments": "{broken", "unknown": "1" });
        assert_eq!(to_schema(&schema(), args.clone()), args);
        // A schema without types (any value) changes nothing.
        assert_eq!(to_schema(&json!({}), json!({ "a": "1" })), json!({ "a": "1" }));
    }

    #[test]
    fn a_self_referring_schema_ends() {
        let s = json!({ "$ref": "#", "type": "object" });
        assert_eq!(to_schema(&s, json!({ "a": "1" })), json!({ "a": "1" }));
    }
}
