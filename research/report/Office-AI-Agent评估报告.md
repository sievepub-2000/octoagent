# Office AI Agent 开源项目评估报告（Windows 视角）

> 项目：octoagent　|　评估日期：2026-09-11　|　工作目录：`D:\cc-workspace\octoagent`
> 评估对象：**GenOffice（opengenoffice）** + 同类项目 **OfficeCLI / AionUi / Presenton**（另附 OpenGenOffice 社区 fork 与 AionUi 的后端 AionCore）

---

## 0. 结论速览

| 结论 | 说明 |
|---|---|
| **"opengenoffice" 指什么** | 指 Genspark（Mainfunc）2026-08-02 开源的 **GenOffice**（`genspark-ai/genoffice`，Apache-2.0）。GitHub 上另有一个同名 fork **OpenGenOffice**（`sergedoub/open-genoffice`，12★），它基于上游 v0.4.0 的快照，8 月 8 日后就没再更新，而上游已经到了 v0.9.431。**建议以上游 GenOffice 为准。** |
| **Windows 上性能最好的同类项目** | **OfficeCLI**（`iOfficeAI/OfficeCLI`，30.4k★）：C#/.NET 10 自包含单文件（31.9 MB），不依赖 Office，每个文档常驻一个命名管道进程，CI 在 windows-latest 上构建并做冒烟测试。本机从源码构建后实测（i5-3210M）：batch 模式每项操作 2.9–3.3 ms，常驻模式单条命令比直接模式快 2.5 倍；生成的 docx/xlsx/pptx 全部通过 OpenXML 架构校验，Office 2021 打开后内容逐项一致。 |
| **综合排名靠前的另外两个** | **AionUi**（32.8k★，Electron 桌面 Cowork 应用，Office 助手底层调用 OfficeCLI）；**Presenton**（10.2k★，AI 生成 PPT，FastAPI + Next.js + Electron，有 Windows 桌面版） |
| **GenOffice 定位** | 目前唯一"全功能 AI 办公套件"形态的开源项目：Docs/Sheets/Slides/PDF/Markdown/HTML 六个编辑器 + 统一的 AI 面板，打开和保存都是原生 OOXML，并且字节级保真（未改动的部分原样写回）。Agent 深度嵌入各编辑器，6 个 App 共 130 个 AI 工具（去重后 99 个）。 |
| **GenOffice 在 Windows 上的实测** | 21 个 workspace、10,094 个用例，**10,034 通过（99.65%）**。35 个失败逐条归因后，**只有 1 个是真实的 Windows 缺陷**（PDF 生成文件名遇到 `:` 时被 `basename` 截断）和 1 个平台差异（0600 权限在 NTFS 上无效）；另有 2 个是与平台无关的上游缺陷，27 个是测试环境或测试本身的 POSIX 假设，4 个是 CPU 争用导致的超时（机器空闲时复跑全部通过）。 |
| **在 Windows 上的主要问题** | GenOffice：CI 只跑 Linux；在 Clash 等 fake-ip 代理环境下，SSRF 防护会把远程图片拦截掉（198.18.0.0/15 被当成内网）；`npm run dev` 脚本用了 POSIX 写法的环境变量，在 Windows 的 cmd 下跑不起来；代码对 macOS 的适配多于 Windows（darwin 分支 53 处，win32 分支 29 处）；BYOK 密钥明文写在 `ai-settings.json`。AionUi：运行时通过 `irm … | iex` 安装**未锁定版本**的 OfficeCLI。Presenton：Windows 上 3 个文件权限保护测试失败（0600 在 NTFS 上无效）；Mixpanel 会话录屏 100% 开启且不遮挡文本。 |
| **选型建议** | 要一个"开箱即用的 AI 办公套件" → **GenOffice**；要"让任意 Agent 在 Windows 上高速、稳定地读写 Office 文件" → **OfficeCLI**（最适合作为 Agent 的底层引擎）；要"桌面多 Agent 协作 + Office 生成" → **AionUi**；只要"AI 生成 PPT（可自托管/API 化）" → **Presenton**。 |

---

## 1. 评估对象与选型过程

### 1.1 候选池（GitHub API 实时检索，2026-09-11）

检索关键词包括 `topic:ai-office`、office agent、word/excel/powerpoint agent、office mcp、cowork desktop agent 等 18 组（脚本：`_eval/scripts/gh-search.ps1`，原始结果：`_eval/data/search.json`）。与"Office 文档 + AI Agent"直接相关、星数靠前的项目如下：

| 项目 | ★ | 语言 | 形态 | Windows | 是否入选 |
|---|---:|---|---|---|---|
| iOfficeAI/AionUi | 32,750 | TS | 桌面 Cowork 应用（多 Agent + Office 助手） | ✅ 安装包 x64/arm64 | ✅ 综合排名 #2 |
| iOfficeAI/OfficeCLI | 30,434 | C# | 面向 Agent 的 Office 命令行套件 + MCP | ✅ 原生 exe，Windows CI | ✅ **Windows 性能最佳** |
| presenton/presenton | 10,167 | TS/Py | AI 生成 PPT + API，Docker/桌面 | ✅ 桌面 exe | ✅ 综合排名 #3 |
| genspark-ai/genoffice | 6,476 | TS | 全功能 AI 办公套件 | ✅ 安装包 x64/arm64 | 主评估对象 |
| dtyq/magic | 5,026 | TS | 服务端 AI 生产力平台（Docker） | ⚠ 服务端部署 | ✗ 不是桌面 Office Agent |
| icip-cas/PPTAgent | 5,017 | Py | 学术 PPT 生成框架 | ⚠ 只是库 | ✗ 只做 PPT，而且是研究原型 |
| GongRzhe/Office-Word-MCP-Server | 2,105 | Py | Word MCP（python-docx） | ✅ | ✗ 单一格式，2025-12 后停更 |
| ranuts/document | 1,932 | HTML | OnlyOffice WASM 浏览器编辑器 | ✅ | ✗ 没有 Agent |
| criptogus/HermesOffice | 559 | TS | AI 办公套件（GenOffice 的同类） | ? 无 Release | ✗ 星数少，没有发行版 |
| sergedoub/open-genoffice | 12 | TS | GenOffice fork（OpenGenOffice） | ✅ v0.4.0 exe | 附带分析 |

**入选逻辑**：第一步挑"支持 Windows 且性能最好"的 → OfficeCLI（原生编译、单文件、常驻进程架构、专门的 Windows 构建和冒烟 CI、Windows 累计下载约 15.3 万次）。第二步在剩下的候选里按"综合能力 × 排名"挑两个 → AionUi（星数第一、Windows 下载约 14.6 万次，而且是唯一带 GUI 的 Office Agent 平台）和 Presenton（专业 PPT 生成、有 Windows 桌面端、1 万多星）。

### 1.2 实际拉取的仓库（`D:\cc-workspace\octoagent\repos`）

| 目录 | 仓库 | HEAD | 提交数 |
|---|---|---|---:|
| `genoffice` | genspark-ai/genoffice | d2b898f（2026-09-11） | 129 |
| `open-genoffice` | sergedoub/open-genoffice（+ upstream 远程） | e65c065（2026-08-04） | 7 |
| `OfficeCLI` | iOfficeAI/OfficeCLI | 1f0fd193（2026-09-11） | 6,109 |
| `AionUi` | iOfficeAI/AionUi | 6744099b（2026-09-09） | 5,988 |
| `AionCore` | iOfficeAI/AionCore（AionUi 的 Rust 后端） | f11be91（2026-09-10） | 1,451 |
| `presenton` | presenton/presenton | 07f1b5b0（2026-09-09） | 2,779 |

---

## 2. 总览对比

| 维度 | GenOffice | OfficeCLI | AionUi（+AionCore） | Presenton |
|---|---|---|---|---|
| 形态 | Electron 办公套件（6 个编辑器 + 外壳） | 单文件 CLI + 内置 MCP Server | Electron 桌面应用 + Rust 后端 | FastAPI + Next.js，Docker 或 Electron |
| 许可 | Apache-2.0（`ee/` 目录除外） | Apache-2.0 | Apache-2.0 | Apache-2.0（导出核心单独分发） |
| ★ / Fork | 6,477 / 865 | 30,435 / 2,077 | 32,750 / 3,372 | 10,167 / 1,569 |
| 首次提交 | 2026-08-02 | 2026-03-15 | 2025-08-07 | 2025-05-10 |
| 近 30 天 / 90 天提交 | 90 / 129 | 58 / 1,801 | 75 / 424 | 257 / 1,124 |
| 作者数 | 18 | 19 | 138 | 28 |
| 最新版本 | v0.9.431（09-09） | v1.0.149（09-10） | v2.2.2（09-09）/ AionCore v0.2.2 | v0.9.10-beta（09-08） |
| 累计下载（其中 Windows） | 6.9 万（4.4 万） | 45.3 万（15.3 万） | 73.7 万（14.6 万） | 0.4 万（0.24 万）* |
| 有效代码行 | ≈ 70.4 万（TS 64 万 + Rust 1.7 万） | ≈ 31 万（C# 26 万） | ≈ 26.9 万（TS）+ AionCore Rust | ≈ 19.5 万（TS 11 万 + Py 7.6 万） |
| 测试文件 / 测试代码行 | 926 / 16.6 万 | **0**（测试工程未公开） | 671 / 10.3 万 | 111 / 2.6 万 |
| CI 工作流 / 含 Windows 的 | 1 / **0** | 6 / 2 | 14 / 5 | 5 / **0** |
| Windows 分支代码（darwin : win32 引用） | 53 : 29 | 50 处 Windows 专属分支 | 49 : 59 | 1 : 0 |
| 大模型接入 | 17 个槽位（含自定义 OpenAI 兼容 / 本地） | 不内置模型（给 Agent 调用） | 30+ 平台 + 20+ 外部 CLI Agent | 16 个 Provider |
| 遥测 | 默认开启的使用统计（可关，不含内容） | 每日更新检查 | Sentry（构建时注入 DSN） | Mixpanel，默认开启 + 100% 会话录屏 |

\* Presenton 的桌面版主要从 presenton.ai 分发，GitHub Release 的下载数不代表真实用户量。

---

## 3. 各项目详评

### 3.1 GenOffice（主评估对象）

**架构**：7 个 Electron 应用（docs / sheets / slides / pdf / markdown / html + shell 外壳）共用 14 个纯 TypeScript 引擎包，另有一个 Rust 写的 `.xlsx` 旁路进程（sidecar）。所有渲染进程都开启了 `contextIsolation + sandbox`，IPC 做了类型校验。

**文档引擎（自研为主）**
- `docx-engine`（4.5 万行，109 个测试文件）：把 `word/document.xml` 解析成块树，每个块锚定到原始 XML；保存时只把改动过的块重新生成 OOXML 片段并拼回原文件，其余 zip 条目按字节原样复制，即所谓"字节级保真"。
- `pptx-engine` + `pptx-render`（5.2 万行）：自研 PPTX 解析和渲染，支持母版、图表、裁剪、墨迹，用 HarfBuzz（wasm）做文字排版度量，还移植了 MicroType Express（EOT）嵌入字体解码器。
- Sheets：UI 基于 Univer 0.25.1；读写走 Rust 旁路进程（calamine 0.36 读取 + IronCalc 0.7.1 计算）；CI 带"兼容性闸门"——做一次近似空操作的编辑后，未改动的包条目必须字节一致。
- PDF：PDFium（@embedpdf/pdfium 2.15.0）直接改写内容流来编辑文字（不是贴批注遮盖），pdf.js 6.2.108 负责渲染；`pdf2docx`（3.2 万行）在本地把 PDF 转成 Word/Excel/PPT，扫描件走系统 OCR。

**Agent 设计**
- `agent-core`：自研 ReAct 循环（820 行）。单次运行最多 100 轮；有退化循环保护（同样的回合连续 3 次、全部出错的回合连续 8 次就中止，工具入参连续 3 次解析失败也中止）；上下文按 UTF-8 字节预算压缩（超过 256 KB 时用 LLM 摘要，保留最近 96 KB）；空流会重试；第一次改动文档前拍快照，支持一键回滚。
- `ai-provider`：自己实现 Anthropic / Gemini / OpenAI 兼容三套协议，加上 Codex app-server，不依赖任何官方 SDK。
- 各 App 的工具数量：Docs 33、Sheets 18、Slides 18、PDF 45、Markdown 8、HTML 8（**合计 130，去重后 99 个**）。改表格时会生成真实公式（例如 SUMIF），不是贴数值；改 Docs 可以走修订模式（Track Changes）。
- Slides 的 `execute_slide_script`：模型生成的排版脚本用 Acorn 解析，再由**受限 AST 解释器**执行（不经过 eval/VM），有语句数、调用深度和正则步数上限——这个安全设计做得不错。
- **不支持 MCP**（代码里查不到 MCP），外部 Agent 没法调用它的引擎。

**Windows 支持**
- ✅ 发布 x64 和 arm64 的 NSIS 安装包（有签名），v0.9.431 的 x64 安装包 130.9 MB。
- ⚠ CI 只有 `ubuntu-latest` 和 `ubuntu-22.04`，**Windows 从来不在 CI 里测**。
- ⚠ 根目录 `npm run dev` 用的是 `DOCS_RENDERER_URL=… npm run dev` 这种 POSIX 写法，在 Windows 的 cmd 下无法启动开发环境。
- ⚠ 根目录 postinstall 的 `install-electron` 用 Node 的 fetch 下载 Electron，不走系统代理，在有代理的内网环境里 `npm ci` 会失败（本次实测复现）。
- ❌ **真实的 Windows 缺陷**：`apps/pdf/src/main/generated-output.ts:13` 先调用 `basename()` 再替换非法字符，而 Windows 上 `path.basename('a:b?.pdf')` 会把 `a:` 当成盘符去掉，于是像"Q3: Summary"这样的建议文件名会被静默截断（测试 `generated-output.test.ts` 期望 `a_b_.pdf`，实际得到 `b_.pdf`）。修复办法：先替换再取 basename，或者用 `path.posix` / `path.win32` 显式处理。
- ⚠ **代理兼容性**：远程图片拉取经过 `fetchWithSsrfGuard`。在 Clash / TUN 的 fake-ip 模式下，域名会被解析到 198.18.x.x（RFC 2544 保留网段），被当成非公网地址拦截，AI 生成图片、网络图片插入都会失败（`remote-image.test.ts` 4 个用例复现）。国内 Windows 用户很常见这种环境，建议把 198.18.0.0/15 做成可配置的放行项。
- ✅ 保存流程考虑到了 Windows 杀软、索引器、同步盘锁文件导致的 `EPERM/EBUSY`，做了重试 → 原地复制 → 可本地化报错这一整套处理（`promoteFileAtomically`），是少见的针对 Windows 的细致工作。
- 实测结果见 §6.1。

**工程质量**：测试非常密集（926 个测试文件，Windows 上跑出 10,094 个用例）；CI 做了格式、主题色、英文注释、许可证、夹具字节确定性等多道闸门；GitHub Actions 全部固定到 SHA。但公开仓库是私有仓库的**快照镜像**（129 次提交里有 26 次是"Sync snapshot"，其余大多是社区 PR），核心开发不公开；而且最近合入的社区 PR 质量没把好关——#275 新增的 CSV 测试期望值本身违反 RFC 4180，slides 拼写检查偏好（#249）也出现了回归，两者都与平台无关，说明 main 分支当前 CI 是红的。

**安全与隐私**
- ✅ 渲染进程全面锁定；`shell.openExternal` 统一走白名单；AI 生成的 HTML 放在隔离的 BrowserWindow 里渲染。
- ⚠ BYOK 密钥**明文**存在 `userData/ai-settings.json`（没有用 `safeStorage`），而且 `ai:get-settings` 会把配置返回给渲染进程；SECURITY.md 里"存在 OS 级设置存储"的说法与实际不符。
- ⚠ Genspark 登录态的密钥文件用 0600 权限写入，但 NTFS 上不生效（Windows 测试 `ai-search/genoffice-auth` 断言 438≠384 复现了这一点）。
- ⚠ 官方构建默认开启使用统计（设置里可以关；按文档不含文档内容和路径）。

### 3.2 OpenGenOffice（`sergedoub/open-genoffice`，同名 fork）

- 基于上游 2026-08-03 的快照（约 v0.4），一共 7 次提交，只有 1 个作者，**2026-08-08 后停更**，v0.4.0 安装包只下载了 69 次。
- 改动：Genspark 保留为默认，新增 OpenRouter / Anthropic / OpenAI 的 BYOK；**用 Electron `safeStorage` 加密密钥**（这一点比上游好）；按文档记住 provider/模型路由；独立的应用标识和更新通道；加了 Windows 签名发布流程。
- 结论：上游此后自己加入了 17 个模型槽位的 BYOK，这个 fork 的价值只剩下"密钥加密"这一个思路，**不建议使用**，但它的 `safeStorage` 方案值得反向合并回上游。

### 3.3 OfficeCLI（Windows 性能最佳）

**架构**：.NET 10，`PublishSingleFile + SelfContained + PublishTrimmed`（剪裁后仍是 JIT，不是 NativeAOT），依赖只有 **DocumentFormat.OpenXml 3.4.1** 和 System.CommandLine 3.0-preview 两个。
- **常驻（resident）模式**：第一次访问某个文档时自动拉起一个后台进程，把 DOM 常驻内存，后续命令经**命名管道**转发，省掉每次解析和写回 zip 的开销。自适应自动保存（按保存耗时的指数移动平均 ×4，限制在 2–10 s），空闲 12 分钟后释放文件锁；"能 ping 通 ⇔ 文件被持有"这个不变式设计得很严谨。
- 命令：28 个主命令（create / add / set / get / query / batch / view / watch / validate / dump / merge / raw-set …）+ install / skills / mcp / config。
- **内置 MCP Server**（只有一个 `officecli` 工具，参数是命令字符串原样透传），可以一键注册到 Claude Code、Cursor、VS Code 等。
- 渲染：自研 HTML 渲染器（图表、公式 KaTeX、3D .glb、morph 切换），给 Agent 提供"渲染 → 看 → 修"的闭环；在 Windows 上截图和导出 PDF 可以调用本机 Word/PowerPoint 做原生渲染。
- 公式引擎：自研，**实现了 387 个 Excel 函数**（包括动态数组溢出、金融、统计函数），批量写入后能直接算出值。

**Windows 支持**：CI 构建 win-x64 和 win-arm64，并在 windows-latest 上做 create/add/get/close 冒烟 + `install.ps1` 冒烟；安装位置在 `%LOCALAPPDATA%\OfficeCLI`；源码里有 50 处 Windows 专属分支（例如 MSYS 路径转换、Word/PowerPoint 原生后端）。本次**从源码构建**出的 exe 为 31.9 MB，和官方 Release 一致；构建用了 1402 s（4 核机器，同时还在跑其他任务）。

**工程质量问题**
- ❌ **公开仓库没有单元测试**：`officecli.slnx` 引用了 `tests/OfficeCli.Tests`，但目录不存在，git 历史显示测试工程是"local-only"、被刻意移出了版本控制（`d8e76309 untrack the local-only … test project`）。外部贡献者没法做回归验证。
- ⚠ 默认**静默自动更新**：每天检查一次，从自家镜像 `d.officecli.ai`（CF + VPS）下载，只校验同源的 SHA256SUMS，**没有签名校验**（代码注释里自己也承认）。企业环境建议执行 `officecli config autoUpdate false`。
- ⚠ 直接运行不带参数的 `officecli` 会自动安装，并把 skill 写进它检测到的所有 Agent 目录；不管怎样都会写 `%USERPROFILE%\.officecli`（日志和配置）。
- ⚠ Mermaid 转 PNG 时会从 `d.officecli.ai` 在线拉取 mermaid.js。
- ⚠ **样式悬空引用**：`create` 生成的空白 docx 只定义了 Normal 样式，`--prop style=Heading1` 照样写入 `pStyle=Heading1`，却不补上样式定义，也不给任何告警；Word 打开后回退成"正文"（11pt）。Agent 应该先用 `add … --type style` 建好样式，或者基于模板创建文档。

**实测**：在 Windows 上表现最好（数据见 §6.2 / §6.3）。设置 `OFFICECLI_SKIP_UPDATE=1` 后，整个测试过程**没有在用户目录写入任何文件**。

### 3.4 AionUi（+ AionCore）

**架构（v2.x 起有很大变化）**：AionUi 仓库现在主要是 **Electron 37.10.3 的前端外壳**（desktop 包约 15.4 万行 TS）；Agent 引擎、助手目录、技能、Office 服务都在单独的 **AionCore（Rust，27 个 crate）** 里，构建时按 `aioncoreVersion`（当前 v0.2.2）从 GitHub Release **下载预编译二进制**打包进去。所以"只看 AionUi 仓库"是看不到它的 Agent 核心的，本次一并拉取了 AionCore 来分析。
- 内置 Agent：aionrs（Rust）；另外能自动发现 Claude Code、Codex、Qwen Code、Gemini CLI、OpenCode、Hermes、Cursor Agent 等 20 多个 CLI Agent（ACP 协议），支持 Team 模式（Leader/Teammate 通过 Team MCP 协作）。
- Office 能力：**完全建立在 OfficeCLI 之上**——`aionui-office` crate 通过 OfficeCLI 的 `watch` 做实时预览，用 OfficeCLI 做 PPT→JSON 转换；Word→Markdown 调用外部的 **pandoc**；Excel→JSON 用 calamine。前端还依赖 docx 9.5.1、mammoth 1.11、officeparser 5.2.2、pptx2json 0.0.10、xlsx-republish 0.20.3（SheetJS 的第三方重发包）。
- 内置 **21 个助手**（其中 10 个是 Office 类：Word / PPT / Excel / Morph PPT / 3D Morph PPT / Pitch Deck / Dashboard / Academic Paper / Financial Model / Word Form）和 **22 个内置技能**（其中 10 个 officecli-* 或 morph，1 个 pdf）。
- 远程使用：WebUI + Telegram / 飞书 / 钉钉 / 企业微信 / 微信，支持 Cron 定时任务。

**Windows 支持**：14 个工作流里有 5 个含 Windows（PR 检查、构建发布、手动构建、Web CLI 打包）；有专门的 Windows 安装器冒烟测试（重启管理器、自锁、失败弹窗）；win32 引用（59）多于 darwin（49），**是四个项目里 Windows 工程化做得最好的**。

**风险**
- ❌ **OfficeCLI 不锁版本、从远程执行脚本**：检测不到 officecli 时，会执行 `powershell -ExecutionPolicy Bypass -Command "irm https://d.officecli.ai/install.ps1 | iex"`，失败后回退到 GitHub 的 main 分支，装的是 latest。这是供应链风险，也会导致结果不可复现。
- ⚠ 构建时如果没设置 `aioncoreVersion`，会回退到拉取 latest（不可复现）；核心在另一个仓库，只有 102★，issue 和 PR 却有 92 个。
- ⚠ issue 和 PR 积压 888 个。
- ⚠ Sentry 崩溃上报（官方构建会注入 DSN）；README 里有较多合作推广内容。
- 本次按你的选择**只做静态分析**，没有运行它的测试。

### 3.5 Presenton

**架构**：FastAPI（Python 3.11，约 1.8 万行服务代码 + 2.8 万行测试）+ Next.js 16.2.6 + Electron 42.2.0。桌面版用 PyInstaller 把后端打包，内置 Chromium 149 负责导出，另带 ImageMagick。
- 生成流程：提示词或上传的文档 → 大纲 → 按模板布局生成 HTML/JSON 幻灯片 → 用 **presenton-export 核心**导出成可编辑的 PPTX/PDF。
- **导出核心是单独分发的**：`presenton/presenton-export` 仓库里只有一个 72 字节的 README，代码以 Release 压缩包（`presenton-export-core-opensource-1.0.32.tgz`，0.2 MB）的形式提供，**没有公开的提交历史和 LICENSE**，可审计性不足。桌面端锁定 v1.0.30。
- 用 python-pptx 1.0.2 解析用户上传的 PPTX 模板；mem0 做"演示记忆"（依赖 spaCy 3.8 + fastembed/onnxruntime）。
- 16 个 LLM Provider（Ollama / LM Studio / OpenAI / Gemini / Vertex / Azure / Bedrock / Anthropic / OpenRouter / Codex …）、8 个图片来源、7 个联网搜索来源、10 套内置模板、107 个 REST 路由、7 个 MCP 工具（OpenAPI 自动映射）。

**Windows 支持**：有 Windows 桌面版（.exe），但**公开 CI 只有 Linux 和 Docker**，Windows 包不在公开流水线里构建；源码里几乎没有 Windows 分支。

**实测（本机 Windows）**：FastAPI 全量 pytest **883 通过 / 5 失败**（用时 123.7 s）。
- 3 个失败是**真实的 Windows 问题**：`userConfig.json`（存 API Key）、导出目录、认证引导文件预期是 0600/0755 权限，但 Windows 上 `os.chmod` 只能控制只读位，实际得到的是 0666/0777。也就是说它的"本地密钥文件加固"在 Windows 上完全不生效（实际风险取决于 `%APPDATA%` 默认的 ACL）。
- 2 个失败是测试代码写死了 `/` 路径分隔符（只影响测试，不影响产品）。

**隐私**：Mixpanel **默认开启**（opt-out，需要设置 `DISABLE_ANONYMOUS_TRACKING=true`）；遥测状态接口出错时**默认开启**（fail-open）；开启后是 `record_sessions_percent: 100`、`record_mask_text_selector: ''`、`record_canvas: true`，也就是**100% 会话录屏，文本不打码，还录 canvas**，演示文稿内容有可能被录下来。另外 mem0 默认也会上报遥测。企业使用必须关掉。

---

## 4. 各项目 Agent 所加载的 Office 引擎与版本

| 项目 | 应用版本 | Word（.docx） | Excel（.xlsx） | PowerPoint（.pptx） | PDF / 其它 | 运行时 |
|---|---|---|---|---|---|---|
| **GenOffice** | v0.9.431 | 自研 `docx-engine`（块树 + 字节级拼接）；编辑器 Tiptap 3.31 / ProseMirror 1.25 | Univer 0.25.1（UI）+ Rust 旁路进程：calamine 0.36.0（读）/ IronCalc 0.7.1（计算）/ quick-xml 0.38 / zip 4.6 | 自研 `pptx-engine` + `pptx-render`，Konva 9.3，HarfBuzz 1.5（wasm），opentype.js 2.0 | PDFium（@embedpdf 2.15.0）、pdf.js 6.2.108、pdf-lib 1.17.1；自研 pdf2docx / html2docx；Mermaid 11.17、KaTeX 0.16 | Electron 43.3.0，Node ≥22.12，React 19.2 |
| **OpenGenOffice** | v0.4.0 | 同上游 2026-08-03 快照 | 同左 | 同左 | 同左 | 同上游当时的版本 |
| **OfficeCLI** | v1.0.149 | **Open XML SDK（DocumentFormat.OpenXml）3.4.1**，覆盖 Office 2007–365 的 OOXML 架构（ECMA-376 / ISO 29500） | 同一个 SDK + 自研公式引擎（387 个函数）+ 自研透视表 | 同一个 SDK + 自研动画/morph/3D 模板 | 自研 HTML/SVG 渲染；PNG/PDF 可调用本机 Word/PowerPoint（Windows）或无头浏览器；mermaid 在线获取；插件可扩展 .doc/.hwpx/.pdf | .NET 10（自包含，SDK 10.0.401 构建） |
| **AionUi** | v2.2.2（AionCore v0.2.2） | **OfficeCLI（运行时安装 latest，不锁版本）**；Word→Markdown 用 pandoc；前端 docx 9.5.1 / mammoth 1.11 | OfficeCLI；Excel→JSON 用 calamine（Rust）；前端 xlsx-republish 0.20.3（SheetJS） | OfficeCLI（morph-ppt / morph-ppt-3d 技能）；前端 pptx2json 0.0.10 / officeparser 5.2.2 | pdf 技能；文件预览 | Electron 37.10.3 + Rust 后端（aioncore.exe） |
| **Presenton** | v0.9.10-beta | —（只接收上传的 docx/pdf 作为素材） | — | **presenton-export core v1.0.30**（独立分发的 tgz）导出可编辑 PPTX；python-pptx 1.0.2 解析模板 | Chromium 149.0.7827.196 导出 PDF；ImageMagick；pdfplumber 0.11.9 | Python 3.11 / FastAPI 0.136 / Next.js 16.2.6 / Electron 42.2.0 |

> 说明：这四个项目**都不依赖本机安装的 Microsoft Office**。只有 OfficeCLI 会在 Windows 上"如果检测到 Word/PowerPoint 就用它们做原生渲染和截图"，这是可选增强。本机 Office 版本（用于兼容性验证）：**Microsoft Office Professional 2021，16.0.20326.20132 x64**。

---

## 5. 功能数量统计

| 项目 | 统计口径 | 数量 |
|---|---|---|
| **GenOffice** | 编辑器应用 | 6（Docs / Sheets / Slides / PDF / Markdown / HTML）+ 外壳 |
| | Agent 工具（按 App） | Docs 33 · Sheets 18 · Slides 18 · PDF 45 · Markdown 8 · HTML 8 = **130**（去重 **99**） |
| | 模型接入槽位 | **17**（Genspark、Claude、OpenAI、Gemini、DeepSeek、Kimi、GLM、Qwen、Doubao、MiniMax、Grok、Mistral、OpenRouter、OpenCode Zen/Go、Codex、自定义） |
| | 引擎包 | 14 个 TS 包 + 1 个 Rust 旁路进程 |
| | 界面语言 | 20 种 |
| **OfficeCLI** | CLI 主命令 | **28** + install / skills / mcp / config |
| | 元素 schema（可 add/set/get 的对象类型） | docx **46** · xlsx **41** · pptx **34** = **121**（另有 30 个共享定义） |
| | Excel 函数（自研求值） | **387** |
| | 内置 Agent 技能 | **11**（officecli、docx、xlsx、pptx、morph-ppt、morph-ppt-3d、pitch-deck、data-dashboard、financial-model、academic-paper、word-form） |
| | MCP 工具 | 1（命令透传，覆盖全部能力） |
| | 发布平台 | 8 个 RID（Windows / macOS / Linux / Alpine，各 x64 + arm64） |
| **AionUi** | 内置助手 | **21**（Office 类 10 个） |
| | 内置技能 | **22**（officecli / morph 系 10 个 + pdf 1 个） |
| | 外部 CLI Agent | README 列出 **23 个**（含内置 aionrs），ACP 注册表另有 12 个可通过 npx 拉起 |
| | 模型平台 | 30+（含 Bedrock、Ollama、LM Studio、NewAPI） |
| | 远程通道 | WebUI + 5 个 IM（Telegram / 飞书 / 钉钉 / 企业微信 / 微信） |
| | Rust 后端 crate | 27 |
| **Presenton** | LLM Provider | **16** |
| | 图片来源 / 搜索来源 | **8 / 7** |
| | 内置模板 | **10** 套 |
| | REST 路由 / MCP 工具 | **107 / 7** |
| | 输出格式 | PPTX（可编辑）、PDF |

---

## 6. Windows 实测

测试环境：Windows 10 Enterprise LTSC 2021（19044）· **Intel Core i5-3210M（2012 年，双核四线程）** · 16 GB · Node 22.22.3 · Python 3.11.16（uv 0.12.13）· .NET SDK 10.0.401 · Office 2021 16.0.20326 · 网络经 Clash（fake-ip）。所有依赖、缓存、TEMP 都重定向到了项目目录。这台机器比较老，**绝对耗时请按 3–5 倍折算到现代 CPU**，但各项之间的相对比例是可比的。

### 6.1 GenOffice 单元测试（21 个 workspace，Windows 上串行执行 vitest）

| Workspace | 测试文件 | 用例 | 通过 | 失败 | 跳过 |
|---|---:|---:|---:|---:|---:|
| apps/docs | 203 | 1,922 | 1,920 | 2 | 0 |
| apps/sheets | 219 | 2,510 | 2,486 | 23 | 1 |
| apps/slides | 68 | 727 | 713 | 1 | 13 |
| apps/pdf | 45 | 719 | 718 | 1 | 0 |
| apps/markdown | 15 | 215 | 213 | 0 | 2 |
| apps/html | 14 | 129 | 128 | 0 | 1 |
| apps/shell | 21 | 239 | 239 | 0 | 0 |
| packages/docx-engine | 109 | 1,119 | 1,117 | 1 | 1 |
| packages/pptx-engine | 85 | 882 | 882 | 0 | 0 |
| packages/pptx-render | 10 | 255 | 255 | 0 | 0 |
| packages/pdf2docx | 47 | 720 | 713 | 0 | 7 |
| packages/html2docx | 1 | 66 | 66 | 0 | 0 |
| packages/ai-provider | 17 | 210 | 210 | 0 | 0 |
| packages/agent-core | 4 | 79 | 79 | 0 | 0 |
| packages/electron-utils | 10 | 121 | 115 | 6 | 0 |
| packages/ai-search | 3 | 51 | 50 | 1 | 0 |
| 其余 5 个（file-parse、font-metrics、i18n、project-store、ui） | 9 | 130 | 130 | 0 | 0 |
| **合计** | **880** | **10,094** | **10,034** | **35** | **25** |

**35 个失败的逐条归因**

| 类别 | 数量 | 明细 |
|---|---:|---|
| 真实的 Windows 缺陷 | 1 | pdf：生成文件名时 `basename()` 把 `a:` 当成盘符截掉（§3.1） |
| Windows 平台差异（低风险） | 1 | ai-search：Genspark 密钥文件用 0600 写入，NTFS 上实际是 0666 |
| 上游缺陷（与平台无关） | 2 | sheets：#275 的 CSV 测试期望值违反 RFC 4180；slides：拼写检查偏好（#249）回归 |
| 测试环境缺失 | 23 | sheets：没有 cargo，所以 Rust 旁路进程 `xlsx-sidecar.exe` 不存在（19 个）；electron-utils：本机代理的 fake-ip 触发 SSRF 拦截（4 个） |
| 测试写死了 POSIX 假设 | 4 | electron-utils：路径期望 `/work`，Windows 上是 `\work`（2 个）；sheets：用 `chmod 0o555` 模拟锁目录，在 NTFS 上无效（2 个） |
| CPU 争用导致超时 | 4 | docs 加密（32 s）、docs 保护对话框（10 s）、docx-engine 2000 层嵌套表格（32 s）、sheets 10 万次写入（40.7 s，预算 30 s）：当时 .NET 编译在同时进行，**机器空闲时单独复跑全部通过**（13–32 s） |

另外：html2docx 第一次跑时因为没设置 `CHROME_PATH`，66 个用例全部跳过；指向本机 Chrome 后 66/66 通过。electron-utils 有一个测试套件因为没下载 Electron 二进制而无法加载。

### 6.2 OfficeCLI 基准测试（从源码构建的 win-x64 exe，脚本 `officecli-bench.ps1`）

| 场景 | 结果 |
|---|---|
| 冷启动（`--version`，7 次取中位数） | **387 ms** |
| `create` 空白文档 docx / xlsx / pptx | 1.87 s / 1.67 s / 1.79 s |
| 逐条 `add paragraph`：**直接模式**（`OFFICECLI_NO_AUTO_RESIDENT=1`）中位数 | 2,639 ms |
| 逐条 `add paragraph`：**常驻模式**中位数 | **1,060 ms（快 2.5 倍）** |
| 逐条 `set cell`：直接模式 / 常驻模式 中位数 | 2,255 ms / **1,058 ms** |
| `open` / `close`（加载进常驻 / 保存并释放） | 764 ms / 768 ms |
| **batch：1000 个 Word 段落**（一次保存） | **2.94 s（每项 2.9 ms）** |
| **batch：Excel 1000 个数值 + 1000 个公式 + SUM** | **6.55 s（每项 3.3 ms）**，`SUM(B1:B1000)` 当场算出 1,001,000 ✓ |
| batch：PPT 30 页 + 30 个形状 | 2.41 s |
| 读取：docx outline / stats / query 1000 段 | 2.97 s / 1.19 s / 3.55 s |
| 渲染 HTML：docx / xlsx / pptx | 1.78 s / 1.30 s / 1.49 s |
| `validate`（OpenXML 架构校验） | 5 个文件**全部通过**（1.2–3.5 s） |
| 常驻进程内存 | 每个文档 45–46 MB（峰值 48–50 MB） |
| 产物大小 docx / xlsx / pptx | 14 KB / 20 KB / 37 KB |

**解读**：在这台老机器上，单条命令的耗时主要花在 .NET 进程启动和 JIT 上（约 0.4 s），外加命名管道往返；真正的文档操作只要几毫秒。所以**Agent 集成时一定要用 `batch` 或者常驻的 MCP Server**，单项成本能从约 1 s 降到约 3 ms（相差 300 倍以上）。它不是 NativeAOT 编译，冷启动还有优化空间。

### 6.3 用 Microsoft Office 2021 做兼容性校验（COM 隐藏只读打开，脚本 `msoffice-validate.ps1`）

| 文件 | 程序 | 打开耗时 | 读回结果 | 是否一致 |
|---|---|---:|---|---|
| bench.docx（batch 写入 1000 段） | Word 16.0 | 2.43 s | 1,000 段 · 20 页 · 首段文本正确 | ✅（首段样式见下方说明） |
| direct.docx / resident.docx | Word | 0.21 / 0.32 s | 各 30 段 · 1 页 | ✅ |
| bench.xlsx（2001 个单元格） | Excel 16.0 | 1.66 s | 已用区域 A1:D1000；D1 缓存值 = 重算值 = 1,001,000；B10 = 20 | ✅ 公式缓存值正确 |
| direct.xlsx / resident.xlsx | Excel | 0.11 / 0.11 s | 已用区域 A1:A30 | ✅ |
| bench.pptx（30 页） | PowerPoint 16.0 | 0.57 s | 30 页 · 60 个形状 · 标题和正文正确 | ✅ |
| direct.pptx（空白） | PowerPoint | 0.11 s | 0 页 | ✅ |

说明：首段设置了 `style=Heading1`，Word 里却显示为"正文"，原因是空白模板里缺少 Heading1 的样式定义，形成悬空引用（§3.3）。另外，第一次跑基准时脚本有 bug（PowerShell 变量名不区分大小写，循环变量覆盖了结果对象），而且残留的常驻进程锁住了文件导致旧文件被追加，结果出现了"页数翻倍"的假象；已修复脚本（开跑前结束残留进程、确认目录清空，否则中止）并重跑，上面是干净重跑的数据。

### 6.4 Presenton 后端测试

883 通过 / 5 失败 / 123.7 s（通过率 99.4%）。3 个失败是真实的 Windows 权限加固失效，2 个是测试写死了 `/` 路径分隔符（§3.5）。

### 6.5 构建和安装记录

| 步骤 | 耗时 / 规模 | 备注 |
|---|---|---|
| OfficeCLI `dotnet publish -r win-x64`（剪裁 + 单文件） | 1,402 s | 与测试同时运行；NuGet 首次有一个包因 TLS 被重置而重试，最后成功；产物 31.9 MB，和官方一致 |
| GenOffice `npm ci` | 321 s，node_modules 802 MB | 根目录 postinstall 下载 Electron 失败（Node fetch 不走代理），不影响引擎测试 |
| Presenton `uv sync --group dev` | 92 s（迁移后用缓存重建只要 10 s） | Python 3.11.16 由 uv 管理 |
| .NET SDK 10.0.401 便携版 | 300 MB 压缩包 | 微软官方签名的 dotnet-install.ps1 |

---

## 7. 安全与隐私对照

| 项目 | 主要风险 | 严重度 | 建议 |
|---|---|---|---|
| GenOffice | BYOK 密钥明文 JSON；密钥 0600 在 NTFS 上无效；默认开启使用统计 | 中 | 改用 `safeStorage`（参考 OpenGenOffice fork）；企业部署时关闭统计 |
| OfficeCLI | 静默自动更新（只有同源 SHA256，无签名）；不带参数运行会自动安装并写入各 Agent 目录；在线拉取 mermaid | 中 | `officecli config autoUpdate false` 并锁定版本；自己托管二进制 |
| AionUi | 运行时 `irm \| iex` 安装未锁定版本的 OfficeCLI（带 ExecutionPolicy Bypass）；后端预编译二进制来自另一个仓库；Sentry | 高 | 预装并锁定 OfficeCLI 版本放进 PATH（这样 AionCore 就不会触发安装）；审计 AionCore 版本 |
| Presenton | Mixpanel 100% 会话录屏、不打码、fail-open、默认开启；Windows 上配置文件权限加固失效；导出核心没有公开源码历史 | 高 | 设置 `DISABLE_ANONYMOUS_TRACKING=true`；在服务器上用 Docker 部署；审计导出核心的 tgz |

---

## 8. 综合评分（满分 10）

权重：Windows 支持与性能 25% · Office 文档能力与保真度 25% · Agent 能力 20% · 工程质量 15% · 安全隐私 10% · 社区活跃度 5%

| 维度（权重） | GenOffice | OfficeCLI | AionUi | Presenton |
|---|---:|---:|---:|---:|
| Windows 支持与性能（25%） | 7.0 | **9.0** | 8.5 | 5.5 |
| Office 文档能力与保真度（25%） | **9.0** | 8.0 | 7.0 | 6.0 |
| Agent 能力（20%） | 8.5 | 8.0 | **9.0** | 6.5 |
| 工程质量（15%） | **8.0** | 6.0 | 7.0 | 7.0 |
| 安全隐私（10%） | **6.0** | **6.0** | 4.5 | 4.0 |
| 社区活跃度（5%） | 7.0 | 9.0 | **9.5** | 7.5 |
| **加权总分** | **7.85** | **7.80** | **7.65** | **6.00** |

打分依据：
- **GenOffice**：保真能力和编辑器完整度最强（字节级保真、直接改 PDF 内容流、在本地做格式转换），Windows 实测 99.65% 通过、只找到 1 个真实缺陷；扣分点是没有 Windows CI、Windows 开发体验差、密钥明文存储、不支持 MCP。
- **OfficeCLI**：原生单文件加上常驻架构，在 Windows 上性能最好，产物能通过 OpenXML 校验并被 Office 2021 正确打开，还原生支持 Agent（MCP / skills / batch）；扣分点是公开仓库没有测试、自动更新没有签名校验、样式悬空不告警，而且它只是引擎，没有编辑界面。
- **AionUi**：多 Agent 协作和远程通道最完整，Windows 工程化做得最好；扣分点是 Office 能力完全依赖外部的 OfficeCLI（而且不锁版本、`irm | iex`），核心在另一个预编译仓库里，issue 积压较多；本次没有做运行测试。
- **Presenton**：PPT 生成和 API 化做得好、测试充分；但只能做 PPT，Windows 支持弱（没有 Windows CI，权限加固失效），隐私风险（不打码的会话录屏）和导出核心可审计性不足扣分较多。

> GenOffice 和 OfficeCLI 总分只差 0.05，但它们不是替代关系：GenOffice 是给**人**用的 AI 办公套件，OfficeCLI 是给 **Agent** 用的 Office 引擎。

---

## 9. 选型建议

| 需求场景 | 推荐 | 理由 |
|---|---|---|
| 给员工一个开箱即用、离线可编辑的 AI 办公套件（Windows 桌面） | **GenOffice** | 六个编辑器 + 统一 AI 面板，原生格式、字节级保真；可以接自己的模型，包括本地 OpenAI 兼容服务 |
| 让现有 Agent（Claude Code / Cursor / 自研 Agent）在 Windows 服务器或桌面上批量生成、修改 Office 文件 | **OfficeCLI** | 单文件、不依赖 Office，batch 每项约 3 ms，支持 MCP 一键接入，产物能通过 Office 校验 |
| 团队想要一个桌面"多 Agent 协作台"，顺带生成 Word / PPT / Excel | **AionUi** | 23+ 个 Agent 统一管理，支持 Team 模式、Cron、IM 远程控制；Office 能力来自 OfficeCLI |
| 只需要 AI 生成演示文稿，并且希望私有化部署、做成 API | **Presenton**（服务器上用 Docker） | 16 个模型 Provider、10 套模板、REST + MCP；**必须关闭遥测** |

### 9.1 如果 octoagent 要在 GenOffice 基础上做 Windows 版本，先解决这些问题

1. **把 Windows 加进 CI**：在 `ci.yml` 里加一个 `windows-latest` 的测试任务。本次已经证明 99.65% 的用例能在 Windows 上直接跑通，剩下的问题（PDF 文件名、POSIX 路径和权限假设）正好靠这个任务来持续发现。
2. **修复 PDF 文件名截断**（`generated-output.ts:13`，先清洗再取 basename）。
3. **密钥改用 `safeStorage` 加密**（可以直接参考 OpenGenOffice fork 的实现），并且不再把密钥下发到渲染进程。
4. **SSRF 防护适配 fake-ip 代理**（把 198.18.0.0/15 做成可配置的放行项，或者在代理模式下信任系统代理的解析结果）。
5. **让开发脚本跨平台**：根目录 `dev` 脚本改用 `cross-env`；`install-electron` 支持 `HTTPS_PROXY`，或者允许设置 `ELECTRON_SKIP_BINARY_DOWNLOAD`。
6. **补齐 Rust 旁路进程在 Windows 上的构建**（需要 MSVC + cargo），并把 sheets 的兼容性闸门也放到 Windows 上跑。
7. **可选：接入 OfficeCLI 作为外部 Agent 的 MCP 通道**。GenOffice 自己没有 MCP，接上 OfficeCLI 以后，外部 Agent 也能读写同一批文档。

---

## 10. 附录：方法与复现

- 目录结构：`repos/`（6 个仓库）· `_eval/scripts/`（全部脚本）· `_eval/data/`（原始数据、测试 JSON/日志）· `build/officecli-win-x64/`（源码构建产物）· `bench/`（基准测试生成的文件）· `.tools/`（node / uv / python / dotnet）· `.cache/` · `.tmp/` · `report/`（本报告）
- 脚本：`gh-search.ps1`（候选检索）· `gh-meta.ps1`（星数和下载数）· `repo-metrics.ps1`（代码行、测试、CI、git 活跃度）· `env.ps1`（把缓存和 TEMP 都指向项目目录）· `genoffice-tests.ps1` · `vitest-failures.cjs` · `officecli-bench.ps1` · `msoffice-validate.ps1`
- 局限：AionUi 按你的选择只做了静态分析；GenOffice 的 Rust 旁路进程需要 cargo，没有构建；没有接入真实大模型做端到端的 Agent 任务评测（需要 API Key 和费用），Agent 能力的结论来自源码和测试。
