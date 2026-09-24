//! Test helpers: minimal local HTTP server and a tiny valid PDF builder.
//! No external network access happens in these tests.

#![allow(clippy::unwrap_used, clippy::expect_used, dead_code, unreachable_pub)]

use std::io::Write;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A local HTTP/1.1 server that answers every GET with the given
/// content-type and body (same response for all paths).
pub struct TestServer {
    pub addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    shutdown: Arc<Mutex<bool>>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl TestServer {
    /// Start serving `body` with `content_type` on a random localhost port.
    pub async fn start(content_type: &'static str, body: Vec<u8>) -> TestServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let shutdown = Arc::new(Mutex::new(false));
        let hits2 = hits.clone();
        let shut2 = shutdown.clone();
        let handle = tokio::spawn(async move {
            loop {
                if *shut2.lock().unwrap() {
                    break;
                }
                let accepted = tokio::time::timeout(
                    std::time::Duration::from_millis(100),
                    listener.accept(),
                )
                .await;
                let Ok(Ok((mut sock, _))) = accepted else {
                    continue;
                };
                let body = body.clone();
                hits2.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    // Read the request head (ignore its content).
                    let mut buf = vec![0u8; 4096];
                    let mut total = 0usize;
                    loop {
                        let cap = buf.len() - 1;
                        let start = total.min(cap);
                        let n = sock.read(&mut buf[start..]).await.unwrap_or(0);
                        total += n;
                        if n == 0 {
                            break;
                        }
                        if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") || total >= cap {
                            break;
                        }
                    }
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                    let _ = sock.flush().await;
                });
            }
        });
        TestServer {
            addr,
            hits,
            shutdown,
            handle: Some(handle),
        }
    }

    /// `http://127.0.0.1:<port><path>`
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    /// Number of requests served so far.
    pub fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        *self.shutdown.lock().unwrap() = true;
        if let Some(h) = self.handle.take() {
            h.abort();
        }
    }
}

fn pdf_obj(id: u32, body: &str) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
    v.extend_from_slice(body.as_bytes());
    v.extend_from_slice(b"\nendobj\n");
    v
}

/// Build a minimal one-page PDF with uncompressed content streams.
/// Each entry in `pages` is the text drawn on that page (empty = blank page).
pub fn make_pdf(pages: &[&str]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");
    let n = pages.len() as u32;
    // 1: catalog, 2: pages, 3: font, then per page: page obj (4+2i), content (5+2i)
    let mut offsets = Vec::new();

    let mut kids = String::new();
    for i in 0..n {
        kids.push_str(&format!(" {} 0 R", 4 + 2 * i));
    }
    let catalog = "<< /Type /Catalog /Pages 2 0 R >>".to_string();
    let pagesobj = format!("<< /Type /Pages /Kids [{kids}] /Count {n} >>");
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string();

    offsets.push(out.len());
    out.extend_from_slice(&pdf_obj(1, &catalog));
    offsets.push(out.len());
    out.extend_from_slice(&pdf_obj(2, &pagesobj));
    offsets.push(out.len());
    out.extend_from_slice(&pdf_obj(3, &font));
    for (i, text) in pages.iter().enumerate() {
        let id = 4 + 2 * i as u32;
        let page = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            id + 1
        );
        offsets.push(out.len());
        out.extend_from_slice(&pdf_obj(id, &page));
        let stream = if text.is_empty() {
            "BT /F1 12 Tf ET".to_string()
        } else {
            format!("BT /F1 12 Tf 72 700 Td ({text}) Tj ET")
        };
        let content = format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            stream.len(),
            stream
        );
        offsets.push(out.len());
        out.extend_from_slice(&pdf_obj(id + 1, &content));
    }

    let xref_pos = out.len();
    let count = offsets.len() + 1;
    let mut xref = format!("xref\n0 {count}\n0000000000 65535 f \n");
    for off in &offsets {
        xref.push_str(&format!("{off:010} 00000 n \n"));
    }
    xref.push_str(&format!(
        "trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
    ));
    out.extend_from_slice(xref.as_bytes());
    out
}

/// GBK-encoded HTML page (no BOM), for encoding tests.
pub fn gbk_bytes(s: &str) -> Vec<u8> {
    let (cow, _, _) = encoding_rs::GBK.encode(s);
    cow.into_owned()
}

/// Write bytes to a temp file and return its path.
pub fn temp_file(dir: &std::path::Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let p = dir.join(name);
    let mut f = std::fs::File::create(&p).unwrap();
    f.write_all(bytes).unwrap();
    p
}
