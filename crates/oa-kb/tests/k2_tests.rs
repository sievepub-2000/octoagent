//! K2 tests: FTS index, lint, KnowledgeBase facade.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use oa_kb::{Index, KbError, KnowledgeBase, LintIssue, Vault};

fn profile(name: &str) -> oa_kb::KbProfile {
    let mut p = oa_kb::KbProfile::default_for(name);
    p.description = "测试领域".into();
    p
}

fn open_index(dir: &std::path::Path) -> Index {
    Index::open(&dir.join("index.db")).unwrap()
}

// ---------------------------------------------------------------- index ----

#[test]
fn index_chinese_substring_search() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open_index(dir.path());
    let md = "# 公文格式\n\n党政机关公文格式规定了版头、主体、版记的排版要求。\n";
    idx.upsert_page("wiki/公文.md", md, 800).unwrap();
    let hits = idx.search("公文格式", 5, None).unwrap();
    assert!(!hits.is_empty(), "trigram substring search should hit");
    assert_eq!(hits[0].path, "wiki/公文.md");
    assert!(
        hits[0].snippet.contains("«公文格式»"),
        "snippet marks the match: {}",
        hits[0].snippet
    );
    assert_eq!(hits[0].title, "公文格式");
    assert!(
        hits[0].heading_path.is_empty(),
        "preamble chunk has no heading path"
    );
}

#[test]
fn a_chinese_question_finds_the_passage_that_answers_it() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open_index(dir.path());
    idx.upsert_page(
        "wiki/通用.md",
        "# 通用\n\n开机启动：登录 Windows 后自动启动 OctoAgent，默认关闭。\n",
        800,
    )
    .unwrap();
    idx.upsert_page(
        "wiki/卸载.md",
        "# 安装与卸载\n\n在“设置 → 应用”里找到 OctoAgent，点卸载即可；你的数据会保留。\n",
        800,
    )
    .unwrap();
    idx.upsert_page("wiki/外观.md", "# 外观\n\n主题与透明度在外观页调整。\n", 800)
        .unwrap();
    // As phrases these questions are nowhere in the text.
    let hits = idx.search("怎么设置开机自动启动", 3, None).unwrap();
    assert_eq!(
        hits.first().map(|h| h.path.as_str()),
        Some("wiki/通用.md"),
        "{hits:?}"
    );
    assert!(hits[0].snippet.contains('«'), "{}", hits[0].snippet);
    let hits = idx.search("如何卸载程序", 3, None).unwrap();
    assert_eq!(
        hits.first().map(|h| h.path.as_str()),
        Some("wiki/卸载.md"),
        "{hits:?}"
    );
    // Nothing of the question in the pages: nothing found.
    assert!(idx.search("怎么订购火车票", 3, None).unwrap().is_empty());
}

#[test]
fn an_exact_phrase_still_ranks_above_pieces() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open_index(dir.path());
    idx.upsert_page("wiki/a.md", "# 甲\n\n开机自动启动的说明。\n", 800)
        .unwrap();
    idx.upsert_page("wiki/b.md", "# 乙\n\n开机后启动程序，自动运行。\n", 800)
        .unwrap();
    let hits = idx.search("开机自动启动", 3, None).unwrap();
    assert_eq!(hits[0].path, "wiki/a.md", "{hits:?}");
    assert!(
        hits[0].score >= 1.0 && hits.iter().skip(1).all(|h| h.score < 1.0),
        "{hits:?}"
    );
}

#[test]
fn index_short_query_falls_back_to_like() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open_index(dir.path());
    idx.upsert_page("wiki/a.md", "# 甲\n\n这是关于公文的两个字测试。", 800)
        .unwrap();
    let hits = idx.search("公文", 5, None).unwrap();
    assert_eq!(hits.len(), 1, "LIKE fallback should hit");
    assert!((hits[0].score - 0.1).abs() < f32::EPSILON);
    // No results for an absent short word.
    assert!(idx.search("机票", 5, None).unwrap().is_empty());
}

#[test]
fn index_english_multiword_or() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open_index(dir.path());
    idx.upsert_page("wiki/one.md", "# One\n\nalpha only content here", 800)
        .unwrap();
    idx.upsert_page("wiki/two.md", "# Two\n\nbeta only content here", 800)
        .unwrap();
    let hits = idx.search("alpha beta", 10, None).unwrap();
    let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
    assert!(paths.contains(&"wiki/one.md"));
    assert!(paths.contains(&"wiki/two.md"));
}

#[test]
fn index_one_hit_per_page() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open_index(dir.path());
    let md = "# 标题\n\n## 小节一\n\n重复测试内容一二三。\n\n## 小节二\n\n重复测试内容一二三。\n\n## 小节三\n\n重复测试内容一二三。\n";
    idx.upsert_page("wiki/dup.md", md, 200).unwrap();
    let hits = idx.search("重复测试内容", 10, None).unwrap();
    assert_eq!(hits.len(), 1, "same path appears once");
    assert!(hits[0].score > 0.1);
}

#[test]
fn index_remove_page() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open_index(dir.path());
    idx.upsert_page("wiki/gone.md", "# 临时\n\n可删除的索引内容。", 800)
        .unwrap();
    assert!(!idx.search("可删除的索引内容", 5, None).unwrap().is_empty());
    idx.remove_page("wiki/gone.md").unwrap();
    assert!(idx.search("可删除的索引内容", 5, None).unwrap().is_empty());
    assert!(idx.page_hash("wiki/gone.md").unwrap().is_none());
}

#[test]
fn index_special_characters_do_not_error() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open_index(dir.path());
    idx.upsert_page("wiki/s.md", "# S\n\n特殊字符测试 (带括号) 与星号 * 号。", 800)
        .unwrap();
    for q in ["\"公文\"", "*(测试)", "(括号)", "**", "\"\"", "a\"b*c(d"] {
        let r = idx.search(q, 5, None);
        assert!(r.is_ok(), "query {q:?} errored: {:?}", r.err());
    }
    // A quoted phrase still finds content.
    let hits = idx.search("\"特殊字符测试\"", 5, None).unwrap();
    assert_eq!(hits.len(), 1);
}

#[test]
fn index_folder_filter_and_hash() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open_index(dir.path());
    idx.upsert_page("wiki/a.md", "# A\n\n可搜索的索引内容甲", 800)
        .unwrap();
    idx.upsert_page("raw/b.md", "# B\n\n可搜索的索引内容乙", 800)
        .unwrap();
    let hits = idx.search("可搜索的索引内容", 10, Some("wiki")).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "wiki/a.md");
    let h = idx.page_hash("wiki/a.md").unwrap();
    assert!(h.is_some());
    assert_eq!(h, idx.page_hash("wiki/a.md").unwrap());
}

#[test]
fn index_title_from_yaml_or_filename() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open_index(dir.path());
    idx.upsert_page(
        "wiki/y.md",
        "---\ntitle: \"YAML 标题\"\n---\n\n# 正文标题\n\n内容内容内容。",
        800,
    )
    .unwrap();
    idx.upsert_page("wiki/file-only.md", "没有标题的纯文本内容。", 800)
        .unwrap();
    // A word both pages contain, so the assertions below are about the titles and nothing else.
    let hits = idx.search("内容", 10, None).unwrap();
    let y = hits.iter().find(|h| h.path == "wiki/y.md").unwrap();
    assert_eq!(y.title, "YAML 标题");
    let f = hits.iter().find(|h| h.path == "wiki/file-only.md").unwrap();
    assert_eq!(f.title, "file-only");
}

#[test]
fn index_heading_path_present() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open_index(dir.path());
    idx.upsert_page(
        "wiki/h.md",
        "# 顶层\n\n## 二层\n\n这段文字带有标题路径标记。\n",
        800,
    )
    .unwrap();
    let hits = idx.search("标题路径标记", 5, None).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].heading_path, "顶层 > 二层");
}

// ---------------------------------------------------------------- lint ----

fn vault_with(dir: &std::path::Path, files: &[(&str, &str)]) -> Vault {
    let v = Vault::create(dir, profile("体检")).unwrap();
    for (rel, content) in files {
        if rel.starts_with("wiki/") || *rel == "index.md" {
            v.write_wiki_page(rel, content).unwrap();
        } else {
            let full = dir.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        }
    }
    v
}

#[test]
fn lint_broken_link() {
    let dir = tempfile::tempdir().unwrap();
    let v = vault_with(
        dir.path(),
        &[
            ("wiki/a.md", "见 [[不存在页]] 结束。来源：[[raw/x]]\n"),
            ("raw/x.md", "# x\n\n原始资料"),
            ("index.md", "# 目录\n- [[a]]\n"),
        ],
    );
    let issues = oa_kb::lint(&v).unwrap();
    assert!(issues.contains(&LintIssue::BrokenLink {
        page: "wiki/a.md".into(),
        target: "不存在页".into()
    }));
}

#[test]
fn lint_alias_and_section_links_resolve() {
    let dir = tempfile::tempdir().unwrap();
    let v = vault_with(
        dir.path(),
        &[
            (
                "wiki/a.md",
                "别名 [[b|显示名]] 小节 [[b#小节]]。来源：[[raw/x]]\n",
            ),
            ("wiki/b.md", "# b\n\n## 小节\n\n内容。来源：[[raw/x]]\n"),
            ("raw/x.md", "# x\n\n原始资料"),
            ("index.md", "# 目录\n- [[a]]\n- [[b]]\n"),
        ],
    );
    let issues = oa_kb::lint(&v).unwrap();
    assert!(
        !issues.iter().any(|i| matches!(i, LintIssue::BrokenLink { .. })),
        "alias/section links must resolve: {issues:?}"
    );
}

#[test]
fn lint_orphan_and_not_in_index() {
    let dir = tempfile::tempdir().unwrap();
    let v = vault_with(
        dir.path(),
        &[
            ("wiki/a.md", "链接到 [[b]]。来源：[[raw/x]]\n"),
            ("wiki/b.md", "b 页内容。来源：[[raw/x]]\n"),
            ("wiki/lonely.md", "孤独页内容。来源：[[raw/x]]\n"),
            ("raw/x.md", "# x\n\n原始资料"),
            ("index.md", "# 目录\n- [[a]]\n- [[b]]\n"),
        ],
    );
    let issues = oa_kb::lint(&v).unwrap();
    assert!(issues.contains(&LintIssue::Orphan {
        page: "wiki/lonely.md".into()
    }));
    assert!(issues.contains(&LintIssue::NotInIndex {
        page: "wiki/lonely.md".into()
    }));
    assert!(
        !issues
            .iter()
            .any(|i| matches!(i, LintIssue::NotInIndex { page } if page == "wiki/b.md"))
    );
}

#[test]
fn lint_missing_source() {
    let dir = tempfile::tempdir().unwrap();
    let v = vault_with(
        dir.path(),
        &[
            ("wiki/a.md", "没有来源的页面内容。\n"),
            ("index.md", "# 目录\n- [[a]]\n"),
        ],
    );
    let issues = oa_kb::lint(&v).unwrap();
    assert!(issues.contains(&LintIssue::MissingSource {
        page: "wiki/a.md".into()
    }));
    // A page with a 来源 section passes even without a raw link.
    let dir2 = tempfile::tempdir().unwrap();
    let v2 = vault_with(
        dir2.path(),
        &[
            ("wiki/a.md", "内容。\n\n## 来源\n\n- 手工整理\n"),
            ("index.md", "# 目录\n- [[a]]\n"),
        ],
    );
    let issues2 = oa_kb::lint(&v2).unwrap();
    assert!(
        !issues2
            .iter()
            .any(|i| matches!(i, LintIssue::MissingSource { .. })),
        "{issues2:?}"
    );
}

#[test]
fn lint_duplicate_titles() {
    let dir = tempfile::tempdir().unwrap();
    let v = vault_with(
        dir.path(),
        &[
            ("wiki/a.md", "# 同一标题\n\n甲。来源：[[raw/x]]\n"),
            (
                "wiki/b.md",
                "---\ntitle: \"同一标题\"\n---\n\n# 另一标题\n\n乙。来源：[[raw/x]]\n",
            ),
            ("raw/x.md", "# x\n\n原始资料"),
            ("index.md", "# 目录\n- [[a]]\n- [[b]]\n"),
        ],
    );
    let issues = oa_kb::lint(&v).unwrap();
    assert!(issues.contains(&LintIssue::DuplicateTitle {
        title: "同一标题".into(),
        pages: vec!["wiki/a.md".into(), "wiki/b.md".into()]
    }));
}

#[test]
fn lint_ignores_code_blocks_and_inline_code() {
    let dir = tempfile::tempdir().unwrap();
    let v = vault_with(
        dir.path(),
        &[
            (
                "wiki/a.md",
                "正文正常。\n\n```\n[[x]]\n```\n\n行内 `[[y]]` 忽略。来源：[[raw/x]]\n",
            ),
            ("raw/x.md", "# x\n\n原始资料"),
            ("index.md", "# 目录\n- [[a]]\n"),
        ],
    );
    let issues = oa_kb::lint(&v).unwrap();
    assert!(
        !issues.iter().any(|i| matches!(i, LintIssue::BrokenLink { .. })),
        "{issues:?}"
    );
    assert_eq!(
        oa_kb::extract_wikilinks("```\n[[x]]\n```\n`[[y]]` [[z]]"),
        vec!["z".to_string()]
    );
}

// ------------------------------------------------------------ knowledge ----

#[test]
fn kb_create_write_search() {
    let dir = tempfile::tempdir().unwrap();
    let kb = KnowledgeBase::create(dir.path(), profile("测试库")).unwrap();
    kb.write_wiki_page("wiki/公文格式.md", "# 公文格式\n\n版头部分使用红色分隔线。\n")
        .unwrap();
    let hits = kb.search("红色分隔线", 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "wiki/公文格式.md");
    let page = kb.read_page("wiki/公文格式.md", 10).unwrap();
    assert!(page.contains("内容已截断"));
    let pages = kb.list_pages(Some("wiki")).unwrap();
    assert_eq!(pages, vec!["wiki/公文格式.md".to_string()]);
    kb.append_log("单元测试").unwrap();
    let log = kb.read_page("log.md", 100_000).unwrap();
    assert!(log.contains("单元测试"));
}

#[test]
fn kb_reindex_skips_unchanged_and_removes_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let kb = KnowledgeBase::create(dir.path(), profile("测试库")).unwrap();
    kb.write_wiki_page("wiki/a.md", "# A\n\n增量索引测试内容甲。\n")
        .unwrap();
    kb.write_wiki_page("wiki/b.md", "# B\n\n增量索引测试内容乙。\n")
        .unwrap();
    let first = kb.reindex().unwrap();
    // The two pages went through `write_wiki_page`, which indexes them, so this sweep skips them.
    // It may still index the vault's own scaffold pages (index.md, log.md, …) for the first time.
    assert!(first.skipped >= 2, "already-indexed pages are skipped: {first:?}");
    let second = kb.reindex().unwrap();
    assert_eq!(second.chunks, 0, "unchanged pages produce no new chunks");
    assert!(second.skipped >= 2, "second run skips everything: {second:?}");
    assert!(second.pages >= 2);

    std::fs::remove_file(dir.path().join("wiki").join("b.md")).unwrap();
    let third = kb.reindex().unwrap();
    assert_eq!(third.chunks, 0, "removing a page re-chunks nothing: {third:?}");
    let hits = kb.search("增量索引测试内容乙", 5).unwrap();
    // The near-identical a.md may still match by its pieces; b.md itself must be gone.
    assert!(
        !hits.iter().any(|h| h.path == "wiki/b.md"),
        "deleted file must leave the index: {hits:?}"
    );
    let (wiki, raw) = kb.stats().unwrap();
    assert_eq!(wiki, 1);
    assert_eq!(raw, 0);
}

#[test]
fn kb_open_existing_vault_and_lint() {
    let dir = tempfile::tempdir().unwrap();
    {
        let kb = KnowledgeBase::create(dir.path(), profile("测试库")).unwrap();
        kb.write_wiki_page("wiki/a.md", "# A\n\n内容。来源：[[raw/x]]\n")
            .unwrap();
    }
    let kb = KnowledgeBase::open(dir.path()).unwrap();
    assert_eq!(kb.vault().profile().name, "测试库");
    let issues = kb.lint().unwrap();
    // a is linked by nothing → orphan; raw/x does not exist → broken link.
    assert!(issues.iter().any(|i| matches!(i, LintIssue::Orphan { .. })));
}

#[test]
fn kb_chunk_chars_clamped() {
    let dir = tempfile::tempdir().unwrap();
    let mut kb = KnowledgeBase::create(dir.path(), profile("测试库")).unwrap();
    kb.set_chunk_chars(10); // clamps to 200; must not panic
    kb.set_chunk_chars(999_999); // clamps to 4000
    kb.write_wiki_page("wiki/a.md", "# A\n\n内容。").unwrap();
    let _ = &kb;
}

#[test]
fn kb_error_type_is_send_sync() {
    fn check<T: std::fmt::Debug + Send + Sync + 'static>() {}
    check::<KbError>();
}
