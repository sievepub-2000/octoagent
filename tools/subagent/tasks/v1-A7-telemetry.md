---
root: .
allow:
  - crates/oa-telemetry/src/**
check:
  - cargo clippy -p oa-telemetry --all-targets --message-format short -- -D warnings
  - cargo test -p oa-telemetry --message-format short
context:
  - crates/oa-telemetry/Cargo.toml
read_only:
  - tracing-appender-0.2.5
  - tracing-subscriber-0.3.23
max_iters: 60
---
# 任务卡 v1-A7：日志、脱敏与进程指标（oa-telemetry）

## 公共 API（逐字一致）
```rust
pub struct LogConfig { pub logs_dir: std::path::PathBuf, pub level: String /* "info" */, pub diagnostic: bool, pub also_stderr: bool, pub retain_days: usize /* 7 */ }
/// Installs the global tracing subscriber: daily rolling file `octoagent.YYYY-MM-DD.log` (plain text, UTC timestamps),
/// optional stderr layer, `RUST_LOG` overrides `level`. Returns a guard that must live until exit (flushes on drop).
pub fn init(cfg: &LogConfig) -> anyhow_free::Result<LogGuard>;   // 用本 crate 的 TelemetryError，不引入 anyhow
pub struct LogGuard { /* tracing_appender::non_blocking::WorkerGuard */ }
/// Deletes log files older than `retain_days` (by date in file name). Returns deleted count.
pub fn prune_logs(logs_dir: &std::path::Path, retain_days: usize, today: (i32, u32, u32)) -> std::io::Result<usize>;

/// Redaction for anything that may reach a log line (§1.5.7).
pub fn redact_path(path: &str) -> String;        // 把用户主目录前缀替换为 %USERPROFILE%（Windows）/ ~（其他）；大小写不敏感
pub fn redact_secret(s: &str) -> String;         // 保留末 4 位：`sk-abc…wxyz` → `****wxyz`；长度 ≤ 4 返回 `****`
pub fn redact_text(s: &str, keep: usize) -> String;   // 文档/提示词内容：只保留长度与前 keep 个字符，如 `"今天的会…"(1234 chars)`

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MemoryInfo { pub working_set_mb: f64, pub private_mb: f64, pub peak_working_set_mb: f64 }
pub fn memory() -> MemoryInfo;                    // Windows: GetProcessMemoryInfo + PROCESS_MEMORY_COUNTERS_EX；其他平台返回默认值

/// Append-only JSON-lines metrics file (diagnostics page reads it).
pub struct MetricsWriter { /* path */ }
impl MetricsWriter {
    pub fn new(path: std::path::PathBuf) -> MetricsWriter;
    pub fn write(&self, fields: &[(&str, serde_json::Value)]) -> std::io::Result<()>;   // 自动加 "ts"（Unix 毫秒）
}
```
- `anyhow_free::Result` 只是示意：请定义 `pub enum TelemetryError`（Io、Subscriber(String)）并用 `Result<LogGuard, TelemetryError>`。
- `memory()` 中的 `unsafe` 只允许在一个私有函数里，写 `// SAFETY:`；本 crate 在 `lib.rs` 顶部加 `#![allow(unsafe_code)]` 并注明原因（平台指标）。
- 测试（至少 10 个）：三个脱敏函数的多种输入；`prune_logs` 按日期删除；`MetricsWriter` 写两行后可逐行解析且含 ts；Windows 上 `memory().working_set_mb > 0`。
