---
root: .
allow:
  - crates/oa-office-com/src/ppt.rs
  - crates/oa-office-com/src/ppt/**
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
# 任务卡 v1-B5：PowerPoint 适配器（oa-office-com/src/ppt.rs）

## 背景
与 v1-B3（预读）相同的底层与规则：只写安全 Rust，实现 `impl Adapter for PptAdapter`（保留 `pub(crate) static PPT: PptAdapter`）。

## 要点
- **open(window)**：`window` 是 `DocumentWindow` → `application = window.Application`，`document = window.Presentation`。若拿到的是 `Application` 以外的对象导致失败，回退 `application.ActivePresentation` 并用 `ActiveWindow` 作为 window。
- **create**：`app.Presentations.Add(WithWindow:=True)`，若有模板 `ApplyTemplate(path)`；新演示文稿先加一页标题版式（`Slides.Add(1, 1 /*ppLayoutTitle*/)`）；返回 `(pres, pres.Windows(1))`。
- **info**：`units = Slides.Count`，`size_hint` = 所有幻灯片形状数之和，`read_only = ReadOnly`（-1 为真），`saved = Saved`（msoTrue=-1）。
- **read**：`Summary` → `{ name, path, slides: [{index, layout: CustomLayout.Name, title: 标题占位符文字（无则第一个有文字的形状）, shapes: 数量}], current_slide: ActiveWindow.View.Slide.SlideIndex, design: SlideMaster.Design.Name }`（最多 300 页）；`Slide{index}` → `{index, layout, shapes: [{index, name, type, left, top, width, height, text (HasTextFrame 且 TextFrame.HasText 时), table: 二维文本（HasTable 时）}], notes: NotesPage.Shapes.Placeholders(2).TextFrame.TextRange.Text}`；`Selection` → 当前页与选中形状的文字；`Find` → 遍历所有形状文本做子串匹配返回 `[{slide, shape, excerpt}]`；Word/Excel 查询 → InvalidArgument。
- **apply**：撤销组用 `application.StartNewUndoEntry()`（PowerPoint 2010+，调用失败则忽略）；`UndoToken::UndoGroup{count:1}`；undo 用 `application.CommandBars.ExecuteMso("Undo")` 执行 `count` 次。
- **Target**：`Shape{slide, shape}` → `Slides(slide).Shapes(index 或 name)`；`Slide{index}` → `Slides(index)`；`Selection` → `ActiveWindow.Selection.ShapeRange(1)`（无选中 → InvalidArgument）；Word/Excel Target → InvalidArgument。
- **各 op**：`WriteText{target: Shape, at, text}`：`shape.TextFrame.TextRange`，Replace 时先 `Text = ""`，然后 `typing::run(... |c| TextRange.InsertAfter(c))`（InsertAfter 返回新 Range，忽略即可），Before/Start 用 `InsertBefore`，逐字前先 `shape.Select()` 并把窗口切到该页（`ActiveWindow.View.GotoSlide(index)`）以便用户看到；`format` 设 `TextRange.Font.{Name,Size,Bold,Italic,Underline,Color.RGB}`；`AddSlide{after, layout, title, body, notes}`：layout 名映射到 ppLayout（"title"=1, "title_content"=2 (ppLayoutText), "section"=?用 CustomLayouts 按名称匹配优先，"blank"=12, "two_content"=29, "title_only"=11），`Slides.Add(after+1 或末尾, layout)`，标题写 `Shapes.Placeholders(1)`，body 各行用 `\r` 连接写入第二个占位符（没有则加文本框），均走 typing；notes 写备注；`AddTextBox`（`Shapes.AddTextbox(1 /*msoTextOrientationHorizontal*/, left, top, width, height)` 后写文本）；`AddShape{shape}`（rectangle=1, rounded_rectangle=5, oval=9, triangle=7, arrow_right=33, star=92；fill → `Fill.ForeColor.RGB`）；`SetNotes`；`DeleteSlide`；`MoveSlide{from,to}`（`Slides(from).MoveTo(to)`）；`DuplicateSlide`；`ApplyDesign{theme_path, font}`（`ApplyTheme(path)`；font 时遍历所有文本改 `Font.Name`）；`FindReplace`（遍历所有形状 `TextRange.Replace(find, replace)` 循环计数）；`Delete{target: Shape}` → `shape.Delete()`；`FormatText{target: Shape}`；`InsertImage{target: Slide}` → `Shapes.AddPicture(path, 0, -1, left, top)`；`InsertTable{target: Slide}` → `Shapes.AddTable(rows, cols)` 逐格写 `Cell(r,c).Shape.TextFrame.TextRange.Text`；其余（Word/Excel 专用）→ InvalidArgument。
- **select**：切到对应页并选中形状；**save**：`Save` / `SaveAs(path)` / `SaveAs(path, 32 /*ppSaveAsPDF*/)`。
- 常量用具名 const；纯函数（版式名映射、形状名映射、RGB 换算、msoTriState 解析 `tri_state(value) -> bool`）写单元测试（至少 8 个）。
