//! End-to-end through real HTTP: a local server stands in for OpenAlex, Crossref and Unpaywall.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use oa_research::{Catalogue, Research, ResearchConfig, Verdict, WorkSource};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn openalex_page() -> String {
    serde_json::json!({ "results": [{
        "doi": "https://doi.org/10.1038/nature14539",
        "display_name": "Deep learning",
        "publication_year": 2015,
        "authorships": [{ "author": { "display_name": "Yann LeCun" } }],
        "primary_location": { "source": { "display_name": "Nature" } },
        "open_access": { "oa_url": null },
        "cited_by_count": 1
    }]})
    .to_string()
}

fn crossref_item(doi: &str, title: &str, family: &str, year: i64) -> serde_json::Value {
    serde_json::json!({
        "DOI": doi, "title": [title], "author": [{ "given": "A", "family": family }],
        "issued": { "date-parts": [[year]] }, "container-title": ["Journal"]
    })
}

static FLAKY_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Routes by request line; returns (status, body).
fn route(request_line: &str) -> (u16, String) {
    let path = request_line.split_whitespace().nth(1).unwrap_or("/");
    // Rate limited once, then fine.
    if let Some(rest) = path.strip_prefix("/flaky") {
        if FLAKY_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            return (429, "slow down".into());
        }
        return route(&format!("GET {rest} HTTP/1.1"));
    }
    if path.starts_with("/busy") {
        return (429, "slow down".into());
    }
    if path.contains("api_key=secret-key") {
        return (200, openalex_page());
    }
    if path.starts_with("/works?search=") {
        return (200, openalex_page());
    }
    if path.starts_with("/works?query.bibliographic=") {
        let items = vec![crossref_item(
            "10.1000/rice",
            "Rice cultivation in the Yangtze delta",
            "Wang",
            2011,
        )];
        return (
            200,
            serde_json::json!({ "message": { "items": items } }).to_string(),
        );
    }
    if path.starts_with("/works?query=") {
        let items = vec![
            crossref_item("10.1038/nature14539", "Deep learning", "LeCun", 2015),
            crossref_item("10.1000/extra", "Deep learning in practice", "Doe", 2019),
        ];
        return (
            200,
            serde_json::json!({ "message": { "items": items } }).to_string(),
        );
    }
    if path.starts_with("/works/10.1038%2Fnature14539") || path.starts_with("/works/10.1038/nature14539") {
        let item = crossref_item("10.1038/nature14539", "Deep learning", "LeCun", 2015);
        return (200, serde_json::json!({ "message": item }).to_string());
    }
    if path.starts_with("/works/") {
        return (404, "Resource not found.".into());
    }
    if path.starts_with("/v2/10.1000") {
        return (
            200,
            serde_json::json!({ "best_oa_location": { "url_for_pdf": "https://oa.example/extra.pdf" } })
                .to_string(),
        );
    }
    if path.starts_with("/v2/") {
        return (200, serde_json::json!({ "best_oa_location": null }).to_string());
    }
    (500, "unexpected".into())
}

async fn serve() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut total = 0;
                while total < buf.len() {
                    let n = sock.read(&mut buf[total..]).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    total += n;
                    if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&buf[..total]).into_owned();
                let (status, body) = route(req.lines().next().unwrap_or(""));
                let retry = if status == 429 { "Retry-After: 1\r\n" } else { "" };
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{retry}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(body.as_bytes()).await;
            });
        }
    });
    base
}

async fn client(mailto: Option<&str>) -> Arc<Research> {
    let base = serve().await;
    let cfg = ResearchConfig {
        mailto: mailto.map(str::to_string),
        openalex_base: base.clone(),
        crossref_base: base.clone(),
        unpaywall_base: base,
        ..ResearchConfig::default()
    };
    Arc::new(Research::new(cfg).unwrap())
}

#[tokio::test]
async fn search_merges_catalogues_without_duplicate_dois_and_fills_open_access() {
    let r = client(Some("dev@example.com")).await;
    let works = r.search("deep learning", 5, Catalogue::All).await.unwrap();
    let dois: Vec<_> = works.iter().map(|w| w.doi.as_deref().unwrap_or("")).collect();
    assert_eq!(
        dois,
        vec!["10.1038/nature14539", "10.1000/extra"],
        "OpenAlex first, Crossref duplicate dropped"
    );
    assert_eq!(works[0].source, WorkSource::OpenAlex);
    assert_eq!(
        works[1].oa_url.as_deref(),
        Some("https://oa.example/extra.pdf"),
        "Unpaywall filled the gap"
    );
    assert_eq!(works[0].oa_url, None);
}

#[tokio::test]
async fn open_access_lookup_needs_a_contact_email() {
    let r = client(None).await;
    let works = r.search("deep learning", 5, Catalogue::Crossref).await.unwrap();
    assert!(works.iter().all(|w| w.oa_url.is_none()));
}

#[tokio::test]
async fn a_correct_reference_with_a_doi_is_verified() {
    let r = client(None).await;
    let v = r
        .verify("LeCun Y. Deep learning. Nature, 2015. https://doi.org/10.1038/nature14539")
        .await
        .unwrap();
    assert_eq!(v.verdict, Verdict::Verified, "{:?}", v.notes);
    assert_eq!(v.doi_in_citation.as_deref(), Some("10.1038/nature14539"));
}

#[tokio::test]
async fn an_unregistered_doi_is_reported_as_not_found() {
    let r = client(None).await;
    let v = r
        .verify("Smith J. A made-up study. Journal of Things, 2020. doi:10.9999/fake.123")
        .await
        .unwrap();
    assert_eq!(v.verdict, Verdict::NotFound);
    assert!(v.record.is_none());
}

#[tokio::test]
async fn a_reference_without_doi_that_matches_nothing_is_not_found() {
    let r = client(None).await;
    let v = r
        .verify("Zhao Q. Quantum knitting of hyperbolic scarves. Imaginary Letters, 2022.")
        .await
        .unwrap();
    assert_eq!(v.verdict, Verdict::NotFound);
}

#[tokio::test]
async fn a_rate_limited_call_is_retried_once_after_the_wait() {
    let base = serve().await;
    let cfg = |openalex: String| ResearchConfig {
        openalex_base: openalex,
        retry_wait_cap: std::time::Duration::from_millis(20),
        ..ResearchConfig::default()
    };
    let r = Research::new(cfg(format!("{base}/flaky"))).unwrap();
    let works = r.search("deep learning", 3, Catalogue::OpenAlex).await.unwrap();
    assert_eq!(works.len(), 1, "second attempt succeeded");
    let busy = Research::new(cfg(format!("{base}/busy"))).unwrap();
    let err = busy
        .search("deep learning", 3, Catalogue::OpenAlex)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("429"), "{err}");
}

#[tokio::test]
async fn the_openalex_key_is_sent_when_set() {
    let base = serve().await;
    let r = Research::new(ResearchConfig {
        openalex_base: format!("{base}/keyed"),
        openalex_api_key: Some(" secret-key ".into()),
        ..ResearchConfig::default()
    })
    .unwrap();
    assert_eq!(
        r.search("deep learning", 3, Catalogue::OpenAlex)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_server_error_surfaces_as_an_error_not_an_empty_result() {
    let base = serve().await;
    let cfg = ResearchConfig {
        openalex_base: format!("{base}/boom"),
        crossref_base: format!("{base}/boom"),
        ..ResearchConfig::default()
    };
    let r = Research::new(cfg).unwrap();
    assert!(r.search("x", 3, Catalogue::All).await.is_err());
}
