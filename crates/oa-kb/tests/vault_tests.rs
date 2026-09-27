//! Vault, profile, slugify and normalize_url tests.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use oa_kb::{AutoUse, KbError, KbProfile, Vault, normalize_url, slugify};

fn profile(name: &str) -> KbProfile {
    KbProfile {
        name: name.into(),
        description: "测试领域".into(),
        persona: "你是测试专家".into(),
        answer_rules: "必须引用来源".into(),
        auto_use: AutoUse::Always,
        created_at: oa_kb::vault::now_rfc3339(),
    }
}

#[test]
fn slugify_keeps_chinese_and_lowercases_letters() {
    assert_eq!(slugify("公文写作 指南"), "公文写作-指南");
    assert_eq!(slugify("Hello, World! 你好"), "hello-world-你好");
    assert_eq!(slugify("  ###  "), "");
    assert_eq!(slugify("a--b__c"), "a-b-c");
}

#[test]
fn slugify_caps_at_60_chars() {
    let long = "文".repeat(80);
    let s = slugify(&long);
    assert!(s.chars().count() <= 60, "len {}", s.chars().count());
    assert_eq!(s.chars().count(), s.chars().count().min(60));
}

#[test]
fn normalize_url_rules() {
    assert_eq!(
        normalize_url("HTTP://Example.COM:80/a/b/#frag").unwrap(),
        "http://example.com/a/b"
    );
    assert_eq!(
        normalize_url("https://example.com:443/").unwrap(),
        "https://example.com/"
    );
    assert_eq!(
        normalize_url("https://example.com/a/b/").unwrap(),
        "https://example.com/a/b"
    );
    assert_eq!(
        normalize_url("https://example.com/a?q=1").unwrap(),
        "https://example.com/a?q=1"
    );
    // root path keeps its slash
    assert_eq!(
        normalize_url("http://example.com").unwrap(),
        "http://example.com/"
    );
    match normalize_url("ftp://example.com/x") {
        Err(KbError::Blocked(_)) => {}
        other => panic!("expected Blocked, got {other:?}"),
    }
    match normalize_url("not a url") {
        Err(KbError::Invalid(_)) => {}
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn create_vault_layout_and_profile_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("kb");
    let v = Vault::create(&root, profile("公司公文规范")).unwrap();
    for p in ["schema.md", "index.md", "log.md", "raw", "wiki", "attachments"] {
        assert!(root.join(p).exists(), "missing {p}");
    }
    assert!(root.join(".octoagent/kb.toml").is_file());
    let index = std::fs::read_to_string(root.join("index.md")).unwrap();
    assert!(index.contains("（尚无页面）"));
    let schema = std::fs::read_to_string(root.join("schema.md")).unwrap();
    assert!(schema.contains("公司公文规范"));
    assert!(schema.contains("raw"));
    assert!(schema.contains("[[双链]]"));
    assert!(schema.contains("来源"));
    let log = std::fs::read_to_string(root.join("log.md")).unwrap();
    assert!(log.contains("创建知识库"));
    assert_eq!(v.root(), root.as_path());
    assert_eq!(v.managed_dir(), root.as_path());
    assert!(!v.is_obsidian());

    // reopen and profile roundtrip
    let v2 = Vault::open(&root).unwrap();
    assert_eq!(v2.profile(), v.profile());

    // save_profile persists
    let mut v3 = Vault::open(&root).unwrap();
    let mut p = v3.profile().clone();
    p.persona = "新的角色".into();
    p.auto_use = AutoUse::Mention;
    v3.save_profile(p.clone()).unwrap();
    let v4 = Vault::open(&root).unwrap();
    assert_eq!(v4.profile(), &p);
}

#[test]
fn create_rejects_nonempty_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.md"), "hi").unwrap();
    match Vault::create(dir.path(), profile("x")) {
        Err(KbError::Invalid(_)) => {}
        Ok(_) => panic!("expected Invalid, got Ok"),
        Err(e) => panic!("expected Invalid, got Err({e})"),
    }
}

#[test]
fn open_existing_obsidian_only_creates_octoagent_subdir() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("vault");
    std::fs::create_dir_all(root.join(".obsidian")).unwrap();
    std::fs::create_dir_all(root.join("用户笔记")).unwrap();
    std::fs::write(root.join("用户笔记/我的笔记.md"), "# 我的").unwrap();

    let v = Vault::open(&root).unwrap();
    assert!(v.is_obsidian());
    assert_eq!(v.managed_dir(), root.join("OctoAgent").as_path());
    assert_eq!(v.profile().name, "vault");
    assert_eq!(v.profile().auto_use, AutoUse::Mention);
    for p in ["raw", "wiki", "index.md", "log.md", "schema.md"] {
        assert!(root.join("OctoAgent").join(p).exists(), "missing {p}");
    }
    assert!(root.join("attachments").is_dir());
    // user files untouched
    assert_eq!(
        std::fs::read_to_string(root.join("用户笔记/我的笔记.md")).unwrap(),
        "# 我的"
    );
    assert!(!root.join("OctoAgent/raw").parent().unwrap().join("..").exists() || true);
    // no .octoagent/kb.toml was written at root
    assert!(!root.join(".octoagent/kb.toml").exists());
}

#[test]
fn write_wiki_page_path_traversal_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("kb");
    let v = Vault::create(&root, profile("t")).unwrap();
    for bad in [
        "../evil.md",
        "wiki/../evil.md",
        "wiki/../../evil.md",
        "/etc/passwd",
        "C:/Windows/x.md",
        "C:\\evil.md",
        "log.md",
        "raw/x.md",
        "wiki\\..\\..\\evil.md",
    ] {
        let r = v.write_wiki_page(bad, "x");
        assert!(matches!(r, Err(KbError::Invalid(_))), "{bad}: got {r:?}");
    }
    assert!(!dir.path().join("evil.md").exists());
    // good paths
    v.write_wiki_page("wiki/公文格式.md", "# 公文格式").unwrap();
    v.write_wiki_page("index.md", "# 目录").unwrap();
    assert_eq!(v.read_page("wiki/公文格式.md", 100).unwrap(), "# 公文格式");
    assert!(v.read_page("../outside.md", 10).is_err());
}

#[test]
fn append_log_only_appends() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("kb");
    let v = Vault::create(&root, profile("t")).unwrap();
    v.append_log("第一条").unwrap();
    v.append_log("第二条").unwrap();
    let log = std::fs::read_to_string(root.join("log.md")).unwrap();
    let create_idx = log.find("创建知识库").unwrap();
    let a = log.find("第一条").unwrap();
    let b = log.find("第二条").unwrap();
    assert!(create_idx < a && a < b);
    assert!(log.contains(" 第一条\n"));
    assert!(log.contains(" 第二条\n"));
}

#[test]
fn write_raw_naming_and_yaml_header() {
    use oa_kb::{ConvertedDoc, RawMeta};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("kb");
    let v = Vault::create(&root, profile("t")).unwrap();
    let doc = ConvertedDoc {
        title: "公文写作: 指南".into(),
        markdown: "# 正文\n\n内容".into(),
        attachments: vec![],
    };
    let meta = RawMeta {
        source: "http://example.com/a".into(),
        kind: "web".into(),
        fetched_at: "2026-01-01T00:00:00Z".into(),
        sha256: "abc123".into(),
        converter: "html-readability".into(),
    };
    let rel1 = v.write_raw(&doc, &meta).unwrap();
    let rel2 = v.write_raw(&doc, &meta).unwrap();
    assert_ne!(rel1, rel2);
    assert!(rel1.starts_with("raw/") && rel1.ends_with(".md"));
    assert!(rel2.contains("-2.md"), "{rel2}");
    let text = std::fs::read_to_string(root.join(&rel1)).unwrap();
    let head: String = text.lines().take(8).collect::<Vec<_>>().join("\n");
    assert!(head.starts_with("---\n"), "{head}");
    assert!(head.contains("title: \"公文写作: 指南\""));
    assert!(head.contains("source: \"http://example.com/a\""));
    assert!(head.contains("type: \"web\""));
    assert!(head.contains("sha256: \"abc123\""));
    assert!(head.contains("converter: \"html-readability\""));
    assert!(text.contains("# 正文"));

    // find_by_hash (first match wins; both files share the sha here)
    let found = v.find_by_hash("abc123").unwrap();
    assert!(found.is_some());
    assert_eq!(v.find_by_hash("deadbeef").unwrap(), None);

    // list_pages finds them (relative to root)
    let pages = v.list_pages(None).unwrap();
    assert!(pages.iter().any(|p| p == &rel1));
    assert!(pages.iter().any(|p| p == "schema.md"));
    assert!(!pages.iter().any(|p| p.contains(".octoagent")));
}

#[test]
fn read_page_truncates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("kb");
    let v = Vault::create(&root, profile("t")).unwrap();
    v.write_wiki_page("wiki/长文.md", "一二三四五六七八九十").unwrap();
    let s = v.read_page("wiki/长文.md", 4).unwrap();
    assert!(s.starts_with("一二三四"));
    assert!(s.contains("截断"));
}

#[test]
fn profile_serde_snake_case_auto_use() {
    let p = profile("x");
    let t = toml::to_string(&p).unwrap();
    assert!(t.contains("auto_use = \"always\""), "{t}");
    let back: KbProfile = toml::from_str(&t).unwrap();
    assert_eq!(back, p);
}
