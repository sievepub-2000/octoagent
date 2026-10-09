//! The tool contract (docs/design/13-工具接口契约.md) as checks a test can run over a whole
//! registry: every tool, whatever crate it lives in, is held to the same rules.
//!
//! [`check_tool`] returns the rules a tool breaks; [`ratchet`] compares them with a checked-in
//! allowlist of known violations. The allowlist may only shrink: a violation that is not listed
//! fails the test, and so does a listed one that no longer occurs (delete its line).

use serde_json::Value;

use crate::Tool;

/// One broken rule.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Violation {
    /// Rule id, e.g. `TC-14`.
    pub rule: &'static str,
    /// Tool name.
    pub tool: String,
    /// A stable key of what breaks it (a field path, `example`, `name` …): the allowlist entry.
    pub key: String,
    /// What is wrong, for the failure message (not part of the allowlist entry).
    pub detail: String,
}

impl Violation {
    /// The allowlist line for this violation: `RULE tool key`.
    pub fn entry(&self) -> String {
        format!("{} {} {}", self.rule, self.tool, self.key)
    }
}

/// Longest description (TC-15).
pub const MAX_DESCRIPTION_CHARS: usize = 600;

/// Every rule of the contract a single tool can be checked against offline: its name (TC-01),
/// its schema (TC-14), its description and examples (TC-15), its step-card title (TC-13).
pub fn check_tool(tool: &dyn Tool) -> Vec<Violation> {
    let name = tool.name();
    let mut out = Vec::new();
    let mut add = |rule: &'static str, key: &str, detail: String| {
        out.push(Violation {
            rule,
            tool: name.to_owned(),
            key: key.to_owned(),
            detail,
        });
    };
    if !is_namespaced_snake_case(name) {
        add(
            "TC-01",
            "name",
            format!("`{name}` is not `<namespace>.<snake_case>`"),
        );
    }
    let schema = tool.schema();
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        add("TC-14", "type", "the schema's root is not an object".into());
    }
    for path in undocumented_properties(&schema) {
        add("TC-14", &path, format!("property {path} has no description"));
    }
    let description = tool.description();
    if description.chars().count() > MAX_DESCRIPTION_CHARS {
        add(
            "TC-15",
            "length",
            format!(
                "the description has {} characters (at most {MAX_DESCRIPTION_CHARS})",
                description.chars().count()
            ),
        );
    }
    match examples_of(description) {
        Err(why) => add("TC-15", "example", why),
        Ok(examples) => {
            for (i, example) in examples.iter().enumerate() {
                if let Err(e) = tool.check(example) {
                    add(
                        "TC-15",
                        &format!("example{}", i + 1),
                        format!("example {} does not pass check(): {e}", i + 1),
                    );
                }
                if tool.title(example).trim().is_empty() {
                    add(
                        "TC-13",
                        &format!("title{}", i + 1),
                        format!("the title of example {} is empty", i + 1),
                    );
                }
            }
        }
    }
    out
}

/// `<namespace>.<name>` in lower-case snake case, e.g. `document.edit`, `outlook.draft_mail`.
pub fn is_namespaced_snake_case(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|p| {
            p.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                && p.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

/// Paths (`properties.server`, `$defs.TextFormat.properties.font`) of properties without a
/// description. A property that is a constant (an enum's tag such as `"op"`) needs none.
pub fn undocumented_properties(schema: &Value) -> Vec<String> {
    let mut out = Vec::new();
    walk_properties(schema, String::new(), &mut out);
    out.sort();
    out.dedup();
    out
}

fn walk_properties(v: &Value, at: String, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            if let Some(Value::Object(props)) = map.get("properties") {
                for (name, prop) in props {
                    let documented = prop
                        .get("description")
                        .is_some_and(|d| d.as_str().is_some_and(|d| !d.trim().is_empty()));
                    let constant = prop.get("const").is_some();
                    if !documented && !constant {
                        let prefix = if at.is_empty() {
                            String::new()
                        } else {
                            format!("{at}.")
                        };
                        out.push(format!("{prefix}properties.{name}"));
                    }
                }
            }
            for (k, child) in map {
                let next = if at.is_empty() {
                    k.clone()
                } else {
                    format!("{at}.{k}")
                };
                walk_properties(child, next, out);
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                walk_properties(item, format!("{at}[{i}]"), out);
            }
        }
        _ => {}
    }
}

/// The JSON objects after "Example:" (or "Examples:", several separated by commas) in a
/// description. An error when there is none or one does not parse.
pub fn examples_of(description: &str) -> Result<Vec<Value>, String> {
    let at = description
        .find("Examples:")
        .map(|i| i + "Examples:".len())
        .or_else(|| description.find("Example:").map(|i| i + "Example:".len()))
        .ok_or_else(|| "the description has no \"Example:\"".to_owned())?;
    let mut rest = &description[at..];
    let mut out = Vec::new();
    loop {
        rest = rest.trim_start();
        if !rest.starts_with('{') {
            break;
        }
        let end = object_end(rest).ok_or_else(|| format!("an example is not closed: {rest}"))?;
        let text = &rest[..end];
        let value: Value =
            serde_json::from_str(text).map_err(|e| format!("an example is not JSON ({e}): {text}"))?;
        out.push(value);
        rest = rest[end..].trim_start();
        match rest.strip_prefix(',') {
            Some(more) => rest = more,
            None => break,
        }
    }
    if out.is_empty() {
        return Err("\"Example:\" is not followed by a JSON object".into());
    }
    Ok(out)
}

/// The byte length of the JSON object `text` starts with (strings and escapes respected).
fn object_end(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        if in_string {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '{' | '[' => depth += 1,
            '}' | ']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i + c.len_utf8());
                }
            }
            _ => {}
        }
    }
    None
}

/// Compare the violations found with the allowlist (`RULE tool key` per line, `#` comments):
/// `Err` lists every violation that is not allowed and every allowed one that is gone.
pub fn ratchet(found: &[Violation], allowlist: &str) -> Result<(), String> {
    let allowed: std::collections::BTreeSet<String> = allowlist
        .lines()
        .map(|l| l.split('#').next().unwrap_or_default().trim())
        .filter(|l| !l.is_empty())
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    let entries: std::collections::BTreeSet<String> = found.iter().map(Violation::entry).collect();
    let mut problems = Vec::new();
    for v in found {
        if !allowed.contains(&v.entry()) {
            problems.push(format!("new violation: {}  ({})", v.entry(), v.detail));
        }
    }
    for a in &allowed {
        if !entries.contains(a) {
            problems.push(format!("fixed, delete it from the allowlist: {a}"));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        problems.sort();
        problems.dedup();
        Err(problems.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_namespaced_snake_case() {
        assert!(is_namespaced_snake_case("document.edit"));
        assert!(is_namespaced_snake_case("outlook.draft_mail"));
        assert!(!is_namespaced_snake_case("Document.edit"));
        assert!(!is_namespaced_snake_case("edit"));
        assert!(!is_namespaced_snake_case("doc.drawMail"));
        assert!(!is_namespaced_snake_case("doc."));
    }

    #[test]
    fn examples_are_read_one_or_several() {
        let one = examples_of("Do it. Example: {\"a\":\"}\",\"b\":[1,{\"c\":2}]}").unwrap();
        assert_eq!(one, vec![serde_json::json!({"a": "}", "b": [1, {"c": 2}]})]);
        let many = examples_of("Examples: {\"a\":1}, {\"b\":2}, {\"c\":\"x\\\"y\"}").unwrap();
        assert_eq!(many.len(), 3);
        assert!(examples_of("no example").is_err());
        assert!(examples_of("Example: {\"a\":").is_err());
        assert!(examples_of("Example: a call").is_err());
    }

    #[test]
    fn undocumented_properties_are_found_at_any_depth_but_tags_are_not() {
        let s = serde_json::json!({
            "properties": { "a": { "description": "A." }, "b": {} },
            "$defs": { "Op": { "oneOf": [{ "properties": { "op": { "const": "x" }, "c": {} } }] } }
        });
        assert_eq!(
            undocumented_properties(&s),
            vec!["$defs.Op.oneOf[0].properties.c", "properties.b"]
        );
    }

    #[test]
    fn the_allowlist_only_shrinks() {
        let v = |tool: &str| Violation {
            rule: "TC-14",
            tool: tool.into(),
            key: "properties.x".into(),
            detail: String::new(),
        };
        assert!(ratchet(&[v("a.b")], "# known\nTC-14 a.b properties.x\n").is_ok());
        let e = ratchet(&[v("a.b"), v("c.d")], "TC-14 a.b properties.x").unwrap_err();
        assert!(e.contains("new violation: TC-14 c.d"), "{e}");
        let e = ratchet(&[], "TC-14 a.b properties.x").unwrap_err();
        assert!(e.contains("fixed, delete it"), "{e}");
    }
}
