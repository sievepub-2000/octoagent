# OctoAgent 整合方案评估：ECC / Cordis / WeKnora（2026-09-26）

> 状态：**待确认**。本文件只做评估和方案，确认前不改架构、不动代码。

## 1. 先纠正一个事实：ECC 不是基于 Cordis 的

| 项目 | 是什么 | 语言 / 运行时 | 许可 | 规模 |
|---|---|---|---|---|
| **ECC**（affaan-m/ECC） | 面向编码 agent 的"工作流操作系统"：68 个子 agent、约 290 个技能、hooks（在模型上下文之外执行的确定性检查）、rules、**记忆系统**（会话摘要 + 带置信度的"本能" instincts、跨工具交接） | Node.js 为主，Python / Bash 辅助；以 Claude Code / Codex 等插件形式分发 | MIT | 约 26.7 万★，单人维护，周更 |
| **Cordis**（shigma） | **可逆插件内核**（"时空可组合的元框架"）：Context、Service（依赖注入）、Plugin、Effect（副作用登记，卸载时逆序回滚）、Fork（子上下文）、生命周期事件；支持热插拔 / 热重载 | TypeScript（Koishi 四年生产使用）；v4 与 **DeepSeek Harness**（2026-08-13 预览）同期发布 | MIT | Koishi 约 6k★ |
| **DeepSeek Harness** | 用 Cordis 实现"一切皆插件"的 agent 运行时：模型适配器、工具注册表、会话日志、沙箱、存储、agent 循环、UI 全部是可替换插件（`ctx.llm` / `ctx.tools` / `ctx.sessions` / `ctx.agents` / `ctx.systemPrompt`） | TypeScript | — | — |
| **rutis**（eric8810） | **Cordis 核心范式的 Rust 实现**：五大支柱（插件装配、Fiber 六态生命周期 + 依赖门控 + 级联卸载 + 恰好一次清理、按类型键的服务注册表、四种派发语义的事件总线 emit/parallel/serial/waterfall、依赖驱动重载）+ 极简 agent 框架（LanguageModel 服务 + ToolRegistry 插件 + driver 插件） | Rust，已发 crates.io | MIT | 21★，243 次提交，个人项目 |
| **WeKnora**（Tencent/WeKnora） | 企业级知识框架：文档解析 → 向量化 → 检索 → 推理；RAG 带引用、agent、自动生成 wiki；**长期记忆五类（画像 / 偏好 / 事实 / 任务 / 兴趣），自动抽取 + 用户确认**，`search_memory` 工具 | Go；标准部署 PostgreSQL + Redis（Docker）；**Lite 模式 = 单二进制，SQLite + 内存队列，无外部依赖**；REST（约 360 个端点）+ 内置 MCP Server + CLI | MIT | 约 3 万★，v0.8.2（2026-09-24） |

所以"ECC 基于 Cordis"是两个项目的混淆。按您的意图理解为：**用 Cordis 范式做 OctoAgent 的核心基础设施、吸收 ECC 的工作流与记忆方法、用 WeKnora 做记忆和知识积累**。下面按这个理解给方案。

## 2. 建议

### 2.1 核心基础设施：在 Rust 里原生实现 Cordis 范式（`oa-kernel`），不直接依赖 rutis

**理由**
- OctoAgent 已定为 Rust 原生内核（09-25 决议），TypeScript 的 Cordis 无法直接嵌入；嵌一个 Node 运行时会破坏"单个轻量托盘程序"的定位。
- Cordis 的价值在**范式**而非代码量：Context + 类型化服务注册表 + 插件 apply/dispose + Effect 逆序回滚 + 依赖驱动重载。这些在 Rust 里约 1000 行可实现，且与 `Drop`/RAII 天然契合。
- rutis 证明了可行性（MIT，可以参考其 Fiber 状态机与 141 组契约测试），但 21★ 的个人项目不宜作为核心依赖：建议**参考设计、按需移植代码（保留 MIT 署名），自持 `oa-kernel`**。

**现有模块映射为插件**（大部分已有清晰边界，改造是"装进插件壳"而不是重写）

| 服务（ctx.*） | 现有 crate | 说明 |
|---|---|---|
| `llm` | oa-llm | 模型适配器；按配置热切换 profile |
| `tools` | oa-tools + oa-agent registry | 带护栏的工具注册表；插件可增删工具，卸载即撤销 |
| `office` | oa-office / oa-office-com | 前台 / 后台驱动两个插件；**切换工作模式 = 卸载一个、装载另一个**（现在的"重启 agent"变成标准的插件重载，更安全） |
| `dock` | oa-dock | 吸附引擎 |
| `workflow` | oa-workflow | 调度器 |
| `memory` / `kb` | oa-kb（→ WeKnora 适配，见 2.3） | |
| `sessions` / `prompt` | oa-agent | 会话、系统提示拼装 |
| `hooks` | 新增 | 吸收 ECC hooks：工具前后、会话起止、保存前的确定性检查 |
| `mcp`、`browser`、`computer` | 规划中 | 直接以插件形式新增 |

**收益**：模式切换、插件（Visio / OneNote 等预留插件）、技能、MCP 都统一成"可装可卸、卸载即还原"；agent 自我修改（技能 / 本能升级）也有了回滚保障——这正是 Cordis 最适合 agent 的地方。

### 2.2 ECC：吸收方法与内容，不引入其 Node 运行时

- **会话摘要**：会话结束 / 上下文压缩前生成摘要，下次注入（默认保留 30 天）。
- **本能（instincts）**：带 0–1 置信度的行为模式，≥0.7 才注入；来源于用户纠正与复盘，经用户确认升级为技能（与 09-25 方案 §6 一致）。
- **hooks**：以 `hooks` 服务落地（见上表），用于确定性检查（如"保存前必须校验"、"宏必须审批"）。
- **技能**：ECC 约 290 个技能以编码为主，只挑选与 Office 文档工作相关的思路改写为 `skills/*.md`，不整体搬运。

### 2.3 WeKnora：作为记忆与知识模块——建议"WeKnora Lite 边车 + 统一接口 + 本地兜底"

| 方案 | 做法 | 优点 | 缺点 |
|---|---|---|---|
| A. 边车 | 随安装包带 WeKnora Lite 单二进制（SQLite），OctoAgent 通过其 REST / MCP 调用 | 功能最全（解析、检索、wiki、五类记忆 + 确认），跟随上游升级，开发量最小 | 多一个进程；Windows 版需实测（官方未写明）；Go 二进制体积 |
| B. 移植 | 把五类记忆模型与检索流程移植进 oa-kb（Rust，SQLite FTS5 + sqlite-vec） | 单进程、最轻 | 工作量大，解析 / wiki 等能力很难追平上游 |
| **C. 推荐：A + 接口** | 定义 `memory` / `kb` 服务 trait；默认实现 = WeKnora Lite 适配插件；WeKnora 不可用时退回 oa-kb 的轻量实现（只做记忆 + 全文检索） | 兼得功能与稳健；将来想换实现只换插件 | 需维护一层适配 |

## 3. 需要您确认的三点

1. **核心基础设施**：同意在 Rust 中自持 `oa-kernel`（Cordis 范式，参考 rutis），把现有模块逐步改为插件？
2. **WeKnora 形态**：同意方案 C（WeKnora Lite 边车为默认实现 + 本地兜底）？若同意，第一步先做 Windows 实测 spike（构建 / 启动 / 记忆抽取 / MCP 调用 / 资源占用）。
3. **ECC 范围**：同意只吸收会话摘要、本能、hooks 与相关技能思路，不引入其 Node 运行时？

## 4. 确认后的实施顺序（草案）

| 里程碑 | 内容 | 验收 |
|---|---|---|
| K1 | `oa-kernel`：Context / 服务注册表 / 插件 apply-dispose / Effect / 依赖重载 / 事件总线；移植 rutis 契约测试思路 | 单元 + 契约测试；卸载后零残留 |
| K2 | 把 office（前台 / 后台）、llm、tools、workflow 装进插件；工作模式切换改为插件重载 | 现有 800+ 测试全过；真机前台 / 后台回归 |
| M1 | WeKnora Lite Windows spike | 报告 + 是否采用的结论 |
| M2 | `memory` / `kb` 服务 + WeKnora 适配插件 + 记忆收件箱（确认 / 修改 / 丢弃） | 真机：记住偏好并在新会话生效 |
| M3 | hooks 服务 + 会话摘要 + 本能 | 真机：纠正一次后第二次自动遵守 |

## 来源

- ECC：https://github.com/affaan-m/ECC
- Cordis 介绍：https://floatboat.ai/blog/cordis-plugin-framework ；DeepSeek Harness Cordis 教程：https://deepseek-harness.github.io/deepseek-harness/en/develop/cordis-tutorial/
- rutis：https://github.com/eric8810/rutis
- WeKnora：https://github.com/Tencent/WeKnora


---

## 用户决定（2026-09-26）

**完全同意本方案**，按文中推荐执行；未单列的选项一律取文中的推荐项。实施进度记录在 `docs/评估报告-2026-09-26.md` 与后续提交中。
