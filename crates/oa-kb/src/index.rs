//! SQLite FTS5 full-text index over vault Markdown (§12.6).
//!
//! The database lives in the OctoAgent-owned directory
//! (`<managed_dir>/.octoagent/index.db`). Chunks are produced by
//! [`text_splitter::MarkdownSplitter`] and carry a heading path so results
//! can show where in the document they came from.

use std::collections::HashMap;
use std::path::Path;

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use text_splitter::{ChunkConfig, MarkdownSplitter};

use crate::error::KbError;
use crate::vault::sha256_hex;

/// Current index schema version recorded in `schema_version`.
const SCHEMA_VERSION: i64 = 1;

/// Max characters of a result snippet.
const SNIPPET_CHARS: usize = 300;

/// Floor added to every full-text score so it outranks the LIKE fallback's flat 0.1.
const FTS_SCORE_BASE: f32 = 1.0;

/// One search hit.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    /// Page path relative to the vault root.
    pub path: String,
    /// Page title.
    pub title: String,
    /// Heading path inside the page, e.g. `"A > B"`.
    pub heading_path: String,
    /// Snippet of at most 300 characters with the match marked by « ».
    pub snippet: String,
    /// Result score (higher is better).
    pub score: f32,
}

/// Statistics of a reindex run.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct IndexStats {
    /// Pages present in the vault.
    pub pages: u32,
    /// Chunks newly written.
    pub chunks: u32,
    /// Pages whose sha256 was unchanged (skipped).
    pub skipped: u32,
    /// Wall-clock duration in milliseconds.
    pub millis: u64,
}

/// A chunk produced from a page: heading path plus body.
#[derive(Clone, Debug)]
pub struct Chunk {
    /// Heading path ("A > B"), empty for the document preamble.
    pub heading_path: String,
    /// Chunk body.
    pub body: String,
}

/// Split Markdown into chunks and compute the page title.
///
/// The YAML header is dropped (never indexed). The title is the YAML `title`
/// key, else the first `#` heading, else the file stem of `file_name`.
pub(crate) fn split_page(markdown: &str, file_name: &str, chunk_chars: usize) -> (String, Vec<Chunk>) {
    let (yaml, body) = split_yaml(markdown);
    let yaml_title = yaml
        .iter()
        .find(|(k, _)| k == "title")
        .map(|(_, v)| v.clone())
        .filter(|v| !v.trim().is_empty());
    let first_heading = first_heading(&body);
    let title = yaml_title
        .or_else(|| first_heading.clone())
        .unwrap_or_else(|| stem_of(file_name));

    let mut lines: Vec<String> = Vec::new();
    let mut in_code = false;
    for line in body.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            in_code = !in_code;
            lines.push(line.to_string());
            continue;
        }
        if !in_code && t.starts_with('#') {
            // Put each ATX heading on its own line so the splitter can key
            // on it.
            let indent = &line[..line.len() - t.len()];
            lines.push(format!("{}{t}", indent.trim_end()));
        } else {
            lines.push(line.to_string());
        }
    }
    let normalized = lines.join("\n");

    let chunk_chars = chunk_chars.clamp(64, 200_000);
    let config = ChunkConfig::new(chunk_chars).with_trim(false);
    let splitter = MarkdownSplitter::new(config);
    let mut heading_stack: Vec<(usize, String)> = Vec::new();
    let mut out: Vec<Chunk> = Vec::new();
    for (_, chunk) in splitter.chunk_indices(&normalized) {
        let mut rest = chunk.trim();
        // A chunk normally opens with the heading(s) that introduce it. Peel those off to update
        // the heading stack and index what follows — treating the whole chunk as "a heading" and
        // skipping it would throw the section's text away, which is most of the document.
        while let Some((level, text, tail)) = leading_heading(rest) {
            while heading_stack.last().is_some_and(|(l, _)| *l >= level) {
                heading_stack.pop();
            }
            heading_stack.push((level, text));
            rest = tail.trim_start();
        }
        if rest.is_empty() {
            continue;
        }
        out.push(Chunk {
            heading_path: heading_path_of(&heading_stack),
            body: rest.to_string(),
        });
    }
    (title, out)
}

/// Split off a leading YAML header delimited by `---` lines.
fn split_yaml(markdown: &str) -> (Vec<(String, String)>, String) {
    let mut lines = markdown.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return (Vec::new(), markdown.to_string());
    }
    let mut yaml = Vec::new();
    let mut body_lines: Vec<&str> = Vec::new();
    let mut in_body = false;
    for line in lines {
        if in_body {
            body_lines.push(line);
            continue;
        }
        if line.trim_end() == "---" {
            in_body = true;
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim();
            let v = if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
                let inner = &v[1..v.len() - 1];
                inner
                    .replace("\\\"", "\"")
                    .replace("\\\\", "\\")
                    .replace("\\n", "\n")
            } else {
                v.to_string()
            };
            yaml.push((k.trim().to_string(), v));
        }
    }
    if !in_body {
        // Unterminated header: treat everything as YAML-less body.
        return (Vec::new(), markdown.to_string());
    }
    (yaml, body_lines.join("\n"))
}

fn first_heading(body: &str) -> Option<String> {
    let mut in_code = false;
    for line in body.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            continue;
        }
        if let Some(h) = atx_heading(t) {
            return Some(h.to_string());
        }
    }
    None
}

/// ATX heading text of a trimmed line (`## A` → `A`), if any.
pub(crate) fn heading_of(trimmed: &str) -> Option<&str> {
    if !trimmed.starts_with('#') {
        return None;
    }
    let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
    if hashes > 6 {
        return None;
    }
    let rest = &trimmed[hashes..];
    if rest.is_empty() {
        return Some("");
    }
    if rest.starts_with([' ', '\t']) {
        Some(rest.trim())
    } else {
        None
    }
}

fn atx_heading(trimmed: &str) -> Option<&str> {
    heading_of(trimmed)
}

/// Heading of a chunk if the chunk starts with one.
/// If `chunk` starts with an ATX heading, return its level, text and everything after that line.
fn leading_heading(chunk: &str) -> Option<(usize, String, &str)> {
    let (first, tail) = chunk.split_once('\n').unwrap_or((chunk, ""));
    let trimmed = first.trim_start();
    let text = atx_heading(trimmed)?;
    if text.is_empty() {
        return None;
    }
    let level = trimmed.bytes().take_while(|b| *b == b'#').count();
    Some((level, text.to_string(), tail))
}

/// "A > B" for the current heading stack.
///
/// A lone level-1 heading is the page title, which is reported separately — text sitting directly
/// under it is the document's preamble and gets no path.
fn heading_path_of(stack: &[(usize, String)]) -> String {
    if stack.len() <= 1 && stack.first().is_some_and(|(level, _)| *level == 1) {
        return String::new();
    }
    stack
        .iter()
        .map(|(_, t)| t.as_str())
        .collect::<Vec<_>>()
        .join(" > ")
}

fn stem_of(file_name: &str) -> String {
    Path::new(file_name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "未命名".to_string())
}

/// Build the FTS5 match expression: every whitespace-separated word becomes
/// a quoted phrase (internal `"` doubled), words are OR-ed together.
/// Returns `None` when no usable word is present.
pub(crate) fn fts_expr(query: &str) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for word in query.split_whitespace() {
        // Strip the characters FTS5 reads as syntax, quotes included: the word is re-quoted
        // below, and a user-typed quote would otherwise end up doubled inside the phrase and
        // match a literal `"` instead of the word.
        let w = word
            .trim_matches(|c: char| matches!(c, '*' | '(' | ')' | '[' | ']' | '^' | '+' | '-' | ':' | '"'));
        if w.chars().count() < 3 {
            continue;
        }
        parts.push(format!("\"{}\"", w.replace('"', "\"\"")));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" OR "))
    }
}

/// Words too short for the trigram tokenizer; served by the LIKE fallback.
fn short_words(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| matches!(c, '*' | '(' | ')' | '[' | ']' | '^' | '+' | '-' | ':'))
                .to_string()
        })
        .filter(|w| !w.is_empty() && w.chars().count() < 3)
        .collect()
}

/// Words that carry a Chinese question rather than its subject (怎么、哪里、是什么…), and particles.
/// Longer ones first: they are matched greedily.
const CJK_STOP: &[&str] = &[
    "能不能",
    "有没有",
    "有哪些",
    "是什么",
    "在哪里",
    "怎么样",
    "为什么",
    "哪几种",
    "怎么",
    "怎样",
    "如何",
    "什么",
    "哪里",
    "哪儿",
    "哪个",
    "哪些",
    "哪种",
    "几种",
    "是否",
    "能否",
    "可以",
    "请问",
    "一下",
    "我的",
    "我们",
    "你们",
    "在哪",
    "的",
    "了",
    "吗",
    "呢",
    "吧",
    "啊",
    "和",
    "与",
    "及",
    "或",
    "把",
    "被",
    "在",
    "是",
    "有",
    "我",
    "你",
];

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}' | '\u{f900}'..='\u{faff}')
}

/// A question decomposed for matching without a word segmenter: the Chinese runs split at the
/// words in [`CJK_STOP`], and the other words (ASCII, two letters or more), lower-cased.
#[derive(Debug, Default, PartialEq)]
struct Terms {
    segments: Vec<String>,
    words: Vec<String>,
}

impl Terms {
    fn of(query: &str) -> Terms {
        let mut t = Terms::default();
        let chars: Vec<char> = query.chars().collect();
        let mut i = 0;
        let mut seg = String::new();
        let mut word = String::new();
        let flush = |s: &mut String, out: &mut Vec<String>| {
            if !s.is_empty() {
                out.push(std::mem::take(s));
            }
        };
        while i < chars.len() {
            let c = chars[i];
            if is_cjk(c) {
                flush(&mut word, &mut t.words);
                let rest: String = chars[i..chars.len().min(i + 3)].iter().collect();
                if let Some(stop) = CJK_STOP.iter().find(|s| rest.starts_with(**s)) {
                    flush(&mut seg, &mut t.segments);
                    i += stop.chars().count();
                    continue;
                }
                seg.push(c);
            } else if c.is_alphanumeric() {
                flush(&mut seg, &mut t.segments);
                word.extend(c.to_lowercase());
            } else {
                flush(&mut seg, &mut t.segments);
                flush(&mut word, &mut t.words);
            }
            i += 1;
        }
        flush(&mut seg, &mut t.segments);
        flush(&mut word, &mut t.words);
        t.words.retain(|w| w.chars().count() >= 2);
        t.segments.retain(|s| s.chars().count() >= 2);
        t
    }

    /// Overlapping `n`-character pieces of the Chinese segments.
    fn grams(&self, n: usize) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for s in &self.segments {
            let cs: Vec<char> = s.chars().collect();
            for w in cs.windows(n) {
                let g: String = w.iter().collect();
                if !out.contains(&g) {
                    out.push(g);
                }
            }
        }
        out
    }

    /// Share of the question's pieces (two-character pieces, words counting double) found in
    /// `body`, 0..=1.
    fn coverage(&self, body: &str) -> f32 {
        let lower = body.to_lowercase();
        let grams = self.grams(2);
        let total = grams.len() + 2 * self.words.len();
        if total == 0 {
            return 0.0;
        }
        let found = grams.iter().filter(|g| body.contains(g.as_str())).count()
            + 2 * self.words.iter().filter(|w| lower.contains(w.as_str())).count();
        found as f32 / total as f32
    }
}

/// Scores of hits found by the question's pieces: below any full-text match of the query
/// itself ([`FTS_SCORE_BASE`]), above the flat LIKE fallback (0.1).
const PIECES_SCORE_BASE: f32 = 0.2;
const PIECES_SCORE_SPAN: f32 = 0.7;
/// A chunk must hold at least this share of the question's pieces.
const PIECES_MIN_COVERAGE: f32 = 0.3;

fn escape_like(word: &str) -> String {
    // SQLite LIKE has no default escape character, so `%` and `_` are
    // stripped from the bound pattern instead of being backslash-escaped.
    word.replace(['%', '_'], "")
}

const LIKE_SQL: &str = "SELECT c.path, p.title, c.heading_path, c.body
             FROM chunks c JOIN pages p ON p.path = c.path
             WHERE c.body LIKE ?1 ORDER BY c.rowid DESC LIMIT ?2";

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

/// Mark the first occurrence of any query word with « ».
fn make_snippet(body: &str, query: &str) -> String {
    let words: Vec<String> = query
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| matches!(c, '*' | '(' | ')' | '[' | ']' | '^' | '+' | '-' | ':'))
                .to_string()
        })
        .filter(|w| !w.is_empty())
        .collect();
    // ASCII case folding keeps every byte where it was, so an index found in `lower` is valid in
    // `body`; full Unicode lowercasing changes lengths (the Kelvin sign, dotted capital I …) and
    // the slices below would land mid-character or on the wrong words.
    let lower = body.to_ascii_lowercase();
    let mut best: Option<usize> = None;
    for w in &words {
        let wl = w.to_ascii_lowercase();
        if wl.is_empty() {
            continue;
        }
        if let Some(byte_idx) = lower.find(&wl) {
            let dominated = best.is_some_and(|b| b <= byte_idx);
            if !dominated {
                best = Some(byte_idx);
            }
        }
    }
    let body = match best {
        Some(b) => {
            let wlen = words
                .iter()
                .map(|w| {
                    let wl = w.to_ascii_lowercase();
                    if lower[b..].starts_with(&wl) { wl.len() } else { 0 }
                })
                .find(|n| *n > 0)
                .unwrap_or(0);
            let end = b.saturating_add(wlen);
            let mut s = String::with_capacity(body.len() + 4);
            s.push_str(&body[..b]);
            s.push('«');
            s.push_str(&body[b..end]);
            s.push('»');
            s.push_str(&body[end..]);
            s
        }
        None => body.to_string(),
    };
    truncate_chars(&body, SNIPPET_CHARS)
}

/// FTS5 index over the vault's Markdown pages.
pub struct Index {
    conn: Mutex<Connection>,
}

impl Index {
    /// Open (creating if needed) the index database and ensure the schema.
    pub fn open(db_path: &Path) -> Result<Index, KbError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn =
            Connection::open(db_path).map_err(|e| KbError::Invalid(format!("cannot open index db: {e}")))?;
        // Other processes (the guard's upkeep worker, its health check) use the same file.
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .and_then(|()| conn.pragma_update(None, "journal_mode", "WAL"))
            // WAL is safe with fewer syncs, and its file is cut back after checkpoints.
            .and_then(|()| conn.pragma_update(None, "synchronous", "NORMAL"))
            .and_then(|()| conn.pragma_update(None, "journal_size_limit", 4_194_304))
            .and_then(|_| conn.pragma_update(None, "foreign_keys", "ON"))
            .map_err(|e| KbError::Invalid(format!("index db pragma failed: {e}")))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS pages (
                 path TEXT PRIMARY KEY,
                 title TEXT NOT NULL,
                 sha256 TEXT NOT NULL,
                 mtime INTEGER NOT NULL,
                 -- Deliberately not called `chunks`: that is the FTS5 table's name, and a column
                 -- sharing it makes `bm25(chunks)` ambiguous in any query that mentions both.
                 chunk_count INTEGER NOT NULL
             );
             CREATE VIRTUAL TABLE IF NOT EXISTS chunks USING fts5(
                 path UNINDEXED,
                 heading_path,
                 body,
                 tokenize='trigram'
             );",
        )
        .map_err(|e| KbError::Invalid(format!("index schema failed: {e}")))?;
        let version: Option<i64> = conn
            .query_row("SELECT version FROM schema_version LIMIT 1", [], |r| r.get(0))
            .optional()
            .map_err(|e| KbError::Invalid(format!("index version read failed: {e}")))?;
        match version {
            None => {
                conn.execute(
                    "INSERT INTO schema_version (version) VALUES (?1)",
                    params![SCHEMA_VERSION],
                )
                .map_err(|e| KbError::Invalid(format!("index version write failed: {e}")))?;
            }
            Some(v) if v > SCHEMA_VERSION => {
                return Err(KbError::Invalid(format!(
                    "index schema version {v} is newer than this build supports"
                )));
            }
            Some(v) => {
                conn.execute("UPDATE schema_version SET version = ?1", params![SCHEMA_VERSION])
                    .map_err(|e| KbError::Invalid(format!("index version upgrade failed: {e}")))?;
                let _ = v;
            }
        }
        Ok(Index {
            conn: Mutex::new(conn),
        })
    }

    /// (Re-)index one page: split into chunks and replace the old rows.
    /// Returns the number of chunks written.
    pub fn upsert_page(&self, rel: &str, markdown: &str, chunk_chars: usize) -> Result<u32, KbError> {
        self.upsert_page_at(rel, markdown, None, chunk_chars)
    }

    /// Same as [`Index::upsert_page`] but records the file mtime when known.
    pub(crate) fn upsert_page_at(
        &self,
        rel: &str,
        markdown: &str,
        mtime_ms: Option<i64>,
        chunk_chars: usize,
    ) -> Result<u32, KbError> {
        let rel = rel.replace('\\', "/");
        let file_name = rel.rsplit('/').next().unwrap_or(rel.as_str());
        let (title, chunks) = split_page(markdown, file_name, chunk_chars);
        let sha = sha256_hex(markdown.as_bytes());
        let mtime = mtime_ms.unwrap_or(0);
        let mut guard = self.conn.lock();
        let tx = guard
            .transaction()
            .map_err(|e| KbError::Invalid(format!("index tx failed: {e}")))?;
        tx.execute("DELETE FROM chunks WHERE path = ?1", params![rel])
            .and_then(|_| {
                tx.execute(
                    "INSERT OR REPLACE INTO pages (path, title, sha256, mtime, chunk_count) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![rel, title, sha, mtime, chunks.len() as i64],
                )
            })
            .map_err(|e| KbError::Invalid(format!("index write failed: {e}")))?;
        for c in &chunks {
            tx.execute(
                "INSERT INTO chunks (path, heading_path, body) VALUES (?1, ?2, ?3)",
                params![rel, c.heading_path, c.body],
            )
            .map_err(|e| KbError::Invalid(format!("index write failed: {e}")))?;
        }
        tx.commit()
            .map_err(|e| KbError::Invalid(format!("index commit failed: {e}")))?;
        Ok(chunks.len() as u32)
    }

    /// Remove a page and its chunks from the index.
    pub fn remove_page(&self, rel: &str) -> Result<(), KbError> {
        let rel = rel.replace('\\', "/");
        let mut guard = self.conn.lock();
        let tx = guard
            .transaction()
            .map_err(|e| KbError::Invalid(format!("index tx failed: {e}")))?;
        tx.execute("DELETE FROM chunks WHERE path = ?1", params![rel])
            .and_then(|_| tx.execute("DELETE FROM pages WHERE path = ?1", params![rel]))
            .map_err(|e| KbError::Invalid(format!("index delete failed: {e}")))?;
        tx.commit()
            .map_err(|e| KbError::Invalid(format!("index commit failed: {e}")))?;
        Ok(())
    }

    /// Stored sha256 of an indexed page, if present.
    pub fn page_hash(&self, rel: &str) -> Result<Option<String>, KbError> {
        let rel = rel.replace('\\', "/");
        let guard = self.conn.lock();
        guard
            .query_row("SELECT sha256 FROM pages WHERE path = ?1", params![rel], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .map_err(|e| KbError::Invalid(format!("index read failed: {e}")))
    }

    /// Full-text search. `folder` restricts hits to pages under a
    /// top-level-relative subtree (e.g. `"wiki"`).
    pub fn search(&self, query: &str, top_k: usize, folder: Option<&str>) -> Result<Vec<Hit>, KbError> {
        if query.trim().is_empty() || top_k == 0 {
            return Ok(Vec::new());
        }
        let folder = folder.map(|f| f.replace('\\', "/"));
        let guard = self.conn.lock();
        let mut hits: HashMap<String, Hit> = HashMap::new();

        if let Some(expr) = fts_expr(query) {
            // The FTS5 table must not be aliased: `MATCH` and `bm25()` both take the table name,
            // and an alias puts that name out of scope (SQLite then reads `chunks` as a column).
            let sql = "SELECT chunks.path, p.title, chunks.heading_path, chunks.body, -bm25(chunks) AS score
                 FROM chunks JOIN pages p ON p.path = chunks.path
                 WHERE chunks MATCH ?1 ORDER BY score DESC LIMIT ?2";
            let mut stmt = guard
                .prepare(sql)
                .map_err(|e| KbError::Invalid(format!("index query failed: {e}")))?;
            let rows = stmt
                .query_map(params![expr, (top_k.saturating_mul(8) + 16) as i64], |row| {
                    let path: String = row.get(0)?;
                    let title: String = row.get(1)?;
                    let heading_path: String = row.get(2)?;
                    let body: String = row.get(3)?;
                    let score: f64 = row.get(4)?;
                    Ok((path, title, heading_path, body, score))
                })
                .map_err(|e| KbError::Invalid(format!("index query failed: {e}")))?;
            for row in rows {
                let (path, title, heading_path, body, score) =
                    row.map_err(|e| KbError::Invalid(format!("index row failed: {e}")))?;
                if let Some(f) = &folder {
                    if !in_folder(&path, f) {
                        continue;
                    }
                }
                let hit = Hit {
                    path: path.clone(),
                    title,
                    heading_path,
                    snippet: make_snippet(&body, query),
                    // bm25 approaches zero when every indexed page matches (its IDF term
                    // vanishes), so lift full-text hits above the LIKE fallback's flat 0.1 —
                    // an indexed match is always the better answer. Relative order is kept.
                    score: FTS_SCORE_BASE + score as f32,
                };
                let keep = hits.get(&path).is_none_or(|old| hit.score > old.score);
                if keep {
                    hits.insert(path, hit);
                }
            }
        }

        for w in short_words(query) {
            let sql = LIKE_SQL;
            let mut stmt = guard
                .prepare(sql)
                .map_err(|e| KbError::Invalid(format!("index query failed: {e}")))?;
            let rows = stmt
                .query_map(
                    params![
                        format!("%{}%", escape_like(&w)),
                        (top_k.saturating_mul(8) + 16) as i64
                    ],
                    |row| {
                        let path: String = row.get(0)?;
                        let title: String = row.get(1)?;
                        let heading_path: String = row.get(2)?;
                        let body: String = row.get(3)?;
                        Ok((path, title, heading_path, body))
                    },
                )
                .map_err(|e| KbError::Invalid(format!("index query failed: {e}")))?;
            for row in rows {
                let (path, title, heading_path, body) =
                    row.map_err(|e| KbError::Invalid(format!("index row failed: {e}")))?;
                if let Some(f) = &folder {
                    if !in_folder(&path, f) {
                        continue;
                    }
                }
                let hit = Hit {
                    path: path.clone(),
                    title,
                    heading_path,
                    snippet: make_snippet(&body, query),
                    score: 0.1,
                };
                let keep = hits.get(&path).is_none_or(|old| hit.score > old.score);
                if keep {
                    hits.insert(path, hit);
                }
            }
        }

        // A question in Chinese ("怎么设置开机自动启动") is one long "word": as a phrase it is
        // rarely in the text. When the query holds such a run and the passes above found too
        // little, its pieces are matched instead and chunks scored by how many they contain.
        if hits.len() < top_k
            && query
                .split_whitespace()
                .any(|w| w.chars().filter(|c| is_cjk(*c)).count() >= 3)
        {
            let terms = Terms::of(query);
            let limit = (top_k.saturating_mul(8) + 16) as i64;
            let mut rows: Vec<(String, String, String, String)> = Vec::new();
            let mut fts_terms: Vec<String> = terms.grams(3);
            fts_terms.extend(terms.words.iter().filter(|w| w.chars().count() >= 3).cloned());
            if !fts_terms.is_empty() {
                let expr = fts_terms
                    .iter()
                    .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
                    .collect::<Vec<_>>()
                    .join(" OR ");
                let sql = "SELECT chunks.path, p.title, chunks.heading_path, chunks.body
                     FROM chunks JOIN pages p ON p.path = chunks.path
                     WHERE chunks MATCH ?1 ORDER BY bm25(chunks) LIMIT ?2";
                let mut stmt = guard
                    .prepare(sql)
                    .map_err(|e| KbError::Invalid(format!("index query failed: {e}")))?;
                let found = stmt
                    .query_map(params![expr, limit], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })
                    .map_err(|e| KbError::Invalid(format!("index query failed: {e}")))?;
                for row in found {
                    rows.push(row.map_err(|e| KbError::Invalid(format!("index row failed: {e}")))?);
                }
            }
            // Two-character pieces (开机, 卸载) are below the trigram tokenizer.
            let mut short: Vec<String> = terms.grams(2);
            short.extend(terms.words.iter().filter(|w| w.chars().count() == 2).cloned());
            for piece in short {
                let mut stmt = guard
                    .prepare(LIKE_SQL)
                    .map_err(|e| KbError::Invalid(format!("index query failed: {e}")))?;
                let found = stmt
                    .query_map(params![format!("%{}%", escape_like(&piece)), limit], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })
                    .map_err(|e| KbError::Invalid(format!("index query failed: {e}")))?;
                for row in found {
                    rows.push(row.map_err(|e| KbError::Invalid(format!("index row failed: {e}")))?);
                }
            }
            let marks: String = terms
                .grams(2)
                .into_iter()
                .chain(terms.words.iter().cloned())
                .collect::<Vec<_>>()
                .join(" ");
            for (path, title, heading_path, body) in rows {
                if let Some(f) = &folder {
                    if !in_folder(&path, f) {
                        continue;
                    }
                }
                let coverage = terms.coverage(&body);
                if coverage < PIECES_MIN_COVERAGE {
                    continue;
                }
                let score = PIECES_SCORE_BASE + PIECES_SCORE_SPAN * coverage;
                if hits.get(&path).is_some_and(|old| old.score >= score) {
                    continue;
                }
                let snippet = make_snippet(&body, &marks);
                hits.insert(
                    path.clone(),
                    Hit {
                        path,
                        title,
                        heading_path,
                        snippet,
                        score,
                    },
                );
            }
        }

        let mut out: Vec<Hit> = hits.into_values().collect();
        out.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.path.cmp(&b.path))
        });
        out.truncate(top_k);
        Ok(out)
    }

    /// All indexed paths (for reindex bookkeeping).
    pub(crate) fn all_paths(&self) -> Result<Vec<String>, KbError> {
        let guard = self.conn.lock();
        let mut stmt = guard
            .prepare("SELECT path FROM pages")
            .map_err(|e| KbError::Invalid(format!("index read failed: {e}")))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| KbError::Invalid(format!("index read failed: {e}")))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| KbError::Invalid(format!("index row failed: {e}")))?);
        }
        Ok(out)
    }

    /// Total page / chunk counts.
    #[allow(dead_code)] // reserved for the UI stats panel (later cards)
    pub(crate) fn counts(&self) -> Result<(u32, u32), KbError> {
        let guard = self.conn.lock();
        let pages: i64 = guard
            .query_row("SELECT count(*) FROM pages", [], |r| r.get(0))
            .map_err(|e| KbError::Invalid(format!("index read failed: {e}")))?;
        let chunks: i64 = guard
            .query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))
            .map_err(|e| KbError::Invalid(format!("index read failed: {e}")))?;
        Ok((pages.max(0) as u32, chunks.max(0) as u32))
    }
}

fn in_folder(path: &str, folder: &str) -> bool {
    let f = folder.trim_matches('/');
    f.is_empty() || path == f || path.starts_with(&format!("{f}/"))
}

#[cfg(test)]
mod snippet_tests {
    use super::make_snippet;

    #[test]
    fn a_word_is_marked_where_it_is() {
        assert_eq!(
            make_snippet("The Budget for 2026", "budget"),
            "The «Budget» for 2026"
        );
        assert_eq!(make_snippet("年度预算说明", "预算"), "年度«预算»说明");
    }

    /// Characters whose lowercase has another length (the Kelvin sign is three bytes, "k" one)
    /// used to shift the index and slice mid-character.
    #[test]
    fn length_changing_case_does_not_break_the_slices() {
        let s = make_snippet("\u{212A}elvin \u{130}stanbul budget", "budget");
        assert!(s.contains("«budget»"), "{s}");
    }
}
