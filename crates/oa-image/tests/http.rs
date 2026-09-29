//! End-to-end through real HTTP: a local server stands in for the OpenAI-compatible images API,
//! DashScope's task API and the image download host.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use oa_agent::{DocSlot, HostServices, Tool, ToolContext, ToolError, WorkMode};
use oa_image::{
    Aspect, GenerateRequest, ImageApi, ImageConfig, ImageError, ImageGenerate, ImageProvider, Images, Sizes,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

#[derive(Default)]
struct Server {
    seen: Mutex<Vec<Seen>>,
    polls: Mutex<HashMap<String, usize>>,
}

fn png() -> Vec<u8> {
    let img = image::RgbImage::from_pixel(3, 2, image::Rgb([200, 30, 30]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

fn json_reply(status: u16, v: Value) -> (u16, &'static str, Vec<u8>) {
    (status, "application/json", v.to_string().into_bytes())
}

impl Server {
    fn route(&self, base: &str, req: &Seen) -> (u16, &'static str, Vec<u8>) {
        let auth_ok = req.headers.get("authorization").map(String::as_str) == Some("Bearer good");
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/v1/images/generations") => {
                if !auth_ok {
                    return json_reply(
                        401,
                        json!({ "error": { "message": "Incorrect API key provided" } }),
                    );
                }
                let n = req.body["n"].as_u64().unwrap_or(1) as usize;
                match req.body["model"].as_str().unwrap_or("") {
                    "b64" => json_reply(
                        200,
                        json!({ "data": vec![json!({ "b64_json": b64(&png()) }); n] }),
                    ),
                    "url" => json_reply(
                        200,
                        json!({ "data": [ { "url": format!("{base}/files/cat.png") } ] }),
                    ),
                    "html" => json_reply(
                        200,
                        json!({ "data": [ { "url": format!("{base}/files/page.html") } ] }),
                    ),
                    "blocked" => json_reply(
                        400,
                        json!({ "error": { "message": "Rejected by the safety system", "code": "moderation_blocked" } }),
                    ),
                    _ => (503, "text/plain", b"overloaded".to_vec()),
                }
            }
            ("POST", "/api/v1/services/aigc/text2image/image-synthesis") => {
                if req.headers.get("x-dashscope-async").map(String::as_str) != Some("enable") {
                    return json_reply(
                        400,
                        json!({ "code": "InvalidParameter", "message": "async header missing" }),
                    );
                }
                let task = match req.body["model"].as_str().unwrap_or("") {
                    "wan-ok" => "t-ok",
                    "wan-fail" => "t-fail",
                    "wan-partial" => "t-partial",
                    _ => "t-slow",
                };
                json_reply(
                    200,
                    json!({ "output": { "task_id": task, "task_status": "PENDING" }, "request_id": "r1" }),
                )
            }
            ("GET", path) if path.starts_with("/api/v1/tasks/") => {
                let task = path.trim_start_matches("/api/v1/tasks/").to_owned();
                let polls = {
                    let mut p = self.polls.lock().unwrap();
                    let n = p.entry(task.clone()).or_insert(0);
                    *n += 1;
                    *n
                };
                let output = match task.as_str() {
                    "t-ok" if polls >= 2 => json!({ "task_status": "SUCCEEDED",
                        "results": [ { "url": format!("{base}/files/cat.png") } ] }),
                    "t-fail" => json!({ "task_status": "FAILED", "code": "DataInspectionFailed",
                        "message": "Input data may contain inappropriate content." }),
                    "t-partial" => json!({ "task_status": "SUCCEEDED", "results": [
                        { "code": "DataInspectionFailed", "message": "Output data may contain inappropriate content." } ] }),
                    _ => json!({ "task_status": "RUNNING" }),
                };
                json_reply(200, json!({ "output": output }))
            }
            ("GET", "/files/cat.png") => (200, "image/png", png()),
            ("GET", "/files/page.html") => (200, "text/html", b"<html>not found</html>".to_vec()),
            _ => (404, "text/plain", b"no route".to_vec()),
        }
    }
}

async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<Seen> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next()?.split_whitespace();
    let (method, path) = (first.next()?.to_owned(), first.next()?.to_owned());
    let headers: HashMap<String, String> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while buf.len() < head_end + len {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = serde_json::from_slice(&buf[head_end..]).unwrap_or(Value::Null);
    Some(Seen {
        method,
        path,
        headers,
        body,
    })
}

async fn serve() -> (String, Arc<Server>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = Arc::new(Server::default());
    let (s, b) = (server.clone(), base.clone());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let (s, b) = (s.clone(), b.clone());
            tokio::spawn(async move {
                let Some(req) = read_request(&mut sock).await else {
                    return;
                };
                let (status, ctype, body) = s.route(&b, &req);
                s.seen.lock().unwrap().push(req);
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });
    (base, server)
}

fn openai_like(id: &str, base: &str, model: &str, key: Option<&str>) -> ImageProvider {
    ImageProvider {
        id: id.into(),
        api: ImageApi::OpenAiCompatible,
        base_url: format!("{base}/v1"),
        api_key: key.map(str::to_owned),
        model: model.into(),
        sizes: Sizes::openai(),
        extra: serde_json::Map::new(),
    }
}

fn wanx_like(base: &str, model: &str) -> ImageProvider {
    ImageProvider {
        base_url: format!("{base}/api/v1"),
        ..ImageProvider::wanx("good", Some(model))
    }
}

fn images(dir: &std::path::Path, providers: Vec<ImageProvider>) -> Images {
    Images::new(ImageConfig {
        providers,
        output_dir: dir.to_path_buf(),
        poll_interval: Duration::from_millis(20),
        max_wait: Duration::from_millis(400),
        ..ImageConfig::default()
    })
    .unwrap()
}

fn request(prompt: &str, provider: Option<&str>) -> GenerateRequest {
    GenerateRequest {
        prompt: prompt.into(),
        count: 1,
        provider: provider.map(str::to_owned),
        ..GenerateRequest::default()
    }
}

#[tokio::test]
async fn openai_base64_images_are_saved_and_the_request_is_well_formed() {
    let (base, server) = serve().await;
    let dir = tempfile::tempdir().unwrap();
    let mut provider = openai_like("oa", &base, "b64", Some("good"));
    provider.extra.insert("quality".into(), json!("high"));
    let images = images(dir.path(), vec![provider]);
    let req = GenerateRequest {
        prompt: "A red square".into(),
        negative_prompt: Some("text".into()),
        aspect: Aspect::Landscape,
        count: 2,
        ..GenerateRequest::default()
    };
    let saved = images.generate(&req).await.unwrap();
    assert_eq!(saved.len(), 2);
    assert_ne!(saved[0].path, saved[1].path);
    for s in &saved {
        assert!(s.path.starts_with(dir.path()) && s.path.extension().unwrap() == "png");
        assert_eq!((s.width, s.height), (3, 2));
        assert!(
            s.path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("A-red-square-")
        );
    }
    let seen = server.seen.lock().unwrap()[0].clone();
    assert_eq!(seen.body["size"], "1536x1024");
    assert_eq!(seen.body["n"], 2);
    assert_eq!(seen.body["quality"], "high", "extra fields are merged");
    assert!(seen.body["prompt"].as_str().unwrap().ends_with("Avoid: text"));
}

#[tokio::test]
async fn url_results_are_downloaded_and_checked() {
    let (base, _server) = serve().await;
    let dir = tempfile::tempdir().unwrap();
    let images = images(
        dir.path(),
        vec![
            openai_like("url", &base, "url", Some("good")),
            openai_like("html", &base, "html", Some("good")),
        ],
    );
    let saved = images.generate(&request("cat", Some("url"))).await.unwrap();
    assert_eq!(saved[0].width, 3);
    let err = images.generate(&request("cat", Some("html"))).await.unwrap_err();
    assert!(matches!(err, ImageError::NotAnImage { .. }), "{err:?}");
}

#[tokio::test]
async fn service_errors_keep_their_message_and_transience() {
    let (base, _server) = serve().await;
    let dir = tempfile::tempdir().unwrap();
    let images = images(
        dir.path(),
        vec![
            openai_like("badkey", &base, "b64", Some("wrong")),
            openai_like("blocked", &base, "blocked", Some("good")),
            openai_like("busy", &base, "busy", Some("good")),
        ],
    );
    let e = images.generate(&request("x", Some("badkey"))).await.unwrap_err();
    assert!(
        matches!(&e, ImageError::Status { status: 401, message, .. } if message.contains("Incorrect API key"))
    );
    assert!(!e.is_transient() && e.code() == "OA-DOC-0205");
    assert!(
        !e.to_string().contains("wrong"),
        "the key never appears in errors"
    );
    let e = images.generate(&request("x", Some("blocked"))).await.unwrap_err();
    assert!(e.to_string().contains("safety system"));
    let e = images.generate(&request("x", Some("busy"))).await.unwrap_err();
    assert!(e.is_transient());
}

#[tokio::test]
async fn dashscope_tasks_are_submitted_async_and_polled() {
    let (base, server) = serve().await;
    let dir = tempfile::tempdir().unwrap();
    let images = images(dir.path(), vec![wanx_like(&base, "wan-ok")]);
    let req = GenerateRequest {
        negative_prompt: Some("文字".into()),
        ..request("水墨山水", None)
    };
    let saved = images.generate(&req).await.unwrap();
    assert_eq!(saved.len(), 1);
    assert!(
        saved[0]
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("水墨山水-")
    );
    let seen = server.seen.lock().unwrap().clone();
    let submit = &seen[0];
    assert_eq!(submit.headers["x-dashscope-async"], "enable");
    assert_eq!(submit.body["input"]["prompt"], "水墨山水");
    assert_eq!(submit.body["input"]["negative_prompt"], "文字");
    assert_eq!(submit.body["parameters"]["size"], "1024*1024");
    let polls = seen.iter().filter(|s| s.path == "/api/v1/tasks/t-ok").count();
    assert_eq!(polls, 2);
}

#[tokio::test]
async fn dashscope_failures_timeouts_and_filtered_results() {
    let (base, _server) = serve().await;
    let dir = tempfile::tempdir().unwrap();
    let mut fail = wanx_like(&base, "wan-fail");
    fail.id = "fail".into();
    let mut slow = wanx_like(&base, "wan-slow");
    slow.id = "slow".into();
    let mut partial = wanx_like(&base, "wan-partial");
    partial.id = "partial".into();
    let images = images(dir.path(), vec![fail, slow, partial]);
    let e = images.generate(&request("x", Some("fail"))).await.unwrap_err();
    assert!(matches!(&e, ImageError::Rejected { message, .. } if message.contains("inappropriate")));
    let e = images.generate(&request("x", Some("slow"))).await.unwrap_err();
    assert!(matches!(e, ImageError::Timeout { .. }) && e.is_transient());
    let e = images.generate(&request("x", Some("partial"))).await.unwrap_err();
    assert!(matches!(&e, ImageError::Rejected { message, .. } if message.contains("Output data")));
}

#[tokio::test]
async fn provider_selection_and_missing_configuration() {
    let (base, server) = serve().await;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg_images = images(dir.path(), vec![]);
    assert!(matches!(
        cfg_images.generate(&request("x", None)).await,
        Err(ImageError::NoProvider)
    ));
    cfg_images = Images::new(ImageConfig {
        providers: vec![
            openai_like("nokey", &base, "b64", None),
            openai_like("main", &base, "b64", Some("good")),
        ],
        default_provider: Some("main".into()),
        output_dir: dir.path().to_path_buf(),
        ..ImageConfig::default()
    })
    .unwrap();
    assert_eq!(cfg_images.provider_ids(), ["main", "nokey"]);
    assert!(cfg_images.generate(&request("x", None)).await.is_ok());
    let seen_before = server.seen.lock().unwrap().len();
    assert!(matches!(
        cfg_images.generate(&request("x", Some("nokey"))).await,
        Err(ImageError::MissingKey(_))
    ));
    assert_eq!(
        server.seen.lock().unwrap().len(),
        seen_before,
        "no request without a key"
    );
    assert!(matches!(
        cfg_images.generate(&request("x", Some("zzz"))).await,
        Err(ImageError::UnknownProvider(_))
    ));
    assert!(!format!("{:?}", ImageProvider::openai("sk-secret", None)).contains("sk-secret"));
}

struct NoHost;

impl HostServices for NoHost {
    fn ocr_png(&self, _: &[u8]) -> Result<String, String> {
        Err("no ocr".into())
    }
    fn clipboard_text(&self) -> Option<String> {
        None
    }
    fn ask_user(&self, _: oa_core::TaskId, _: &str, _: &[String]) -> Result<String, String> {
        Err("no ui".into())
    }
    fn dock_to(&self, _: &oa_core::WindowRef) -> Result<(), String> {
        Ok(())
    }
}

fn ctx() -> ToolContext {
    ToolContext {
        mode: WorkMode::Background,
        output_dir: None,
        session: oa_core::SessionId::new(),
        task: oa_core::TaskId::new(),
        step: oa_core::StepId::new(),
        doc: DocSlot::new(None),
        office: None,
        write_mode: oa_office::WriteMode::Instant,
        control: oa_office::RunControl::new(),
        progress: Arc::new(|_| {}),
        allowed_dirs: Arc::new(Vec::new()),
        services: Arc::new(NoHost),
    }
}

#[tokio::test]
async fn the_tool_checks_arguments_and_reports_files() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let (base, _server) = serve().await;
    let dir = tempfile::tempdir().unwrap();
    let tool = ImageGenerate(Arc::new(images(
        dir.path(),
        vec![
            openai_like("main", &base, "b64", Some("good")),
            openai_like("nokey", &base, "b64", None),
        ],
    )));
    assert_eq!(tool.name(), "image.generate");
    let schema = tool.schema().to_string();
    assert!(schema.contains("one of main, nokey") && schema.contains("landscape"));
    assert_eq!(
        tool.title(&json!({ "prompt": "蓝色渐变背景" })),
        "生成图片：蓝色渐变背景"
    );

    let out = tool
        .run(&ctx(), json!({ "prompt": "blue gradient", "count": 2 }))
        .await
        .unwrap();
    let v: Value = serde_json::from_str(&out.content).unwrap();
    assert_eq!(v["provider"], "main");
    assert_eq!(v["files"].as_array().unwrap().len(), 2);
    assert!(std::path::Path::new(v["files"][0]["path"].as_str().unwrap()).exists());

    let bad = |args: Value| {
        let tool = &tool;
        async move { tool.run(&ctx(), args).await.err().unwrap() }
    };
    assert!(matches!(
        bad(json!({ "prompt": "x", "count": 9 })).await,
        ToolError::InvalidArgs(_)
    ));
    assert!(matches!(
        bad(json!({ "prompt": "  " })).await,
        ToolError::InvalidArgs(_)
    ));
    assert!(matches!(
        bad(json!({ "prompt": "x", "style": "oil" })).await,
        ToolError::InvalidArgs(_)
    ));
    match bad(json!({ "prompt": "x", "provider": "zzz" })).await {
        ToolError::InvalidArgs(m) => assert!(m.contains("available: main, nokey")),
        other => panic!("{other:?}"),
    }
    assert!(
        matches!(bad(json!({ "prompt": "x", "provider": "nokey" })).await, ToolError::Fatal(m) if m.contains("Settings"))
    );
}
