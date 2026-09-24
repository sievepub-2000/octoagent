---
root: .
allow:
  - crates/oa-office-com/src/word.rs
  - crates/oa-office-com/src/word/**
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
max_iters: 100
---
# 任务卡 v1-B3：Word 适配器（oa-office-com/src/word.rs）

## 背景
Office COM 底层已由主导者完成：`Dispatch`（安全的后期绑定封装）、`typing::run`（拟人输入执行器）、`Session` 与 `Adapter` trait（均在预读文件中）。你只需在 `word.rs` 中实现 `impl Adapter for WordAdapter`（保留 `pub(crate) struct WordAdapter; pub(crate) static WORD: WordAdapter = WordAdapter;`），**全部是安全 Rust**，不得写 `unsafe`，不得直接使用 `windows` crate。文件过大时可拆成 `word/` 子模块（`word.rs` 里 `mod read; mod edit;`）。

## 可用 API（crate 内部，已实现）
```rust
// dispatch.rs
d.get("Paragraphs", &[Arg::I32(3)])?.object("Paragraph")?   // 属性/集合索引
d.call("TypeText", &[Arg::Str("abc")])?                     // 方法
d.put("Bold", Arg::Bool(true))?                             // 属性写
d.obj("Range")? / d.val("Text")? / d.string("Name")? / d.int("Count")? / d.boolean("Saved")?
d.walk("Paragraphs(3).Range")?                              // 路径
Arg::{Json(&Value), Str(&str), I32(i32), F64(f64), Bool(bool), Obj(&Dispatch), Missing}
Out::{Value(Value), Object(Dispatch)};  out.object("what")? / out.value()
// typing.rs
typing::run(text, ctx.mode, ctx.control, ctx.progress, |chunk| selection.call("TypeText", &[Arg::Str(chunk)]).map(|_| ()))? -> Typed { chars, cancelled }
```

## 需要实现的方法（Word 对象模型，VBA 名称）
- **open(window)**：`window` 是 Word `Window` 对象 → `application = window.Application`，`document = window.Document`。
- **create(app, template)**：`app.Documents.Add(Template?)` → `(doc, doc.ActiveWindow)`；`app.Visible = True`。
- **info**：`DocInfo { app, kind: Word, app_version: Application.Version, name: Document.Name, path: Some(FullName) 若 Path 非空, saved: Saved, read_only: ReadOnly, protected_view: false（受保护视图的窗口 attach 时拿不到 Document，保持 false）, units: Document.ComputeStatistics(2 /*wdStatisticPages*/), size_hint: Characters.Count }`。
- **read**（返回 `ReadResult { data: serde_json::Value, truncated }`，JSON 字段用英文 snake_case）：
  - `Summary`：`{ name, path, pages, words: ComputeStatistics(0), paragraphs: Paragraphs.Count, tables: Tables.Count, inline_shapes: InlineShapes.Count, comments: Comments.Count, revisions: Revisions.Count, track_changes: TrackRevisions, outline: [ {index, level, text, paragraph} ... 最多 200 个：遍历 Paragraphs，OutlineLevel 1..=9（wdOutlineLevelBodyText=10 跳过）], styles_used: 出现次数前 10 的样式名, selection: {start, end, text 前 200 字, paragraph_index} }`。**大文档性能**：段落超过 2000 时只扫描标题（用 `Range.Find` 按样式或直接逐段读 OutlineLevel 但每 500 段 `pumped` 一次不需要），并设置 `truncated`。
  - `Selection`：选区文本（≤ 4000 字）、起止位置、所在段落序号与文本、所在表格（若有）。
  - `Paragraphs{from,to,max_chars}`：`[{index, style, text}]`，累计超过 max_chars 截断并 `truncated=true`。段落文本去掉末尾 `\r`。
  - `Section{index,max_chars}`：大纲第 index 个标题到下一个同级或更高级标题之间的段落。
  - `Table{index}`：`Tables(index)` 二维文本数组（`Cell(r,c).Range.Text` 去掉结尾的 `\r\a`；合并单元格访问失败时填 null）。
  - `Review`：批注 `[{index, author, text, scope_text}]` 与修订 `[{index, type, author, text}]`（各最多 200）。
  - `Find{text,match_case,max_hits}`：用 `Content.Find`（`Execute` 循环），返回 `[{paragraph, start, excerpt}]`。
  - Excel/PPT 专用查询 → `OfficeError::InvalidArgument("not a Word query")`。
- **apply(ops, ctx)**：
  1. 开撤销组：`application.UndoRecord.StartCustomRecord(ctx.label)`；结束（包括出错路径）必须 `EndCustomRecord`。返回 `UndoToken::UndoGroup { session: s.id, label, count: 1 }`。
  2. 可选：若 `WriteMode::Typed(p)` 且 `p.show_status`，写 `application.StatusBar = "OctoAgent 正在输入…"`，结束后写空串。
  3. 逐个 op 执行（`ctx.progress(Progress::Op{..})`），`ctx.control.is_cancelled()` 时停止并 `cancelled=true`。
  4. `summary` 用英文概括，`affected` 填段落范围如 `"Paragraphs(3)"`。
- **Target 解析为 Range**：`Selection`→`application.Selection.Range`；`Paragraphs{from,to}`→`document.Range(Paragraphs(from).Range.Start, Paragraphs(to).Range.End)`；`Document`→`document.Content`；`Find{text,occurrence}`→`Content.Find.Execute(FindText)` 第 occurrence 次命中的 Range（找不到 → InvalidArgument）。Excel/PPT 的 Target → InvalidArgument。
- **各 EditOp 在 Word 中的实现**：
  - `WriteText{target, at, text, style, format}`：先 `range.Select()` 再根据 `at` 调整选区（Replace：直接在选区上输入会替换；Before：`Selection.Collapse(1 /*wdCollapseStart*/)`；After/End：`Collapse(0 /*wdCollapseEnd*/)`；Start 同 Before），若有 `style` 先设 `Selection.Style = style`，`format` 设 `Selection.Font.*`（Color 用 `Font.Color = BGR 整数`，由 `#RRGGBB` 换算），然后 `typing::run(... |c| Selection.TypeText(c))`。文本中的 `\n` 转为 `\r`（Word 段落符）。
  - `Delete{target}`→`range.Delete()`；`FormatText`→`range.Font.{Name,Size,Bold,Italic,Underline(1/0),Color}`、`range.HighlightColorIndex`（yellow=7, green=4, turquoise=3, pink=5, blue=2, red=6, none=0）；`FormatParagraph`→`range.ParagraphFormat.{Alignment(0 左 1 中 2 右 3 两端), CharacterUnitFirstLineIndent, LeftIndent, SpaceBefore, SpaceAfter, LineSpacingRule=5(wdLineSpaceMultiple)+LineSpacing=倍数*12}`；`ApplyStyle`→`range.Style = name`（样式不存在时返回 InvalidArgument，提示可用 `define_style`）；`ListFormat{numbered}`→`range.ListFormat.ApplyBulletDefault()` / `ApplyNumberDefault()` / `RemoveNumbers()`；
  - `FindReplace`→`Content.Find` 设 `Text, Replacement.Text, MatchCase, MatchWholeWord` 后 `Execute(Replace:=2 /*wdReplaceAll*/ 或 1)`，返回替换次数（循环 Execute 计数方式实现：all=true 时逐个替换计数）；
  - `InsertTable`→在目标位置 `document.Tables.Add(range, rows, cols)`，逐格写 `Cell(r,c).Range.Text`（表格内容即时写入，不走拟人），`header=true` 时首行加粗并 `Rows(1).HeadingFormat=True`，`style` 设 `Table.Style`；
  - `InsertImage`→`range.InlineShapes.AddPicture(path)`，`width_pt` 时按比例缩放；路径必须存在，否则 InvalidArgument；
  - `InsertBreak`→`range.InsertBreak(7 /*page*/ | 2 /*section next page*/ | 8 /*column*/)`；
  - `HeaderFooter`→`document.Sections(1).Headers(1).Range.Text` / `Footers(1)`；`page_numbers`→`Footers(1).PageNumbers.Add(1 /*center*/)`；
  - `PageSetup`→`document.PageSetup.{Orientation(0 纵 1 横), PaperSize（"A4"=7,"Letter"=2）, TopMargin…}`（厘米 × 28.35 = 磅）；
  - `InsertToc`→`document.TablesOfContents.Add(range, UseHeadingStyles=True, UpperHeadingLevel=1, LowerHeadingLevel=levels)`；
  - `Comment`→`document.Comments.Add(range, text)`；`TrackChanges{on}`→`document.TrackRevisions = on`；
  - Excel / PowerPoint 专用 op → `OfficeError::InvalidArgument("not a Word operation")`。
- **undo(token)**：`UndoGroup{count}` → `document.Undo(count)`；其他 token → InvalidArgument。
- **select(target)**：解析为 Range 后 `range.Select()`，并 `window.ScrollIntoView(range)`。
- **save(target)**：`Save`→`document.Save()`；`SaveAs{path}`→`document.SaveAs2(path)`；`ExportPdf{path}`→`document.ExportAsFixedFormat(path, 17 /*wdExportFormatPDF*/)`。（安全审批由上层负责。）

## 规则
- 常量用具名 `const`（如 `const WD_COLLAPSE_END: i32 = 0;`），不写魔法数。
- 所有 COM 错误直接 `?` 传播（已是 `OfficeError`）；不要吞错误。
- 纯函数（颜色换算 `hex_to_bgr`、高亮名映射、厘米换算、Target 分类、`\n`→`\r`）写单元测试（至少 8 个）；COM 相关逻辑不需要单元测试（主导者会做实机测试）。
