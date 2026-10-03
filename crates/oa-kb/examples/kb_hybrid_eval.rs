//! Keyword vs hybrid (keyword + vectors) retrieval of the knowledge base, with a real embedding
//! model (2026-10-03):
//!
//!     cargo run -p oa-kb --example kb_hybrid_eval -- <file.md> <queries.txt> <embeddings base URL> [model] [top_k]
//!
//! The file is split at its `##` / `###` headings into one page per section, as a vault of notes
//! would be; each page is named after its heading. Every page is indexed for full text and
//! embedded through `POST <base>/embeddings` (OpenAI-compatible, e.g. the local bge-m3 service at
//! `http://127.0.0.1:8090/v1`). Prints one JSON line per query: the pages found by full text
//! alone and by the hybrid search, best first.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::sync::Arc;

use oa_kb::{Embedder, HybridConfig, HybridSearch, Index, VectorStore, vectors::BoxFuture};

struct Http {
    base: String,
    model: String,
    client: reqwest::Client,
}

impl Embedder for Http {
    fn model_id(&self) -> &str {
        &self.model
    }
    fn embed<'a>(&'a self, texts: &'a [String]) -> BoxFuture<'a, Result<Vec<Vec<f32>>, String>> {
        Box::pin(async move {
            let body = serde_json::json!({ "model": self.model, "input": texts });
            let reply: serde_json::Value = self
                .client
                .post(format!("{}/embeddings", self.base.trim_end_matches('/')))
                .json(&body)
                .send()
                .await
                .map_err(|e| e.to_string())?
                .error_for_status()
                .map_err(|e| e.to_string())?
                .json()
                .await
                .map_err(|e| e.to_string())?;
            let data = reply["data"].as_array().ok_or("no data")?;
            Ok(data
                .iter()
                .map(|d| {
                    d["embedding"]
                        .as_array()
                        .map(|v| v.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect())
                        .unwrap_or_default()
                })
                .collect())
        })
    }
}

/// `(page name, markdown)` per `##` / `###` section; text before the first heading is dropped.
fn sections(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let heading = line
            .strip_prefix("### ")
            .or_else(|| line.strip_prefix("## "))
            .map(str::trim);
        if let Some(h) = heading {
            out.push((format!("{h}.md"), format!("# {h}\n")));
        } else if let Some((_, body)) = out.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    out
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(file), Some(queries), Some(base)) = (args.first(), args.get(1), args.get(2)) else {
        eprintln!("usage: kb_hybrid_eval <file.md> <queries.txt> <embeddings base URL> [model] [top_k]");
        std::process::exit(2);
    };
    let model = args.get(3).cloned().unwrap_or_else(|| "bge-m3".into());
    let top_k = args.get(4).and_then(|k| k.parse().ok()).unwrap_or(3);
    let embedder = Arc::new(Http {
        base: base.clone(),
        model,
        client: reqwest::Client::builder().no_proxy().build()?,
    });
    let dir = tempfile::tempdir()?;
    let index = Arc::new(Index::open(&dir.path().join("index.db"))?);
    let vectors = Arc::new(VectorStore::open(&dir.path().join("vectors.db"))?);
    let started = std::time::Instant::now();
    let pages = sections(&std::fs::read_to_string(file)?);
    for (name, body) in &pages {
        index.upsert_page(name, body, 800)?;
        vectors
            .index_page(name, body, 800, embedder.as_ref(), oa_kb::Backoff::default())
            .await?;
    }
    eprintln!(
        "{} pages indexed and embedded in {:?}",
        pages.len(),
        started.elapsed()
    );
    let config = HybridConfig {
        query_timeout: std::time::Duration::from_secs(10),
        ..HybridConfig::default()
    };
    let hybrid = HybridSearch::new(index.clone(), vectors, Some(embedder), config);
    for q in std::fs::read_to_string(queries)?
        .lines()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    {
        let keyword: Vec<String> = index
            .search(q, top_k, None)?
            .into_iter()
            .map(|h| h.path)
            .collect();
        let t = std::time::Instant::now();
        let fused: Vec<String> = hybrid
            .search(q, top_k, None)
            .await?
            .into_iter()
            .map(|h| h.path)
            .collect();
        println!(
            "{}",
            serde_json::json!({ "query": q, "keyword": keyword, "hybrid": fused, "ms": t.elapsed().as_millis() as u64 })
        );
    }
    Ok(())
}
