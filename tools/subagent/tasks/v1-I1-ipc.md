---
root: .
allow:
  - crates/oa-ipc/src/**
check:
  - cargo clippy -p oa-ipc --all-targets --message-format short -- -D warnings
  - cargo test -p oa-ipc --message-format short -- --test-threads=1
context:
  - crates/oa-ipc/Cargo.toml
read_only:
  - interprocess-2.4.4/src
  - interprocess-2.4.4/examples/local_socket/sync
max_iters: 80
---
# 任务卡 v1-I1：单实例与进程间命令转发（oa-ipc）

需求 FR-SHELL-05：同一用户只运行一个 OctoAgent；再次启动（含双击 `.octheme` / `.oalang`、命令行参数）时把请求转发给已运行的实例并退出。

## 已核实的 interprocess 2.4.4 API（sync）
```rust
use interprocess::local_socket::{prelude::*, GenericNamespaced, ListenerOptions, Stream};
let name = "octoagent-xyz.sock".to_ns_name::<GenericNamespaced>()?;          // Windows 上即命名管道 \\.\pipe\octoagent-xyz.sock
let listener = ListenerOptions::new().name(name).create_sync()?;             // 已被占用 → io::ErrorKind::AddrInUse
for conn in listener.incoming() { let conn = conn?; /* conn: Stream，实现 Read + Write */ }
let conn = Stream::connect(name)?;                                           // 无服务端 → Err（NotFound 等）
```
（其他细节请在只读目录中 search 确认，例如非阻塞/超时选项；不要臆造。）

## 公共 API（逐字一致）
```rust
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcRequest {
    Show,                                   // 唤出面板
    NewPanel,
    DockForeground,
    InstallTheme { path: std::path::PathBuf },
    InstallLanguage { path: std::path::PathBuf },
    Open { path: std::path::PathBuf },      // 用 OctoAgent 打开的其他文件（例如作为附件）
    Quit,
}
#[derive(Debug, thiserror::Error)] pub enum IpcError { #[error("io: {0}")] Io(#[from] std::io::Error), #[error("protocol: {0}")] Protocol(String) }

/// 进程启动时调用。
pub enum Instance {
    /// 本进程是首个实例；`requests` 在后台线程接收其他实例发来的请求（线程名 "oa-ipc"）。
    Primary(Primary),
    /// 已有实例在运行；已把 `forward` 中的请求全部送达并收到确认（本进程应当退出）。
    Secondary,
}
pub struct Primary { /* 持有 listener 线程句柄 */ }
impl Primary {
    /// 接收端：每个请求一个元素。drop Primary 时停止监听（线程退出不需要 join 完成，但不能泄漏 panic）。
    pub fn requests(&self) -> &std::sync::mpsc::Receiver<IpcRequest>;
    /// 注册回调：每收到一个请求在监听线程上调用（应用层用它 `slint::invoke_from_event_loop` 唤醒 UI）。可在 requests() 之外二选一使用。
    pub fn set_waker(&self, waker: Box<dyn Fn() + Send + 'static>);
}
/// `app_id` 例如 "OctoAgent"；实际管道名 = `{app_id}-{user_key}.sock`，user_key = 当前用户名（环境变量 USERNAME / USER）的 SHA-less 简单哈希（FNV-1a 64 位的 16 位 hex），使不同用户互不干扰。
/// 逻辑：先尝试 connect；成功 → 发送 forward 中的每个请求（没有请求时发送 Show）→ 返回 Secondary。
/// 连接失败 → create listener；若 AddrInUse（竞态：另一个进程刚创建）→ 等 100 ms 再 connect 重试，最多 3 次。
pub fn acquire(app_id: &str, forward: &[IpcRequest]) -> Result<Instance, IpcError>;
/// 解析命令行（不含程序名）：`--install-theme <f>`、`--install-language <f>`、`--new-panel`、`--dock`、`--quit`；
/// 单独的文件参数按扩展名：.octheme → InstallTheme，.oalang → InstallLanguage，其他 → Open。未知 `--xxx` 忽略并 tracing::warn。
pub fn requests_from_args<I: IntoIterator<Item = String>>(args: I) -> Vec<IpcRequest>;
```
## 协议
每个连接：客户端发送一行 JSON（`serde_json::to_string(&req)` + `\n`），服务端回复一行 `{"ok":true}\n` 后关闭；客户端读取确认（超时 2 秒：用单独线程 + channel 实现超时，或查找 interprocess 是否提供 recv 超时）。一次连接只发一个请求；多个请求就多次连接。服务端对无法解析的行回复 `{"ok":false,"error":"..."}` 并 warn，不崩溃。单行上限 64 KiB，超出即断开。

## 停止监听
`incoming()` 是阻塞的。`Primary` 的 `Drop`：先置 `AtomicBool stop = true`，再自己 `Stream::connect(name)` 一次把阻塞的 accept 唤醒（线程看到 stop 后退出循环并释放 listener），然后 join（最多等 1 秒，用 `JoinHandle::is_finished` 轮询 10 ms）。

## 测试（至少 8 个；用唯一的 app_id（带进程 id 与随机数）避免与真实实例冲突；`--test-threads=1`）
requests_from_args 的各种组合；FNV 哈希稳定；第一次 acquire → Primary，第二次 acquire（同 app_id）→ Secondary 且 Primary 收到转发的请求（顺序一致）；无 forward 时收到 Show；Primary drop 后再次 acquire → 新的 Primary；服务端收到坏 JSON 不崩溃（手动 Stream::connect 写入垃圾行）；set_waker 被调用。
