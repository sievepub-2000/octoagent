//! Ingestion pipeline tests against a local HTTP server (no external net).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use oa_kb::ingest::{FetchPolicy, IngestStatus, Source, check_url_allowed, ingest};
use oa_kb::{AutoUse, Converters, KbError, KbProfile, Vault};

use common::TestServer;

fn profile(name: &str) -> KbProfile {
    KbProfile {
        name: name.into(),
        description: String::new(),
        persona: String::new(),
        answer_rules: String::new(),
        auto_use: AutoUse::Mention,
        created_at: oa_kb::vault::now_rfc3339(),
    }
}

fn test_html() -> &'static str {
    r#"<!DOCTYPE html><html><head><title>网页标题</title></head><body>
<article><h1>网页标题</h1>
<p>这是第一段正文内容，包含足够的长度让正文提取算法把它识别为主要内容区域，从而保留下来。</p>
<p>第二段继续补充细节，确保文章主体被完整抓取并转换为 Markdown 格式保存到知识库中。</p>
</article><footer>页脚噪声</footer></body></html>"#
}

fn local_policy() -> FetchPolicy {
    FetchPolicy {
        allow_private_hosts: vec!["127.0.0.1".into()],
        ..Default::default()
    }
}

fn collect_progress() -> (Arc<Mutex<Vec<IngestStatus>>>, impl Fn(IngestStatus)) {
    let seen: Arc<Mutex<Vec<IngestStatus>>> = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    (seen, move |st| s2.lock().unwrap().push(st))
}

#[tokio::test]
async fn ingest_url_stored_then_duplicate() {
    let srv = TestServer::start("text/html; charset=utf-8", test_html().as_bytes().to_vec()).await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("kb");
    let vault = Vault::create(&root, profile("t")).unwrap();
    let conv = Converters::builtin();
    let policy = local_policy();
    let http = reqwest::Client::new();
    let (seen, prog) = collect_progress();

    let url = srv.url("/page.html");
    let res = ingest(&vault, &conv, Source::Url(url.clone()), &policy, &http, &prog).await;
    let st = match res {
        Ok(st) => st,
        Err(e) => panic!("ingest failed: {e}"),
    };
    let rel = match &st {
        IngestStatus::Stored { rel_path } => rel_path.clone(),
        other => panic!("expected Stored, got {other:?}"),
    };
    let final_state = st.clone();
    assert!(rel.starts_with("raw/"));
    let stored = std::fs::read_to_string(root.join(&rel)).unwrap();
    assert!(stored.contains("网页标题"));
    assert!(stored.contains("第一段正文内容"));
    assert!(stored.contains("source: "));
    let log = std::fs::read_to_string(root.join("log.md")).unwrap();
    assert!(log.contains("摄入资料"));

    // progress states observed
    let states: Vec<IngestStatus> = seen.lock().unwrap().clone();
    assert!(states.contains(&IngestStatus::Queued), "states {states:?}");
    assert!(states.contains(&IngestStatus::Fetching), "states {states:?}");
    assert!(states.contains(&IngestStatus::Converting), "states {states:?}");
    assert!(
        states.contains(&final_state),
        "states {states:?} final {final_state:?}"
    );

    // second ingest of the same URL → Duplicate
    let (seen2, prog2) = collect_progress();
    let res2 = ingest(&vault, &conv, Source::Url(url), &policy, &http, &prog2)
        .await
        .unwrap();
    assert_eq!(res2, IngestStatus::Duplicate { rel_path: rel });
    assert!(seen2.lock().unwrap().contains(&res2));
}

#[tokio::test]
async fn ingest_respects_page_size_limit() {
    let big = vec![b'a'; 3000];
    let srv = TestServer::start("text/html", big).await;
    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::create(&dir.path().join("kb"), profile("t")).unwrap();
    let conv = Converters::builtin();
    let policy = FetchPolicy {
        max_page_mb: 0, // any non-empty page exceeds 0 MB
        ..local_policy()
    };
    let http = reqwest::Client::new();
    let (_seen, prog) = collect_progress();
    let res = ingest(
        &vault,
        &conv,
        Source::Url(srv.url("/big.html")),
        &policy,
        &http,
        &prog,
    )
    .await;
    match res {
        Err(KbError::TooLarge { limit_mb }) => assert_eq!(limit_mb, 0),
        other => panic!("expected TooLarge, got {other:?}"),
    }
}

#[tokio::test]
async fn ingest_file_and_text_sources() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::create(&dir.path().join("kb"), profile("t")).unwrap();
    let conv = Converters::builtin();
    let policy = local_policy();
    let http = reqwest::Client::new();
    let (_s1, p1) = collect_progress();

    let file = common::temp_file(dir.path(), "笔记.md", "# 标题\n\n正文内容\n".as_bytes());
    let res = ingest(&vault, &conv, Source::File(file), &policy, &http, &p1)
        .await
        .unwrap();
    match &res {
        IngestStatus::Stored { rel_path } => {
            let text = std::fs::read_to_string(vault.root().join(rel_path)).unwrap();
            assert!(text.contains("正文内容"));
            assert!(text.contains("type: \"text\""));
        }
        other => panic!("expected Stored, got {other:?}"),
    }

    let (_s2, p2) = collect_progress();
    let res = ingest(
        &vault,
        &conv,
        Source::Text {
            title: "剪贴板片段".into(),
            markdown: "剪贴板内容".into(),
            origin: "clipboard".into(),
        },
        &policy,
        &http,
        &p2,
    )
    .await
    .unwrap();
    assert!(matches!(res, IngestStatus::Stored { .. }));
}

#[tokio::test]
async fn ingest_file_too_large() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::create(&dir.path().join("kb"), profile("t")).unwrap();
    let conv = Converters::builtin();
    let policy = FetchPolicy {
        max_file_mb: 0,
        ..Default::default()
    };
    let http = reqwest::Client::new();
    let file = common::temp_file(dir.path(), "big.txt", b"some bytes");
    let (_s, p) = collect_progress();
    let res = ingest(&vault, &conv, Source::File(file), &policy, &http, &p).await;
    match res {
        Err(KbError::TooLarge { limit_mb }) => assert_eq!(limit_mb, 0),
        other => panic!("expected TooLarge, got {other:?}"),
    }
}

#[tokio::test]
async fn ssrf_localhost_blocked_by_default_allowed_when_listed() {
    let policy = FetchPolicy::default();
    match check_url_allowed("http://127.0.0.1:8080/x", &policy).await {
        Err(KbError::Blocked(_)) => {}
        other => panic!("expected Blocked, got {other:?}"),
    }
    match check_url_allowed("http://localhost:80/x", &policy).await {
        Err(KbError::Blocked(_)) => {}
        other => panic!("expected Blocked, got {other:?}"),
    }
    match check_url_allowed("ftp://example.com/x", &policy).await {
        Err(KbError::Blocked(_)) => {}
        other => panic!("expected Blocked, got {other:?}"),
    }
    // allowed host passes
    let ok_policy = local_policy();
    check_url_allowed("http://127.0.0.1:8080/x", &ok_policy)
        .await
        .unwrap();
    // and ingest works against the local server with the allow-list
    let srv = TestServer::start("text/html; charset=utf-8", test_html().as_bytes().to_vec()).await;
    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::create(&dir.path().join("kb"), profile("t")).unwrap();
    let conv = Converters::builtin();
    let http = reqwest::Client::new();
    let (_s, p) = collect_progress();
    let res = ingest(
        &vault,
        &conv,
        Source::Url(srv.url("/a.html")),
        &ok_policy,
        &http,
        &p,
    )
    .await
    .unwrap();
    assert!(matches!(res, IngestStatus::Stored { .. }));
}

#[tokio::test]
async fn ingest_downloads_images_into_attachments() {
    // The server returns the same body for every path; the image path gets
    // PNG bytes, the page path gets HTML — distinguished by Accept? Simpler:
    // serve HTML; the image URL also returns HTML bytes but is stored anyway.
    let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body = "<html><head><title>图页</title></head><body><article><h1>图页</h1>\
<p>这一段包含一张图片，正文长度足够让可读性算法把它当作主要内容保留下来继续处理。</p>\
<p><img src=\"/pic.png\"></p><p>图片后面的段落继续提供正文长度以保证提取质量效果。</p></article></body></html>";
    let png2 = png.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let png = png2.clone();
            let body = body;
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = vec![0u8; 4096];
                let mut total = 0usize;
                loop {
                    let n = sock.read(&mut buf[total.min(4095)..]).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    total += n;
                    if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") || total >= 4095 {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&buf[..total]).into_owned();
                let is_img = req.starts_with("GET /pic.png");
                let (ctype, bytes): (&str, Vec<u8>) = if is_img {
                    ("image/png", png)
                } else {
                    ("text/html; charset=utf-8", body.as_bytes().to_vec())
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&bytes).await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::create(&dir.path().join("kb"), profile("t")).unwrap();
    let conv = Converters::builtin();
    let policy = local_policy();
    let http = reqwest::Client::new();
    let (_s, p) = collect_progress();
    let res = ingest(
        &vault,
        &conv,
        Source::Url(format!("http://{addr}/page.html")),
        &policy,
        &http,
        &p,
    )
    .await
    .unwrap();
    let rel = match res {
        IngestStatus::Stored { rel_path } => rel_path,
        other => panic!("expected Stored, got {other:?}"),
    };
    let text = std::fs::read_to_string(vault.root().join(&rel)).unwrap();
    assert!(text.contains("](attachments/"), "markdown not rewritten: {text}");
    let att = std::fs::read_dir(vault.attachments_dir()).unwrap();
    assert!(att.flatten().next().is_some(), "attachments empty");
    server.abort();
}

#[tokio::test]
async fn ingest_unsupported_content_type_fails_with_progress() {
    let srv = TestServer::start("application/zip", vec![1, 2, 3]).await;
    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::create(&dir.path().join("kb"), profile("t")).unwrap();
    let conv = Converters::builtin();
    let policy = local_policy();
    let http = reqwest::Client::new();
    let (seen, p) = collect_progress();
    let res = ingest(&vault, &conv, Source::Url(srv.url("/f.zip")), &policy, &http, &p).await;
    assert!(matches!(res, Err(KbError::Unsupported(_))), "{res:?}");
    let states = seen.lock().unwrap();
    assert!(
        states.iter().any(|s| matches!(s, IngestStatus::Failed { .. })),
        "no Failed state: {states:?}"
    );
}

/// IPv4 addresses dressed as IPv6, IPv6 link-local and the whole carrier-grade NAT range are
/// internal addresses too.
#[tokio::test]
async fn disguised_internal_addresses_are_blocked() {
    let policy = FetchPolicy::default();
    for url in [
        "http://[::ffff:127.0.0.1]/x",
        "http://[::ffff:c0a8:0101]/x",
        "http://[fe80::1]/x",
        "http://100.100.1.1/x",
        "http://0.1.2.3/x",
    ] {
        match check_url_allowed(url, &policy).await {
            Err(KbError::Blocked(_)) => {}
            other => panic!("{url}: expected Blocked, got {other:?}"),
        }
    }
}

/// A page on an allowed host that redirects to an internal address (here the cloud metadata
/// address) must not be followed there.
#[tokio::test]
async fn a_redirect_to_an_internal_address_is_refused() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let resp = "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::create(&dir.path().join("kb"), profile("t")).unwrap();
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let res = ingest(
        &vault,
        &Converters::builtin(),
        Source::Url(format!("{base}/page.html")),
        &local_policy(),
        &http,
        &|_| {},
    )
    .await;
    assert!(matches!(res, Err(KbError::Blocked(_))), "got {res:?}");
}
