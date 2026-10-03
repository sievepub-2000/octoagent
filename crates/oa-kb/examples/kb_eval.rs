//! Keyword retrieval of the knowledge base on one Markdown file, for comparing with other engines
//! (the WeKnora evaluation of 2026-10-03):
//!
//!     cargo run -p oa-kb --example kb_eval -- <file.md> <queries.txt> [top_k]
//!
//! Indexes the file as one page (chunks of 800 characters, the default `kb.chunk_chars`) in a
//! temporary index, then prints one JSON line per query: the query and its hits (heading path,
//! snippet without the « » marks, score).
#![allow(clippy::print_stdout, clippy::print_stderr)]

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(file), Some(queries)) = (args.first(), args.get(1)) else {
        eprintln!("usage: kb_eval <file.md> <queries.txt> [top_k]");
        std::process::exit(2);
    };
    let top_k = args.get(2).and_then(|k| k.parse().ok()).unwrap_or(3);
    let text = std::fs::read_to_string(file)?;
    let queries = std::fs::read_to_string(queries)?;
    let dir = tempfile::tempdir()?;
    let index = oa_kb::index::Index::open(&dir.path().join("index.db"))?;
    let chunks = index.upsert_page("doc.md", &text, 800)?;
    eprintln!("{chunks} chunks");
    for q in queries.lines().map(str::trim).filter(|q| !q.is_empty()) {
        let hits: Vec<serde_json::Value> = index
            .search(q, top_k, None)?
            .iter()
            .map(|h| {
                serde_json::json!({
                    "heading_path": h.heading_path,
                    "snippet": h.snippet.replace(['«', '»'], ""),
                    "score": h.score,
                })
            })
            .collect();
        println!("{}", serde_json::json!({ "query": q, "hits": hits }));
    }
    Ok(())
}
