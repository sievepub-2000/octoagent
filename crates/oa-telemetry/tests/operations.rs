//! The operation log (D5) goes to its own JSON-lines file, not into the program log.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[test]
fn operation_records_have_their_own_file() {
    let dir = std::env::temp_dir().join(format!("oa-ops-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let guard = oa_telemetry::init(&oa_telemetry::LogConfig {
        logs_dir: dir.clone(),
        level: "info".into(),
        operations: true,
        ..oa_telemetry::LogConfig::default()
    })
    .expect("init");
    tracing::info!(target: "oa_ops", tool = "document.edit", outcome = "done", doc = "Word · 周报.docx", "step");
    tracing::info!("an ordinary line");
    drop(guard); // flushes both writers

    let read = |prefix: &str| -> String {
        std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
            .map(|e| std::fs::read_to_string(e.path()).unwrap())
            .collect()
    };
    let ops = read("operations.");
    let line = ops.lines().next().expect("one record");
    let record: serde_json::Value = serde_json::from_str(line).expect("JSON");
    assert_eq!(record["tool"], "document.edit");
    assert_eq!(record["doc"], "Word · 周报.docx");
    assert!(
        record["timestamp"].as_str().is_some_and(|t| t.ends_with('Z')),
        "{record}"
    );
    assert!(!ops.contains("an ordinary line"));
    let main = read("octoagent.");
    assert!(
        main.contains("an ordinary line") && !main.contains("document.edit"),
        "{main}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
