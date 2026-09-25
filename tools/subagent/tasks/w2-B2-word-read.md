---
root: .
allow:
  - crates/oa-office-com/src/word.rs
check:
  - cargo clippy -p oa-office-com --all-targets --message-format short -- -D warnings
  - cargo test -p oa-office-com --message-format short
context:
  - crates/oa-office/src/read.rs
max_iters: 70
---
# 任务卡 w2-B2：Word 读取查询（Section / Table / Review / Find）

`crates/oa-office-com/src/word.rs` 的 `fn read` 已支持 `Summary | Selection | Paragraphs`，其余 todo。补上四个。**只改这一个文件。** 先 `read_file` word.rs 的 `read`、`summary`、`paragraphs` 函数，复用它们取段落文本的方式。

## 1. `Section { index, max_chars }`
- 标题 = `Paragraph.OutlineLevel < 10`（10 是 wdOutlineLevelBodyText）的段落，按出现顺序编号 1..n（与 summary 的大纲一致——先看 summary 怎么列大纲，用同一规则；若 summary 用的是样式名判断，就用同一判断）。
- 第 index 节 = 从该标题段落开始，到下一个"级别 ≤ 它"的标题之前。index 越界 → InvalidArgument（含总节数）。
- 返回 `{"index", "heading", "level", "text"}`，text 超 `max_chars`（0 → 8000）截断并 `truncated = true`。

## 2. `Table { index }`
- `doc.Tables.Item(index)`，越界 → InvalidArgument（含表格总数）。
- 用 `table.Range.Cells` 集合逐个取（合并单元格时 `Cell(r,c)` 会报错，集合不会）：每个 cell 的 `RowIndex`、`ColumnIndex`、`Range.Text`；**去掉结尾的 `\r\u{7}`**（单元格结束标记）。
- 组装成二维数组 `rows`（缺位填 ""），返回 `{"index", "rows": [[...]], "row_count", "column_count"}`；最多 2000 个单元格，超出 `truncated`。
- 去结束标记写成纯函数 `fn cell_text(raw: &str) -> String` 并测试。

## 3. `Review`
- 批注：`doc.Comments`，每条 `{author: Author, text: Range.Text, anchor: Scope.Text（截 80 字）}`；修订：`doc.Revisions`，每条 `{type: Type（整数）, author: Author, text: Range.Text（截 200 字）}`。各最多 50 条，超出 `truncated`。

## 4. `Find { text, match_case, max_hits }`
- Rust 侧搜索即可：逐段取文本（同 paragraphs 的取法），`match_case == false` 时都转小写比较；命中记录 `{paragraph: 段号, excerpt: 命中处前后各 30 个字符}`。空 text → InvalidArgument；`max_hits == 0` 取 20，最多 200。
- 摘录截取写成纯函数 `fn excerpt(text: &str, at_char: usize, radius: usize) -> String`（按字符而不是字节，中文不能切坏）并测试。

## 测试（至少 8 个）
`cell_text`、`excerpt`（中文、开头、结尾、radius 超长）、大小写不敏感匹配的纯函数、节范围计算的纯函数（给一组 (level) 序列算第 i 节的段落区间）。
