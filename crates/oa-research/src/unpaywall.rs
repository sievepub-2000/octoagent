//! Unpaywall open-access lookup (<https://unpaywall.org/products/api>). Requires a contact e-mail.

use serde_json::Value;

use crate::{Research, ResearchError};

const SERVICE: &str = "Unpaywall";

/// The best free full-text URL for `doi`, preferring a PDF. `Ok(None)` if the work is not open access.
pub(crate) async fn best_oa_url(
    r: &Research,
    doi: &str,
    email: &str,
) -> Result<Option<String>, ResearchError> {
    let mut url = url::Url::parse(&format!(
        "{}/v2/",
        r.config().unpaywall_base.trim_end_matches('/')
    ))
    .map_err(|e| ResearchError::Parse {
        service: SERVICE,
        detail: e.to_string(),
    })?;
    url.path_segments_mut()
        .map_err(|()| ResearchError::Parse {
            service: SERVICE,
            detail: "base URL cannot take a path".into(),
        })?
        .pop_if_empty()
        .push(doi);
    url.query_pairs_mut().append_pair("email", email);
    let Some(body) = r.get_json(SERVICE, url).await? else {
        return Ok(None);
    };
    Ok(parse_best(&body))
}

pub(crate) fn parse_best(body: &Value) -> Option<String> {
    let loc = body.get("best_oa_location")?;
    ["url_for_pdf", "url"]
        .iter()
        .find_map(|k| loc.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pdf_link_is_preferred() {
        let body = serde_json::json!({ "best_oa_location": { "url": "https://a/landing", "url_for_pdf": "https://a/x.pdf" } });
        assert_eq!(parse_best(&body).as_deref(), Some("https://a/x.pdf"));
        let body =
            serde_json::json!({ "best_oa_location": { "url": "https://a/landing", "url_for_pdf": null } });
        assert_eq!(parse_best(&body).as_deref(), Some("https://a/landing"));
        assert_eq!(parse_best(&serde_json::json!({ "best_oa_location": null })), None);
    }
}
