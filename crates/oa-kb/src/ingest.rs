//! Ingestion pipeline: fetch → convert → dedup → write raw → log (§12.4).

use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::convert::{Converters, SourceHint};
use crate::error::KbError;
use crate::vault::{RawMeta, Vault, normalize_url, now_rfc3339, sha256_hex};

/// What the user submitted.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// Web page URL.
    Url(String),
    /// Local file.
    File(PathBuf),
    /// Already-Markdown text (clipboard, current document, ...).
    Text {
        /// Title.
        title: String,
        /// Markdown content.
        markdown: String,
        /// Origin description ("clipboard", "document:<path>", ...).
        origin: String,
    },
}

/// Ingestion progress states reported to the UI.
#[derive(Clone, Debug, PartialEq)]
pub enum IngestStatus {
    /// Waiting in queue.
    Queued,
    /// Downloading / reading.
    Fetching,
    /// Converting to Markdown.
    Converting,
    /// Stored in raw/ at the given relative path.
    Stored {
        /// Path relative to the vault root.
        rel_path: String,
    },
    /// Same source already stored.
    Duplicate {
        /// Existing path relative to the vault root.
        rel_path: String,
    },
    /// Failed with this message.
    Failed {
        /// Error message.
        error: String,
    },
}

/// Fetch limits and SSRF policy (§12.11).
#[derive(Clone, Debug)]
pub struct FetchPolicy {
    /// Max web page size in MB.
    pub max_page_mb: u64,
    /// Max local file size in MB.
    pub max_file_mb: u64,
    /// Download web images into attachments/.
    pub fetch_images: bool,
    /// Hosts allowed to resolve to private IPs.
    pub allow_private_hosts: Vec<String>,
    /// Request timeout.
    pub timeout: Duration,
}

impl Default for FetchPolicy {
    fn default() -> Self {
        FetchPolicy {
            max_page_mb: 20,
            max_file_mb: 100,
            fetch_images: true,
            allow_private_hosts: Vec::new(),
            timeout: Duration::from_secs(30),
        }
    }
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                // 0.0.0.0/8 ("this network") and 100.64.0.0/10 (carrier-grade NAT).
                || a == 0
                || (a == 100 && (b & 0xC0) == 64)
        }
        IpAddr::V6(v6) => {
            let bits = v6.to_bits();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // fc00::/7 unique local, fe80::/10 link local.
                || bits >> 121 == 0x7e
                || bits >> 118 == 0x3fa
                // ::ffff:127.0.0.1, ::127.0.0.1 and friends are IPv4 addresses in disguise.
                || v6.to_ipv4().is_some_and(|v4| is_blocked_ip(IpAddr::V4(v4)))
                // 64:ff9b::/96 (NAT64) carries the IPv4 address in its last 32 bits.
                || (bits >> 32 == 0x0064_ff9b_u128 << 64
                    && is_blocked_ip(IpAddr::V4(std::net::Ipv4Addr::from(bits as u32))))
                // 2002::/16 (6to4) carries it in bits 16..48.
                || (bits >> 112 == 0x2002
                    && is_blocked_ip(IpAddr::V4(std::net::Ipv4Addr::from((bits >> 80) as u32))))
        }
    }
}

/// SSRF guard: resolve the host and reject loopback/private/link-local/
/// unspecified/multicast addresses unless the host is explicitly allowed.
pub async fn check_url_allowed(url: &str, policy: &FetchPolicy) -> Result<(), KbError> {
    let parsed =
        url::Url::parse(url.trim()).map_err(|e| KbError::Invalid(format!("bad URL {url:?}: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(KbError::Blocked(format!(
            "scheme {:?} is not http/https",
            parsed.scheme()
        )));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| KbError::Invalid("URL has no host".into()))?
        .to_lowercase();
    let host_no_brackets = host.trim_matches(|c| c == '[' || c == ']');
    if let Ok(ip) = host_no_brackets.parse::<IpAddr>() {
        if is_blocked_ip(ip) && !policy.allow_private_hosts.iter().any(|h| h == host_no_brackets) {
            return Err(KbError::Blocked(format!("{host} resolves to a private address")));
        }
        return Ok(());
    }
    if policy.allow_private_hosts.iter().any(|h| h == host_no_brackets) {
        return Ok(());
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    let addrs = tokio::net::lookup_host((host_no_brackets, port))
        .await
        .map_err(|e| KbError::Http(format!("cannot resolve {host}: {e}")))?;
    let mut found = false;
    for a in addrs {
        found = true;
        if is_blocked_ip(a.ip()) {
            return Err(KbError::Blocked(format!(
                "{host} resolves to a private address ({})",
                a.ip()
            )));
        }
    }
    if !found {
        return Err(KbError::Http(format!("cannot resolve {host}")));
    }
    Ok(())
}

/// Pictures downloaded for one page; the rest stay links.
const MAX_FETCHED_IMAGES: usize = 100;

/// Redirects followed for one fetch.
const MAX_REDIRECTS: usize = 5;

/// GET `url` under the SSRF guard: every hop is checked with [`check_url_allowed`] before it is
/// requested — the page itself, each redirect (a public page may redirect to the router or to
/// 127.0.0.1) and the pictures a page embeds. Needs a client that does not follow redirects on
/// its own (`redirect::Policy::none()`); with one that does, the final address is still checked,
/// but only after the request.
async fn fetch_url(
    url: &str,
    policy: &FetchPolicy,
    http: &reqwest::Client,
) -> Result<(Vec<u8>, String), KbError> {
    let mut current =
        url::Url::parse(url.trim()).map_err(|e| KbError::Invalid(format!("bad URL {url:?}: {e}")))?;
    let mut hops = 0;
    let resp = loop {
        check_url_allowed(current.as_str(), policy).await?;
        let resp = http
            .get(current.clone())
            .send()
            .await
            .map_err(|e| KbError::Http(format!("GET {current} failed: {e}")))?;
        // A client that followed redirects itself: the final address must pass too.
        if resp.url() != &current {
            check_url_allowed(resp.url().as_str(), policy).await?;
        }
        if !resp.status().is_redirection() {
            break resp;
        }
        hops += 1;
        if hops > MAX_REDIRECTS {
            return Err(KbError::Http(format!("{url}: more than {MAX_REDIRECTS} redirects")));
        }
        let location = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| KbError::Http(format!("{current} redirected without a Location")))?;
        current = current
            .join(location)
            .map_err(|e| KbError::Http(format!("{current} redirected to a bad address: {e}")))?;
    };
    let url = current.as_str();
    let status = resp.status();
    if !status.is_success() {
        return Err(KbError::Http(format!("GET {url} returned {status}")));
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let limit = policy.max_page_mb.saturating_mul(1024 * 1024);
    if let Some(len) = resp.content_length()
        && len > limit
    {
        return Err(KbError::TooLarge {
            limit_mb: policy.max_page_mb,
        });
    }
    let mut resp = resp;
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| KbError::Http(format!("reading {url} failed: {e}")))?
    {
        buf.extend_from_slice(&chunk);
        if buf.len() as u64 > limit {
            return Err(KbError::TooLarge {
                limit_mb: policy.max_page_mb,
            });
        }
    }
    Ok((buf, content_type))
}

static IMG_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
static DATA_IMG_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();

fn img_re() -> &'static regex::Regex {
    IMG_RE.get_or_init(|| {
        // Infallible: the pattern is a compile-time constant.
        #[allow(clippy::expect_used)]
        regex::Regex::new(r#"!\[([^\]]*)\]\((<[^>]*>|[^)\s]+)(?:\s+"[^"]*")?\)"#).expect("valid image regex")
    })
}

fn data_img_re() -> &'static regex::Regex {
    DATA_IMG_RE.get_or_init(|| {
        // Infallible: the pattern is a compile-time constant.
        #[allow(clippy::expect_used)]
        regex::Regex::new(r"data:image/(png|jpe?g|gif|webp|svg\+xml);base64,([A-Za-z0-9+/=]+)")
            .expect("valid data-uri regex")
    })
}

fn ext_for_mime(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        _ => "img",
    }
}

/// Download images referenced in the Markdown into attachments/, rewriting
/// links to relative paths; failures keep the original URL.
async fn rewrite_images(
    markdown: &str,
    page_url: &str,
    vault: &Vault,
    policy: &FetchPolicy,
    http: &reqwest::Client,
) -> String {
    if !policy.fetch_images {
        return markdown.to_string();
    }
    let base = url::Url::parse(page_url).ok();
    let att_dir = vault.attachments_dir();
    let mut out = String::with_capacity(markdown.len());
    let mut last = 0usize;
    let mut seen: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    // A page with thousands of pictures must not turn one ingest into thousands of requests.
    let mut fetched = 0usize;
    for cap in img_re().captures_iter(markdown) {
        let Some(whole) = cap.get(0) else {
            continue;
        };
        let alt = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let src_raw = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        let src = src_raw.trim_matches('<').trim_matches('>');
        out.push_str(&markdown[last..whole.start()]);
        last = whole.end();
        let mut replaced = false;
        if let Some(dc) = data_img_re().captures(src) {
            let mime = dc.get(1).map(|m| m.as_str()).unwrap_or("png");
            let b64 = dc.get(2).map(|m| m.as_str()).unwrap_or("");
            if let Ok(bytes) = base64_decode(b64) {
                let name = format!(
                    "img-{}.{}",
                    &sha256_hex(&bytes)[..12],
                    ext_for_mime(&format!("image/{mime}"))
                );
                if std::fs::create_dir_all(&att_dir).is_ok()
                    && std::fs::write(att_dir.join(&name), &bytes).is_ok()
                {
                    out.push_str(&format!("![{alt}](attachments/{name})"));
                    replaced = true;
                }
            }
        } else if let Some(ref b) = base
            && let Ok(abs) = b.join(src)
            && matches!(abs.scheme(), "http" | "https")
        {
            let cached = seen.get(abs.as_str()).cloned();
            if let Some(name) = cached {
                out.push_str(&format!("![{alt}](attachments/{name})"));
                replaced = true;
            } else if fetched >= MAX_FETCHED_IMAGES {
                // Over the cap: the picture keeps its web address.
            } else {
                fetched += 1;
                match fetch_url(abs.as_str(), policy, http).await {
                    Ok((bytes, ctype)) => {
                        let mime = ctype.split(';').next().unwrap_or("").trim().to_lowercase();
                        let name = format!("{}.{}", sha256_hex(&bytes), ext_for_mime(&mime));
                        let ok = std::fs::create_dir_all(&att_dir).is_ok()
                            && std::fs::write(att_dir.join(&name), &bytes).is_ok();
                        if ok {
                            seen.insert(abs.to_string(), name.clone());
                            out.push_str(&format!("![{alt}](attachments/{name})"));
                            replaced = true;
                        }
                    }
                    Err(e) => {
                        tracing::debug!("image fetch failed, keeping URL: {e}");
                    }
                }
            }
        }
        if !replaced {
            out.push_str(&format!("![{alt}]({src_raw})"));
        }
    }
    out.push_str(&markdown[last..]);
    out
}

/// Minimal base64 decoder (standard alphabet, with padding).
fn base64_decode(s: &str) -> Result<Vec<u8>, ()> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = s.bytes().filter(|b| *b != b'=').collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut n = 0u32;
    for b in bytes {
        acc = (acc << 6) | u32::from(val(b).ok_or(())?);
        n += 1;
        if n == 4 {
            out.extend_from_slice(&acc.to_be_bytes()[1..]);
            acc = 0;
            n = 0;
        }
    }
    if n == 2 {
        out.push((acc << 2) as u8);
    } else if n == 3 {
        let b = acc << 2;
        out.push(((b >> 8) & 0xFF) as u8);
        out.push((b & 0xFF) as u8);
    }
    Ok(out)
}

fn kind_for(mime: &str, ext: &str) -> &'static str {
    if mime == "text/html" || mime == "application/xhtml+xml" || matches!(ext, "html" | "htm" | "xhtml") {
        "html"
    } else if mime == "application/pdf" || ext == "pdf" {
        "pdf"
    } else if matches!(ext, "docx" | "doc") {
        "docx"
    } else if matches!(ext, "xlsx" | "xls") {
        "xlsx"
    } else if matches!(ext, "pptx" | "ppt") {
        "pptx"
    } else if mime.starts_with("image/") || matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp") {
        "image"
    } else {
        "text"
    }
}

/// Fetch, convert, dedup, write into raw/ and append to log.md.
/// `progress` is called on every state change.
pub async fn ingest(
    vault: &Vault,
    conv: &Converters,
    src: Source,
    policy: &FetchPolicy,
    http: &reqwest::Client,
    progress: &(dyn Fn(IngestStatus) + Send + Sync),
) -> Result<IngestStatus, KbError> {
    progress(IngestStatus::Queued);
    let result = run_ingest(vault, conv, &src, policy, http, progress).await;
    match &result {
        Ok(status) => progress(status.clone()),
        Err(e) => progress(IngestStatus::Failed { error: e.to_string() }),
    }
    result
}

async fn run_ingest(
    vault: &Vault,
    conv: &Converters,
    src: &Source,
    policy: &FetchPolicy,
    http: &reqwest::Client,
    progress: &(dyn Fn(IngestStatus) + Send + Sync),
) -> Result<IngestStatus, KbError> {
    progress(IngestStatus::Fetching);
    let (bytes, hint, source_desc, is_web) = match src {
        Source::Url(url) => {
            let normalized = normalize_url(url)?;
            check_url_allowed(&normalized, policy).await?;
            let (bytes, ctype) = fetch_url(&normalized, policy, http).await?;
            let hint = SourceHint {
                url: Some(normalized.clone()),
                file_name: None,
                content_type: Some(ctype),
            };
            (bytes, hint, normalized, true)
        }
        Source::File(path) => {
            let meta = std::fs::metadata(path)
                .map_err(|e| KbError::Invalid(format!("cannot read {}: {e}", path.display())))?;
            let limit = policy.max_file_mb.saturating_mul(1024 * 1024);
            if meta.len() > limit {
                return Err(KbError::TooLarge {
                    limit_mb: policy.max_file_mb,
                });
            }
            let bytes = std::fs::read(path)?;
            let hint = SourceHint {
                url: None,
                file_name: path.file_name().map(|s| s.to_string_lossy().into_owned()),
                content_type: mime_guess::MimeGuess::from_path(path)
                    .first_raw()
                    .map(|s| s.to_string()),
            };
            (bytes, hint, path.to_string_lossy().into_owned(), false)
        }
        Source::Text {
            title,
            markdown,
            origin,
        } => {
            let doc = crate::convert::ConvertedDoc {
                title: title.clone(),
                markdown: markdown.clone(),
                attachments: Vec::new(),
            };
            let sha = sha256_hex(markdown.as_bytes());
            return finish(
                vault,
                conv,
                doc,
                sha,
                origin.clone(),
                "text",
                "clipboard",
                None,
                policy,
                http,
                "text-passthrough",
            )
            .await;
        }
    };

    // Dedup by content hash of the raw bytes.
    let sha = sha256_hex(&bytes);
    if let Some(existing) = vault.find_by_hash(&sha)? {
        progress(IngestStatus::Duplicate {
            rel_path: existing.clone(),
        });
        return Ok(IngestStatus::Duplicate { rel_path: existing });
    }

    progress(IngestStatus::Converting);
    let doc = if is_web {
        convert_web(conv, &bytes, &hint)?
    } else {
        // For files, go through convert_file so external converters apply.
        match src {
            Source::File(p) => conv.convert_file(p)?,
            _ => conv.convert_bytes(&bytes, &hint)?,
        }
    };
    let converter = converter_name(conv, &hint).to_string();

    finish(
        vault,
        conv,
        doc,
        sha,
        source_desc,
        kind_for(
            hint.content_type.as_deref().unwrap_or(""),
            hint.file_name
                .as_deref()
                .and_then(|n| std::path::Path::new(n).extension())
                .and_then(|e| e.to_str())
                .unwrap_or(""),
        ),
        if is_web { "web" } else { "file" },
        if is_web { hint.url.clone() } else { None },
        policy,
        http,
        &converter,
    )
    .await
}

fn converter_name(conv: &Converters, hint: &SourceHint) -> &'static str {
    let mime = hint
        .content_type
        .as_deref()
        .map(|c| c.split(';').next().unwrap_or("").trim().to_lowercase())
        .unwrap_or_default();
    let ext = hint
        .file_name
        .as_deref()
        .and_then(|n| std::path::Path::new(n).extension())
        .and_then(|e| e.to_str())
        .unwrap_or("");
    conv.builtin_name_for(&mime, ext).unwrap_or("external")
}

fn convert_web(
    conv: &Converters,
    bytes: &[u8],
    hint: &SourceHint,
) -> Result<crate::convert::ConvertedDoc, KbError> {
    let mime = hint
        .content_type
        .as_deref()
        .map(|c| c.split(';').next().unwrap_or("").trim().to_lowercase())
        .unwrap_or_default();
    // Only these content types are processed; nothing is ever executed.
    const ALLOWED: &[&str] = &[
        "text/html",
        "application/xhtml+xml",
        "application/pdf",
        "application/json",
    ];
    if !mime.starts_with("text/") && !ALLOWED.contains(&mime.as_str()) {
        return Err(KbError::Unsupported(format!("content type {mime:?}")));
    }
    conv.convert_bytes(bytes, hint)
}

#[allow(clippy::too_many_arguments)]
async fn finish(
    vault: &Vault,
    _conv: &Converters,
    mut doc: crate::convert::ConvertedDoc,
    sha: String,
    source_desc: String,
    kind: &str,
    _channel: &str,
    page_url: Option<String>,
    policy: &FetchPolicy,
    http: &reqwest::Client,
    converter: &str,
) -> Result<IngestStatus, KbError> {
    if let Some(ref url) = page_url {
        doc.markdown = rewrite_images(&doc.markdown, url, vault, policy, http).await;
    }
    let fetched_at = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| now_rfc3339());
    let meta = RawMeta {
        source: source_desc.clone(),
        kind: kind.to_string(),
        fetched_at,
        sha256: sha,
        converter: converter.to_string(),
    };
    let rel = vault.write_raw(&doc, &meta)?;
    vault.append_log(&format!("摄入资料：{source_desc} → {rel}"))?;
    tracing::info!("ingested {source_desc} as {rel}");
    Ok(IngestStatus::Stored { rel_path: rel })
}
