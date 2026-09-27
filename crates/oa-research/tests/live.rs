//! Local's live queries (2026-09-27) against the real OpenAlex and Crossref. Ignored: they need
//! the network and the catalogues change. `OA_RESEARCH_MAILTO` is sent as the contact address.
//!
//! cargo test -p oa-research --test live -- --ignored --nocapture
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use oa_research::{Catalogue, Research, ResearchConfig, Work};

fn client() -> Research {
    Research::new(ResearchConfig {
        mailto: std::env::var("OA_RESEARCH_MAILTO")
            .ok()
            .filter(|m| m.contains('@')),
        ..ResearchConfig::default()
    })
    .unwrap()
}

fn show(query: &str, works: &[Work]) {
    println!("\n{query}");
    for w in works {
        println!(
            "  {:?} {} | {:?} | cited {:?} | {:?}",
            w.year, w.title, w.doi, w.cited_by, w.source
        );
    }
}

#[tokio::test]
#[ignore = "network"]
async fn a_title_search_finds_the_2017_paper() {
    let q = "attention is all you need transformer";
    let works = client().search(q, 5, Catalogue::All).await.unwrap();
    show(q, &works);
    assert!(
        works[0]
            .title
            .to_lowercase()
            .starts_with("attention is all you need")
    );
    assert_eq!(
        works[0].year,
        Some(2017),
        "the original record, not a re-registration"
    );
}

#[tokio::test]
#[ignore = "network"]
async fn author_and_venue_find_lecun_2015() {
    let q = "deep learning nature lecun";
    let works = client().search(q, 5, Catalogue::All).await.unwrap();
    show(q, &works);
    assert!(
        works
            .iter()
            .any(|w| w.doi.as_deref() == Some("10.1038/nature14539")),
        "LeCun, Bengio & Hinton 2015 in the first five"
    );
}

#[tokio::test]
#[ignore = "network"]
async fn a_chinese_query_returns_nothing_unrelated() {
    let q = "大语言模型 综述";
    let works = client().search(q, 5, Catalogue::All).await.unwrap();
    show(q, &works);
    for w in &works {
        let t = w.title.to_lowercase();
        assert!(
            ["语言", "模型", "综述"].iter().any(|k| t.contains(k)),
            "unrelated: {}",
            w.title
        );
    }
}
