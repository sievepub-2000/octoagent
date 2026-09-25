---
root: .
allow:
  - crates/oa-core/src/lib.rs
  - crates/oa-office/src/**
  - crates/oa-office-com/src/**
  - crates/oa-platform-windows/src/classify.rs
  - crates/oa-tools/src/**
  - crates/oa-tools/tests/**
check:
  - cargo clippy -p oa-core -p oa-office -p oa-office-com -p oa-platform-windows -p oa-tools --all-targets --message-format short -- -D warnings
  - cargo test -p oa-core -p oa-office -p oa-office-com -p oa-platform-windows -p oa-tools --message-format short
  - cargo check -p octoagent --message-format short
context:
  - crates/oa-core/src/lib.rs
  - crates/oa-office/src/lib.rs
  - crates/oa-office/src/edit.rs
  - crates/oa-office/src/read.rs
  - crates/oa-office-com/src/lib.rs
  - crates/oa-office-com/src/session.rs
  - crates/oa-office-com/src/attach.rs
  - crates/oa-office-com/src/ppt.rs
  - crates/oa-office-com/src/ppt_edit.rs
  - crates/oa-office-com/src/save.rs
  - crates/oa-office-com/src/dispatch.rs
  - crates/oa-platform-windows/src/classify.rs
max_iters: 160
---
# 任务卡 r2-V1：Microsoft Visio 通道（画图能力）

## 背景
用户决定画图能力对接 **Microsoft Visio**：面板吸附 Visio 窗口，agent 在用户眼前的 Visio 里放形状、连线、写字、自动布局。实现方式与 Word/Excel/PPT 相同——COM 对象模型（`Visio.Application`），全部在 `oa-office-com` 的 STA 线程里执行。**本机 Visio 正在安装，你无法真机运行**：所有 COM 代码按下面给出的官方对象模型写，测试只测纯逻辑（参数换算、JSON 形状、分派），COM 调用本身不测。

硬性规则：不得改 Cargo.toml、不得加依赖；`unsafe` 只能出现在 `attach.rs`，每块写 `// SAFETY:`；不要 unwrap。

## 1. 类型（oa-core / oa-office）
- `oa_core::AppKind` 增加 `Visio`；`DocKind` 增加 `Visio`。`AppKind::has_object_model()` 包含 Visio；`family()`：Visio → `Some(DocKind::Visio)`。修好所有因此不全的 `match`（`cargo check -p octoagent` 会报出来；app 里如有 match 也要补，但**只允许**改上面 allow 列出的文件——若 app 代码必须改，把需要改的位置写进 done 的 summary，由主导者改）。
- `oa-platform-windows/src/classify.rs`：`visio.exe` → `AppKind::Visio`；`is_dockable` 自然包含（has_object_model）。加测试。
- `oa-office::edit::EditOp` 新增 Visio 操作（每个变体写英文 `///` 文档——模型看到的就是这些说明）：
```rust
/// Visio: drop a master shape from a stencil onto page `page` (1-based) at (`x_mm`, `y_mm`)
/// measured from the page's bottom-left corner. `master` is the master's universal name, e.g.
/// "Rectangle", "Process", "Decision", "Circle", "Start/End". `stencil` defaults to the Basic
/// Shapes stencil. `key` is a short id you choose so later ops can refer to this shape.
DropShape { page: u32, master: String, stencil: Option<String>, x_mm: f32, y_mm: f32,
            w_mm: Option<f32>, h_mm: Option<f32>, text: Option<String>, key: Option<String> },
/// Visio: connect two shapes with a dynamic connector (glued, re-routes when shapes move).
Connect { page: u32, from: ShapeRef, to: ShapeRef, text: Option<String> },
/// Visio: set the text of a shape.
SetShapeText { page: u32, shape: ShapeRef, text: String },
/// Visio: move and/or resize a shape (millimetres, page coordinates).
PlaceShape { page: u32, shape: ShapeRef, x_mm: Option<f32>, y_mm: Option<f32>, w_mm: Option<f32>, h_mm: Option<f32> },
/// Visio: delete a shape (its connectors go with it).
DeleteShape { page: u32, shape: ShapeRef },
/// Visio: fill / line colour (#RRGGBB) and line weight of a shape.
StyleShape { page: u32, shape: ShapeRef, fill: Option<String>, line: Option<String>, line_mm: Option<f32> },
/// Visio: add a page (optionally named) at the end.
AddPage { name: Option<String> },
/// Visio: lay out the page automatically: "flowchart" (top-to-bottom), "left_to_right", "hierarchy", "radial", "circular".
LayoutPage { page: u32, style: String },
```
  `ShapeRef` 复用已有类型：`Index(u32)` = 形状 ID（Visio `Shape.ID`），`Name(String)` = 先按本批 `DropShape.key` 查，再按 `Shape.NameU`、再按形状文字精确匹配。`EditOp::is_destructive()` 加上 `DeleteShape`。
- `ReadQuery`：`Summary` 对 Visio 返回页面列表 + 当前页形状；`Slide { index }` 对 Visio 表示"第 index 页"（在其文档注释里补一句 "Visio: page index"）。

## 2. Visio 适配器（oa-office-com）
新文件 `visio.rs`（`Adapter` 实现：open/create/info/read/select/save/undo）与 `visio_edit.rs`（apply）。在 `lib.rs` 的 `adapter()`、`prog_id()`（`"Visio.Application"`，无 WPS 对应）、`launcher_key()` 里加 Visio 分支；`save.rs` 的 `extension_of(DocKind::Visio)` = `"vsdx"`。

**attach**（`attach.rs`）：Visio 的文档窗口不支持 `OBJID_NATIVEOM`。`window_object(top, AppKind::Visio)` 改为：`application("Visio.Application")` → 遍历 `Windows`（1..=Count），取 `WindowHandle32` 等于 `top`（或其祖先等于 top 的）窗口对象返回；找不到 → `OfficeError::NotAttachable`。`candidate_classes(Visio)` 返回空。

**对象模型要点（按官方文档）**：
- 单位：Visio 内部是**英寸**。`mm → in = mm / 25.4`。读 `Cells("PinX").ResultIU` / 写 `Cells("PinX").ResultIU = x_in`（用 `CellsU`）。`Width`/`Height`/`PinX`/`PinY` 同理。
- create：`Documents.Add("")` 得到空白绘图（文档）；`window = Application.ActiveWindow`。
- 模板形状：`Documents.OpenEx(stencil, 4 /*visOpenDocked*/ | 2 /*visOpenRO*/)`；默认模具 `"BASIC_M.VSSX"`（公制基本形状）；流程图常用 `"BASFLO_M.VSSX"`。已打开的模具先在 `Documents` 里按 `Name` 找，避免重复打开。`master = stencil.Masters.ItemU(name)`；若 ItemU 失败，再按 `Masters(i).NameU`/`Name` 不区分大小写遍历匹配；都找不到 → `OfficeError::InvalidArgument("no master named …; available: <前 30 个 NameU>")`（让模型能自我纠正）。
- drop：`shape = page.Drop(master, x_in, y_in)`；有 w/h 时写 `Width`/`Height`；有 text 写 `shape.Text`。
- connect：`from.AutoConnect(to, 0 /*visAutoConnectDirNone*/)`；新连接线 = `page.Shapes(page.Shapes.Count)`；有 text 时写连接线 `Text`。
- style：`FillForegnd`、`LineColor` 写公式 `"RGB(r,g,b)"`（`CellsU(..).FormulaU`）；`LineWeight` 写 `"{pt} pt"`（mm→pt ×72/25.4）。
- delete：`shape.Delete()`。add page：`Document.Pages.Add()`，有名字写 `NameU`。
- layout：`page.PageSheet.CellsSRC(1 /*visSectionObject*/, 24 /*visRowPageLayout*/, 5 /*visPLOPlaceStyle*/)` 写 style 编码（flowchart=1 visPLOPlaceTopToBottom，left_to_right=2 visPLOPlaceLeftToRight，radial=3，hierarchy=6 visPLOPlaceHierarchyTopToBottomLeft，circular=4），然后 `page.Layout()`；未知 style → InvalidArgument 列出可选值。
- **撤销**：`apply` 整批包在 `scope = Application.BeginUndoScope(label)` … `Application.EndUndoScope(scope, true)`（出错时 `EndUndoScope(scope, false)` 回滚本批）；返回 `UndoToken::UndoGroup { count: 1 }`；`undo` = `Application.Undo()`。
- read `Summary`：`{"pages":[{"index","name","shapes":n}], "page": <当前页>, "shapes":[{"id","name","master","text","x_mm","y_mm","w_mm","h_mm"}], "connections":[{"from","to","text"}]}`；形状最多 200 个（超出 truncated=true）；连接关系用 `page.Connects`（`FromSheet` 是连接线，`ToSheet` 是被连形状；两端都连上的连接线输出为一条 from→to）。
- `Slide { index }`：同上但针对该页。`Find { text }`：遍历所有页形状文字包含 text 的，返回 `{page, id, text}`。其他查询 → `Unsupported`。
- info：`DocInfo { app: Visio, kind: Visio, app_version: Application.Version, name: Document.Name, path: Document.FullName（未保存则 None）, saved: Document.Saved, read_only: Document.ReadOnly != 0, protected_view: false, units: Pages.Count, size_hint: 当前页 Shapes.Count }`。
- select（定位）：`Target::Shape { slide: page, shape }` → `Window.Page = page`；`Window.Select(shape, 2 /*visSelect*/)`；`Target::Slide { index }` → 切页。
- save：`Save` → `Document.Save()`；`SaveAs{path}` → `Document.SaveAs(path)`；`ExportPdf{path}` → `Document.ExportAsFixedFormat(1 /*visFixedFormatPDF*/, path, 1 /*visDocExIntentPrint*/, 0 /*visPrintAll*/)`。

**纯逻辑（放进可测试的私有函数）**：mm↔inch、mm→pt、颜色 `#RRGGBB` → `RGB(r,g,b)`（非法 → InvalidArgument）、layout style → 编码、ShapeRef 解析顺序、Summary JSON 组装（输入用普通 Rust 结构体，不碰 COM）。

## 3. 工具（oa-tools）
- `document.create` 的 `kind` 接受 `"visio"`（DocKind 的 serde 名 `visio`），保存扩展名 vsdx。
- `document.edit` 的 Destructive 判定包含 `DeleteShape`（经 `is_destructive`）。
- 工具说明里加一句：Visio 用 DropShape/Connect/LayoutPage；尺寸单位毫米，原点在页面左下角。

## 4. 测试（至少 25 个，离线）
单位换算往返；颜色转换（大小写、非法）；layout 编码与未知 style 报错；ShapeRef 解析顺序（key 优先于 NameU 优先于文字）；Summary JSON 形状（含 truncated）；连接关系从 Connects 列表还原 from→to；EditOp 新变体 serde 往返（op 名 snake_case）；`is_destructive(DeleteShape)`；classify `visio.exe`；`extension_of(Visio)=="vsdx"`；`document.create {"kind":"visio","title":"流程图"}` 的保存路径以 `.vsdx` 结尾；DocKind/AppKind 新变体 serde 名。

done 的 summary：新文件、每个对象模型调用对应的 EditOp、需要主导者在 app 里改的位置、测试数量、已知风险（无法真机）。
