---
root: .
allow:
  - crates/oa-office-com/src/ppt.rs
check:
  - cargo clippy -p oa-office-com --all-targets --message-format short -- -D warnings
  - cargo test -p oa-office-com --message-format short
context:
  - crates/oa-office/src/read.rs
max_iters: 50
---
# 任务卡 w2-B3：PowerPoint 读取查询（Selection / Find）

`crates/oa-office-com/src/ppt.rs` 的 `fn read` 已支持 `Summary | Slide`。补上两个。**只改这一个文件。** 先 `read_file` ppt.rs 的 `read`、`slide`、`shape_text`，复用 `shape_text` 取形状文字。

## 1. `Selection`
- `Application.ActiveWindow`（拿不到——后台无窗口——返回 `{"kind": "none"}`，不报错）。
- `sel = ActiveWindow.Selection`；`sel.Type`：0 ppSelectionNone、1 ppSelectionSlides、2 ppSelectionShapes、3 ppSelectionText。
- 当前幻灯片：`ActiveWindow.View.Slide.SlideIndex`（失败则省略）。
- 返回 `{"kind": "none"|"slides"|"shapes"|"text", "slide": n, "text": sel.TextRange.Text（仅 text 时）, "shapes": [名字…]（仅 shapes 时，`sel.ShapeRange` 逐个 `Name`）}`。
- Type → kind 的映射写成纯函数并测试（未知值 → "other"）。

## 2. `Find { text, match_case, max_hits }`
- Rust 侧搜索：逐页 `Slides.Item(i)`、逐形状用 `shape_text`；再加备注页 `slide.NotesPage.Shapes.Placeholders.Item(2)` 的文字（失败就跳过）。
- 命中记录 `{slide, shape: 形状名 或 "notes", excerpt: 前后各 30 个字符}`；空 text → InvalidArgument；`max_hits == 0` 取 20，最多 200，超出 `truncated`。
- 摘录按字符截取（中文不能切坏），写成纯函数并测试。

## 测试（至少 5 个）
Selection 类型映射、摘录函数、大小写不敏感匹配函数。
