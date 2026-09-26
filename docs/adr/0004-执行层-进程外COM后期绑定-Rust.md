# ADR 0004 执行层：进程外 COM + 后期绑定，Rust 原生实现

- 日期：2026-09-26
- 状态：已采纳（用户 2026-09-26 指定执行层要求；本 ADR 记录实现语言的选择与版本兼容做法）
- 范围：仅 Windows。支持 Office 2007 至 365 的 Word / Excel / PowerPoint（WPS 走同一套 IDispatch 接口）。不考虑 Linux / macOS / Office.js。

## 用户要求与现状对照

| 要求 | 实现位置 | 状态 |
|---|---|---|
| 进程外 COM 自动化（跨 32/64 位） | `attach.rs`：`GetActiveObject` / `CoCreateInstance(CLSCTX_LOCAL_SERVER)`；窗口→对象用 `AccessibleObjectFromWindow(OBJID_NATIVEOM)`，由系统跨进程封送 | 已有 |
| 后期绑定，不依赖 PIA | `dispatch.rs`：`IDispatch::GetIDsOfNames` + `Invoke`，按名字调用，参数用 VARIANT（含 by-ref 输出参数） | 已有 |
| `IMessageFilter` 处理 `RPC_E_CALL_REJECTED`，按退避重试 | `filter.rs`：前 2 s 每 100 ms 重试一次，之后每 500 ms 一次，15 s 放弃并报 `Busy`；`attach.rs` 对冷启动的 `0x80080005` / `0x8001010A` 另有 3 次重试 | 已有 |
| 所有调用在 STA 线程 | `sta.rs`：每个 Office 进程一个 STA 工作线程，等待时抽取消息（`pumped_sleep`）| 已有 |
| Word 2010+ 用 `Application.UndoRecord` 打包撤销 | `word_edit.rs`：**2026-09-26 修正**。原来调用的是 `Document.UndoRecord`，该属性不存在，所以批次从来没有被合并成一步撤销；已改为 `Application.UndoRecord`，并有真实 Word 冒烟测试 `word_batch_is_one_undo_step` | 已修复 |
| Excel 撤销 | Excel 的对象模型修改没有可编程撤销（`Application.Undo` 只撤销界面操作）→ 写入前快照 `Formula` / `NumberFormat`，撤销时写回 | 已有 |
| PowerPoint 撤销 | `Application.StartNewUndoEntry`（2010+）；2007 下每个操作各自一步撤销 | 已有 |

## 为什么选 Rust，不选 C# / .NET Framework 4.8

1. **同一进程，没有第二个运行时。** 整个系统就是 Rust 单个 exe。用 C# 意味着多一个进程，外加进程间通信协议，还要为它另写一套取消、进度、审批通道。执行层本来就在 Rust 里跑通了 Word / Excel / PPT 的全部测试。
2. **后期绑定能力相同。** C# 的 `dynamic` 本质上也是 `IDispatch::GetIDsOfNames` + `Invoke`。我们在 Rust 里直接调用这两个函数，能力一样，还能完全控制 VARIANT、by-ref 参数和 HRESULT。
3. **COM 引用释放是确定的。** .NET 的 RCW 要等 GC 或手动 `Marshal.ReleaseComObject` 才释放 COM 引用，导致 Office 进程在 `Quit` 后仍残留，这是常见问题。Rust 离开作用域就 `Release`。我们 2026-09-25 实测过残留问题，已靠这一点解决（`lib.rs` 关闭顺序）。
4. **Win7 不是约束。** 已确认只支持 Windows 10 及以上。Office 2007–2024 都能在 Win10 上运行，所以 Office 全版本支持不需要 Win7。

## 版本兼容做法

每个 2007 之后才引入的成员都要有退路，或者明确报"此版本不支持"：

| 成员 | 最低版本 | 退路 |
|---|---|---|
| Word `Application.UndoRecord` | 2010 | 批次变成多步撤销 |
| Word `Document.SaveAs2` | 2010 | `SaveAs`（`save.rs`） |
| Word / Excel / PPT `ExportAsFixedFormat`、另存为 PDF | 2007 SP2 | 报错并说明需要 SP2 |
| Word / Excel `Window.Hwnd` | 2013 | 用窗口枚举找新窗口 |
| Excel `Shapes.AddChart2` | 2013 | `ChartObjects.Add`（`excel_edit.rs`） |
| Excel `Chart.SetElement` | 2007 | `ApplyDataLabels` 等旧接口 |
| PPT `Application.StartNewUndoEntry` | 2010 | 忽略（多步撤销） |
| PPT `CommandBars.ExecuteMso` | 2010 | 旧式 `CommandBars` 控件 |

规则：新增对 Office 成员的调用时，先查微软 VBA 参考里的最低版本；高于 2007 的必须写退路，并在本表登记。

## 已知限制（如实记录）

- 本机只有 Office 2021（16.0，64 位）。2007 / 2010 / 2013 / 2016 和 32 位 Office 的兼容性是按文档写的，**没有实机验证**。需要对应版本的测试机或虚拟机才能验证。
- 进程外调用在 Office 的界面线程上执行：一次调用执行期间，用户无法操作这个窗口。所以"人机同时操作"靠的是每次调用都很短：写入每 100 ms 一块，写在 agent 自己的 Range 上，不动 Selection。Office 内部一旦卡死（2026-09-26 Word 分页卡死 35 分钟以上），不能结束用户自己的 Office。`hang.rs` 会在窗口挂起时停止发送，并告诉用户。
