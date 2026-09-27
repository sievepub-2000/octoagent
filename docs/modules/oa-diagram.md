# oa-diagram：图表与架构图（S2）

> 对应生态整合路线 S2（`docs/调研-办公能力生态整合-2026-09-26.md` §1.4），由本机在 `e365250` 派给云端。作者：云端主开发会话，2026-09-27。
> 规范与"校验 → 修复提示 → 再调用"的回路参考 archify（tt-a1i/archify，MIT）的思路；**没有复制其代码**，布局与渲染全部是 Rust 自写。

## 1. 做什么

| 工具 | 作用 | 风险级别 |
|---|---|---|
| `diagram.render` | 模型写一份小 JSON 规范，本模块校验、自动布局、画成 SVG，再用 resvg 转成 PNG，保存到 app 自己的输出文件夹，返回文件路径和像素尺寸 | `Risk::Read`（只在 app 自己的输出文件夹里新建文件，不碰用户文件，不覆盖） |

三类图：

| `kind` | 用途 | 布局 |
|---|---|---|
| `graph` | 流程图、架构图、数据流图。节点形状 `box` / `round` / `diamond`（判断）/ `cylinder`（数据库）/ `ellipse`（外部角色）；连线可带文字、虚线、双向；可选分组框 | 分层自动布局（Sugiyama 简化版）：断环 → 最长路径分层 → 长边插虚拟点 → 重心法排序 → 保序回归定位；方向 `down`（默认）或 `right` |
| `sequence` | 时序图：参与者 + 消息（`call` / `reply` / `async`，可自调用） | 列间距按消息文字宽度自动撑开 |
| `chart` | `bar` / `line` / `pie` | 刻度取整；支持负值；多系列有图例；饼图标名称和百分比 |

插入 Word / PowerPoint 由本机的 Office 工具完成（`diagram.render` 只返回路径）；PPT 原生形状方案也归本机。

## 2. 校验与修复回路

规范不合格时，工具**一次返回所有问题**，每条都有位置、原因和改法，模型改完再调用：

```
The diagram spec has 2 problem(s). Fix all of them and call diagram.render again:
- edges[0].to: refers to unknown node `zzz` (fix: use one of: a, b)
- nodes[1].id: duplicate id `a` (fix: make every id unique)
```

规则：id 非空且唯一；引用的节点 / 分组 / 参与者存在；不允许自环和重复边；空分组；文字长度（标题 80、节点 60、连线 30 字）；数量上限（节点 60、边 120、分组 12、参与者 12、消息 60、类别 40、系列 8、饼图 12 片）；每个系列的值个数等于类别数、值是有限数；饼图只能一个系列、值非负且总和大于 0。JSON 里的未知字段直接拒绝，防止拼写错误被悄悄忽略。

## 3. 接入方式（待本机完成）

```rust
let cfg = oa_diagram::DiagramConfig {
    output_dir: app_data_dir.join("diagrams"),   // app 自己的文件夹
    scale: 2.0,                                   // PNG 像素倍率，打印和高分屏清晰
};
registry.register(Arc::new(oa_diagram::DiagramRender(Arc::new(oa_diagram::Diagrams::new(cfg)))));
```

- 按本机要求，设置里加"图表与架构图"开关，**默认关**，打开才注册。
- 如果用 K2 的工具中心：写一个插件在 `apply` 里 `oa_tools::plugin::contribute(ctx, [tool])`。
- 生成的文件名 = 标题（只保留文字、数字、`-`、`_`，最多 40 字）+ 8 位随机后缀，不会覆盖已有文件。
- 渲染在 `spawn_blocking` 里做；系统字体只在第一次渲染时加载一次（几十毫秒）。

## 4. 字体

SVG 的字体列表依次是 Microsoft YaHei、PingFang SC、Noto Sans CJK SC、Source Han Sans SC、WenQuanYi Zen Hei、sans-serif，由 resvg 从系统字体中挑第一个可用的；缺字时自动换用含该字的字体。Windows 上即微软雅黑。

## 5. 错误码

| 错误码 | 变体 | 含义 |
|---|---|---|
| OA-DOC-0101 | `Invalid` | 规范不合格（附全部问题和改法） |
| OA-DOC-0102 | `Render` | 栅格化失败 |
| OA-DOC-0103 | `Io` | 写文件失败 |

## 6. 验证情况（2026-09-27，Linux）

- `cargo test -p oa-diagram`：10 项单元测试（断环与分层、保序回归定位、形状裁剪、文字宽度与换行、转义、刻度、文件名清洗）+ 7 项集成测试（6 种样例全部渲染成 PNG、标签转义、校验报全部问题且带改法、图表规则、未知字段拒绝、保存不覆盖且不能跳出输出目录、工具真实执行与修复提示）+ 1 项文档测试，全部通过。
- 6 张样例图人工目检（`OA_DIAGRAM_SAMPLES=<目录> cargo test -p oa-diagram` 可重新生成）：中文渲染正常；分组框只框住自己的成员、互不重叠。
- clippy `-D warnings` 零警告；按 `rustfmt.toml` 格式化。
- **未真机验证**：Windows 上的字体效果和插入 Office 的流程由本机确认。

## 7. 已知问题 / 后续

- ~~连线标签没有避让；回边穿过分组框；往返边重叠~~ 已修（C2.5，本机 L7 真机反馈）：`graph` 连线改为正交折线，按 A* 在稀疏网格上布线（障碍 = 其他节点留 10 px 间隙、两端都不属于的分组框、所有分组标题；代价 = 长度 + 拐弯 + 交叉 + 与已布连线/分组框边线重合），回边可从节点侧面出入绕到外侧；同一侧的多个端口按对端位置错开，独占一侧的端口可滑动与对端对齐以免拐小弯；标签在沿线候选位置中选与节点、标题、其他标签、其他连线冲突最少的。分组标题与成员间留 10 px 通道，层距 80 px。回归样例 `graph-loops`，单元测试断言：线段全为水平/竖直、不穿非端点节点和无关分组框及任何标题、同一对节点间的边不共线、标签互不相交且不压节点和标题（上下、左右两个方向）。
- 仍可能：线多时标签放在竖线旁边而不是压在线上；复杂图偶有较长绕行。
- 没有"原生 PPT 形状"输出（归本机）。
- 可以加的图：思维导图、甘特图、状态图。
