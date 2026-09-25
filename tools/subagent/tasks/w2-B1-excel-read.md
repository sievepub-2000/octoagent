---
root: .
allow:
  - crates/oa-office-com/src/excel.rs
check:
  - cargo clippy -p oa-office-com --all-targets --message-format short -- -D warnings
  - cargo test -p oa-office-com --message-format short
context:
  - crates/oa-office/src/read.rs
max_iters: 60
---
# 任务卡 w2-B1：Excel 读取查询（Range / Selection / Find）

`crates/oa-office-com/src/excel.rs` 的 `fn read` 现在只支持 `Summary | Sheets`，其余返回 todo。补上三个查询。**只改这一个文件。** 先 `read_file` excel.rs 第 60–175 行（`read`、`summary`、`render`），照 `render` 的写法取单元格（`Range.Cells(r, c)`，`.Text` 是显示值，错误会显示成 `#DIV/0!` 这类文本，正好给校验用）。

## 1. `ReadQuery::Range { sheet, address, formulas, max_cells }`
- 工作表：`sheet` 有值 → `Workbook.Worksheets.Item(name)`（找不到 → `OfficeError::InvalidArgument("no sheet named …; sheets: a, b")`，列出所有表名）；否则 `Workbook.ActiveSheet`。
- `rng = ws.Range(address)`（失败 → InvalidArgument，信息含 address）。
- 上限：`max_cells == 0` 取 2000；最多 10000。
- 逐行逐列：`formulas == true` 取 `.Formula`（字符串），否则 `.Text`。
- 返回 `data = {"sheet": 表名, "address": rng.Address, "formulas": bool, "rows": [[...], ...]}`，超上限时停止并 `truncated = true`。
- 把"上限计算"写成纯函数 `fn cell_cap(max_cells: u32) -> i64` 并测试。

## 2. `ReadQuery::Selection`
- `Application.Selection`；若它有 `Address`（是区域）→ 与 Range 同样输出（上限 500），再加 `"kind": "range"`；否则 `{"kind": "object"}`。拿不到（后台无窗口）→ `{"kind": "none"}`，不要报错。

## 3. `ReadQuery::Find { text, match_case, max_hits }`
- 空 text → InvalidArgument。`max_hits == 0` 取 20，最多 200。
- 每个工作表：`used = ws.UsedRange`；`first = used.Find(What=text, LookIn=-4163 /*xlValues*/, LookAt=2 /*xlPart*/, SearchOrder=1 /*xlByRows*/, MatchCase=match_case)`（参数按位置传：What, After 省略不传, LookIn, LookAt, SearchOrder；如果按位置跳过 After 不方便，就先只传 What，再在循环里用 Rust 侧 `contains` 比对大小写）。
- 找到 → 记录 `{sheet, address, text}`，`used.FindNext(After=上一个)` 继续，直到地址回到第一个或达到上限。
- 返回 `{"hits": [...]}`，达到上限 `truncated = true`。

## 测试（至少 6 个，纯逻辑）
`cell_cap` 边界（0、正常、超大）；表名列表格式化函数；Find 的 max_hits 规范化函数。COM 部分无法离线测，保证编译 + clippy 通过即可。
