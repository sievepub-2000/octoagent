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

## 4. 待定 / 下一步

1. **界面入口**：在"管理 → 命令行工具"加"从 CLI-Anything 导入"按钮（扫描 PATH → 列出 → 勾选导入 / 移除）。要改 `startup.rs` 和 Slint 页面，oa-ui 编译峰值内存高，留到确认方向后再做。
2. **首批推荐的 harness**：draw.io、Inkscape、GIMP、Zotero（学术检索已有 OpenAlex / Crossref，Zotero 可以补上本地文献库）。
3. **分支规则冲突**：`CLAUDE.md` 规定只用 `main`；本次按要求放在本地分支，合并方式待用户决定。
