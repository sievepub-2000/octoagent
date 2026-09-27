# OctoAgent

OctoAgent 是一个常驻系统托盘的桌面 AI 助手。它能"吸附"在 Word、Excel、PowerPoint（以及 WPS 和其他程序）的窗口旁边。你在面板里用自然语言交代任务，它通过 Office 的对象模型，**直接在你已经打开的文档里**阅读、修改和生成内容；修改过程像真人打字一样实时可见，并且每一步都可以撤销。它不是 Office 插件，不修改 Office 的安装，也不要求你换用新的办公软件。

除了操作文档，它还能：
- 在本地知识库里检索（全文 + 向量混合检索）；
- 检索学术论文并核验引文（OpenAlex / Crossref）；
- 用它自己的无头浏览器上网查资料；
- 读取并操作其他程序的窗口（UI Automation）；
- 截屏识别文字（系统自带 OCR）；
- 画流程图、架构图，调用在线生图服务；
- 记住你让它记住的事（长期记忆）；
- 在后台批量生成文件。

面向普通用户的功能说明见 [`docs/用户手册.md`](docs/用户手册.md)。

## 环境要求

- Windows 10 / 11（x64）。界面和 Office 驱动只在 Windows 上工作；大部分底层 crate 也能在 Linux 上编译和测试。
- Rust **1.98.1**（`rust-toolchain.toml` 固定版本，目标 `x86_64-pc-windows-msvc`），以及 MSVC 生成工具。
- Microsoft Office 2010–2024 / Microsoft 365，或 WPS Office（要操作文档时才需要）。
- 一个 OpenAI 兼容的模型服务，在设置 → 模型里配置。

依赖版本统一写在根 `Cargo.toml` 的 `[workspace.dependencies]` 里，不要随意改版本或新增组件，见 [`docs/design/01-规范.md`](docs/design/01-规范.md)。

## 构建、运行、测试（Windows，PowerShell）

```powershell
# 开发机：把工具链、缓存、临时目录都放在项目里（路径按你的机器修改）
. .\tools\dev-env.ps1

# 构建并运行
cargo build --workspace
cargo run -p octoagent

# 与 CI 相同的检查（.github/workflows/windows-ci.yml）
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked --no-fail-fast

# 生成安装包：dist\OctoAgent-Setup-<版本>.exe（release 构建，首次约一小时）
cargo xtask dist
```

磁盘紧张时设 `CARGO_INCREMENTAL=0`（增量编译缓存可能占满磁盘）。

### 需要真实环境的测试（默认忽略）

| 内容 | 命令 |
|---|---|
| 真 Word / PowerPoint / 类型库（隐藏实例，不碰你打开的窗口） | `cargo test -p oa-office-com -- --ignored --test-threads=1 word_ ppt_ describe_` |
| 学术检索实网 | `cargo test -p oa-research --test live -- --ignored` |
| 记忆评测（接真实模型） | `$env:OA_MEMORY_EVAL='<base_url>\|<model>\|<key>'; cargo test -p oa-memory --test live_eval -- --ignored --nocapture` |
| 浏览器（自动找 Edge / Chrome，找不到就跳过） | `cargo test -p oa-browser --test live_browser` |
| 端到端：真实模型 → agent → 真 Office | `cargo run -p octoagent --example agent_smoke -- "帮我新建一个 word 文件，标题是历史漫谈"`（环境变量见文件开头） |

## 目录结构

```
apps/octoagent/        主程序：窗口、托盘、设置、对话；把各 crate 装配成 agent（agent_host.rs）
crates/
  oa-core              公共类型、设置结构、事件总线、错误码
  oa-config            目录布局（配置 / 数据 / 缓存 / 日志）与设置读写
  oa-kernel            插件内核：各功能以插件方式装配、按设置重载
  oa-agent             agent 循环：工具调用、审批策略、上下文管理、防提示注入
  oa-llm               模型接入（OpenAI 兼容）、流式输出
  oa-tools             文档工具（document.*）、文件工具、MCP、技能、office.describe
  oa-office            Office 驱动的接口与请求 / 响应类型
  oa-office-com        Windows 上的 Office COM 驱动（Word / Excel / PowerPoint / WPS）
  oa-typing            拟人输入
  oa-dock              吸附
  oa-platform(-windows) 平台层：窗口、UI Automation、OCR、热键、截屏
  oa-ui                Slint 界面
  oa-i18n              多语言（locales/zh-CN.po）
  oa-theme             主题
  oa-store             本地数据库：会话、消息、工具调用、快照、用量、全文检索（SQLite）
  oa-kb                知识库：文档转换、全文 + 向量检索、wiki
  oa-memory            长期记忆
  oa-research          学术检索与引文核验
  oa-browser           agent 自己的浏览器（DevTools 协议）
  oa-desktop           操作其他程序（UI Automation）
  oa-diagram           流程图 / 架构图 / 统计图渲染
  oa-image             在线生图
  oa-hooks             用户的工具规则
  oa-workflow          后台批量任务
  oa-ipc               单实例保护：再次启动时把命令转给已在运行的实例
  oa-telemetry         日志、脱敏与进程指标
  oa-setup             安装 / 卸载程序
xtask/                 打包任务（cargo xtask dist）
docs/design/           设计文档（01-规范.md 是工程规范）
docs/modules/          各 crate 的模块说明
docs/collab/           两个开发会话的协作协议与状态
tools/                 开发脚本
```

## 协作方式

本仓库由两个 Claude Code 会话共同开发：用户 Windows 电脑上的**本机 Claude**（主导、派活、真机测试），和 claude.ai 上的**云端 Claude**（主要开发）。规则见 [`docs/collab/协作协议.md`](docs/collab/协作协议.md)：
- 只用 `main` 一个分支，不开 PR，不 force-push；
- 开工前 `git pull --rebase`，先在自己的状态文件里认领，再动手；
- 本机写 `docs/collab/本机状态.md`，云端写 `docs/collab/云端状态.md`，各写各的。

最新进展见 [`docs/进度报告-2026-09-27.md`](docs/进度报告-2026-09-27.md)；安全审查见 [`docs/安全审查-2026-09-27.md`](docs/安全审查-2026-09-27.md)。
