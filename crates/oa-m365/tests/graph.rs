//! Through real HTTP: a local server stands in for the Microsoft identity platform and Graph.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oa_m365::{M365, M365Config, M365Error, MemoryStore, SignInState, TokenStore};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Default)]
struct Server {
    token_polls: AtomicUsize,
    issued: AtomicUsize,
    plan_calls: AtomicUsize,
    /// Requests seen, as "METHOD path | if-match".
    log: Mutex<Vec<String>>,
}

struct Req {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Req {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn route(s: &Server, r: &Req) -> (u16, String) {
    s.log.lock().unwrap().push(format!(
        "{} {} | {}",
        r.method,
        r.path,
        r.header("If-Match").unwrap_or("")
    ));
    if r.path.ends_with("/oauth2/v2.0/devicecode") {
        assert!(r.body.contains("client_id=app-123"), "{}", r.body);
        assert!(r.body.contains("offline_access"), "{}", r.body);
        return (
            200,
            json!({"device_code": "dev-1", "user_code": "ABCD-EFGH", "verification_uri": "https://microsoft.com/devicelogin",
                   "expires_in": 60, "interval": 1, "message": "To sign in, open the page and enter ABCD-EFGH."})
            .to_string(),
        );
    }
    if r.path.ends_with("/oauth2/v2.0/token") {
        if r.body
            .contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code")
        {
            // Pending once, then approved.
            if s.token_polls.fetch_add(1, Ordering::SeqCst) == 0 {
                return (400, json!({"error": "authorization_pending"}).to_string());
            }
        } else {
            assert!(r.body.contains("grant_type=refresh_token"), "{}", r.body);
            if r.body.contains("refresh_token=revoked") {
                return (
                    400,
                    json!({"error": "invalid_grant", "error_description": "revoked"}).to_string(),
                );
            }
        }
        let n = s.issued.fetch_add(1, Ordering::SeqCst) + 1;
        return (
            200,
            json!({"access_token": format!("at-{n}"), "refresh_token": format!("rt-{n}"), "expires_in": 3600}).to_string(),
        );
    }
    let auth = r.header("Authorization").unwrap_or("");
    if !auth.starts_with("Bearer at-") {
        return (
            401,
            json!({"error": {"code": "InvalidAuthenticationToken", "message": "no token"}}).to_string(),
        );
    }
    match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/v1.0/me/planner/plans") => {
            // The first token is "expired" once: the client must refresh and retry.
            if s.plan_calls.fetch_add(1, Ordering::SeqCst) == 0 && auth == "Bearer at-1" {
                return (401, json!({"error": {"code": "InvalidAuthenticationToken", "message": "expired"}}).to_string());
            }
            (
                200,
                json!({"value": [{"id": "p1", "title": "Launch"}], "@odata.nextLink": "PAGE2"}).to_string(),
            )
        }
        ("GET", "/v1.0/page2") => (200, json!({"value": [{"id": "p2", "title": "Ops"}]}).to_string()),
        ("GET", "/v1.0/planner/tasks/t1") => (200, json!({"id": "t1", "@odata.etag": "W/\"abc\""}).to_string()),
        ("PATCH", "/v1.0/planner/tasks/t1") => {
            if r.header("If-Match") == Some("W/\"abc\"") {
                (204, String::new())
            } else {
                (412, json!({"error": {"code": "PreconditionFailed", "message": "etag"}}).to_string())
            }
        }
        ("PUT", p) if p.starts_with("/v1.0/sites/site%201,a,b/drive/root:/Reports/q3.txt:/content") => (
            409,
            json!({"error": {"code": "nameAlreadyExists", "message": "The specified item name already exists."}}).to_string(),
        ),
        _ => (404, json!({"error": {"code": "itemNotFound", "message": format!("no route {}", r.path)}}).to_string()),
    }
}

async fn serve(state: Arc<Server>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let next = base.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let state = Arc::clone(&state);
            let next = next.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let head_end;
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        head_end = i + 4;
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                let mut lines = head.lines();
                let first: Vec<&str> = lines.next().unwrap_or("").split_whitespace().collect();
                let headers: Vec<(String, String)> = lines
                    .filter_map(|l| {
                        l.split_once(':')
                            .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
                    })
                    .collect();
                let len: usize = headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, v)| v.parse().ok())
                    .unwrap_or(0);
                while buf.len() < head_end + len {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let req = Req {
                    method: first.first().copied().unwrap_or("").to_owned(),
                    path: first.get(1).copied().unwrap_or("").to_owned(),
                    headers,
                    body: String::from_utf8_lossy(&buf[head_end..(head_end + len).min(buf.len())])
                        .into_owned(),
                };
                let (status, body) = route(&state, &req);
                let body = body.replace("PAGE2", &format!("{next}/v1.0/page2"));
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(body.as_bytes()).await;
            });
        }
    });
    base
}

async fn client(store: Arc<dyn TokenStore>) -> (Arc<M365>, Arc<Server>) {
    let server = Arc::new(Server::default());
    let base = serve(Arc::clone(&server)).await;
    let mut cfg = M365Config::new("app-123", "", std::env::temp_dir());
    cfg.login_base = base.clone();
    cfg.graph_base = format!("{base}/v1.0");
    (M365::new(cfg, store).unwrap(), server)
}

#[tokio::test]
async fn device_code_sign_in_then_graph_calls_refresh_an_expired_token_and_follow_pages() {
    let store = Arc::new(MemoryStore::default());
    let (m, server) = client(store.clone()).await;
    assert_eq!(m.state(), SignInState::SignedOut);
    assert!(matches!(
        m.get("/me/planner/plans").await,
        Err(M365Error::NotSignedIn)
    ));

    let (code, url, message) = m.sign_in().await.unwrap();
    assert_eq!(code, "ABCD-EFGH");
    assert_eq!(url, "https://microsoft.com/devicelogin");
    assert!(message.contains("ABCD-EFGH"));
    assert!(matches!(m.state(), SignInState::Waiting { .. }));
    // Pending once (1 s), then approved (1 s more).
    for _ in 0..50 {
        if m.state() == SignInState::SignedIn {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(m.state(), SignInState::SignedIn);
    assert_eq!(store.load().as_deref(), Some("rt-1"), "refresh token kept");

    let plans = m.get_all("/me/planner/plans", 10).await.unwrap();
    let ids: Vec<&str> = plans.iter().filter_map(|p| p["id"].as_str()).collect();
    assert_eq!(ids, ["p1", "p2"], "second page followed");
    assert_eq!(
        store.load().as_deref(),
        Some("rt-2"),
        "the 401 refreshed the token"
    );
    assert_eq!(server.issued.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn planner_changes_carry_the_etag_and_conflicts_surface_as_graph_errors() {
    let store = Arc::new(MemoryStore::default());
    store.save(Some("rt-0"));
    let (m, server) = client(store).await;
    let current = m.get("/planner/tasks/t1").await.unwrap();
    let etag = current["@odata.etag"].as_str().unwrap();
    m.patch("/planner/tasks/t1", &json!({"percentComplete": 100}), etag)
        .await
        .unwrap();
    assert!(
        server
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|l| l == "PATCH /v1.0/planner/tasks/t1 | W/\"abc\""),
        "{:?}",
        server.log.lock().unwrap()
    );

    let path = format!(
        "/sites/{}/drive/root:/{}/{}:/content?@microsoft.graph.conflictBehavior=fail",
        oa_m365::segment("site 1,a,b"),
        oa_m365::path_segments("Reports"),
        oa_m365::segment("q3.txt")
    );
    match m.put_bytes(&path, b"hello").await {
        Err(M365Error::Graph {
            status: 409, code, ..
        }) => assert_eq!(code, "nameAlreadyExists"),
        other => panic!("expected a 409, got {other:?}"),
    }
}

#[tokio::test]
async fn a_revoked_sign_in_signs_out_instead_of_failing_forever() {
    let store = Arc::new(MemoryStore::default());
    store.save(Some("revoked"));
    let (m, _server) = client(store.clone()).await;
    assert_eq!(
        m.state(),
        SignInState::SignedIn,
        "a saved token counts as signed in"
    );
    assert!(matches!(
        m.get("/me/planner/plans").await,
        Err(M365Error::NotSignedIn)
    ));
    assert_eq!(m.state(), SignInState::SignedOut);
    assert_eq!(store.load(), None, "the dead token is forgotten");
}

#[tokio::test]
async fn without_a_client_id_it_says_how_to_set_it_up() {
    let mut cfg = M365Config::new("", "", std::env::temp_dir());
    cfg.login_base = "http://127.0.0.1:9".into();
    let m = M365::new(cfg, Arc::new(MemoryStore::default())).unwrap();
    assert!(matches!(m.sign_in().await, Err(M365Error::NotConfigured)));
}
