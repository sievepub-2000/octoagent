---
root: .
allow:
  - crates/oa-office/src/edit.rs
  - crates/oa-office-com/src/**
  - crates/oa-tools/src/document.rs
  - crates/oa-agent/src/context.rs
check:
  - cargo clippy -p oa-office -p oa-office-com -p oa-tools -p oa-agent --all-targets --message-format short -- -D warnings
  - cargo test -p oa-office -p oa-office-com -p oa-tools -p oa-agent --message-format short
context:
  - crates/oa-office/src/edit.rs
  - crates/oa-office-com/src/word_edit.rs
  - crates/oa-office-com/src/excel_edit.rs
  - crates/oa-office-com/src/ppt_edit.rs
  - crates/oa-office-com/src/policy.rs
  - crates/oa-tools/src/document.rs
  - crates/oa-agent/src/context.rs
max_iters: 160
---
# 任务卡 w2-A：复杂操作——宏、Excel 图表格式、PPT 动画与切换

## 背景
前台/后台都复用同一套 `EditOp` 执行器。用户要求 agent 能做：Word 宏命令、Excel 图表展示与脚本执行、PPT 动态效果。按官方对象模型实现；**你无法真机运行**，测试只测纯逻辑（参数编码、常量映射、JSON 形状）。不得改 Cargo.toml；不要 unwrap；每个新 `EditOp` 变体写英文 `///` 文档（模型看到的就是这些）。

## 1. 宏（三个程序通用）
```rust
/// Run a macro that already exists in the document or its template (VBA `Application.Run`).
/// `name` is the macro name, optionally qualified ("Module1.FormatReport"); up to 10 arguments.
/// Only when the user asked for this macro by name.
RunMacro { name: String, args: Vec<serde_json::Value> },
/// Add a VBA module with `code` to the document (needs "Trust access to the VBA project object
/// model" enabled by the user in the Trust Center; the document must be saved as a macro-enabled
/// file: .docm / .xlsm / .pptm).
AddMacroModule { module: String, code: String },
```
- 执行：`Application.Run(name, args…)`（Word/Excel/PowerPoint 都有；Excel 的宏名可带工作簿前缀 `'Book1.xlsm'!Macro`，原样传）；返回值（若有）放进 `affected` 描述里。
- `AddMacroModule`：`Document(Workbook/Presentation).VBProject.VBComponents.Add(1 /*vbext_ct_StdModule*/)`，`.Name = module`，`.CodeModule.AddFromString(code)`。**访问 VBProject 失败**（信任中心未开启时 COM 报错）→ 返回 `OfficeError::Blocked("需要在 Office 信任中心开启"信任对 VBA 工程对象模型的访问"——这是安全设置，请用户自己打开")`。**绝不**去改注册表 `AccessVBOM`。
- `EditOp::is_destructive()` 把 `RunMacro`、`AddMacroModule` 归为 Destructive（宏可以做任何事 → 永远弹审批）。
- `oa-office-com/src/policy.rs` 若有禁止 `Run` 的规则，只对通用 `Invoke` 路径保留；这两个显式 EditOp 走审批而不是被静默拒绝。
- `oa-agent/src/context.rs` 的系统提示把 "Never execute macros." 改为："Run or add a macro only when the user explicitly asks for it by name or purpose; it always needs the user's approval."

## 2. Excel 图表格式
```rust
/// Excel: format an existing chart (by 1-based index on the sheet, or by name).
FormatChart { sheet: Option<String>, chart: ShapeRef, chart_type: Option<String>, title: Option<String>,
              x_title: Option<String>, y_title: Option<String>, legend: Option<String> /* "right"|"bottom"|"top"|"left"|"none" */,
              data_labels: Option<bool>, style: Option<i32> },
```
- `ChartObjects(i|name).Chart`；`ChartType` 用已有的图表类型映射（若 CreateChart 已有字符串→`XlChartType` 的映射就复用并补全：column/bar/line/pie/area/scatter/doughnut/radar/stacked_column/stacked_bar/combo 以外的报 InvalidArgument 并列出可选值）；`HasTitle`+`ChartTitle.Text`；轴标题：`Axes(1 /*xlCategory*/).HasTitle` / `.AxisTitle.Text`，`Axes(2 /*xlValue*/)`；图例：none → `HasLegend=False`，否则 `HasLegend=True` + `Legend.Position`（xlLegendPositionRight=-4152、Bottom=-4107、Top=-4160、Left=-4131）；`data_labels` → `SetElement(msoElementDataLabelShow=202 / None=200)` 失败时回退 `ApplyDataLabels`；`style` → `ChartStyle`。
- 同时检查 `CreateChart`：若它还不能指定图表类型之外的标题，保持不变（FormatChart 负责）。

## 3. PowerPoint 动画与切换
```rust
/// PowerPoint: animate a shape. `effect`: "appear"|"fade"|"fly_in"|"wipe"|"zoom"|"float_in"|"split"|"wheel"|"grow_turn"|"bounce";
/// `trigger`: "on_click"|"with_previous"|"after_previous"; `delay_s` / `duration_s` optional.
AddAnimation { slide: u32, shape: ShapeRef, effect: String, trigger: Option<String>, delay_s: Option<f32>, duration_s: Option<f32> },
/// PowerPoint: remove every animation of a slide (or of one shape).
ClearAnimations { slide: u32, shape: Option<ShapeRef> },
/// PowerPoint: slide transition. `effect`: "none"|"cut"|"fade"|"fade_smoothly"|"push"|"wipe"|"split"|"reveal"|"cover"; `duration_s` optional; `advance_after_s` = auto-advance.
SetTransition { slide: u32, effect: String, duration_s: Option<f32>, advance_after_s: Option<f32> },
```
- 动画：`Slide.TimeLine.MainSequence.AddEffect(Shape, effectId, 0 /*msoAnimateLevelNone*/, trigger)`；`MsoAnimEffect`（**已由主导者按微软官方枚举表核对，照抄即可**）：appear=1、fly_in=2（msoAnimEffectFly）、fade=10、wipe=22、zoom=23、float_in=30（msoAnimEffectFloat）、split=16、wheel=21、grow_turn=31、bounce=26；trigger：on_click=1、with_previous=2、after_previous=3；`Effect.Timing.TriggerDelayTime = delay_s`、`Effect.Timing.Duration = duration_s`。
- 清除：遍历 `MainSequence` 倒序 `Item(i).Delete()`（指定 shape 时只删 `Effect.Shape.Name` 匹配的）。
- 切换：`Slide.SlideShowTransition.EntryEffect` 用 `PpEntryEffect` 常量（**已按官方枚举表核对**）：none=0、cut=257（ppEffectCut）、fade=1793（ppEffectFade）、fade_smoothly=3849（ppEffectFadeSmoothly）、push=3853（ppEffectPushLeft）、wipe=2817（ppEffectWipeLeft）、split=3585（ppEffectSplitHorizontalOut）、reveal=3894（ppEffectRevealSmoothLeft）、cover=1281（ppEffectCoverLeft）。平滑（Morph）不在该枚举中，不支持；`.Duration = duration_s`；自动换片：`.AdvanceOnTime = True`、`.AdvanceTime = advance_after_s`。
- 未知 effect → InvalidArgument 列出可选值。
- `ReadQuery::Slide` 的结果里加每个形状的动画列表（effect 名、trigger），便于 agent 读回校验。

## 4. 工具说明
`document.edit` 的 description 补一句：可以做宏（需用户点名并审批）、Excel 图表格式、PPT 动画/切换。

## 5. 测试（至少 25 个）
各新 EditOp serde 往返（op 名 snake_case）；effect/trigger/transition/legend/chart_type 映射与未知值报错（错误信息含可选值列表）；RunMacro/AddMacroModule 为 destructive；参数上限（>10 个 args → InvalidArgument）；AddMacroModule 的 Blocked 文案不含"注册表"修改指引以外的操作；系统提示新文案存在且旧 "Never execute macros" 不存在。

done 的 summary：新 EditOp 与对象模型调用对照、常量来源说明、测试数量、风险（未真机）。
