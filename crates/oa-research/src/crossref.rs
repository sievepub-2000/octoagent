//! Crossref REST API (<https://api.crossref.org/swagger-ui/index.html>): keyword search, the
//! bibliographic citation matcher, and DOI lookup.

use serde_json::Value;

use crate::{Research, ResearchError, Work, WorkSource, normalize_doi};

const SERVICE: &str = "Crossref";

fn works_url(r: &Research) -> Result<url::Url, ResearchError> {
    url::Url::parse(&format!(
        "{}/works",
        r.config().crossref_base.trim_end_matches('/')
    ))
    .map_err(|e| ResearchError::Parse {
        service: SERVICE,
        detail: e.to_string(),
    })
}

async fn query(r: &Research, field: &str, text: &str, rows: usize) -> Result<Vec<Work>, ResearchError> {
    let mut url = works_url(r)?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair(field, text);
        q.append_pair("rows", &rows.to_string());
        if let Some(m) = &r.config().mailto {
            q.append_pair("mailto", m);
        }
    }
    let Some(body) = r.get_json(SERVICE, url).await? else {
        return Ok(Vec::new());
    };
    parse_list(&body)
}

/// Free keyword search.
pub(crate) async fn search(r: &Research, text: &str, rows: usize) -> Result<Vec<Work>, ResearchError> {
    query(r, "query", text, rows).await
}

/// Citation matcher: `query.bibliographic` is tuned for whole reference strings.
pub(crate) async fn bibliographic(
    r: &Research,
    citation: &str,
    rows: usize,
) -> Result<Vec<Work>, ResearchError> {
    query(r, "query.bibliographic", citation, rows.clamp(1, 10)).await
}

/// `Ok(None)` when Crossref does not know the DOI.
pub(crate) async fn by_doi(r: &Research, doi: &str) -> Result<Option<Work>, ResearchError> {
    let Some(doi) = normalize_doi(doi) else {
        return Ok(None);
    };
    let mut url = works_url(r)?;
    url.path_segments_mut()
        .map_err(|()| ResearchError::Parse {
            service: SERVICE,
            detail: "base URL cannot take a path".into(),
        })?
        .push(&doi);
    if let Some(m) = &r.config().mailto {
        url.query_pairs_mut().append_pair("mailto", m);
    }
    let Some(body) = r.get_json(SERVICE, url).await? else {
        return Ok(None);
    };
    let message = body.get("message").ok_or_else(|| ResearchError::Parse {
        service: SERVICE,
        detail: "no `message`".into(),
    })?;
    Ok(parse_work(message))
}

pub(crate) fn parse_list(body: &Value) -> Result<Vec<Work>, ResearchError> {
    let items = body
        .pointer("/message/items")
        .and_then(Value::as_array)
        .ok_or_else(|| ResearchError::Parse {
            service: SERVICE,
            detail: "no `message.items` array".into(),
        })?;
    Ok(items.iter().filter_map(parse_work).collect())
}

fn first_string(v: &Value, key: &str) -> Option<String> {
    match v.get(key)? {
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .find(|s| !s.is_empty())
            .map(str::to_string),
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    }
}

pub(crate) fn parse_work(v: &Value) -> Option<Work> {
    let title = first_string(v, "title")?;
    let authors = v
        .get("author")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let family = p.get("family").and_then(Value::as_str).unwrap_or("").trim();
                    let given = p.get("given").and_then(Value::as_str).unwrap_or("").trim();
                    let name = p.get("name").and_then(Value::as_str).unwrap_or("").trim();
                    match (given.is_empty(), family.is_empty()) {
                        (false, false) => Some(format!("{given} {family}")),
                        (true, false) => Some(family.to_string()),
                        _ if !name.is_empty() => Some(name.to_string()),
                        _ => None,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let year = [
        "issued",
        "published",
        "published-print",
        "published-online",
        "created",
    ]
    .iter()
    .find_map(|k| v.pointer(&format!("/{k}/date-parts/0/0")).and_then(Value::as_i64))
    .and_then(|y| i32::try_from(y).ok());
    let venue = first_string(v, "container-title");
    let doi = v.get("DOI").and_then(Value::as_str).and_then(normalize_doi);
    let url = v
        .get("URL")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| doi.as_ref().map(|d| format!("https://doi.org/{d}")));
    let cited_by = v.get("is-referenced-by-count").and_then(Value::as_u64);
    let abstract_text = v
        .get("abstract")
        .and_then(Value::as_str)
        .map(strip_jats)
        .filter(|s| !s.is_empty());
    Some(Work {
        title,
        authors,
        year,
        venue,
        doi,
        url,
        oa_url: None,
        cited_by,
        abstract_text,
        source: WorkSource::Crossref,
    })
}

/// Crossref abstracts are JATS XML fragments; keep the text.
fn strip_jats(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> Value {
        serde_json::json!({
            "DOI": "10.1145/3292500.3330701",
            "title": ["Optuna: A Next-generation Hyperparameter Optimization Framework"],
            "author": [
                { "given": "Takuya", "family": "Akiba" },
                { "family": "Sano" },
                { "name": "Preferred Networks" }
            ],
            "container-title": ["Proceedings of the 25th ACM SIGKDD"],
            "issued": { "date-parts": [[2019, 7, 25]] },
            "URL": "https://doi.org/10.1145/3292500.3330701",
            "is-referenced-by-count": 5000,
            "abstract": "<jats:p>The purpose of this study is <jats:italic>to</jats:italic> introduce.</jats:p>"
        })
    }

    #[test]
    fn a_work_record_is_normalised() {
        let w = parse_work(&item()).unwrap();
        assert_eq!(
            w.title,
            "Optuna: A Next-generation Hyperparameter Optimization Framework"
        );
        assert_eq!(w.authors, vec!["Takuya Akiba", "Sano", "Preferred Networks"]);
        assert_eq!(w.year, Some(2019));
        assert_eq!(w.venue.as_deref(), Some("Proceedings of the 25th ACM SIGKDD"));
        assert_eq!(w.doi.as_deref(), Some("10.1145/3292500.3330701"));
        assert_eq!(w.cited_by, Some(5000));
        assert_eq!(
            w.abstract_text.as_deref(),
            Some("The purpose of this study is to introduce.")
        );
        assert_eq!(w.source, WorkSource::Crossref);
    }

    #[test]
    fn a_list_drops_untitled_items_and_requires_items() {
        let body = serde_json::json!({ "message": { "items": [item(), { "DOI": "10.1/x", "title": [] }] } });
        assert_eq!(parse_list(&body).unwrap().len(), 1);
        assert!(parse_list(&serde_json::json!({ "message": {} })).is_err());
    }

    #[test]
    fn the_year_falls_back_to_other_dates() {
        let v = serde_json::json!({ "title": "T", "published-online": { "date-parts": [[2021]] } });
        assert_eq!(parse_work(&v).unwrap().year, Some(2021));
    }
}
