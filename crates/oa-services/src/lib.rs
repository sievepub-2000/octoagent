//! OctoAgent's local background services (S8): the WeKnora knowledge base and the bge-m3
//! embedding gateway in `extensions\services`, run by the resident guard.
//!
//! What used to need Python (`tools/weknora/setup.py provision`) is here, in Rust, for the guard
//! (automatic first-run set-up) and the app (Manage → Background services → Set up / repair):
//!
//! * [`envfile`]: a service's environment file made from its template on first start, with fresh
//!   secrets — a freshly installed WeKnora has none and would never start;
//! * [`http`]: a small HTTP/1.1 client for services on this computer only (no proxy, loopback
//!   addresses only, chunked answers), and a health wait that wants a real `200`;
//! * [`weknora`]: the local account, the embedding model, the knowledge base, its PDF rule and the
//!   MCP endpoint, created once and checked again on every run (a second run changes nothing),
//!   then OctoAgent's `extensions\mcp\weknora\server.json`;
//! * [`embed`]: the embedding gateway's settings file, model file and llama.cpp arguments.

pub mod embed;
pub mod envfile;
pub mod http;
pub mod weknora;

/// The embedding service's OpenAI-compatible address.
pub const EMBED_URL: &str = "http://127.0.0.1:8090/v1";
/// Its health address.
pub const EMBED_HEALTH: &str = "http://127.0.0.1:8090/health";
/// WeKnora's address.
pub const WEKNORA_URL: &str = "http://127.0.0.1:8080";
/// The embedding model's name at the service.
pub const EMBED_MODEL: &str = "bge-m3";
/// Its vector size.
pub const EMBED_DIMENSION: u32 = 1024;
/// The id of the model profile OctoAgent's own knowledge base embeds with.
pub const LOCAL_EMBED_PROFILE: &str = "local-embed";

/// `n` random bytes as lower-case hex (UUID v4 draws from the system's CSPRNG; hashed so every
/// byte is uniform, version bits included).
#[must_use]
pub fn random_hex(n: usize) -> String {
    use sha2::{Digest, Sha256};
    let mut out = String::with_capacity(n * 2);
    while out.len() < n * 2 {
        let mut h = Sha256::new();
        for _ in 0..3 {
            h.update(uuid::Uuid::new_v4().as_bytes());
        }
        for b in h.finalize() {
            if out.len() >= n * 2 {
                break;
            }
            out.push_str(&format!("{b:02x}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn random_hex_has_the_length_asked_for_and_differs() {
        let a = super::random_hex(16);
        let b = super::random_hex(32);
        assert_eq!((a.len(), b.len()), (32, 64));
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, super::random_hex(16));
    }
}
