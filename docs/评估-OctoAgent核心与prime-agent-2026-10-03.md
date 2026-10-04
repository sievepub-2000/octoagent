# 评估：OctoAgent 的核心是不是 prime-agent（2026-10-03）

## 一句话结论

**是，但只是"一半"。** OctoAgent 的 agent 循环（模型 ↔ 工具的多轮回路）就是 prime-agent 的 `pa-agent`，自 0.1.8（2026-10-01 引擎决策）起原样内置，与上游 main 只差 3 处小补丁；prime-agent 的其余部分——会话引擎 `pa-core`、Python RLM 内核、守护进程 `pa-daemon`、终端界面 `pa-tui`、模型层 `pa-ai`——**没有**使用。OctoAgent 在这个循环外面包了一层自己的"办公策略层"（`oa-agent`）和全部的办公执行能力。

这个分法是有意的，下面逐层说明理由，并给出值得继续吸收的能力和下一步计划。

## 1. 核对方法

- OctoAgent：`D:\cc-workspace\octoagent`，main `e19dd11`（0.1.12，本地 0.1.14）。
- prime-agent 上游：`PrimeIntellect-ai/prime-agent` main `e387021`（2026-10-02，v0.9.9-beta.34，MIT），浅克隆于 `research/build/prime-agent`。
- 内置副本：`third_party/pa-agent`，来源提交 `5784abc`，改动记在 `third_party/pa-agent/PATCHES.md`。
- 比对方式：逐文件 diff 内置副本与上游 `crates/pa-agent`；统计两边各 crate 的代码行数；读两边的入口、桥接与 README。

## 2. 分层对比

| 层 | prime-agent | OctoAgent | 关系 |
|---|---|---|---|
| Agent 循环（回合、工具调用、并行/串行、钩子） | `pa-agent`（7 353 行） | `third_party/pa-agent`（6 107 行，去掉 `proxy.rs`） | **同一份代码**。与上游 main 的差异只有 3 处：删掉 `proxy.rs`；`AgentTool::validates_arguments`；`AgentLoopConfig::unknown_tool_message`。上游自 `5784abc` 起 65 次提交里 **`pa-agent` 没有改动**，无需合并 |
| 循环外的策略 | 在 `pa-core` 的会话引擎里 | `oa-agent`（4 331 行）：审批、参数修复、守卫、同一失败提示、步数上限与收尾回合、压缩、运行中插话（Steering）、不可信内容封装 | 各自实现。OctoAgent 通过 `pa_bridge.rs` 把自己的对话记录、模型客户端、工具接到 pa-agent 的钩子上 |
| 会话引擎 | `pa-core`（128 269 行）：`SessionEngine`，以 **Python IPython 内核（RLM）** 为唯一主工具，文件、命令、子 agent 都通过写代码完成 | 不用。OctoAgent 的会话 = `oa-agent::engine::Conversation` + `oa-store`（SQLite） | 设计路线不同（见第 3 节） |
| 模型层 | `pa-ai`（38 091 行）+ `pa-models` | `oa-llm`（6 677 行）：OpenAI 兼容 / Anthropic / 本机模型，`key_from` 存凭据管理器 | 不用 `pa-ai` |
| 工具 | bash / edit / ipython；MCP 在内核侧运行 | 约 300 个办公工具：`oa-office-com`（18 227 行，Word/Excel/PPT/OneNote/Outlook/Access…进程外 COM）、`oa-tools`、`oa-desktop`、`oa-browser`、`oa-kb`、`oa-research`… | OctoAgent 独有，是产品主体 |
| 常驻 / 后台 | `pa-daemon`（167 103 行）：后台会话、心跳、计划任务、agent 间消息 | `octoagent-guard`（3 743 行）：看门、自动重启、每日维护、计划任务、0.1.12 起托管后台服务（WeKnora、向量模型） | 目标相近，规模和形态不同 |
| 界面 | `pa-tui`（141 978 行）终端界面 + `pa-cli` | Slint 桌面面板（5 531 行 .slint + `octoagent` 14 894 行），吸附在 Office 窗口旁 | 不同受众 |
| 子 agent | `rlm.spawn(...)` 在 Python 里起子 agent | `oa-workflow`：每个产出文件一个独立子 agent（前台串行/后台并行，逐个校验产物）；另有可选插件 `prime.delegate`，把整件任务交给用户自行安装的 prime-agent | OctoAgent 以"产出物"为单位分派 |
| 自我改进 | `/refine`：回看轨迹，对补充提示/记忆/技能做小改动，带快照可回滚 | 驻守程序的维护任务：任务结束后反思、起草技能（`--maintain summaries/memory`），用户在"技能"里确认 | 思路相同，OctoAgent 少了"快照 + 回滚" |

规模对照：OctoAgent 共 107 729 行 Rust + 5 531 行 Slint；prime-agent 的 Rust 部分约 57 万行，另有 24 095 行 Python 运行时和 12 个技能。

## 3. 为什么只用循环，不用整套引擎

1. **执行模型不同。** prime-agent 的核心抽象是"让模型写 Python 并在常驻内核里执行"（RLM）。README 明确写着它以用户权限执行模型生成的代码，进程隔离**不是安全沙箱**。OctoAgent 面向办公用户，每个写操作都是带风险等级的具名工具，需要审批、能撤销、记操作日志。把任意 Python 当主工具会推翻这套安全模型。
2. **运行时成本。** 用整套引擎就要随安装包带 Python 运行时与内核，而 OctoAgent 的约定是"除非必要只用 Rust，不加新的环境组件"。现在的安装包约 20 MB。
3. **循环本身是通用、成熟的部分。** 回合调度、并行工具、钩子点、流式事件，这些和业务无关，直接用上游代码最省事；业务策略挂在钩子上，因此补丁可以保持 3 处，便于跟进上游。
4. **需要 RLM 的场景另有出口。** 像"整理这 100 个工作簿"这类适合写代码批处理的任务，用户可以自行安装 prime-agent，OctoAgent 通过 `prime.delegate` 把整件任务交给它，每次调用都需要审批，返回结果按不可信数据处理。

结论：**当前的分层是合适的，不建议改成"整套 prime-agent 为核心"。**

## 4. 自 10-01 引擎决策以来上游的变化

- `pa-agent` 无改动，内置副本仍与上游一致（除 3 处补丁）。
- `pa-core` 的模块已公开（`SessionEngine` 可被外部 crate 引用），但引擎仍然绑定 Python 内核，第 3 节的理由不变。
- 上游增加了 Windows 安装脚本 `install.ps1` 和 Windows 运行时排障工作流，`prime.delegate` 在 Windows 上可用的前提更好了。
- README 新增或强调的能力：持久目标（`/goal`）、心跳与计划、`/autonomous` 的预算与关卡、agent 间消息、`/refine` 快照回滚。这些能力可以作为借鉴对象，见下一节。

## 5. 值得吸收的能力（按收益排序）

| # | 能力 | OctoAgent 现状 | 建议做法 | 工作量 |
|---|---|---|---|---|
| 1 | **模型请求自动重试**（限流、5xx、断流） | `oa-llm` 已在收到数据前重试（默认 2 次，0.5 s / 2 s / 5 s 退避）；**流到一半断开**时任务直接报错，也不读取 `Retry-After` | 断流时丢弃这一回合的半截输出并重发同一请求（每回合最多 1 次）；限流时按 `Retry-After` 等待；面板显示"正在重试" | 小 |
| 2 | **长任务预算与关卡**（`/autonomous`） | 有步数上限和收尾回合 | 增加按 token、时间、写操作次数计算的预算；超出预算时暂停，让用户选择继续或停止 | 中 |
| 3 | **持久目标**（`/goal`） | 压缩提示里保留"目标"，但不是独立状态 | 会话级"目标"字段，压缩时不丢失，面板顶部可见、可编辑；`--resume` 时一并恢复 | 小 |
| 4 | **自我改进的快照与回滚**（`/refine`） | 维护任务会起草技能，由用户确认 | 每次采纳前保存技能、提示和记忆的快照，"技能"页提供"撤销这次改进" | 中 |
| 5 | **分支摘要**（压缩时保留被放弃的尝试） | 压缩时只保留一条主线 | 压缩提示里单列"试过但放弃的做法和原因"，避免重复踩坑 | 小 |

## 6. 本轮实测中发现并修复的引擎相关缺陷

真人方式在面板里提问"用 WeKnora 知识库查一下……"时，agent 正确选择了 `mcp.call` → `weknora · search_knowledge`，但 9 次调用全部失败（"query is required"）。原因是模型把 `arguments` 写成了 **JSON 字符串**（`"{\"query\": …}"`），OctoAgent 原样转发，服务端收到的就是空参数。agent 最终如实回答"连不上"，没有编造答案，这一点符合预期。

修复（0.1.13，`crates/oa-tools/src/mcp.rs`）：`mcp.call` 会把字符串形式的参数解析成对象；参数既不是对象也无法解析成对象时，返回明确的参数错误；参数说明也写明"JSON 对象（不是字符串）"。已补单元测试 `call_arguments_written_out_as_a_string_are_read_as_the_object`。这是 pa-agent 之上、OctoAgent 自己的工具层问题。

## 7. OctoAgent 当前状态（2026-10-03）

| 方面 | 状态 |
|---|---|
| 版本 | 0.1.14：0.1.13 修复 `mcp.call` 参数；0.1.14 修复托盘出现两个图标，以及服务数据变化被误判为扩展变化 |
| CI | `d11aead` 全绿（两个构建任务，CARGO_BUILD_JOBS=2） |
| 真实模型前台测试 | 24/24 通过（4 号机 qwen38-flash-next，2.2.2.2 有线优先） |
| 4 号机无人值守 | 已核查：自动登录、断电自启、不休眠；实测重启后 oMLX 自动启动，两个地址均可用，agent 实际推理正常 |
| 后台服务（0.1.12 新增） | 驻守程序按 `extensions\services\*\service.toml` 启动、按依赖排序、健康检查、崩溃重启（10 分钟内最多 3 次）；健康检查报告逐项列出 |
| 向量模型 | llama.cpp Vulkan `llama-server` + bge-m3 Q8_0，`127.0.0.1:8090/v1`，1024 维，常驻约 830 MB |
| WeKnora | Lite v0.8.2，Go + MinGW + cgo + anydoc 自行构建，作为后台服务运行在 `127.0.0.1:8080`；md/docx/pdf 导入都在约 2 秒内完成；混合检索（向量 + 关键词）正常 |
| OctoAgent ↔ WeKnora | MCP（Streamable HTTP + Bearer）：列出 9 个工具，`search_knowledge` 实测返回正确段落；0.1.13 面板真人问答 2/2 通过（`kb_chat_test.py`，真实模型，答案依据 WeKnora 中的文档） |
| OctoAgent 自带知识库 | `kb.embedding_profile = local-embed`；18 条查询中 hit@1 从 10 条升到 13 条，hit@3 从 11 条升到 16 条（纯关键词 → 混合检索） |

## 8. 下一步工作计划

**P0（本周）**
1. ~~0.1.13 安装后复测面板问答~~：已完成，2/2 通过。
2. ~~全面检查工具参数中"对象被写成字符串"的问题~~：0.1.15 已完成，`oa-agent::coerce` 按参数说明统一转换所有工具的参数，在审批之前完成。
3. ~~模型流中途断开时的重试，以及遵守 `Retry-After`（第 5 节 #1）~~：0.1.15 已完成。

**P1（两周内）**
4. 持久目标与分支摘要（#3、#5）。
5. 长任务预算与关卡（#2），与 `oa-workflow` 的后台批处理共用一套设置。
6. WeKnora 一键安装：把 `tools/weknora/setup.py` 的 install/provision 做成"管理 → 扩展"里的一个按钮。可选组件单独下载，不进主安装包，主安装包仍保持约 20 MB。
7. ~~向量服务瘦身~~：0.1.15 已只复制 `llama-server` 及其依赖库，但只省下约 5 MB。之前估计有误：696 MB 里有 606 MB 是模型本身，要再缩小只能换更小的量化版本。

**P2**
8. 自我改进快照与回滚（#4）。
9. WeKnora 的 PDF 目前走 anydoc（只能处理文字型 PDF）；扫描件可以考虑接入 OctoAgent 已有的 Windows OCR，或在 WeKnora 侧接一个本机 OCR 服务。
10. 每季度对照一次上游 `pa-agent`；如果有改动，按 `PATCHES.md` 手动合并。
