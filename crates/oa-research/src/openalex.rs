//! OpenAlex works search (<https://docs.openalex.org/api-entities/works>).

use serde_json::Value;

use crate::{Research, ResearchError, Work, WorkSource, normalize_doi};

const SERVICE: &str = "OpenAlex";

pub(crate) async fn search(r: &Research, query: &str, limit: usize) -> Result<Vec<Work>, ResearchError> {
    let mut url = url::Url::parse(&format!(
        "{}/works",
        r.config().openalex_base.trim_end_matches('/')
    ))
    .map_err(|e| ResearchError::Parse {
        service: SERVICE,
        detail: e.to_string(),
    })?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("search", query);
        q.append_pair("per-page", &limit.to_string());
        if let Some(m) = &r.config().mailto {
            q.append_pair("mailto", m);
        }
        if let Some(key) = r
            .config()
            .openalex_api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
        {
            q.append_pair("api_key", key.trim());
        }
    }
    let Some(body) = r.get_json(SERVICE, url).await? else {
        return Ok(Vec::new());
    };
    parse_results(&body)
}

pub(crate) fn parse_results(body: &Value) -> Result<Vec<Work>, ResearchError> {
    let results = body
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| ResearchError::Parse {
            service: SERVICE,
            detail: "no `results` array".into(),
        })?;
    Ok(results.iter().filter_map(parse_work).collect())
}

fn parse_work(v: &Value) -> Option<Work> {
    let title = v
        .get("display_name")
        .or_else(|| v.get("title"))
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    if title.is_empty() {
        return None;
    }
    let authors = v
        .get("authorships")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.pointer("/author/display_name").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let year = v
        .get("publication_year")
        .and_then(Value::as_i64)
        .and_then(|y| i32::try_from(y).ok());
    let venue = v
        .pointer("/primary_location/source/display_name")
        .and_then(Value::as_str)
        .map(str::to_string);
    let doi = v.get("doi").and_then(Value::as_str).and_then(normalize_doi);
    let url = v
        .pointer("/primary_location/landing_page_url")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| doi.as_ref().map(|d| format!("https://doi.org/{d}")));
    let oa_url = v
        .pointer("/open_access/oa_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let cited_by = v.get("cited_by_count").and_then(Value::as_u64);
    let abstract_text = v.get("abstract_inverted_index").and_then(rebuild_abstract);
    Some(Work {
        title,
        authors,
        year,
        venue,
        doi,
        url,
        oa_url,
        cited_by,
        abstract_text,
        source: WorkSource::OpenAlex,
    })
}

/// OpenAlex ships abstracts as `{word: [positions]}`; put the words back in order.
fn rebuild_abstract(index: &Value) -> Option<String> {
    let map = index.as_object()?;
    let mut slots: Vec<(u64, &str)> = Vec::new();
    for (word, positions) in map {
        for p in positions.as_array()?.iter().filter_map(Value::as_u64) {
            slots.push((p, word.as_str()));
        }
    }
    if slots.is_empty() {
        return None;
    }
    slots.sort_by_key(|(p, _)| *p);
    Some(slots.into_iter().map(|(_, w)| w).collect::<Vec<_>>().join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_page_is_normalised() {
        let body = serde_json::json!({
            "results": [{
                "id": "https://openalex.org/W1",
                "doi": "https://doi.org/10.1038/nature14539",
                "display_name": "Deep learning",
                "publication_year": 2015,
                "authorships": [
                    { "author": { "display_name": "Yann LeCun" } },
                    { "author": { "display_name": "Yoshua Bengio" } }
                ],
                "primary_location": { "landing_page_url": "https://www.nature.com/articles/nature14539",
                                      "source": { "display_name": "Nature" } },
                "open_access": { "is_oa": false, "oa_url": null },
                "cited_by_count": 70000,
                "abstract_inverted_index": { "Deep": [0], "learning": [1, 4], "allows": [2], "models": [3] }
            }, { "display_name": "" }]
        });
        let works = parse_results(&body).unwrap();
        assert_eq!(works.len(), 1, "untitled records are dropped");
        let w = &works[0];
        assert_eq!(w.title, "Deep learning");
        assert_eq!(w.authors, vec!["Yann LeCun", "Yoshua Bengio"]);
        assert_eq!(w.year, Some(2015));
        assert_eq!(w.venue.as_deref(), Some("Nature"));
        assert_eq!(w.doi.as_deref(), Some("10.1038/nature14539"));
        assert_eq!(w.oa_url, None);
        assert_eq!(w.cited_by, Some(70000));
        assert_eq!(
            w.abstract_text.as_deref(),
            Some("Deep learning allows models learning")
        );
    }

    #[test]
    fn a_body_without_results_is_an_error() {
        assert!(parse_results(&serde_json::json!({ "error": "bad" })).is_err());
    }
}
