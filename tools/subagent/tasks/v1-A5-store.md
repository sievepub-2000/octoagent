---
root: .
allow:
  - crates/oa-store/src/**
  - crates/oa-store/tests/**
  - crates/oa-store/Cargo.toml
check:
  - cargo clippy -p oa-store --all-targets --message-format short -- -D warnings
  - cargo test -p oa-store --message-format short
context:
  - crates/oa-store/Cargo.toml
  - crates/oa-core/src/ids.rs
  - crates/oa-core/src/error.rs
  - docs/design/08-文档工具-存储-安全.md
read_only:
  - rusqlite-0.40.2
  - rusqlite_migration-2.6.0
max_iters: 80
---
# 任务卡 v1-A5：本地数据库（oa-store）

## 背景
设计文档 §14.2（预读）给出了 SQLite 表结构。本 crate 封装全部持久化，`rusqlite`（bundled）+ `rusqlite_migration`。

## 公共 API（逐字一致）
```rust
mod error; mod migrations; pub use error::StoreError;
use oa_core::{SessionId, TaskId, StepId};

#[derive(Clone, Debug, PartialEq)] pub struct SessionRow { pub id: SessionId, pub title: String, pub doc_key: Option<String>, pub app: Option<String>,
    pub created_at: i64, pub updated_at: i64, pub pinned: bool, pub model_profile: Option<String>, pub archived: bool }
#[derive(Clone, Debug, PartialEq)] pub enum Role { User, Assistant, Tool, System }
#[derive(Clone, Debug, PartialEq)] pub struct MessageRow { pub id: uuid::Uuid, pub session_id: SessionId, pub seq: i64, pub role: Role, pub content: String, pub meta_json: Option<String>, pub created_at: i64 }
#[derive(Clone, Debug, PartialEq)] pub struct ToolCallRow { pub id: StepId, pub message_id: uuid::Uuid, pub tool: String, pub args_json: String, pub risk: String,
    pub status: String, pub result_json: Option<String>, pub undo_token: Option<String>, pub started_at: i64, pub finished_at: Option<i64> }
#[derive(Clone, Debug, PartialEq)] pub struct SearchHit { pub session_id: SessionId, pub message_id: uuid::Uuid, pub snippet: String, pub created_at: i64 }
#[derive(Clone, Debug, PartialEq, Default)] pub struct UsageTotals { pub requests: i64, pub prompt_tokens: i64, pub completion_tokens: i64, pub avg_ttft_ms: f64 }

/// Single connection, WAL mode, foreign keys on. Not Sync: wrap in a Mutex or own it on one thread.
pub struct Store { /* rusqlite::Connection */ }
impl Store {
    pub fn open(path: &std::path::Path) -> Result<Store, StoreError>;     // 运行迁移到最新
    pub fn open_in_memory() -> Result<Store, StoreError>;
    pub fn schema_version(&self) -> Result<i64, StoreError>;
    // sessions
    pub fn create_session(&self, title: &str, doc_key: Option<&str>, app: Option<&str>, model_profile: Option<&str>) -> Result<SessionRow, StoreError>;
    pub fn get_session(&self, id: SessionId) -> Result<Option<SessionRow>, StoreError>;
    pub fn list_sessions(&self, limit: u32, include_archived: bool) -> Result<Vec<SessionRow>, StoreError>;   // pinned 优先，然后 updated_at 降序
    pub fn latest_session_for_doc(&self, doc_key: &str) -> Result<Option<SessionRow>, StoreError>;
    pub fn rename_session(&self, id: SessionId, title: &str) -> Result<(), StoreError>;
    pub fn set_pinned(&self, id: SessionId, pinned: bool) -> Result<(), StoreError>;
    pub fn delete_session(&self, id: SessionId) -> Result<(), StoreError>;      // 级联删除消息、工具调用、快照
    // messages
    pub fn append_message(&self, session: SessionId, role: Role, content: &str, meta_json: Option<&str>) -> Result<MessageRow, StoreError>;  // seq 自增；更新 session.updated_at
    pub fn list_messages(&self, session: SessionId) -> Result<Vec<MessageRow>, StoreError>;
    // tool calls
    pub fn insert_tool_call(&self, row: &ToolCallRow) -> Result<(), StoreError>;
    pub fn finish_tool_call(&self, id: StepId, status: &str, result_json: Option<&str>, undo_token: Option<&str>) -> Result<(), StoreError>;
    pub fn tool_calls_for_message(&self, message_id: uuid::Uuid) -> Result<Vec<ToolCallRow>, StoreError>;
    // snapshots (payload 为调用方已压缩的字节)
    pub fn put_snapshot(&self, tool_call: StepId, kind: &str, doc_key: &str, payload: &[u8], ttl_secs: i64) -> Result<uuid::Uuid, StoreError>;
    pub fn get_snapshot(&self, id: uuid::Uuid) -> Result<Option<Vec<u8>>, StoreError>;
    pub fn purge_expired(&self, now: i64) -> Result<usize, StoreError>;            // 删除过期快照；返回条数
    pub fn purge_sessions_older_than(&self, cutoff: i64) -> Result<usize, StoreError>;   // 不删 pinned
    // usage
    pub fn record_usage(&self, profile: &str, prompt: i64, completion: i64, ttft_ms: i64, total_ms: i64) -> Result<(), StoreError>;
    pub fn usage_totals(&self, profile: Option<&str>, since: i64) -> Result<UsageTotals, StoreError>;
    // search (FTS5 trigram，支持中文子串)
    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<SearchHit>, StoreError>;   // query < 3 个字符时退化为 LIKE
    pub fn clear_all(&self) -> Result<(), StoreError>;
}
pub fn now_unix() -> i64;
```
- 表结构按 §14.2；`messages_fts` 用外部内容表 + 触发器同步（insert/delete/update 三个触发器）。**先确认 bundled SQLite 是否启用了 FTS5**（在 rusqlite 源码或 libsqlite3-sys 的 build 配置中查找 `SQLITE_ENABLE_FTS5`）；若默认未启用，可以在 `crates/oa-store/Cargo.toml` 中为 rusqlite 追加必要 feature（这是本任务唯一允许修改 Cargo.toml 的地方）。
- 时间一律 Unix 秒（i64）。所有 SQL 用参数绑定，禁止拼接。
- `StoreError`（Sqlite(String)、Migration(String)、NotFound、Corrupt(String)）实现 `HasErrorCode`（OA-STORE-0001 起）。

## 测试（至少 14 个）
迁移后 schema_version；会话 CRUD 与排序（pinned 优先）；消息 seq 递增与 updated_at 更新；级联删除；工具调用插入与完成；快照存取与过期清理；按文档找最近会话；中文子串搜索命中（例如插入"季度销售报告"后搜"销售"）；两个字符查询走 LIKE；用量汇总；clear_all。
