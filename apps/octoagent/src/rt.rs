//! One async runtime for the panel's one-off jobs (0.1.22, S1).
//!
//! Adding a document, testing a model or an MCP server, summarizing a template and embedding
//! the knowledge base each used to build a runtime of their own (a reactor and a timer every
//! time). They now share this one, started on first use. The agent keeps its own runtime: a
//! rebuilt agent ends it to stop every task and helper program the old one started.

use std::sync::OnceLock;

use tokio::runtime::Runtime;

static SHARED: OnceLock<Result<Runtime, String>> = OnceLock::new();

/// The shared runtime. Call `block_on` on it from a worker thread, never from inside a task.
pub fn shared() -> Result<&'static Runtime, String> {
    SHARED
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .thread_name("oa-jobs")
                .enable_all()
                .build()
                .map_err(|e| format!("starting the async runtime: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}
