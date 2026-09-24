---
root: .
allow:
  - crates/oa-config/src/**
check:
  - cargo clippy -p oa-config --all-targets --message-format short -- -D warnings
  - cargo test -p oa-config --message-format short
context:
  - crates/oa-config/Cargo.toml
  - crates/oa-core/src/lib.rs
  - crates/oa-core/src/error.rs
read_only:
  - keyring-4.2.0
  - directories-6.0.0
max_iters: 80
---
# 任务卡 v1-A2：配置持久化、数据目录、凭据库（oa-config）

## 背景
`oa-core::settings::Settings` 是配置模型（由 v1-A1 实现，若尚未完成，按 `Settings: Default + Serialize + DeserializeOwned + JsonSchema` 使用即可）。本 crate 负责读写 `settings.toml`、提供数据目录、访问系统凭据库。

## 公共 API（逐字一致）
```rust
pub mod paths;   pub mod store;   pub mod secrets;   mod error;
pub use error::ConfigError;

// paths.rs
/// All OctoAgent directories. Env `OA_DATA_DIR` overrides the root (tests, portable mode).
pub struct Paths { pub config_dir: PathBuf, pub data_dir: PathBuf, pub cache_dir: PathBuf, pub logs_dir: PathBuf,
                   pub crashes_dir: PathBuf, pub themes_dir: PathBuf, pub languages_dir: PathBuf, pub snapshots_dir: PathBuf, pub skills_dir: PathBuf }
impl Paths {
    pub fn resolve() -> Result<Paths, ConfigError>;          // Windows: config=%APPDATA%\OctoAgent, data/cache/logs=%LOCALAPPDATA%\OctoAgent\{…}
                                                               // macOS: ~/Library/Application Support/OctoAgent 等（用 directories::BaseDirs）
    pub fn under(root: &Path) -> Paths;                        // 所有目录都放在 root 下（OA_DATA_DIR 与测试使用）
    pub fn ensure(&self) -> Result<(), ConfigError>;          // 创建全部目录
    pub fn settings_file(&self) -> PathBuf;                    // config_dir/settings.toml
    pub fn database_file(&self) -> PathBuf;                    // data_dir/octoagent.db
}

// store.rs
pub struct SettingsStore { /* path */ }
impl SettingsStore {
    pub fn new(path: PathBuf) -> Self;
    /// 文件不存在 → 默认值；解析失败 → 把原文件改名为 `settings.corrupt-<unix秒>.toml` 备份，返回默认值与警告；
    /// 成功后调用 `Settings::validate()`，其修正项作为警告返回。
    pub fn load(&self) -> Result<(Settings, Vec<String>), ConfigError>;
    /// 原子写入：先写 `settings.toml.tmp` 再 rename 覆盖。
    pub fn save(&self, s: &Settings) -> Result<(), ConfigError>;
    pub fn path(&self) -> &Path;
}
pub fn settings_json_schema() -> serde_json::Value;           // schemars::schema_for!(Settings)

// secrets.rs
/// OS credential store (Windows Credential Manager / macOS Keychain) via `keyring`. Service name "OctoAgent".
pub struct Secrets;
impl Secrets {
    pub fn get(account: &str) -> Result<Option<String>, ConfigError>;   // 条目不存在返回 Ok(None)
    pub fn set(account: &str, secret: &str) -> Result<(), ConfigError>;
    pub fn delete(account: &str) -> Result<(), ConfigError>;            // 不存在也返回 Ok
    pub fn llm_account(profile_id: &str) -> String;                     // "llm/<profile_id>"
}

// error.rs
#[derive(Debug, thiserror::Error)]
pub enum ConfigError { #[error("no home directory")] NoHome, #[error("io error at {path}: {source}")] Io { path: PathBuf, source: std::io::Error },
                       #[error("toml serialize: {0}")] Serialize(String), #[error("credential store: {0}")] Keyring(String) }
impl oa_core::error::HasErrorCode for ConfigError { /* NoHome→OA-CORE-0101, Io→0102, Serialize→0103, Keyring→OA-SEC-0101 */ }
```

## 要求
- `keyring` 4.x 的 API 与 3.x 不同，**先用 search 在只读目录 keyring-4.2.0 中确认 `Entry::new`、`get_password`、`set_password`、`delete_credential` 的实际签名与 NoEntry 错误变体**，再写代码。
- 测试（`tests` 模块或 `tests/` 目录，至少 8 个）：`Paths::under` 布局、`ensure` 创建目录、load 不存在文件得默认值、save→load 往返相等、损坏文件被备份且返回默认值、原子写入后无 `.tmp` 残留、schema 含 `properties`、`llm_account` 格式。凭据库测试需真实系统凭据库，用 `#[ignore]` 标注并单独写一个 set/get/delete 往返测试。
- 不引入 Cargo.toml 之外的依赖；日志用 `tracing`。
