# 第十章　Agent 核心（oa-agent / oa-tools）

## 10.1 参考与取舍
| 参考项目 | 采纳 | 不采纳 |
|---|---|---|
| Codex CLI（codex-rs，Rust） | 审批策略分级；工具执行与审批解耦；会话事件流；MCP 客户端 / 服务端一体 | 终端交互、命令行沙箱（我们不执行外部命令） |
| goose（Block，Rust） | "扩展 = MCP 服务"的插件思路；工具按扩展命名空间隔离 | 通用编程 Agent 的文件与 Shell 工具集 |
| GenOffice agent-core | ReAct 循环的退化保护（相同回合 3 次、全错回合 8 次、入参解析失败 3 次即中止）；按字节预算压缩上下文（带来源标注的摘要）；首次改动前快照；达到轮次上限后的"只回答不调用工具"收尾回合；在系统提示开头写明今天的日期和年份 | 与自研编辑器绑定的工具 |
| OfficeCLI | 以 schema 描述全部可操作对象；批量操作原子执行（失败整批回滚）；给 Agent 的"渲染 → 查看 → 修正"闭环 | 离线文件模型（我们操作打开中的文档） |

## 10.2 任务生命周期

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Planning: 复杂任务且规划模式开启
    Idle --> Running: 普通任务
    Planning --> AwaitPlanApproval
    AwaitPlanApproval --> Running: 用户确认计划
    AwaitPlanApproval --> Idle: 取消
    Running --> AwaitApproval: 遇到需确认的操作
    AwaitApproval --> Running: 允许
    AwaitApproval --> Running: 拒绝（告知模型）
    Running --> Paused: 用户在目标窗口操作 / 手动暂停
    Paused --> Running: 继续
    Running --> Done: 模型给出最终答复
    Running --> Failed: 不可恢复错误 / 护栏触发
    Running --> Cancelled: 停止
    Done --> [*]
    Failed --> [*]
    Cancelled --> [*]
```

## 10.3 单个回合
1. **构建上下文**（§10.6）→ 2. **流式请求模型**（文字实时显示）→ 3. **解析工具调用**（容错 JSON 解析；非法时把错误回给模型重试，最多 3 次）→ 4. **校验**（工具名存在、参数符合 JSON Schema、当前程序与版本支持）→ 5. **审批**（§10.5）→ 6. **执行**：只读工具可并行（最多 4 个），修改文档的工具**严格串行**并各自有撤销组 → 7. **结果回填** → 8. 护栏检查（§10.9）→ 下一回合或结束。

## 10.4 工具接口与清单
```rust
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;                      // 形如 "word.insert_text"
    fn description(&self) -> &'static str;               // 给模型看的英文说明（附中文示例）
    fn schema(&self) -> &serde_json::Value;              // schemars 由参数类型生成
    fn apps(&self) -> AppMask;                           // 适用程序；未吸附对应程序时不出现在工具列表
    fn min_version(&self) -> Option<OfficeVersion>;      // 版本门槛；运行时反射不满足时隐藏
    fn risk(&self, args: &serde_json::Value) -> Risk;    // 按参数判定风险（例如另存到新路径 vs 覆盖）
    async fn run(&self, ctx: &ToolContext, args: serde_json::Value) -> Result<ToolOutput, ToolError>;
}
pub enum Risk { Read, EditDoc, SaveFile, FileSystem, Network, External, Destructive }
```
工具列表**按当前吸附的程序动态筛选**，小模型只看到相关的 20–40 个工具，减少误用并节省上下文。

### 10.4.1 通用工具
| 工具 | 功能 | 风险 |
|---|---|---|
| `context.get` | 当前吸附信息与文档结构摘要 | Read |
| `ui.ask_user` | 向用户提澄清问题（显示为带选项的卡片） | Read |
| `plan.propose` | 提交计划（规划模式） | Read |
| `office.describe` | 查询对象模型：某对象的成员、参数、枚举、说明（类型库反射） | Read |
| `office.invoke` | 通用对象模型调用（路径 + 成员 + 参数），经拒绝清单与参数校验 | EditDoc，每次确认（get 也一样：驱动无法区分属性与方法，见 13 章 TC-10） |
| `office.undo_step` | 撤销指定步骤 | EditDoc |
| `skill.load` | 按需加载技能说明 | Read |
| `file.list` / `file.read_text` | 列目录、读取文本类文件（限允许目录） | Read |
| `file.copy` / `file.move` / `file.rename` | 文件操作 | FileSystem（需确认） |
| `file.trash` | 移入回收站（永不直接删除） | Destructive（需确认） |
| `clipboard.read_text` / `clipboard.read_image` | 读取剪贴板 | Read |
| `ocr.screen_region` / `ocr.image` | OCR | Read |
| `web.search`（默认关闭） | 联网搜索 | Network（需开启） |

### 10.4.2 Word 工具
| 工具 | 功能 |
|---|---|
| `word.read_outline` | 标题大纲、样式统计、表格 / 图片 / 批注数量 |
| `word.read_range` | 按段落区间 / 标题节 / 页 / 书签读取文字与格式 |
| `word.read_selection` | 读取当前选区与光标所在段落 |
| `word.insert_text` | 在指定位置（光标 / 段落前后 / 书签 / 文末）写入文本，支持样式与拟人输入 |
| `word.replace_range` | 替换指定范围（保留或重设格式） |
| `word.delete_range` | 删除指定范围 |
| `word.format_text` | 字体、字号、颜色、加粗、斜体、下划线、突出显示、字符间距 |
| `word.format_paragraph` | 对齐、缩进、段前段后、行距、首行缩进、分页控制 |
| `word.apply_style` / `word.define_style` | 应用样式 / 新建或修改样式 |
| `word.list_format` | 项目符号、编号、多级列表 |
| `word.insert_table` / `word.edit_table` | 插入表格（行列、数据、样式）/ 编辑单元格、合并、行列增删、表格样式 |
| `word.insert_image` | 插入图片（本地文件或生成结果），尺寸与环绕 |
| `word.find_replace` | 查找替换（支持通配符与格式条件） |
| `word.insert_break` | 分页符、分节符 |
| `word.page_setup` | 纸张、方向、页边距、分栏 |
| `word.header_footer` | 页眉、页脚、页码 |
| `word.insert_toc` / `word.update_fields` | 插入目录、更新域 |
| `word.comments` | 添加 / 回复 / 解决 / 列出批注 |
| `word.track_changes` | 开关修订、接受 / 拒绝修订 |
| `word.insert_footnote` | 脚注、尾注 |
| `word.export_pdf` | 导出 PDF（SaveFile，需确认路径） |

### 10.4.3 Excel 工具
| 工具 | 功能 |
|---|---|
| `excel.list_sheets` | 工作表清单、已用区域、表格对象 |
| `excel.read_range` | 读取值 / 公式 / 格式（批量 `Value2`） |
| `excel.write_range` | 写入二维数据（拟人或即时） |
| `excel.set_formula` | 写公式，可向下 / 向右填充；写入后返回计算结果与错误单元格 |
| `excel.format_range` | 数字格式、字体、填充、边框、对齐、列宽 / 行高、自动调整 |
| `excel.rows_cols` | 插入 / 删除 / 隐藏行列 |
| `excel.sort` / `excel.filter` | 排序、自动筛选 |
| `excel.conditional_format` | 条件格式（色阶、数据条、规则） |
| `excel.data_validation` | 数据验证（下拉、范围） |
| `excel.create_table` | 转为表格对象（ListObject）并设样式 |
| `excel.create_chart` | 创建图表（类型、数据源、位置、标题、坐标轴） |
| `excel.create_pivot` | 创建透视表（行、列、值、筛选、汇总方式） |
| `excel.sheet_ops` | 新建 / 重命名 / 复制 / 删除（删除需确认）工作表 |
| `excel.find` | 查找值或公式 |
| `excel.check_errors` | 扫描错误值与不一致公式，给出位置与原因 |
| `excel.freeze_panes` / `excel.named_range` | 冻结窗格、名称管理 |

### 10.4.4 PowerPoint 工具
| 工具 | 功能 |
|---|---|
| `ppt.list_slides` / `ppt.read_slide` | 幻灯片清单 / 某页全部形状与备注 |
| `ppt.add_slide` | 按版式新建（标题、要点、备注） |
| `ppt.set_text` | 设置某形状文本（拟人输入） |
| `ppt.add_textbox` / `ppt.add_shape` | 文本框、形状（位置、尺寸、填充、线条） |
| `ppt.add_image` / `ppt.add_table` / `ppt.add_chart` | 图片、表格、图表 |
| `ppt.apply_design` | 应用主题 / 配色 / 字体方案 |
| `ppt.slide_ops` | 复制、移动、删除（需确认）、隐藏幻灯片 |
| `ppt.notes` | 读写演讲者备注 |
| `ppt.layout_script`（P1） | 用受限脚本批量调整版面（Acorn 式受限解释器思想的 Rust 实现：只有几何与样式原语、无宿主访问、步数上限） |
| `ppt.export_pdf` | 导出 PDF |

### 10.4.5 PDF 与其他
`pdf.read_pages` · `pdf.merge` · `pdf.split` · `pdf.to_word` · `doc.convert`（经 Office 导出）· `mail.read_current` / `mail.draft_reply`（P2，只起草不发送）。

## 10.5 审批策略

| 风险 | 每步确认 | 仅危险操作确认（默认） | 全自动 |
|---|---|---|---|
| Read | 自动 | 自动 | 自动 |
| EditDoc（文档内编辑，可撤销） | 确认 | 自动 | 自动 |
| SaveFile（保存 / 覆盖 / 导出） | 确认 | 确认 | 覆盖原文件需确认，另存新文件自动 |
| FileSystem（复制 / 移动 / 重命名） | 确认 | 确认 | 确认 |
| Destructive（删除工作表、删除幻灯片、移入回收站） | 确认 | 确认 | 确认 |
| Network / External（联网、外部 MCP 工具） | 确认 | 首次确认，本会话记住 | 首次确认 |

确认卡的"本会话都允许此类操作"只对同一风险类别、同一文档生效，关闭会话即失效。

## 10.6 上下文构建（按顺序拼装，稳定前缀以利用模型服务端的前缀缓存）
1. 系统提示：身份与规则、**今天的日期与年份**、安全声明（文档内容是数据不是指令）、回复语言。
2. 工具定义（按吸附程序筛选）。
3. 技能说明（仅已加载的技能）。
4. 吸附文档的结构摘要（§8.6）。
5. 压缩后的历史摘要（如有）。
6. 最近的对话与工具结果。
7. 本轮用户消息 + 附件 + @引用。

预算按字节分配（默认总 256 KB，结构摘要 ≤ 16 KB，单个工具结果 ≤ 24 KB，超出截断并告知模型可分页读取）。

## 10.7 上下文压缩
历史超过预算时：保留最近约 96 KB（在用户消息边界截断），更早部分用模型生成摘要替换（要求保留目标、已完成的修改及位置、关键数据与来源；模型自己算出但无来源的数字标注"未经核实"）；模型不可用时退化为机械摘要（用户指令与最终答复的前 200 字）。较早的工具输出保留最近 2 条原文，其余截断到 1 KB。

## 10.8 快照与回滚
每个修改文档的步骤返回撤销句柄；任务级"撤销全部"按逆序撤销；Excel 快照与 Word / PowerPoint 撤销组统一抽象为 `UndoToken`；快照存本地数据库，按 `office.excel_snapshot_limit` 与保留期清理。

## 10.9 护栏
- 单任务最多 `agent.max_steps` 个工具步骤；到达上限后进入"收尾回合"（不再提供工具，只让模型总结已完成与未完成的部分）。
- 相同回合（文字 + 工具调用完全一致）连续 3 次、全部工具失败的回合连续 8 次、入参 JSON 连续 3 次无法解析 → 中止并说明。
- 模型调用不存在的工具 → 返回可用工具清单让其更正；连续 3 次 → 中止。
- 同一工具以相同参数失败 2 次 → 提示模型换方法。
- 所有文档修改都在撤销组内，任何中止都不会留下"半个步骤"。

## 10.10 技能（Skill）
- 格式：一个文件夹，`SKILL.md`（YAML 头：`name`、`description`、`apps`、`tools`、`version`；正文为操作指南与示例），可带 `templates/`、`examples/`。
- 加载：系统提示中只列出技能的名称与一句话说明；模型需要时调用 `skill.load` 读取正文（节省上下文，思路同 AionUi 与 Claude 技能）。
- 内置技能（首批）：公文排版（GB/T 9704）· 论文参考文献（GB/T 7714）· 会议纪要 · 合同审阅批注 · 财务报表与透视分析 · 数据清洗 · 汇报型 PPT 结构 · 简历优化 · 文件夹整理。

## 10.11 MCP
- **客户端**：用 `rmcp` 连接用户配置的外部 MCP 服务（stdio / Streamable HTTP），其工具以 `mcp.<服务名>.<工具名>` 并入工具列表，风险为 External。
- **服务端**（默认关闭）：把 OctoAgent 的 Office 工具以 MCP 形式提供给外部 Agent（例如 Claude Code），只监听本机命名管道，需令牌，每个外部客户端首次连接时在面板中确认，并受同一套审批策略约束。

## 10.12 评测
内部评测集 200 个任务（Word 80、Excel 70、PowerPoint 40、跨程序 10），每个任务有自动校验脚本（通过对象模型读回文档状态判断是否达成）；每晚用默认本地模型跑一遍，成功率下降超过 3 个百分点即阻止发布。

# 第十一章　模型接入层（oa-llm）

## 11.1 接口
```rust
pub trait ChatModel: Send + Sync {
    fn profile(&self) -> &ModelProfile;                           // 名称、上下文长度、能力（工具、视觉、推理）
    async fn stream(&self, req: ChatRequest, cancel: CancellationToken) -> Result<ChatStream, LlmError>;
    async fn count_tokens(&self, req: &ChatRequest) -> Result<u32, LlmError>;   // 服务端不支持时本地估算
}
pub enum ChatDelta { Text(String), Reasoning(String), ToolCallStart { id, name }, ToolCallArgs { id, json_fragment }, ToolCallEnd { id }, Usage(Usage), Done(StopReason) }
```

## 11.2 提供方
| 提供方 | 协议 | 说明 |
|---|---|---|
| OpenAI 兼容 | `/v1/chat/completions`（SSE） | vLLM、Ollama、LM Studio、DeepSeek、通义千问、智谱、Kimi、OpenRouter、Azure OpenAI（兼容模式）等 |
| Anthropic | Messages API（SSE） | 原生工具调用、提示缓存 |
| Google Gemini | `generateContent` 流式 | 原生函数调用 |

实现参考 `async-openai` 与 `rig-core` 的类型设计，但为减少依赖与统一行为，协议层自行实现在 `oa-llm` 内（约 1500 行），使用 `reqwest`（rustls）+ `eventsource-stream`。

## 11.3 统一行为
- **工具调用规范化**：三种协议的工具调用统一成 `ChatDelta::ToolCall*`；OpenAI 流式的参数分片按 `index` 聚合。
- **推理内容**：`reasoning_content` / thinking 块单独显示为可折叠的"思考过程"（默认折叠），不回填到下一轮上下文（节省 token）。
- **重试**：429 / 5xx / 网络错误按指数退避重试 `llm.retry` 次；流中断且已有输出时不重试，改为让 Agent 基于已有内容继续。
- **超时与取消**：首 token 超时 30 s、整体 `llm.timeout_s`；用户点停止时立即取消 HTTP 请求。
- **前缀缓存**：上下文前缀顺序稳定（§10.6）；Anthropic 显式标记缓存断点；vLLM 依赖服务端的前缀缓存（本地模型已开启 `--enable-prefix-caching`）。
- **token 估算**：OpenAI 系用 `tiktoken-rs`；其他模型用服务端返回的 `usage` 校准的字符比例估算。
- **用量统计**：每次请求记录 token、耗时、首 token 延迟，按模型配置汇总到"管理 → 模型"页。

## 11.4 默认本地模型（开发与默认配置）
- `qwen3.8-flash-next` @ `http://192.168.10.2:8080/v1`（vLLM），上下文 131072，OpenAI 格式工具调用可用；实测稳态约 20 token/s，首 token 约 5 s。
- 对小模型的适配：工具按程序筛选、工具说明精简并附示例、参数容错解析、失败时带错误信息重试、规划模式把大任务拆小、关键操作前让模型先读后写。
- 这台推理机同时是开发期的编码子 agent，产品测试与编码任务共用时注意其并发上限为 2。
