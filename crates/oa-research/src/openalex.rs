//! OpenAlex works search (<https://docs.openalex.org/api-entities/works>).

use serde_json::Value;

use crate::{Research, ResearchError, Work, WorkSource, doi_is_reregistration, normalize_doi};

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
    // Catalogues re-date papers (a 2017 arXiv preprint shows up as 2025); the arXiv number in
    // any of the record's locations tells the real year.
    let arxiv = arxiv_id_of(v);
    let year = v
        .get("publication_year")
        .and_then(Value::as_i64)
        .and_then(|y| i32::try_from(y).ok());
    let year = match (year, arxiv.as_deref().and_then(arxiv_year)) {
        (Some(y), Some(a)) => Some(y.min(a)),
        (y, a) => y.or(a),
    };
    let venue = v
        .pointer("/primary_location/source/display_name")
        .and_then(Value::as_str)
        .map(str::to_string);
    let doi = best_doi(v, arxiv.as_deref());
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

/// URLs of every place the record lists (primary, other locations, best open-access one).
fn location_urls(v: &Value) -> Vec<&str> {
    let mut locations: Vec<&Value> = ["primary_location", "best_oa_location"]
        .iter()
        .filter_map(|k| v.get(*k))
        .collect();
    locations.extend(v.get("locations").and_then(Value::as_array).into_iter().flatten());
    let mut out: Vec<&str> = locations
        .into_iter()
        .flat_map(|l| ["landing_page_url", "pdf_url"].map(|k| l.get(k).and_then(Value::as_str)))
        .flatten()
        .collect();
    out.extend(v.pointer("/open_access/oa_url").and_then(Value::as_str));
    out
}

/// The new-style arXiv number (`YYMM.NNNNN`) in a URL or DOI, if any.
fn arxiv_id_in(s: &str) -> Option<String> {
    let lower = s.to_ascii_lowercase();
    let rest = ["arxiv.org/abs/", "arxiv.org/pdf/", "10.48550/arxiv."]
        .iter()
        .find_map(|m| lower.find(m).map(|i| &lower[i + m.len()..]))?;
    let id: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let (yymm, num) = id.split_once('.')?;
    let num = num.trim_end_matches('.');
    (yymm.len() == 4 && (4..=5).contains(&num.len()) && !num.contains('.')).then(|| format!("{yymm}.{num}"))
}

fn arxiv_id_of(v: &Value) -> Option<String> {
    let doi = v.get("doi").and_then(Value::as_str);
    doi.into_iter().chain(location_urls(v)).find_map(arxiv_id_in)
}

/// The year an arXiv number was issued: `1706.03762` → 2017 (new-style numbers start in 2007).
fn arxiv_year(id: &str) -> Option<i32> {
    let yy: i32 = id.get(0..2)?.parse().ok()?;
    let mm: i32 = id.get(2..4)?.parse().ok()?;
    ((7..=99).contains(&yy) && (1..=12).contains(&mm)).then_some(2000 + yy)
}

/// The DOI to show: the publisher's first, then the arXiv DOI, a re-registration last. Candidates
/// are the record's DOI and `doi.org` links among its locations.
fn best_doi(v: &Value, arxiv: Option<&str>) -> Option<String> {
    let mut candidates: Vec<String> = v
        .get("doi")
        .and_then(Value::as_str)
        .and_then(normalize_doi)
        .into_iter()
        .collect();
    candidates.extend(
        location_urls(v)
            .into_iter()
            .filter(|u| u.contains("doi.org/"))
            .filter_map(normalize_doi),
    );
    if let Some(id) = arxiv {
        candidates.push(format!("10.48550/arxiv.{id}"));
    }
    let rank = |d: &String| {
        if doi_is_reregistration(d) {
            2
        } else if d.starts_with("10.48550/arxiv") {
            1
        } else {
            0
        }
    };
    candidates.into_iter().min_by_key(rank)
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
    fn a_redated_preprint_takes_its_arxiv_year_and_doi() {
        // The shape of OpenAlex W2626778328 ("Attention Is All You Need") seen live: re-dated to
        // 2025 under a re-registration DOI, the arXiv copy only among the locations.
        let body = serde_json::json!({ "results": [{
            "display_name": "Attention Is All You Need",
            "publication_year": 2025,
            "doi": "https://doi.org/10.65215/2q58a426",
            "type": "preprint",
            "primary_location": { "landing_page_url": "https://doi.org/10.65215/2q58a426" },
            "locations": [
                { "landing_page_url": "https://doi.org/10.65215/2q58a426" },
                { "landing_page_url": "https://arxiv.org/abs/1706.03762",
                  "pdf_url": "https://arxiv.org/pdf/1706.03762v7" },
                { "landing_page_url": "https://doi.org/10.48550/arxiv.1706.03762" }
            ],
            "cited_by_count": 26936
        }]});
        let w = &parse_results(&body).unwrap()[0];
        assert_eq!(w.year, Some(2017));
        assert_eq!(w.doi.as_deref(), Some("10.48550/arxiv.1706.03762"));
    }

    #[test]
    fn a_publisher_doi_wins_over_the_arxiv_one() {
        let body = serde_json::json!({ "results": [{
            "display_name": "Some paper",
            "publication_year": 2019,
            "doi": "https://doi.org/10.1145/1234.5678",
            "locations": [{ "landing_page_url": "https://arxiv.org/abs/1812.01234" }]
        }]});
        let w = &parse_results(&body).unwrap()[0];
        assert_eq!(w.year, Some(2018), "the preprint came first");
        assert_eq!(w.doi.as_deref(), Some("10.1145/1234.5678"));
    }

    #[test]
    fn arxiv_numbers_are_read_from_urls_and_dois() {
        assert_eq!(
            arxiv_id_in("https://arxiv.org/pdf/1706.03762v7").as_deref(),
            Some("1706.03762")
        );
        assert_eq!(
            arxiv_id_in("https://arxiv.org/abs/2401.1234.").as_deref(),
            Some("2401.1234")
        );
        assert_eq!(
            arxiv_id_in("10.48550/arXiv.2310.06825").as_deref(),
            Some("2310.06825")
        );
        assert_eq!(
            arxiv_id_in("https://arxiv.org/abs/hep-th/9901001"),
            None,
            "old-style: no year rule"
        );
        assert_eq!(arxiv_id_in("https://example.org/1706.03762"), None);
        assert_eq!(arxiv_year("1706.03762"), Some(2017));
        assert_eq!(arxiv_year("0704.0001"), Some(2007));
        assert_eq!(arxiv_year("1713.00001"), None, "month 13");
    }

    #[test]
    fn a_body_without_results_is_an_error() {
        assert!(parse_results(&serde_json::json!({ "error": "bad" })).is_err());
    }
}
