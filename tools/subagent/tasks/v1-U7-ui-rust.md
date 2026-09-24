---
root: .
allow:
  - crates/oa-ui/src/markdown.rs
  - crates/oa-ui/src/theme.rs
  - crates/oa-ui/src/lib.rs
  - crates/oa-ui/Cargo.toml
check:
  - cargo clippy -p oa-ui --all-targets --message-format short -- -D warnings
  - cargo test -p oa-ui --message-format short
context:
  - crates/oa-ui/src/lib.rs
  - crates/oa-ui/src/i18n.rs
  - crates/oa-ui/ui/types.slint
  - crates/oa-ui/ui/theme.slint
  - crates/oa-theme/src/lib.rs
read_only:
  - pulldown-cmark-0.13.4/src
  - slint-1.17.1
max_iters: 120
---
# 任务卡 v1-U7：oa-ui 的 Rust 辅助（Markdown 切块、主题写入）

`lib.rs` 已有 `mod generated`（Slint 生成代码）与 `pub mod i18n`；你只**新增** `pub mod markdown; pub mod theme;`，不要改动已有内容。`Cargo.toml` 只允许在 `[dependencies]` 加 `oa-theme.workspace = true`。

## `src/markdown.rs`
```rust
/// Agent 消息 Markdown → `MdBlock` 列表（ADR-0002 第 4 条）。
pub fn to_blocks(md: &str) -> Vec<crate::MdBlock>;
/// 流式输出时的增量版本：只重新切分最后一个块之后的部分；`prev` 为上一次结果。结果必须与 to_blocks(md) 完全相同（测试要验证）。
pub fn to_blocks_incremental(prev: &[crate::MdBlock], prev_len: usize, md: &str) -> Vec<crate::MdBlock>;
```
- 用 `pulldown_cmark::Parser::new_ext(md, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH).into_offset_iter()`，只看**顶层**块的起止偏移。
- `Paragraph`、`List`（有序/无序，含嵌套）→ `kind "para"`，`styled = slint::StyledText::from_markdown(源文本切片)`；若返回 Err（例如切片内含不支持的语法），降级为 `StyledText::from_plain_text(切片)`；`text` 字段同时存放切片原文。
- `Heading(H1/H2/H3…)` → "h1" / "h2" / "h3"（H4 以下归入 "h3"），`text` 为纯文本（去掉 `#` 与行内标记，行内 code 保留内容）。
- `CodeBlock` → "code"，`text` 为代码原文（不含围栏），`lang` 为信息串第一个词。
- `Table` → "table"，`cols` 为列数，`cells` 行优先（首行为表头），单元格为纯文本。
- `BlockQuote` → "quote"，`styled` 为去掉每行前导 `>` 后的内容（同样可降级）。
- `Rule` → "hr"；`Html` 块 → "para" 纯文本（不渲染 HTML，安全）。
- 流式时末尾未闭合的代码围栏：当作 "code" 块（pulldown-cmark 会把未闭合围栏读到文末，符合预期）。
- 知识库引用 `[[页面名]]`：在 para/quote 的源文本中替换为 `[页面名](kb:页面名)` 后再交给 StyledText，使其可点击（代码块内不替换）。
- `crate::MdBlock` 的字段：`kind`、`styled`、`text`、`lang`、`cells: ModelRc<SharedString>`、`cols: i32`（先 search 生成代码或 Slint 文档确认数组字段的 Rust 类型是 `slint::ModelRc<slint::SharedString>`，用 `ModelRc::new(VecModel::from(vec))` 或 `ModelRc::from(Rc<[T]>)` 构造）。

## `src/theme.rs`
```rust
/// 把解析好的主题写入一个根组件实例的 `Theme` 全局（每个面板与托盘各调用一次）。
pub fn apply<C>(component: &C, t: &oa_theme::ResolvedTheme, opts: &ApplyOptions)
where C: slint::ComponentHandle, for<'a> crate::Theme<'a>: slint::Global<'a, C>;
#[derive(Clone, Debug, PartialEq)]
pub struct ApplyOptions { pub font_scale: f32 /* 0.9 / 1.0 / 1.1 / 1.25 */, pub compact: bool, pub reduce_motion: bool }
impl Default for ApplyOptions;   // 1.0, false, false
/// Rgba → slint::Color
pub fn color(c: oa_theme::Rgba) -> slint::Color;
/// 透明度过高时文字下方的局部衬底：若 text_primary 在最坏背景（#000/#FFF）上与合成后的 surface_glass 对比度 < 4.5，
/// 返回一个与 surface_glass 同色、alpha 足以使对比度 ≥ 4.5 的颜色（按 8 步二分 alpha 求得），否则返回全透明。
pub fn text_scrim(t: &oa_theme::ResolvedTheme) -> slint::Color;
```
- `apply` 逐个写入 `theme.slint` 里 `Theme` 的全部可写属性（`set_surface_glass` 等，名称按 kebab→snake 对应 ResolvedTheme 字段；`id`、`dark`、`is_glass` 也写）；字号 × font_scale；`compact` 写入；`reduce_motion` 为真时三个 motion 设为 0ms（`i64` 毫秒）；`text_scrim` 写入。**先读 `crates/oa-theme/src/lib.rs` 确认 ResolvedTheme / Rgba 的真实字段与对比度函数**（有现成 `contrast_ratio`/`composite` 就复用）。
- 透明度已经由 `ThemeRegistry::resolve(id, user_transparency_percent, follow_theme)` 体现在 `surface_glass` 的 alpha 中，本函数不再改 alpha。

## 测试（至少 12 个）
markdown：段落 + 标题 + 代码（带 lang）+ 表格（2×3，cells 顺序）+ 引用 + 分隔线的混合文档；嵌套列表归为一个 para；`[[页面]]` 变为 kb: 链接但代码块内不变；未闭合代码围栏；空字符串 → 空；增量版本与全量结果一致（把一段 600 字文档按每 7 字节递增喂入，每步比较）。
theme：`color()` 通道顺序；`text_scrim` 在不透明主题返回透明、在 alpha 很低的玻璃主题返回非透明；`apply` 用 `slint::platform` 测试后端不可用时，只测 `ApplyOptions::default()` 与字号换算的纯函数（请把换算抽成 `fn scaled(px: f32, scale: f32) -> f32` 并测试）。
