//! Wiki health report and automatic fixes (W3).
//!
//! On top of [`lint`](crate::lint()) this adds WeKnora v0.8.2's wiki checks
//! (`internal/application/service/wiki_lint.go`, MIT, Copyright (C) 2025 Tencent): near-empty
//! pages, mentions of another page that are not linked, and pages that probably describe the
//! same subject ([`wiki_dedup`](crate::wiki_dedup)). It scores the wiki 0–100 the way WeKnora
//! does and can fix what is safe to fix without a model: unlinked mentions become links
//! ([`wiki_links`](crate::wiki_links)), links to missing pages become plain text.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::{
    KbError, KnowledgeBase, LintIssue, Vault, extract_wikilinks,
    wiki_dedup::{PageNames, likely_duplicates},
    wiki_links::{LinkRef, linkify},
};

/// Shorter page bodies (bytes, without the YAML header and headings) count as empty.
const EMPTY_BYTES: usize = 50;

/// How serious a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// One finding of the health report.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HealthIssue {
    /// A finding of the basic [`lint`](crate::lint()).
    Lint { issue: LintIssue },
    /// A page with (almost) no content.
    EmptyContent { page: String },
    /// `page` mentions `target` (as `mention`) without linking it.
    MissingCrossRef {
        page: String,
        target: String,
        mention: String,
    },
    /// Two pages probably describe the same subject.
    LikelyDuplicate {
        first: String,
        second: String,
        score: f64,
    },
}

impl HealthIssue {
    #[must_use]
    pub fn severity(&self) -> Severity {
        match self {
            Self::Lint {
                issue: LintIssue::BrokenLink { .. },
            } => Severity::Error,
            Self::Lint {
                issue:
                    LintIssue::Orphan { .. } | LintIssue::MissingSource { .. } | LintIssue::DuplicateTitle { .. },
            }
            | Self::EmptyContent { .. } => Severity::Warning,
            Self::Lint {
                issue: LintIssue::NotInIndex { .. },
            }
            | Self::MissingCrossRef { .. }
            | Self::LikelyDuplicate { .. } => Severity::Info,
        }
    }

    /// Whether [`autofix`] repairs it.
    #[must_use]
    pub fn auto_fixable(&self) -> bool {
        matches!(
            self,
            Self::MissingCrossRef { .. }
                | Self::Lint {
                    issue: LintIssue::BrokenLink { .. }
                }
        )
    }
}

/// The whole report.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct HealthReport {
    pub issues: Vec<HealthIssue>,
    /// 0–100.
    pub score: u8,
    /// Wiki pages checked.
    pub pages: usize,
    /// Wiki links among them.
    pub links: usize,
    /// One English sentence, e.g. "Found 3 issues: 1 errors, 1 warnings, 1 suggestions."
    pub summary: String,
}

/// What [`autofix`] changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FixStats {
    /// Links added for unlinked mentions.
    pub linked: usize,
    /// Links to missing pages turned into plain text.
    pub unlinked: usize,
    /// Pages rewritten.
    pub pages: usize,
}

struct Page {
    /// Relative to the vault root.
    rel: String,
    id: String,
    title: String,
    aliases: Vec<String>,
    text: String,
}

fn page_id(rel: &str) -> String {
    let unified = rel.replace('\\', "/");
    unified.strip_suffix(".md").unwrap_or(&unified).to_owned()
}

fn stem(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

fn is_content_page(id: &str) -> bool {
    let in_wiki = id.starts_with("wiki/") || id.starts_with("OctoAgent/wiki/");
    let special = ["index", "log", "schema"].iter().any(|s| stem(id) == *s);
    in_wiki && !special
}

/// `aliases:` of the YAML header, as a flow list (`[a, b]`) or block list (`- a`).
fn yaml_aliases(markdown: &str) -> Vec<String> {
    let mut lines = markdown.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Vec::new();
    }
    let clean = |s: &str| s.trim().trim_matches(|c| c == '"' || c == '\'').trim().to_owned();
    let mut out = Vec::new();
    let mut in_list = false;
    for line in lines {
        let t = line.trim_end();
        if t == "---" || t == "..." {
            break;
        }
        if let Some(rest) = t.strip_prefix("aliases:") {
            let rest = rest.trim();
            if let Some(inner) = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
                out.extend(inner.split(',').map(clean).filter(|a| !a.is_empty()));
            } else if !rest.is_empty() {
                out.push(clean(rest));
            }
            in_list = rest.is_empty();
            continue;
        }
        match t.trim_start().strip_prefix("- ") {
            Some(item) if in_list => out.push(clean(item)),
            _ => in_list = false,
        }
    }
    out
}

/// Body text without the YAML header and heading lines.
fn body_bytes(markdown: &str) -> usize {
    let mut lines = markdown.lines().peekable();
    if lines.peek().map(|l| l.trim_end()) == Some("---") {
        lines.next();
        for l in lines.by_ref() {
            if matches!(l.trim_end(), "---" | "...") {
                break;
            }
        }
    }
    lines
        .filter(|l| !l.trim_start().starts_with('#'))
        .map(|l| l.trim().len())
        .sum()
}

fn load(vault: &Vault) -> Result<Vec<Page>, KbError> {
    let mut pages = Vec::new();
    for rel in vault.list_pages(None)? {
        let id = page_id(&rel);
        if !is_content_page(&id) {
            continue;
        }
        let text = vault.read_page(&rel, usize::MAX / 2)?;
        let (title, _) = crate::index::split_page(&text, stem(&id), 800);
        pages.push(Page {
            aliases: yaml_aliases(&text),
            rel: rel.replace('\\', "/"),
            id,
            title,
            text,
        });
    }
    pages.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(pages)
}

/// Names each page can be linked by. The target is the file stem when no other page in the
/// vault has it (the way people write links in Obsidian), else the full id.
fn link_refs(vault: &Vault, pages: &[Page]) -> Result<Vec<LinkRef>, KbError> {
    let mut stem_count: HashMap<String, usize> = HashMap::new();
    for rel in vault.list_pages(None)? {
        *stem_count.entry(stem(&page_id(&rel)).to_owned()).or_default() += 1;
    }
    let mut refs = Vec::new();
    for p in pages {
        let s = stem(&p.id);
        let target = if stem_count.get(s) == Some(&1) {
            s.to_owned()
        } else {
            p.id.clone()
        };
        let mut names: Vec<&str> = vec![p.title.as_str(), s];
        names.extend(p.aliases.iter().map(String::as_str));
        let mut seen = HashSet::new();
        for name in names {
            let name = name.trim();
            if name.chars().count() >= 2 && seen.insert(name.to_owned()) {
                refs.push(LinkRef::new(target.clone(), name));
            }
        }
    }
    Ok(refs)
}

/// Links a page already makes, by target (alias part dropped).
fn linked_targets(text: &str) -> HashSet<String> {
    extract_wikilinks(text).into_iter().collect()
}

/// Targets `page` should link and the wording that mentions each: exactly what [`linkify`]
/// would add, so the report and the fix never disagree.
fn missing_cross_refs(page: &Page, refs: &[LinkRef]) -> Vec<(String, String)> {
    let self_targets: HashSet<&str> = [page.id.as_str(), stem(&page.id)].into_iter().collect();
    let refs: Vec<LinkRef> = refs
        .iter()
        .filter(|r| !self_targets.contains(r.target.as_str()))
        .cloned()
        .collect();
    let before = linked_targets(&page.text);
    let (after, changed) = linkify(&page.text, &refs, "");
    if !changed {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut rest = after.as_str();
    while let Some(open) = rest.find("[[") {
        let Some(close) = rest[open..].find("]]") else {
            break;
        };
        let inner = &rest[open + 2..open + close];
        rest = &rest[open + close + 2..];
        let (target, mention) = inner.split_once('|').unwrap_or((inner, inner));
        if !before.contains(target) && refs.iter().any(|r| r.target == target && r.text == mention) {
            out.push((target.to_owned(), mention.to_owned()));
        }
    }
    out
}

/// Runs every check and scores the wiki.
pub fn health(vault: &Vault) -> Result<HealthReport, KbError> {
    let pages = load(vault)?;
    let refs = link_refs(vault, &pages)?;
    let mut issues: Vec<HealthIssue> = crate::lint(vault)?
        .into_iter()
        .map(|issue| HealthIssue::Lint { issue })
        .collect();
    let mut links = 0;
    for p in &pages {
        links += extract_wikilinks(&p.text).len();
        if body_bytes(&p.text) < EMPTY_BYTES {
            issues.push(HealthIssue::EmptyContent { page: p.rel.clone() });
        }
        for (target, mention) in missing_cross_refs(p, &refs) {
            issues.push(HealthIssue::MissingCrossRef {
                page: p.rel.clone(),
                target,
                mention,
            });
        }
    }
    let names: Vec<PageNames> = pages
        .iter()
        .map(|p| PageNames {
            id: p.id.clone(),
            title: p.title.clone(),
            aliases: p.aliases.clone(),
        })
        .collect();
    for (first, second, score) in likely_duplicates(&names) {
        issues.push(HealthIssue::LikelyDuplicate { first, second, score });
    }
    let score = score(&issues, pages.len(), links);
    let count = |s: Severity| issues.iter().filter(|i| i.severity() == s).count();
    let summary = if issues.is_empty() {
        "Wiki is healthy! No issues found.".to_owned()
    } else {
        format!(
            "Found {} issues: {} errors, {} warnings, {} suggestions.",
            issues.len(),
            count(Severity::Error),
            count(Severity::Warning),
            count(Severity::Info)
        )
    };
    Ok(HealthReport {
        issues,
        score,
        pages: pages.len(),
        links,
        summary,
    })
}

/// WeKnora's score: 100, minus 25 / 10 when more than half / a quarter of the pages are orphans,
/// 5 per broken link, 15 for a wiki of more than two pages without any link, 3 per empty page.
fn score(issues: &[HealthIssue], pages: usize, links: usize) -> u8 {
    if pages == 0 {
        return 100;
    }
    let count = |f: &dyn Fn(&HealthIssue) -> bool| issues.iter().filter(|i| f(i)).count() as i64;
    let orphans = count(&|i| {
        matches!(
            i,
            HealthIssue::Lint {
                issue: LintIssue::Orphan { .. }
            }
        )
    });
    let broken = count(&|i| {
        matches!(
            i,
            HealthIssue::Lint {
                issue: LintIssue::BrokenLink { .. }
            }
        )
    });
    let empty = count(&|i| matches!(i, HealthIssue::EmptyContent { .. }));
    let orphan_pct = orphans as f64 * 100.0 / pages as f64;
    let mut s: i64 = 100;
    if orphan_pct > 50.0 {
        s -= 25;
    } else if orphan_pct > 25.0 {
        s -= 10;
    }
    s -= broken * 5;
    if links == 0 && pages > 2 {
        s -= 15;
    }
    s -= empty * 3;
    u8::try_from(s.clamp(0, 100)).unwrap_or(0)
}

/// Replaces `[[target]]` and `[[target|text]]` (also with `#section`) by their visible text.
fn unlink(text: &str, target: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut n = 0;
    while let Some(open) = rest.find("[[") {
        let Some(close) = rest[open..].find("]]") else {
            break;
        };
        let inner = &rest[open + 2..open + close];
        let (dest, shown) = inner.split_once('|').unwrap_or((inner, inner));
        let dest_page = dest.split('#').next().unwrap_or(dest).trim();
        out.push_str(&rest[..open]);
        if dest_page == target {
            out.push_str(shown.trim());
            n += 1;
        } else {
            out.push_str(&rest[open..open + close + 2]);
        }
        rest = &rest[open + close + 2..];
    }
    out.push_str(rest);
    (out, n)
}

/// Fixes unlinked mentions and links to missing pages, rewriting (and reindexing) the pages
/// it changes. Other findings need a person or the agent.
pub fn autofix(kb: &KnowledgeBase) -> Result<FixStats, KbError> {
    let vault = kb.vault();
    let pages = load(vault)?;
    let refs = link_refs(vault, &pages)?;
    let broken: Vec<(String, String)> = crate::lint(vault)?
        .into_iter()
        .filter_map(|i| match i {
            LintIssue::BrokenLink { page, target } => Some((page.replace('\\', "/"), target)),
            _ => None,
        })
        .collect();
    // Pages are listed from the vault root; they are written relative to the managed folder.
    let managed = vault
        .managed_dir()
        .strip_prefix(vault.root())
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let mut stats = FixStats::default();
    for p in &pages {
        let mut text = p.text.clone();
        for (_, target) in broken.iter().filter(|(page, _)| *page == p.rel) {
            let (fixed, n) = unlink(&text, target);
            text = fixed;
            stats.unlinked += n;
        }
        let self_targets: HashSet<&str> = [p.id.as_str(), stem(&p.id)].into_iter().collect();
        let own: Vec<LinkRef> = refs
            .iter()
            .filter(|r| !self_targets.contains(r.target.as_str()))
            .cloned()
            .collect();
        let before = linked_targets(&text).len();
        let (linked, _) = linkify(&text, &own, "");
        stats.linked += linked_targets(&linked).len().saturating_sub(before);
        if linked != p.text {
            let rel = if managed.is_empty() {
                p.rel.clone()
            } else {
                p.rel
                    .strip_prefix(&format!("{managed}/"))
                    .unwrap_or(&p.rel)
                    .to_owned()
            };
            kb.write_wiki_page(&rel, &linked)?;
            stats.pages += 1;
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KbProfile;

    fn kb(pages: &[(&str, &str)]) -> (tempfile::TempDir, KnowledgeBase) {
        let dir = tempfile::tempdir().unwrap();
        let kb = KnowledgeBase::create(dir.path(), KbProfile::default_for("测试")).unwrap();
        for (rel, text) in pages {
            kb.write_wiki_page(rel, text).unwrap();
        }
        (dir, kb)
    }

    const LONG: &str = "这一页有足够多的正文内容，用来说明一个主题的来龙去脉，不会被当成空页面。";

    #[test]
    fn aliases_and_body_are_read_from_the_page() {
        let flow = "---\ntitle: 北京邮电大学\naliases: [北邮, BUPT]\n---\n# 北京邮电大学\n正文";
        assert_eq!(yaml_aliases(flow), ["北邮", "BUPT"]);
        let block = "---\naliases:\n  - \"北邮\"\n  - BUPT\ntags: [a]\n---\n正文";
        assert_eq!(yaml_aliases(block), ["北邮", "BUPT"]);
        assert!(yaml_aliases("# 没有头\n- 列表").is_empty());
        assert_eq!(body_bytes("---\na: b\n---\n# 标题\n\n  ab  \n"), 2);
    }

    #[test]
    fn report_finds_unlinked_mentions_empty_pages_and_twins() {
        let (_dir, kb) = kb(&[
            (
                "wiki/北京邮电大学.md",
                &format!("---\naliases: [北邮]\n---\n# 北京邮电大学\n{LONG}"),
            ),
            ("wiki/学生.md", &format!("# 学生\n很多学生在北邮读书。{LONG}")),
            ("wiki/空.md", "# 空\n\n几句话"),
            ("wiki/Acme Corp.md", &format!("# Acme Corp\n{LONG}")),
            ("wiki/Acme Corporation.md", &format!("# Acme Corporation\n{LONG}")),
        ]);
        let report = health(kb.vault()).unwrap();
        let has = |f: &dyn Fn(&HealthIssue) -> bool| report.issues.iter().any(f);
        assert!(
            has(
                &|i| matches!(i, HealthIssue::MissingCrossRef { page, target, mention }
            if page == "wiki/学生.md" && target == "北京邮电大学" && mention == "北邮")
            ),
            "{:#?}",
            report.issues
        );
        assert!(has(
            &|i| matches!(i, HealthIssue::EmptyContent { page } if page == "wiki/空.md")
        ));
        assert!(has(
            &|i| matches!(i, HealthIssue::LikelyDuplicate { first, second, .. }
            if first == "wiki/Acme Corp" && second == "wiki/Acme Corporation")
        ));
        assert_eq!(report.pages, 5);
        assert!(
            report.score < 100 && report.summary.starts_with("Found "),
            "{}",
            report.summary
        );
    }

    #[test]
    fn autofix_links_mentions_and_unlinks_missing_pages_then_the_report_is_cleaner() {
        let (_dir, kb) = kb(&[
            ("wiki/北京.md", &format!("# 北京\n{LONG} 另见 [[不存在的页]]。")),
            ("wiki/上海.md", &format!("# 上海\n上海和北京都是大城市。{LONG}")),
        ]);
        let before = health(kb.vault()).unwrap();
        assert!(before.issues.iter().any(|i| i.auto_fixable()));
        let stats = autofix(&kb).unwrap();
        assert_eq!((stats.unlinked, stats.pages), (1, 2), "{stats:?}");
        assert!(stats.linked >= 1);
        let shanghai = kb.read_page("wiki/上海.md", 10_000).unwrap();
        assert!(shanghai.contains("[[北京|北京]]"), "{shanghai}");
        let beijing = kb.read_page("wiki/北京.md", 10_000).unwrap();
        assert!(
            beijing.contains("另见 不存在的页。") && !beijing.contains("[[不存在的页]]"),
            "{beijing}"
        );
        let after = health(kb.vault()).unwrap();
        assert!(
            after.issues.iter().all(|i| !i.auto_fixable()),
            "{:#?}",
            after.issues
        );
        assert!(after.score >= before.score);
        assert_eq!(
            autofix(&kb).unwrap(),
            FixStats::default(),
            "a second run changes nothing"
        );
    }

    #[test]
    fn scoring_matches_weknora() {
        let orphan = |p: &str| HealthIssue::Lint {
            issue: LintIssue::Orphan { page: p.into() },
        };
        let broken = HealthIssue::Lint {
            issue: LintIssue::BrokenLink {
                page: "a".into(),
                target: "b".into(),
            },
        };
        assert_eq!(score(&[], 0, 0), 100);
        assert_eq!(
            score(&[orphan("a"), orphan("b")], 3, 1),
            75,
            "more than half orphaned"
        );
        assert_eq!(score(&[orphan("a")], 3, 1), 90, "a third orphaned");
        assert_eq!(score(&[broken.clone(), broken], 10, 5), 90);
        assert_eq!(score(&[], 3, 0), 85, "no links at all");
        assert_eq!(score(&[HealthIssue::EmptyContent { page: "x".into() }], 1, 1), 97);
    }

    #[test]
    fn unlinking_keeps_the_visible_text() {
        let (text, n) = unlink("见 [[gone]]、[[gone|别名]]、[[gone#节]] 和 [[kept]]", "gone");
        assert_eq!(n, 3);
        assert_eq!(text, "见 gone、别名、gone#节 和 [[kept]]");
    }
}
