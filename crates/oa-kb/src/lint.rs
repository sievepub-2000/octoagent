//! Vault health checks (§12.7 `kb.lint`): broken links, orphans, missing
//! sources, pages missing from index.md, duplicate titles.

use std::collections::{HashMap, HashSet};

use crate::error::KbError;
use crate::vault::Vault;

/// One problem found by [`lint`].
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LintIssue {
    /// A `[[wiki link]]` target does not resolve to any page.
    BrokenLink {
        /// Page containing the link.
        page: String,
        /// Link target as written.
        target: String,
    },
    /// A `wiki/` page no other page (or index.md) links to.
    Orphan {
        /// Page path.
        page: String,
    },
    /// A `wiki/` page without any link into `raw/` and no 来源 section.
    MissingSource {
        /// Page path.
        page: String,
    },
    /// A `wiki/` page not mentioned in index.md.
    NotInIndex {
        /// Page path.
        page: String,
    },
    /// Several pages share the same title.
    DuplicateTitle {
        /// The duplicated title.
        title: String,
        /// Pages carrying it (sorted).
        pages: Vec<String>,
    },
}

/// Extract `[[target]]` wiki-link targets (aliases `|` and sections `#`
/// stripped), ignoring fenced code blocks and inline code.
pub fn extract_wikilinks(markdown: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_code = false;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            continue;
        }
        // Remove inline code spans before scanning for links.
        let scrubbed = strip_inline_code(line);
        let bytes = scrubbed.as_bytes();
        let mut i = 0usize;
        while i + 1 < bytes.len() {
            if bytes[i] == b'[' && bytes[i + 1] == b'[' {
                if let Some(rel_end) = scrubbed[i + 2..].find("]]") {
                    let inner = &scrubbed[i + 2..i + 2 + rel_end];
                    let target = inner
                        .split('|')
                        .next()
                        .unwrap_or("")
                        .split('#')
                        .next()
                        .unwrap_or("")
                        .trim();
                    if !target.is_empty() {
                        out.push(target.to_string());
                    }
                    i += 2 + rel_end + 2;
                    continue;
                }
            }
            i += 1;
        }
    }
    out
}

/// Remove the content of paired inline-code spans on one line.
fn strip_inline_code(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_code = false;
    let mut prev_backtick = false;
    for c in line.chars() {
        if c == '`' {
            if !prev_backtick {
                in_code = !in_code;
            }
            prev_backtick = !prev_backtick;
            continue;
        }
        prev_backtick = false;
        if !in_code {
            out.push(c);
        }
    }
    out
}

/// Page identity for wiki links: relative path without the `.md` extension.
fn page_id(rel: &str) -> String {
    let unified = rel.replace('\\', "/");
    unified.strip_suffix(".md").unwrap_or(&unified).to_string()
}

/// True for a vault's index page. Note the comparison is against the *id*, which `page_id` has
/// already stripped of its `.md` suffix — comparing with "index.md" here would never match.
fn is_index(rel: &str) -> bool {
    let id = page_id(rel);
    id == "index" || id.ends_with("/index")
}

fn file_stem(rel: &str) -> String {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    base.strip_suffix(".md").unwrap_or(base).to_string()
}

fn has_source_section(text: &str) -> bool {
    let mut in_code = false;
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            continue;
        }
        if let Some(h) = crate::index::heading_of(t) {
            let h = h.trim_end_matches([':', '：']);
            if h == "来源" || h.ends_with("来源") {
                return true;
            }
        }
    }
    false
}

fn read(vault: &Vault, rel: &str) -> Result<String, KbError> {
    // Whole pages: generous cap, lint must see the full text.
    vault.read_page(rel, usize::MAX / 2)
}

/// Run all health checks over the vault.
pub fn lint(vault: &Vault) -> Result<Vec<LintIssue>, KbError> {
    let all = vault.list_pages(None)?;
    // Only markdown files inside the vault count as link targets.
    let ids: HashSet<String> = all.iter().map(|p| page_id(p)).collect();
    let stems: HashSet<String> = all.iter().map(|p| file_stem(p)).collect();

    let mut texts: HashMap<String, String> = HashMap::new();
    for p in &all {
        match read(vault, p) {
            Ok(t) => {
                texts.insert(p.clone(), t);
            }
            Err(e) => {
                tracing::debug!("lint: cannot read {p}: {e}");
            }
        }
    }

    let wiki_pages: Vec<String> = all
        .iter()
        .filter(|p| {
            page_id(p).starts_with("wiki/") || page_id(p).starts_with("OctoAgent/wiki/")
        })
        .cloned()
        .collect();

    // The vault's own convention file is not a content page.
    let is_schema = |p: &str| {
        let id = page_id(p);
        id == "schema" || id.ends_with("/schema")
    };

    let mut issues = Vec::new();

    // Broken links.
    for page in &all {
        if is_schema(page) {
            continue;
        }
        let Some(text) = texts.get(page) else { continue };
        let mut seen: HashSet<String> = HashSet::new();
        for target in extract_wikilinks(text) {
            if !seen.insert(target.clone()) {
                continue;
            }
            let pid = page_id(&target);
            let stem = file_stem(&target);
            let resolved = ids.contains(&pid) || stems.contains(&stem);
            if !resolved {
                issues.push(LintIssue::BrokenLink {
                    page: page.clone(),
                    target,
                });
            }
        }
    }

    // Incoming links for orphan detection.
    let mut incoming: HashSet<String> = HashSet::new();
    for page in &all {
        // Being listed in index.md is not an incoming link: an index links everything.
        if is_index(page) {
            continue;
        }
        if is_schema(page) {
            continue;
        }
        let Some(text) = texts.get(page) else { continue };
        for target in extract_wikilinks(text) {
            let pid = page_id(&target);
            let stem = file_stem(&target);
            for w in &wiki_pages {
                let wid = page_id(w);
                if wid == pid || file_stem(w) == stem {
                    incoming.insert(w.clone());
                }
            }
        }
    }

    let index_text: Vec<String> = all
        .iter()
        .filter(|p| is_index(p) && !is_schema(p))
        .filter_map(|p| texts.get(p).cloned())
        .collect();
    // A vault whose index.md is still the empty default does not take part
    // in the NotInIndex / DuplicateTitle checks.
    let index_is_default = index_text.iter().all(|t| t.contains("尚无页面"));
    // Whether any index.md mentions the page (by full id or file stem).
    let mentioned_in_index = |w: &str| -> bool {
        let stem = file_stem(w);
        index_text.iter().any(|t| {
            extract_wikilinks(t)
                .into_iter()
                .any(|tg| page_id(&tg) == page_id(w) || file_stem(&tg) == stem)
        })
    };

    for w in &wiki_pages {
        if !incoming.contains(w) {
            issues.push(LintIssue::Orphan { page: w.clone() });
        }
        let text = texts.get(w).map(String::as_str).unwrap_or("");
        let links_raw = extract_wikilinks(text)
            .into_iter()
            .any(|t| page_id(&t).ends_with("raw") || page_id(&t).contains("/raw/"));
        if !links_raw && !has_source_section(text) {
            issues.push(LintIssue::MissingSource { page: w.clone() });
        }
        let in_index = mentioned_in_index(w);
        if !in_index && !index_is_default {
            issues.push(LintIssue::NotInIndex { page: w.clone() });
        }
    }

    // Duplicate titles among wiki pages (only pages that appear in
    // index.md: the default index.md is empty, so a freshly created vault
    // does not report duplicates until the agent has built the index).
    let mut by_title: HashMap<String, Vec<String>> = HashMap::new();
    for w in &wiki_pages {
        if !index_is_default && !mentioned_in_index(w) {
            continue;
        }
        let Some(text) = texts.get(w) else { continue };
        let (title, _) = crate::index::split_page(text, w, 800);
        by_title.entry(title).or_default().push(w.clone());
    }
    let mut titles: Vec<(String, Vec<String>)> = by_title
        .into_iter()
        .filter(|(_, ps)| ps.len() > 1)
        .map(|(t, mut ps)| {
            ps.sort();
            (t, ps)
        })
        .collect();
    titles.sort_by(|a, b| a.0.cmp(&b.0));
    for (title, pages) in titles {
        issues.push(LintIssue::DuplicateTitle { title, pages });
    }

    Ok(issues)
}
