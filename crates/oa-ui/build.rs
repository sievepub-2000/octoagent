//! Compiles `ui/app.slint`. The style is pinned to "fluent" so every platform renders the
//! same std-widgets (§1.6.3); OctoAgent's own components draw everything else from Theme tokens.

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    if let Err(e) = slint_build::compile_with_config("ui/app.slint", config) {
        // build scripts report errors through the process exit status
        #[allow(clippy::panic)]
        {
            panic!("slint compile failed: {e}");
        }
    }
}
