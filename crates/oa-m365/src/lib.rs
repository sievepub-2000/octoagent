//! Microsoft 365 through Microsoft Graph: SharePoint and Planner (§11.7).
//!
//! These services live in the cloud, not in a desktop program, so there is no COM here: the
//! tools call Graph (`https://graph.microsoft.com/v1.0`) as the signed-in user. Sign-in is the
//! OAuth 2.0 device-code flow — the user opens `microsoft.com/devicelogin`, types a short code and
//! approves; the app never sees a password. It needs the client id of an app registration in the
//! user's Microsoft Entra tenant (public client, device-code flow allowed), configured in
//! Settings → Microsoft 365; Microsoft does not let a program ship one id that works in every
//! organisation without an admin approving it. Planner and SharePoint need a work or school
//! account. The refresh token is kept by the app in the Windows credential store.
//!
//! Modelled on the Graph-based MCP servers (Softeria/ms-365-mcp-server, the official
//! microsoft/mcp SharePoint server): the same endpoints, the same delegated scopes.
//!
//! Microsoft Forms and Loop are not here: Graph has no API for Forms, and none for Loop page
//! content (see docs/调研-Office扩展应用-2026-09-30.md).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::Value;

mod tools;

pub use tools::{title_msgids, tools};

/// Delegated permissions asked for at sign-in. None of them needs an administrator's consent
/// for delegated use; `offline_access` gives the refresh token.
pub const SCOPES: &str = "offline_access User.Read Sites.Read.All Files.ReadWrite.All Tasks.ReadWrite";

/// Where to reach Microsoft (tests point these at a local server).
#[derive(Clone, Debug)]
pub struct M365Config {
    /// Application (client) id of the Entra app registration.
    pub client_id: String,
    /// Tenant: `organizations` (any work/school account), `common`, or a tenant id / domain.
    pub tenant: String,
    pub login_base: String,
    pub graph_base: String,
    pub proxy: Option<String>,
    /// Where downloaded files go.
    pub download_dir: PathBuf,
    pub timeout: Duration,
}

impl M365Config {
    pub fn new(client_id: &str, tenant: &str, download_dir: PathBuf) -> Self {
        Self {
            client_id: client_id.trim().to_owned(),
            tenant: if tenant.trim().is_empty() {
                "organizations".into()
            } else {
                tenant.trim().to_owned()
            },
            login_base: "https://login.microsoftonline.com".into(),
            graph_base: "https://graph.microsoft.com/v1.0".into(),
            proxy: None,
            download_dir,
            timeout: Duration::from_secs(60),
        }
    }
}

/// Keeps the refresh token between runs (the app: Windows credential store).
pub trait TokenStore: Send + Sync {
    fn load(&self) -> Option<String>;
    /// `None` forgets the token (sign-out).
    fn save(&self, refresh_token: Option<&str>);
}

/// A store that forgets everything when the program ends (tests).
#[derive(Default)]
pub struct MemoryStore(Mutex<Option<String>>);

impl TokenStore for MemoryStore {
    fn load(&self) -> Option<String> {
        self.0.lock().clone()
    }
    fn save(&self, refresh_token: Option<&str>) {
        *self.0.lock() = refresh_token.map(str::to_owned);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum M365Error {
    #[error("not signed in to Microsoft 365: call m365.sign_in first")]
    NotSignedIn,
    #[error("Microsoft 365 is not set up: enter the app's client id in Settings → Microsoft 365")]
    NotConfigured,
    #[error("sign-in failed: {0}")]
    SignIn(String),
    #[error("Microsoft Graph: {code}: {message}")]
    Graph {
        status: u16,
        code: String,
        message: String,
    },
    #[error("network: {0}")]
    Network(String),
    #[error("{0}")]
    Invalid(String),
}

/// How the device-code sign-in stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignInState {
    SignedOut,
    /// Waiting for the user to enter `code` at `url`.
    Waiting {
        code: String,
        url: String,
    },
    SignedIn,
    Failed(String),
}

struct Access {
    token: String,
    until: Instant,
}

/// The Graph client of one app run.
pub struct M365 {
    cfg: M365Config,
    http: reqwest::Client,
    store: Arc<dyn TokenStore>,
    access: tokio::sync::Mutex<Option<Access>>,
    /// Serialises token refreshes: Microsoft rotates the refresh token, so two refreshes at once
    /// could leave the store holding the one that was just retired.
    refresh: tokio::sync::Mutex<()>,
    state: Mutex<SignInState>,
}

#[derive(Deserialize)]
struct DeviceCode {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[serde(default = "default_expiry")]
    expires_in: u64,
    #[serde(default = "default_interval")]
    interval: u64,
    #[serde(default)]
    message: String,
}

fn default_expiry() -> u64 {
    900
}
fn default_interval() -> u64 {
    5
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    error: Option<String>,
    error_description: Option<String>,
}

/// Percent-encodes one URL path segment (ids, file names). Commas stay: SharePoint site ids are
/// `host,guid,guid`.
pub fn segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b',' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `application/x-www-form-urlencoded` body of `pairs`.
pub fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", segment(k), segment(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Percent-encodes a folder path, segment by segment (`/` and `\` both separate).
pub fn path_segments(p: &str) -> String {
    p.split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .map(segment)
        .collect::<Vec<_>>()
        .join("/")
}

impl M365 {
    pub fn new(cfg: M365Config, store: Arc<dyn TokenStore>) -> Result<Arc<Self>, M365Error> {
        let mut builder = reqwest::Client::builder()
            .user_agent(concat!("OctoAgent/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(15))
            .timeout(cfg.timeout);
        if let Some(p) = &cfg.proxy {
            builder = builder.proxy(
                reqwest::Proxy::all(p).map_err(|e| M365Error::Network(format!("invalid proxy: {e}")))?,
            );
        }
        let http = builder.build().map_err(|e| M365Error::Network(e.to_string()))?;
        let state = if store.load().is_some() {
            SignInState::SignedIn
        } else {
            SignInState::SignedOut
        };
        Ok(Arc::new(Self {
            cfg,
            http,
            store,
            access: tokio::sync::Mutex::new(None),
            refresh: tokio::sync::Mutex::new(()),
            state: Mutex::new(state),
        }))
    }

    pub fn config(&self) -> &M365Config {
        &self.cfg
    }

    pub fn state(&self) -> SignInState {
        self.state.lock().clone()
    }

    fn token_url(&self) -> String {
        format!(
            "{}/{}/oauth2/v2.0/token",
            self.cfg.login_base,
            segment(&self.cfg.tenant)
        )
    }

    /// Starts the device-code flow and returns Microsoft's instruction for the user ("To sign in,
    /// use a web browser to open … and enter the code …"). Polling for the result runs on.
    pub async fn sign_in(self: &Arc<Self>) -> Result<(String, String, String), M365Error> {
        if self.cfg.client_id.is_empty() {
            return Err(M365Error::NotConfigured);
        }
        let url = format!(
            "{}/{}/oauth2/v2.0/devicecode",
            self.cfg.login_base,
            segment(&self.cfg.tenant)
        );
        let reply = self
            .http
            .post(url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form(&[
                ("client_id", self.cfg.client_id.as_str()),
                ("scope", SCOPES),
            ]))
            .send()
            .await
            .map_err(|e| M365Error::Network(e.to_string()))?;
        let status = reply.status();
        let body: Value = reply
            .json()
            .await
            .map_err(|e| M365Error::Network(e.to_string()))?;
        if !status.is_success() {
            return Err(M365Error::SignIn(
                body["error_description"]
                    .as_str()
                    .unwrap_or("the device code was refused")
                    .to_owned(),
            ));
        }
        let code: DeviceCode = serde_json::from_value(body).map_err(|e| M365Error::SignIn(e.to_string()))?;
        *self.state.lock() = SignInState::Waiting {
            code: code.user_code.clone(),
            url: code.verification_uri.clone(),
        };
        let out = (
            code.user_code.clone(),
            code.verification_uri.clone(),
            code.message.clone(),
        );
        let this = Arc::clone(self);
        tokio::spawn(async move { this.poll(code).await });
        Ok(out)
    }

    async fn poll(self: Arc<Self>, code: DeviceCode) {
        let deadline = Instant::now() + Duration::from_secs(code.expires_in);
        let mut interval = code.interval.max(1);
        loop {
            tokio::time::sleep(Duration::from_secs(interval)).await;
            if Instant::now() > deadline {
                *self.state.lock() = SignInState::Failed("the code expired; sign in again".into());
                return;
            }
            let reply = self
                .http
                .post(self.token_url())
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", self.cfg.client_id.as_str()),
                    ("device_code", code.device_code.as_str()),
                ]))
                .send()
                .await;
            let Ok(reply) = reply else { continue };
            let Ok(t) = reply.json::<TokenReply>().await else {
                continue;
            };
            match t.error.as_deref() {
                None => {
                    self.accept(t).await;
                    *self.state.lock() = SignInState::SignedIn;
                    tracing::info!("signed in to Microsoft 365");
                    return;
                }
                Some("authorization_pending") => {}
                Some("slow_down") => interval += 5,
                Some(other) => {
                    let why = t.error_description.unwrap_or_else(|| other.to_owned());
                    tracing::warn!(error = other, "Microsoft 365 sign-in failed");
                    *self.state.lock() = SignInState::Failed(why);
                    return;
                }
            }
        }
    }

    async fn accept(&self, t: TokenReply) {
        if let Some(r) = t.refresh_token.as_deref() {
            self.store.save(Some(r));
        }
        if let Some(token) = t.access_token {
            // Five minutes of margin so a token never expires in the middle of a call.
            let life = t.expires_in.unwrap_or(3600).saturating_sub(300).max(60);
            *self.access.lock().await = Some(Access {
                token,
                until: Instant::now() + Duration::from_secs(life),
            });
        }
    }

    pub async fn sign_out(&self) {
        self.store.save(None);
        *self.access.lock().await = None;
        *self.state.lock() = SignInState::SignedOut;
    }

    /// A valid access token: the cached one, or a new one from the refresh token.
    async fn token(&self) -> Result<String, M365Error> {
        if let Some(a) = self
            .access
            .lock()
            .await
            .as_ref()
            .filter(|a| a.until > Instant::now())
        {
            return Ok(a.token.clone());
        }
        if self.cfg.client_id.is_empty() {
            return Err(M365Error::NotConfigured);
        }
        let _one_at_a_time = self.refresh.lock().await;
        // Another call may have refreshed while this one waited.
        if let Some(a) = self
            .access
            .lock()
            .await
            .as_ref()
            .filter(|a| a.until > Instant::now())
        {
            return Ok(a.token.clone());
        }
        let refresh = self.store.load().ok_or(M365Error::NotSignedIn)?;
        let t: TokenReply = self
            .http
            .post(self.token_url())
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form(&[
                ("grant_type", "refresh_token"),
                ("client_id", self.cfg.client_id.as_str()),
                ("refresh_token", refresh.as_str()),
                ("scope", SCOPES),
            ]))
            .send()
            .await
            .map_err(|e| M365Error::Network(e.to_string()))?
            .json()
            .await
            .map_err(|e| M365Error::Network(e.to_string()))?;
        if let Some(e) = t.error.as_deref() {
            // invalid_grant: revoked, expired or the password changed — sign in again.
            if e == "invalid_grant" || e == "interaction_required" {
                self.store.save(None);
                *self.state.lock() = SignInState::SignedOut;
                return Err(M365Error::NotSignedIn);
            }
            return Err(M365Error::SignIn(
                t.error_description.unwrap_or_else(|| e.to_owned()),
            ));
        }
        let token = t
            .access_token
            .clone()
            .ok_or_else(|| M365Error::SignIn("no access token in the reply".into()))?;
        self.accept(t).await;
        Ok(token)
    }

    fn url(&self, path: &str) -> String {
        if path.starts_with("https://") || path.starts_with("http://") {
            path.to_owned()
        } else {
            format!("{}{path}", self.cfg.graph_base)
        }
    }

    /// One Graph call with the user's token; a 401 refreshes the token once, a 429/503 waits
    /// out `Retry-After` (at most 10 s) once.
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Body<'_>>,
        if_match: Option<&str>,
    ) -> Result<reqwest::Response, M365Error> {
        let mut refreshed = false;
        let mut waited = false;
        loop {
            let token = self.token().await?;
            let url = self.url(path);
            let mut req = self.http.request(method.clone(), &url);
            // The token belongs to Graph only: an absolute link to any other host (a file's
            // pre-authenticated download address, a next-page link from a hostile reply) gets
            // none.
            if url.starts_with(&self.cfg.graph_base) {
                req = req.bearer_auth(&token);
            }
            if let Some(tag) = if_match {
                req = req.header("If-Match", tag);
            }
            req = match &body {
                Some(Body::Json(v)) => req.json(v),
                Some(Body::Bytes(b)) => req
                    .header("Content-Type", "application/octet-stream")
                    .body(b.to_vec()),
                None => req,
            };
            let reply = req.send().await.map_err(|e| M365Error::Network(e.to_string()))?;
            let status = reply.status().as_u16();
            if status == 401 && !refreshed {
                refreshed = true;
                *self.access.lock().await = None;
                continue;
            }
            if (status == 429 || status == 503) && !waited {
                waited = true;
                let secs = reply
                    .headers()
                    .get("Retry-After")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(2)
                    .min(10);
                tokio::time::sleep(Duration::from_secs(secs)).await;
                continue;
            }
            if reply.status().is_success() {
                return Ok(reply);
            }
            let text = reply.text().await.unwrap_or_default();
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            return Err(M365Error::Graph {
                status,
                code: v["error"]["code"].as_str().unwrap_or("error").to_owned(),
                message: v["error"]["message"]
                    .as_str()
                    .map_or_else(|| text.chars().take(300).collect(), str::to_owned),
            });
        }
    }

    pub async fn get(&self, path: &str) -> Result<Value, M365Error> {
        let r = self.send(reqwest::Method::GET, path, None, None).await?;
        r.json().await.map_err(|e| M365Error::Network(e.to_string()))
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, M365Error> {
        let r = self
            .send(reqwest::Method::POST, path, Some(Body::Json(body)), None)
            .await?;
        Ok(r.json().await.unwrap_or(Value::Null))
    }

    /// PATCH with `If-Match` (Planner refuses changes without the item's current etag).
    pub async fn patch(&self, path: &str, body: &Value, etag: &str) -> Result<(), M365Error> {
        self.send(reqwest::Method::PATCH, path, Some(Body::Json(body)), Some(etag))
            .await?;
        Ok(())
    }

    pub async fn put_bytes(&self, path: &str, bytes: &[u8]) -> Result<Value, M365Error> {
        let r = self
            .send(reqwest::Method::PUT, path, Some(Body::Bytes(bytes)), None)
            .await?;
        Ok(r.json().await.unwrap_or(Value::Null))
    }

    /// The bytes behind `path`, at most `max` of them.
    pub async fn get_bytes(&self, path: &str, max: u64) -> Result<Vec<u8>, M365Error> {
        let r = self.send(reqwest::Method::GET, path, None, None).await?;
        if r.content_length().is_some_and(|n| n > max) {
            return Err(M365Error::Invalid(format!(
                "the file is larger than {} MB",
                max / 1_048_576
            )));
        }
        let bytes = r.bytes().await.map_err(|e| M365Error::Network(e.to_string()))?;
        if bytes.len() as u64 > max {
            return Err(M365Error::Invalid(format!(
                "the file is larger than {} MB",
                max / 1_048_576
            )));
        }
        Ok(bytes.to_vec())
    }

    /// Every page of a collection (`value` + `@odata.nextLink`), up to `limit` items.
    pub async fn get_all(&self, path: &str, limit: usize) -> Result<Vec<Value>, M365Error> {
        let mut out = Vec::new();
        let mut next = Some(path.to_owned());
        // A reply that keeps pointing at another (empty) page must not keep us here for ever.
        for _ in 0..200 {
            let Some(p) = next.take() else { break };
            let page = self.get(&p).await?;
            if let Some(items) = page["value"].as_array() {
                for item in items {
                    if out.len() >= limit {
                        return Ok(out);
                    }
                    out.push(item.clone());
                }
            }
            next = page["@odata.nextLink"].as_str().map(str::to_owned);
        }
        Ok(out)
    }
}

enum Body<'a> {
    Json(&'a Value),
    Bytes(&'a [u8]),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_are_encoded_but_site_ids_keep_their_commas() {
        assert_eq!(
            segment("contoso.sharepoint.com,1a2b,3c4d"),
            "contoso.sharepoint.com,1a2b,3c4d"
        );
        assert_eq!(segment("Q3 report#1.docx"), "Q3%20report%231.docx");
        assert_eq!(segment("报告"), "%E6%8A%A5%E5%91%8A");
        assert_eq!(
            path_segments("/Shared Documents\\2026/"),
            "Shared%20Documents/2026"
        );
    }

    #[test]
    fn an_empty_tenant_means_any_work_account() {
        let c = M365Config::new(" id ", "", PathBuf::from("x"));
        assert_eq!(c.tenant, "organizations");
        assert_eq!(c.client_id, "id");
    }
}
