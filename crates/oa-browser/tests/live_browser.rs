//! A real browser against a local page: open, read, type, submit, click, screenshot. Uses
//! `OA_BROWSER_PATH`, else a Chromium or Edge it can find; without one the test only says so.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use std::path::PathBuf;

use oa_browser::{Browser, BrowserConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn browser_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("OA_BROWSER_PATH")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(p);
    }
    let mut found = Vec::new();
    for base in [
        "/opt/pw-browsers",
        r"C:\Program Files (x86)\Microsoft\Edge\Application",
        r"C:\Program Files\Microsoft\Edge\Application",
        // No Edge browser on LTSC editions (the dev machine has only the WebView2 runtime).
        r"C:\Program Files\Google\Chrome\Application",
    ] {
        let Ok(entries) = std::fs::read_dir(base) else {
            continue;
        };
        for e in entries.flatten() {
            for rel in ["chrome-linux/chrome", "msedge.exe"] {
                let p = e.path().join(rel);
                if p.is_file() {
                    found.push(p);
                }
            }
        }
        for exe in ["msedge.exe", "chrome.exe"] {
            let direct = PathBuf::from(base).join(exe);
            if direct.is_file() {
                found.push(direct);
            }
        }
    }
    found.sort();
    found.pop()
}

const HOME: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>测试页</title></head><body>
<h1>你好</h1>
<a href="/second">第二页</a>
<input id="q" placeholder="搜索词">
<button onclick="document.getElementById('out').textContent='你搜了：'+document.getElementById('q').value">搜索</button>
<form action="/result"><input name="w" placeholder="表单"></form>
<input type="password" value="secret-value" aria-label="">
<p id="out"></p>
<div style="display:none"><button>看不见</button></div>
<button>xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx😀</button>
</body></html>"#;

/// Paths the test server was asked for.
static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn route(path: &str, port: u16) -> String {
    if path.starts_with("/probe") {
        // Its own image may load; the one from `localhost` (the same server, but not on the
        // allow-list) must never reach it.
        return format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>探测</title></head><body>\
             <img src=\"/own-img\"><img src=\"http://localhost:{port}/leak-img\">\
             <script>fetch('http://localhost:{port}/leak-fetch').catch(() => {{}});\
             try {{ new WebSocket('ws://localhost:{port}/leak-ws'); }} catch (e) {{}}\
             try {{ new WebSocket('ws://[::1]:{port}/leak-ws6'); }} catch (e) {{}}</script></body></html>"
        );
    }
    if path.starts_with("/popup") {
        // Pages it opens itself are the browser's targets, not the page's: fenced all the same.
        return format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>弹窗</title></head><body>\
             <form action=\"http://localhost:{port}/leak-popup\" target=\"_blank\"><input name=\"w\" placeholder=\"新窗口\"></form>\
             <input placeholder=\"按键\" onkeydown=\"window.open('/own-popup')\"></body></html>"
        );
    }
    if path.starts_with("/second") {
        return "<!doctype html><html><head><meta charset=\"utf-8\"><title>第二页</title></head><body>第二页的内容</body></html>".into();
    }
    if let Some(q) = path.strip_prefix("/result?w=") {
        return format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>结果</title></head><body>结果 {q}</body></html>"
        );
    }
    HOME.into()
}

async fn serve() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_owned();
                SEEN.lock().unwrap().push(path.clone());
                let body = route(&path, port);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(body.as_bytes()).await;
            });
        }
    });
    base
}

#[tokio::test]
async fn the_agent_reads_types_submits_clicks_and_looks() {
    let Some(exe) = browser_path() else {
        println!("no browser found; set OA_BROWSER_PATH to run this test");
        return;
    };
    let base = serve().await;
    let profile = tempfile::tempdir().unwrap();
    let mut cfg = BrowserConfig::new(profile.path());
    cfg.executable = Some(exe);
    if cfg!(unix) {
        // Containers run tests as root, where Chromium's sandbox refuses to start.
        cfg.extra_args = vec!["--no-sandbox".into()];
    }
    let mut fenced = cfg.clone();
    fenced.allowed_hosts = vec!["example.org".into()];
    // This computer is off limits unless listed, even with an empty list.
    let unlisted = Browser::new(cfg.clone());
    assert!(unlisted.open(&base).await.is_err());
    assert!(!unlisted.is_running().await);
    cfg.allowed_hosts = vec!["127.0.0.1".into()];
    let browser = Browser::new(cfg);

    let page = browser.open(&base).await.unwrap();
    assert_eq!(page.title, "测试页");
    let find =
        |p: &oa_browser::PageView, label: &str| p.elements.iter().find(|e| e.label == label).map(|e| e.index);
    let (link, search, button, form) = (
        find(&page, "第二页").unwrap(),
        find(&page, "搜索词").unwrap(),
        find(&page, "搜索").unwrap(),
        find(&page, "表单").unwrap(),
    );
    assert!(
        page.elements.iter().all(|e| e.label != "看不见"),
        "hidden elements are not listed"
    );
    assert!(
        !page.render().contains("secret-value"),
        "password values are never read out"
    );

    browser.type_text(search, "rust 浏览器", false).await.unwrap();
    let page = browser.click(button).await.unwrap();
    assert!(page.text.contains("你搜了：rust 浏览器"), "{}", page.text);

    let page = browser.type_text(form, "abc", true).await.unwrap();
    assert!(page.url.contains("/result?w=abc"), "{}", page.url);
    assert!(page.text.contains("结果 abc"));

    let page = browser.open(&base).await.unwrap();
    let page = browser
        .click(find(&page, "第二页").unwrap_or(link))
        .await
        .unwrap();
    assert_eq!(page.title, "第二页");
    assert!(browser.click(999).await.is_err(), "unknown numbers are refused");

    // Sub-resources are fenced too: an internal host off the list never gets the request.
    assert_eq!(
        browser.open(&format!("{base}/probe")).await.unwrap().title,
        "探测"
    );
    let page = browser.open(&format!("{base}/popup")).await.unwrap();
    let field = find(&page, "新窗口").unwrap();
    let _ = browser.type_text(field, "x", true).await;
    let page = browser.open(&format!("{base}/popup")).await.unwrap();
    let key = find(&page, "按键").unwrap();
    let _ = browser.type_text(key, "x", true).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let seen = SEEN.lock().unwrap().clone();
    assert!(seen.iter().any(|p| p == "/own-img"), "{seen:?}");
    assert!(
        seen.iter().any(|p| p == "/own-popup"),
        "a popup on the list still loads: {seen:?}"
    );
    assert!(!seen.iter().any(|p| p.starts_with("/leak")), "{seen:?}");

    let png = browser.screenshot_png().await.unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert!(browser.open("file:///etc/passwd").await.is_err());
    browser.close().await;
    // A closed browser starts again on the next call.
    assert_eq!(browser.open(&base).await.unwrap().title, "测试页");
    browser.close().await;
    // Off the allow-list: refused before the browser even starts.
    let fenced = Browser::new(fenced);
    assert!(fenced.open(&base).await.is_err());
    assert!(!fenced.is_running().await);
}
