fn main() {
    // Pin the widget style: Slint's default differs per OS (fluent on Windows, cupertino on macOS),
    // and OctoAgent must render identically on Windows 10/11 and macOS.
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("failed to compile ui/app.slint");
}
