//! Object-path parser for `office.invoke` / `Dispatch::walk` (pure, testable on any OS).
//!
//! Grammar: `segment ("." segment)*`, `segment = Name [ "(" arg ("," arg)* ")" ]`,
//! `arg = integer | float | "string" | 'string' | true | false`.

use serde_json::Value;

/// One path segment: member name plus index/argument list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Segment {
    pub(crate) name: String,
    pub(crate) args: Vec<Value>,
}

pub(crate) fn parse(path: &str) -> Result<Vec<Segment>, String> {
    let s: Vec<char> = path.trim().chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    if s.is_empty() {
        return Ok(out);
    }
    loop {
        let start = i;
        while i < s.len() && (s[i].is_alphanumeric() || s[i] == '_') {
            i += 1;
        }
        if i == start {
            return Err(format!("expected a member name at position {i} in `{path}`"));
        }
        let name: String = s[start..i].iter().collect();
        let mut args = Vec::new();
        if i < s.len() && s[i] == '(' {
            i += 1;
            loop {
                while i < s.len() && s[i] == ' ' {
                    i += 1;
                }
                if i < s.len() && s[i] == ')' {
                    i += 1;
                    break;
                }
                let (v, next) = parse_arg(&s, i, path)?;
                args.push(v);
                i = next;
                while i < s.len() && s[i] == ' ' {
                    i += 1;
                }
                match s.get(i) {
                    Some(',') => i += 1,
                    Some(')') => {
                        i += 1;
                        break;
                    }
                    _ => return Err(format!("expected `,` or `)` at position {i} in `{path}`")),
                }
            }
        }
        out.push(Segment { name, args });
        match s.get(i) {
            None => return Ok(out),
            Some('.') => i += 1,
            Some(c) => return Err(format!("unexpected `{c}` at position {i} in `{path}`")),
        }
    }
}

fn parse_arg(s: &[char], mut i: usize, path: &str) -> Result<(Value, usize), String> {
    match s.get(i) {
        Some(q @ ('"' | '\'')) => {
            let q = *q;
            i += 1;
            let mut text = String::new();
            while i < s.len() && s[i] != q {
                text.push(s[i]);
                i += 1;
            }
            if i >= s.len() {
                return Err(format!("unterminated string in `{path}`"));
            }
            Ok((Value::String(text), i + 1))
        }
        Some(_) => {
            let start = i;
            while i < s.len() && !matches!(s[i], ',' | ')' | ' ') {
                i += 1;
            }
            let tok: String = s[start..i].iter().collect();
            let v = match tok.as_str() {
                "true" | "True" => Value::Bool(true),
                "false" | "False" => Value::Bool(false),
                t => {
                    if let Ok(n) = t.parse::<i64>() {
                        Value::from(n)
                    } else if let Ok(f) = t.parse::<f64>() {
                        Value::from(f)
                    } else {
                        return Err(format!("bad argument `{t}` in `{path}` (strings need quotes)"));
                    }
                }
            };
            Ok((v, i))
        }
        None => Err(format!("missing argument in `{path}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plain_members() {
        let p = parse("ActiveDocument.Content").unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[1].name, "Content");
        assert!(p[1].args.is_empty());
    }

    #[test]
    fn indexed_and_string_args() {
        let p = parse("Worksheets(\"Data 1\").Range('A1:B2').Cells(2, 3)").unwrap();
        assert_eq!(p[0].args, vec![json!("Data 1")]);
        assert_eq!(p[1].args, vec![json!("A1:B2")]);
        assert_eq!(p[2].args, vec![json!(2), json!(3)]);
    }

    #[test]
    fn empty_path_is_root() {
        assert!(parse("  ").unwrap().is_empty());
    }

    #[test]
    fn errors_are_reported() {
        assert!(parse("Paragraphs(3").is_err());
        assert!(parse("A..B").is_err());
        assert!(parse("Range(A1)").is_err());
        assert!(parse("X(\"open)").is_err());
    }
}
