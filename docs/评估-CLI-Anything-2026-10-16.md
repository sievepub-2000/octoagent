# 评估：CLI-Anything 与 OctoAgent 操作本机程序的方式（2026-10-16）

## 1. CLI-Anything 是什么

[HKUDS/CLI-Anything](https://github.com/HKUDS/CLI-Anything)，Apache-2.0。两部分：

- **生成器**：编程 agent 的插件，按 7 步流程读一个程序的源码，生成一个 Python（Click）命令行"harness"，名字是 `cli-anything-<程序>`；
- **CLI-Hub**：harness 的包管理（`pip install cli-anything-hub`）。

每个 harness 的约定：
- 每个命令都支持 `--json`，输出机器可读的结果；
- 带一个 `SKILL.md`（安装后在 `site-packages\cli_anything\<程序>\skills\SKILL.md`）；
- 后台调用真实程序或它的无界面引擎（GIMP 的 Script-Fu、Blender 的 bpy、LibreOffice headless、draw.io CLI、Inkscape、MuseScore、Godot 等），也有一部分只是包了 REST API（Zotero、Obsidian、Ollama、ComfyUI、Zoom…）。

## 2. 和现有实现的对照

| OctoAgent 现有通道 | 覆盖范围 | CLI-Anything 能否替代 |
|---|---|---|
| Office COM（`oa-office-com`，S0–S2 已完成，S3 进行中） | Word / Excel / PPT / WPS / Visio / Publisher / OneNote / Outlook / Access / Project，可撤销、实时可见、精细到单字 | **不能**。它的办公类只有 LibreOffice（生成 ODF + headless 转换），不碰 MS Office，也不在用户打开的窗口里改 |
| 电脑操作（`oa-desktop`，UI Automation） | 任意窗口的按钮、输入框、菜单；后台优先 | **不能替代，可以补充**。UIA 只能点界面；CLI-Anything 走程序自己的脚本接口，适合 GIMP、Blender、Inkscape、draw.io、Zotero 这类界面复杂、UIA 不好用、但有脚本能力的程序 |
| 命令行工具（`extensions\tools\<名字>\tool.json`，`cli.list` / `cli.run`） | 用户自己装的外部程序 | **正好契合**：harness 就是一个命令行程序，`--json` 输出可以直接交给模型 |
| 技能（`extensions\skills\<名字>\SKILL.md`） | 按需加载的说明 | **正好契合**：harness 自带 `SKILL.md`，front matter 格式（name / description）与现有读取代码兼容 |

结论：**不引入 CLI-Anything 本身，也不打包 Python**（与 prime-agent 评估时"不带 Python 运行时"的结论一致）；把用户自己用 pip 装好的 harness 接进现有的"命令行工具 + 技能"两个通道。这样不新增运行程序的路径，审批（`Risk::External`，按工具逐个批准）、不可信输出标记、取消、超时都沿用 `cli.run`。

不适合的情况：
- 需要在用户正在看的窗口里实时修改（这是 Office COM 和 UIA 的长处）；
- harness 质量参差（社区贡献、无版本发布节奏），只当可选扩展，不进安装包。

## 3. 本次实现（分支 `feat/cli-anything`，未推送）

`oa-tools::cli_anything`：
- `find_on_path`：在 PATH 上找 `cli-anything-*.exe`（排除 hub 和 pip 的 `-script.py`），同名的取第一个；从启动器位置推出 `site-packages`，找到包里的 `SKILL.md`（python.org 安装、venv、用户级安装三种布局）。
- `import`：写 `extensions\tools\cli-anything-<程序>\tool.json`（`args: ["--json", "{args}"]`，参数是一个字符串数组，超时 600 秒），并把 `SKILL.md` 复制到 `extensions\skills\cli-anything-<程序>\`，末尾加一段"在 OctoAgent 里怎么调用"。
- 两个目录都放标记文件 `cli-anything.txt`；没有标记的同名目录是用户自己的，**拒绝覆盖**。`remove` 只删带标记的目录。

验证：
- 单元测试 3 个（发现、导入后由现有 `tools_in` / `expand_args` / `skills_in` 读回、同名目录不覆盖、只认启动器）；`cargo test -p oa-tools` 全部通过，clippy `-D warnings`、fmt 通过。
- 真机：临时 venv 装 `mermaid` harness，`tests/cli_anything_live.rs`（`--ignored`）找到命令和技能，经 `cli.run` 的执行代码新建项目（中文带空格路径）并读回图源码，输出是合法 JSON。

## 3b. 用户决定（2026-10-16）：用 Rust 重构进操作层，不依赖 Python

用户的要求：不接 pip 装的 harness，而是把 CLI-Anything 的做法按 OctoAgent 的语言重构进操作代码；先 Office，兼顾 txt、md、rtf、pdf、图片，以及写字板、记事本、Markdown 这类工具的前台操作；做好的工具接进顶部图标栏。

**借鉴的做法 → 落在哪里**

| CLI-Anything 的做法 | OctoAgent 里的实现 |
|---|---|
| 先查后改（info / list / status） | `file.info`：编码、换行、行数、Markdown 标题大纲（含行范围）、PDF 页数和标题、图片尺寸 |
| 每个命令可 `--dry-run` | `text.edit` / `pdf.edit` / `image.edit` 都有 `dry_run`，只报告会改什么，风险降为只读 |
| 撤销 / 重做 | 每次修改先备份，步骤卡的撤销恢复备份（新文件则移到回收站）：新的 `UndoToken::FileBackup` |
| 导出后核验输出（文件头、zip 结构、大小） | `files::verify_output`：PDF 头和页数、docx/xlsx/pptx/ODF 包内主部件、97-2003 OLE 头、RTF 头、图片能否解码、文本能否解码。`document.save` 每次保存后都核验，失败写进 warnings |
| 参数带类型、范围的滤镜注册表 | `image.edit` 的操作是带范围的枚举（缩放、裁剪、旋转、翻转、灰度、反色、亮度、对比度、模糊、锐化、色相），在审批前就校验 |
| 用真实程序 | Office 仍走 COM；`file.show` 用记事本、写字板、画图、PDF 阅读器在前台打开并吸附 |

**没有照搬的**：中间 JSON 文档再整体导出（有损）、整份深拷贝撤销、REPL、LibreOffice 作为主路径。

**新工具**（`crates/oa-tools/src/files/`，纯 Rust，复用工作区已有的 encoding_rs、pdf-extract（含 lopdf）、image）：

| 工具 | 作用 | 风险 |
|---|---|---|
| `file.info` | 见上 | 只读 |
| `file.read` | 文本按行号读（全部、行范围或某个 Markdown 章节），RTF 读成纯文本（含 `\ansicpg936` 的 GBK 文字），PDF 按页读并标出扫描页 | 只读 |
| `text.edit` | 按行替换 / 插入 / 删除、追加、查找替换（第 N 处或全部）、Markdown 按标题替换或追加章节；保持原编码（UTF-8、带 BOM、UTF-16、GBK）和换行 | 改文档 |
| `pdf.edit` | 旋转、删页、只保留某些页；默认另存为新文件 | 保存文件 |
| `image.edit` | 见上；按输出扩展名存为 png / jpg / gif / bmp / webp；默认另存为新文件 | 保存文件 |
| `file.show` | 在前台用对应程序打开并吸附；只接受文本、Markdown、RTF、PDF、图片 | 只读 |

**顶部图标**：新增 Markdown（在桌面新建 `.md`，用记事本打开并吸附）和画图；PDF 图标接通（选一个 PDF，用系统默认程序打开，能吸附的阅读器就吸附）。画图归为新的 `AppKind::ImageEditor`，可吸附。

## 3c. 前台实时编辑（用户 2026-10-16：本项目是前台项目，要实时显示、人和 agent 共同编辑）

- 吸附到记事本、写字板等纯文本编辑器时，消息不再原样打进窗口，而是交给 agent；agent 用 `editor.read` 读窗口里此刻的文字（含行号、Markdown 大纲、用户光标所在行），用 `editor.edit` 在窗口里实时修改。
- 做法（`oa-platform-windows::editctl`，`oa-tools::files::live`）：通过编辑控件自己的消息 `EM_SETSEL` / `EM_REPLACESEL` 操作，不抢键盘焦点。实测 Win11 记事本的 `RichEditD2DPT` 跨进程可用，每一步都进记事本自己的撤销（Ctrl+Z）。
  - 要替换的部分先高亮约 0.35 秒，再删除，然后按 `oa_typing` 的节奏逐段打字。
  - 每打一段前重新读一次文字。用户改过就等他停下来（0.7 秒内没有变化），按差异重新定位：用户的改动在 agent 写的位置之前就顺移，在之后就不动，跨过 agent 写的位置就停下并说明原因。
  - 每段写完都把用户自己的光标和选区放回原处。
- Win11 记事本打开 `.md` 时可能处在"已编排格式"视图，标记符号不在文字里；工具会先通过工具栏的 `ContentButton` 切到"Markdown 语法"视图。
- 步骤卡撤销：新 `UndoToken::EditorText`，只要窗口里的文字还是这一步写完时的样子，就整体恢复；否则提示用记事本的 Ctrl+Z 逐步撤销。
- `text.edit` 如果发现要改的文件正开在旁边的编辑器里，会拒绝在磁盘上直接写，并让 agent 改用 `editor.edit`。
- 真机测试（`crates/oa-desktop/tests/editor_live.rs`，`--ignored`）：
  - 真实记事本里，agent 改第 3 行、追加一行，同时"用户"在第 1 行打字，结果两边的内容都保留；
  - 从"已编排格式"视图打开 `.md`，按标题替换一节，结果完全正确。
## 4. 待定 / 下一步

1. **界面入口**：在"管理 → 命令行工具"加"从 CLI-Anything 导入"按钮（扫描 PATH → 列出 → 勾选导入 / 移除）。要改 `startup.rs` 和 Slint 页面，oa-ui 编译峰值内存高，留到确认方向后再做。
2. **首批推荐的 harness**：draw.io、Inkscape、GIMP、Zotero（学术检索已有 OpenAlex / Crossref，Zotero 可以补上本地文献库）。
3. **分支规则冲突**：`CLAUDE.md` 规定只用 `main`；本次按要求放在本地分支，合并方式待用户决定。
