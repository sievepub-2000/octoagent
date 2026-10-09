//! Unknown fields on the unit variants of the tagged vocabularies.
//!
//! `#[serde(deny_unknown_fields)]` refuses stray fields on every struct variant of the internally
//! tagged enums (`EditOp`, `Target`, `ReadQuery`), but serde lets a *unit* variant —
//! `{"target":"document"}`, `{"query":"summary"}` — through with any extra fields, which are then
//! ignored without a word. Making those variants empty structs would change every match on them,
//! so the tools check the raw JSON with [`unit_variant_fields`] instead, once, before the call is
//! decoded.

use serde_json::Value;

/// Tag key and the unit variants under it that take no other field.
const UNIT_VARIANTS: &[(&str, &[&str])] = &[
    ("target", &["selection", "document"]),
    (
        "query",
        &["summary", "selection", "review", "sheets", "layout", "styles"],
    ),
];

/// Refuse a unit variant written with extra fields anywhere inside `args`, in serde's words
/// ("unknown field `x`, …").
pub fn unit_variant_fields(args: &Value) -> Result<(), String> {
    match args {
        Value::Object(map) => {
            for (tag, units) in UNIT_VARIANTS {
                let Some(Value::String(name)) = map.get(*tag) else {
                    continue;
                };
                if !units.contains(&name.as_str()) {
                    continue;
                }
                if let Some(extra) = map.keys().find(|k| k.as_str() != *tag) {
                    return Err(format!(
                        "unknown field `{extra}`: {{\"{tag}\":\"{name}\"}} takes no other fields"
                    ));
                }
            }
            map.values().try_for_each(unit_variant_fields)
        }
        Value::Array(items) => items.iter().try_for_each(unit_variant_fields),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn unit_variants_with_extra_fields_are_refused_anywhere() {
        assert!(unit_variant_fields(&json!({ "query": { "query": "summary" } })).is_ok());
        let e =
            unit_variant_fields(&json!({ "query": { "query": "summary", "max_chars": 10 } })).unwrap_err();
        assert!(e.contains("unknown field `max_chars`"), "{e}");
        let ops = json!({ "ops": [{ "op": "delete", "target": { "target": "document", "from": 1 } }] });
        assert!(unit_variant_fields(&ops).unwrap_err().contains("`from`"));
        // Struct variants are serde's job; a tag value that is not a unit variant is left alone.
        assert!(
            unit_variant_fields(&json!({ "target": { "target": "paragraphs", "from": 1, "to": 2 } })).is_ok()
        );
        assert!(unit_variant_fields(&json!({ "target": "paragraphs", "from": 1 })).is_ok());
    }
}
