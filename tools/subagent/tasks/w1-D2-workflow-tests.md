---
root: .
allow:
  - crates/oa-workflow/tests/**
  - crates/oa-workflow/src/types.rs
check:
  - cargo clippy -p oa-workflow --all-targets --message-format short -- -D warnings
  - cargo test -p oa-workflow --message-format short
context:
  - crates/oa-workflow/src/lib.rs
  - crates/oa-workflow/src/types.rs
  - crates/oa-workflow/src/scheduler.rs
  - crates/oa-workflow/src/tool.rs
  - crates/oa-agent/tests/engine.rs
  - crates/oa-tools/tests/document_tools.rs
max_iters: 120
---
# 任务卡 w1-D2：oa-workflow 测试（只写测试）

## 背景
`oa-workflow` 已由主导者修好（`Close{save:false}`、共用 `oa_tools::verify`、崩溃保留 job id、drop guard 取消、`WorkflowSubmit::new(scheduler, mode, concurrency)`）。现在 0 个测试。**只写测试**，放在 `crates/oa-workflow/tests/`（可拆多个文件，公共替身放 `tests/common/mod.rs`）。`src/` 只允许给 types.rs 加单元测试模块，不得改逻辑；若发现 scheduler/tool 真有 bug，写一个 `#[ignore = "BUG: ..."]` 的失败测试并在 done summary 里说明，不要改源码。不得改 Cargo.toml；dev 依赖只有 tempfile（tokio 已是普通依赖，`#[tokio::test]` 可用——如宏特性缺失就用 `tokio::runtime::Builder::new_current_thread().enable_all().build()` 手动跑）。

## 替身
- 脚本模型：参考 `oa-agent/tests/engine.rs` 的 `ScriptedModel`，实现 `DynChatModel` 所需 trait，按脚本依次返回工具调用/最终文本；通过 `Scheduler::run_with_factory` 注入（每个 job 调一次工厂 → 各自一份脚本；用 `Arc<Mutex<VecDeque<..>>>` 或按调用计数分配）。
- 假 Office 驱动：参考 `oa-tools/tests/document_tools.rs` 的 `FakeDriver`，记录收到的每个 `OfficeRequest`（Vec<Mutex>），Create/Save 返回合理的 Info（带 path），`Close` 返回 `Closed`。
- 假 HostServices、`SessionGrants`、`ApprovalBroker`、`AgentConfig` 按已有测试的写法构造。
- 输出目录用 `tempfile::tempdir()`。
- 文本类任务（markdown/csv/…）让脚本模型调用 `file.write`（注册表用 `oa_tools::register_all` 或只注册需要的工具，看已有 API）。

## 必测（至少 18 个）
1. types：`OutputKind` 每个变体的 `extension()`/`is_office()`/`doc_kind()`；serde 名称为小写（`"docx"` 等）；`JobSpec` JSON 往返；`WorkflowId`/`JobId` 唯一。
2. 后台单个 markdown 任务：结果 `Done`，文件在输出目录内，`verified == true`。
3. 后台多个任务（3 个，concurrency 2）：返回顺序与 job 顺序一致、id 一一对应。
4. 前台 workflow 即使 `concurrency: 4` 也串行（用脚本模型里的计数器记录同时在跑的最大数 == 1）。
5. 后台 Office 任务结束后驱动收到 `OfficeRequest::Close { save: false, .. }`，且从未收到 `Detach`。
6. 模型工厂返回 Err → 该 job `Failed`，其余 job 正常。
7. 校验失败（例如写出空文件）→ 发起修复轮，最多 2 轮后 `Done{verified:false}` 或 `Failed`（按实际实现断言，并断言模型被调用次数有上限）。
8. 取消：开跑前就 cancel 的 token → 所有 job `Cancelled`（或按实现），且不会挂死（整个测试加 `tokio::time::timeout(10s)`）。
9. 运行中取消：脚本模型第一步卡 sleep，50ms 后 cancel → 在超时内返回。
10. 事件流：`subscribe()` 收到 `Started`、每个 job 的 `JobStarted`/`JobFinished`、最后 `Finished`，顺序合理。
11. `WorkflowSubmit`：空 jobs → InvalidArgs；51 个 → InvalidArgs（信息含 50）；非法 JSON → InvalidArgs。
12. `WorkflowSubmit::risk`：Background → `Risk::SaveFile`，Foreground → `Risk::EditDoc`。
13. `WorkflowSubmit::title` 含任务数和标题；缺标题时用“批量任务”。
14. `WorkflowSubmit` 跑通：返回 content 是 JSON，`done/failed/files/failures` 字段正确，summary 为“完成 n 个，失败 m 个”。
15. `WorkflowSubmit` 的 future 被 drop（用 `tokio::select!` + 短超时丢弃）→ 后台任务随之停止（脚本模型观察到取消/不再被调用）。
16. `ctx.control` 取消 → 批量在超时内结束。

done 的 summary：测试清单与数量、用到的替身、发现的疑似 bug（若有，附 ignore 测试名）。
