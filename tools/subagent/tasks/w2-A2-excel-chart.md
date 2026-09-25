---
root: .
allow:
  - crates/oa-office/src/edit.rs
  - crates/oa-office-com/src/excel_edit.rs
  - crates/oa-office-com/src/word_edit.rs
  - crates/oa-office-com/src/ppt_edit.rs
check:
  - cargo clippy -p oa-office -p oa-office-com -p oa-tools --all-targets --message-format short -- -D warnings
  - cargo test -p oa-office -p oa-office-com --message-format short
context:
  - crates/oa-office/src/edit.rs
max_iters: 80
---
# 任务卡 w2-A2：Excel 图表格式

先 `search` `CreateChart` 在 `crates/oa-office-com/src/excel_edit.rs` 里的位置和已有的图表类型映射，复用它。

## 通用规则
- 新增 `EditOp` 变体写在 `crates/oa-office/src/edit.rs`，每个变体带英文 `///` 文档（模型看到的就是这些）；op 名 serde 为 snake_case，与已有变体一致。
- 各程序的执行入口是 `*_edit.rs` 里对 `EditOp` 的 `match`，末尾已有 `other => Err(OfficeError::Unsupported(..))`，**只在需要的程序里加分支**。若编译器报某处 `match` 不完整（如 `op_name`、描述函数），补上对应分支即可。
- 你**无法真机运行 Office**：测试只测纯逻辑（常量映射、参数校验、serde 往返、错误文案）。把映射写成独立的纯函数（`fn effect_id(name) -> Result<i32, OfficeError>` 之类）以便测试。
- 不改 Cargo.toml；非测试代码不 `unwrap`；先 `run_check`，让编译器告诉你缺什么，不要长时间翻代码。大文件只按需 `read_file` 局部（给 start_line）。

## 2. Excel 图表格式
```rust
/// Excel: format an existing chart (by 1-based index on the sheet, or by name).
FormatChart { sheet: Option<String>, chart: ShapeRef, chart_type: Option<String>, title: Option<String>,
              x_title: Option<String>, y_title: Option<String>, legend: Option<String> /* "right"|"bottom"|"top"|"left"|"none" */,
              data_labels: Option<bool>, style: Option<i32> },
```
- `ChartObjects(i|name).Chart`；`ChartType` 用已有的图表类型映射（若 CreateChart 已有字符串→`XlChartType` 的映射就复用并补全：column/bar/line/pie/area/scatter/doughnut/radar/stacked_column/stacked_bar/combo 以外的报 InvalidArgument 并列出可选值）；`HasTitle`+`ChartTitle.Text`；轴标题：`Axes(1 /*xlCategory*/).HasTitle` / `.AxisTitle.Text`，`Axes(2 /*xlValue*/)`；图例：none → `HasLegend=False`，否则 `HasLegend=True` + `Legend.Position`（xlLegendPositionRight=-4152、Bottom=-4107、Top=-4160、Left=-4131）；`data_labels` → `SetElement(msoElementDataLabelShow=202 / None=200)` 失败时回退 `ApplyDataLabels`；`style` → `ChartStyle`。
- 同时检查 `CreateChart`：若它还不能指定图表类型之外的标题，保持不变（FormatChart 负责）。

完成标准：至少 8 个测试（chart_type / legend 映射与未知值报错且列出可选值、serde 往返）。
