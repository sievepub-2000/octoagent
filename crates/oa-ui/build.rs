//! Compiles `ui/app.slint`. The style is pinned to "fluent" so every platform renders the
//! same std-widgets (§1.6.3); OctoAgent's own components draw everything else from Theme tokens.
//!
//! The compiler runs on a thread with a 64 MB stack: the UI has grown past what the 1 MB main
//! thread of a Windows build script holds, and the release build overflowed it (2026-09-26).
//!
//! Debug builds (and so `cargo test`) carry the element debug info that the headless UI tests
//! query elements by (`tests/composer.rs`); release builds leave it out.

fn main() {
    let worker = std::thread::Builder::new()
        .name("slint-compile".into())
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            let debug = std::env::var("PROFILE").is_ok_and(|p| p == "debug");
            let config = slint_build::CompilerConfiguration::new()
                .with_style("fluent".into())
                .with_debug_info(debug);
            slint_build::compile_with_config("ui/app.slint", config).map_err(|e| e.to_string())
        });
    let result = match worker {
        Ok(handle) => handle
            .join()
            .unwrap_or_else(|_| Err("the Slint compiler panicked".into())),
        Err(e) => Err(format!("could not start the Slint compiler thread: {e}")),
    };
    if let Err(e) = result {
        // build scripts report errors through the process exit status
        #[allow(clippy::panic)]
        {
            panic!("slint compile failed: {e}");
        }
    }
}
