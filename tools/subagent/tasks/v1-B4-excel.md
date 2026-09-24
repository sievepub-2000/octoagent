---
root: .
allow:
  - crates/oa-office-com/src/excel.rs
  - crates/oa-office-com/src/excel/**
check:
  - cargo clippy -p oa-office-com --all-targets --message-format short -- -D warnings
  - cargo test -p oa-office-com --message-format short
context:
  - crates/oa-office-com/src/session.rs
  - crates/oa-office-com/src/dispatch.rs
  - crates/oa-office-com/src/typing.rs
  - crates/oa-office/src/lib.rs
  - crates/oa-office/src/read.rs
  - crates/oa-office/src/edit.rs
  - tools/subagent/tasks/v1-B3-word.md
max_iters: 100
---
# 任务卡 v1-B4：Excel 适配器（oa-office-com/src/excel.rs）

## 背景
与 v1-B3（预读，Word 适配器任务卡）相同的底层与规则：只写安全 Rust，使用 `Dispatch` / `Arg` / `typing::run`，实现 `impl Adapter for ExcelAdapter`（保留 `pub(crate) static EXCEL: ExcelAdapter`）。可拆为 `excel/` 子模块。

## 要点
- **open(window)**：`window` 是 Excel `Window` → `application = window.Application`，`document = window.Parent`（Workbook）。
- **create**：`app.Workbooks.Add(template?)` → `(wb, wb.Windows(1))`，`app.Visible = True`。
- **info**：`units = Worksheets.Count`，`size_hint = ActiveSheet.UsedRange.Count`，`read_only = ReadOnly`，`saved = Saved`，`path = FullName`（Path 非空时）。
- **工作表解析**：`sheet: None` → `document.ActiveSheet`；`Some(name)` → `document.Worksheets(name)`（不存在 → InvalidArgument，并在消息里列出现有工作表名）。
- **read**：
  - `Summary`：`{ name, path, active_sheet, sheets: [{name, used_range: UsedRange.Address(False,False), visible, tables: ListObjects 名称列表, charts: ChartObjects.Count}], header_row: 活动表 UsedRange 第一行的值（≤ 50 列）, selection: {address, value_preview（≤ 20×20）} }`。
  - `Sheets`：同上的 sheets 部分 + 名称管理器 `Names`（name、RefersTo，≤ 100）。
  - `Range{sheet,address,formulas,max_cells}`：`formulas=false` 读 `Value2`，true 读 `Formula`（二维）；`Rows.Count * Columns.Count > max_cells` 时只读左上角 `max_cells` 个单元格对应的子区域并 `truncated=true`；单个单元格也返回二维 `[[v]]`。返回 `{address, values}`。
  - `Selection`：`application.Selection` 若是 Range，按 Range 读取（≤ 400 单元格）。
  - `Find{text,…}`：`UsedRange.Find(What, LookIn=-4163 /*xlValues*/, LookAt=2 /*xlPart*/, MatchCase)` + `FindNext` 循环直到回到首个地址，返回 `[{sheet, address, value}]`。
  - Word/PPT 查询 → InvalidArgument。
- **apply**：不支持撤销组，改为**快照**：执行每个会改动单元格的 op 前，把受影响区域的 `Formula`（二维）与 `NumberFormat`（统一时为字符串，否则 null）记入快照列表；执行结束把快照序列化为 JSON 字节放入 `EditReport::snapshot`，`undo = UndoToken::Snapshot { session, snapshot_id: "" }`（id 由上层存储后填写）。快照格式：
  ```json
  {"version":1,"workbook":"名称","entries":[{"kind":"cells","sheet":"Sheet1","address":"$A$1:$C$3","formulas":[[...]],"number_format":"General"},
   {"kind":"sheet_added","sheet":"新表"}, {"kind":"object_added","sheet":"Sheet1","object":"Chart 1","type":"chart"}]}
  ```
  区域超过 200000 个单元格时不做快照并在 summary 里注明"未创建撤销快照"。
- **typed 写入**（`WriteRange` 且模式为 Typed）：前 60 个非空单元格逐个 `cell.Select()`，字符串值用 `typing::run(text, …, |chunk| { 累加字符串; cell.Value2 = 当前前缀 })` 逐步写入；数字、布尔直接写；超过 60 个的其余部分一次性用二维 `Value2` 写入。Instant 模式整块写 `Value2`（一次 COM 调用）。
- **各 op**：`WriteRange{top_left, values}`（按 values 尺寸扩展区域 `Range(top_left).Resize(rows, cols)`）；`SetFormula{address, formula, fill_to}`（`Formula2` 可用时优先，失败退回 `Formula`；`fill_to` 用 `Range(address).AutoFill(Range(address:fill_to))`；执行后读回结果，含错误值 `#DIV/0!` 等的单元格列入 summary）；`FormatCells`（NumberFormat、Font.*、Interior.Color（BGR）、Borders.LineStyle=1 + Weight（thin=2, medium=-4138）、HorizontalAlignment（left=-4131, center=-4108, right=-4152）、WrapText、ColumnWidth、`EntireColumn.AutoFit()`）；`Sort`（`Range.Sort(Key1:=Columns(key_column), Order1:=1/2, Header:=1 是 /2 否)`）；`AutoFilter`；`ConditionalFormat{rule}`（支持 "color_scale"→`FormatConditions.AddColorScale(3)`、"data_bar"→`AddDatabar()`、"duplicates"→`AddUniqueValues().DupeUnique=1`、其他表达式视为公式规则 `Add(Type:=2 /*xlExpression*/, Formula1:=rule)` 并设浅红填充）；`CreateTable`（`ListObjects.Add(1, Range, , 1)`，Name、TableStyle）；`CreateChart`（`sheet.Shapes.AddChart2(-1, 类型, …)` 不可用时退回 `ChartObjects.Add(left, top, 480, 280).Chart.SetSourceData`；chart_type 映射：column=51, bar=57, line=4, pie=5, scatter=-4169, area=1；anchor 为单元格地址时取其 Left/Top）；`CreatePivot`（`PivotCaches.Create(1, source).CreatePivotTable(TableDestination:=dest_sheet!A3)`，rows/columns 字段 `Orientation=1/2`，values 用 `AddDataField(PivotFields(name), , 聚合函数 sum=-4157 count=-4112 average=-4106 max=-4136 min=-4139)`，dest_sheet 不存在则先新建）；`AddSheet`（`Worksheets.Add(After:=最后一张)` 并命名）；`RenameSheet`；`DeleteSheet`（`DisplayAlerts` 临时 False 后 Delete，结束恢复）；`FreezePanes`（激活工作表、选中 cell、`ActiveWindow.FreezePanes = True`）。其余（Word/PPT）→ InvalidArgument。
- **undo(token, snapshot)**：解析快照 JSON，按逆序还原：cells → 写回 `Formula` 数组与 NumberFormat；sheet_added → 删除该表；object_added → 删除该图表/透视表。
- **select**：`sheet.Activate()` + `Range.Select()`；**save**：Save / SaveAs(path) / `ExportAsFixedFormat(0 /*xlTypePDF*/, path)`。
- 常量用具名 const；纯函数（BGR 换算、图表类型映射、区域截断计算 `clip_to_max_cells(rows, cols, max) -> (rows, cols)`、快照 JSON 往返）写单元测试（至少 8 个）。
