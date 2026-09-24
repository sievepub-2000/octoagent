---
root: .
allow:
  - crates/oa-typing/src/**
check:
  - cargo clippy -p oa-typing --all-targets --message-format short -- -D warnings
  - cargo test -p oa-typing --message-format short
context:
  - crates/oa-typing/src/lib.rs
  - crates/oa-typing/Cargo.toml
  - crates/oa-office/src/lib.rs
  - docs/design/06-Office与拟人输入.md
max_iters: 70
---
# 任务卡 v1-B1：拟人输入节奏模型（oa-typing）

## 背景
设计文档 §9.3（预读 `06-Office与拟人输入.md` 第九章）。本 crate 是**纯函数**：把一段文本按 `TypingProfile` 切成带停顿的块，由 `oa-office-com::typing::run` 在 Office 窗口里逐块写入。保持现有公共 API 不变：
```rust
pub struct Chunk { pub text: String, pub delay_ms: u32 }
pub fn plan(text: &str, profile: &oa_office::TypingProfile, seed: u64) -> Vec<Chunk>;
```
可新增公开辅助函数：`pub fn segment(text: &str, chunk: TypingChunk) -> Vec<String>`、`pub fn estimate_duration_ms(text: &str, profile: &TypingProfile) -> u64`。

## 规则
1. **切分**（`segment`）：
   - `Char`：每个 Unicode 字素（用 `char` 即可，组合字符与 emoji 的 ZWJ 序列要连在一起：遇到 U+200D、变体选择符 U+FE0F、组合附加符号 U+0300–U+036F 时并入前一块）。
   - `Word`：英文/数字按"单词 + 其后的空格"成块；中文、日文、韩文（CJK 统一表意文字、假名、谚文）按 **2 字一组**（遇到标点单独成块）；代码样式（包含 `{`, `}`, `;`, `=` 且无 CJK 的行）按字符切。
   - `Sentence`：按句末标点（`。！？.!?` 及其后的空白/引号）与换行切。
   - 所有块拼接后必须**严格等于**原文（这是必须测的性质）。
2. **节奏**：基础间隔 `base = 1000 / cps * 块内字符数` 毫秒；抖动为对数正态：`base * exp(N(0, σ))`，`σ = 0.1 + 0.6 * jitter`，用 `seed` 驱动的自带小型 PRNG（如 SplitMix64 + Box-Muller），**不引入 rand 依赖**；停顿追加：逗号类（`，、,;；：:`）+80 ms，句号类（`。！？.!?`）+200 ms，换段（`\n`）+350 ms；停顿随速度缩放：`pause * clamp(40 / cps, 0.25, 2.0)`。
3. **帧对齐**：单块间隔低于 16 ms 时，把相邻块合并直到累计间隔 ≥ 16 ms（避免超过约 60 次/秒的写入），合并后仍需拼接等于原文。
4. **上限**：单块间隔不超过 1500 ms；`cps` 为 0 时按 1 处理。
5. 同一 `seed` 结果完全相同；不同 seed 节奏不同但总字符一致。

## 测试（至少 14 个，含 `proptest` 性质测试）
拼接等于原文（任意 Unicode 字符串，三种粒度，proptest）；中文按 2 字成块；英文单词带尾随空格；emoji ZWJ 序列不被拆开；句号后停顿更长；换行停顿；同 seed 可复现；帧对齐后没有间隔 < 16 ms 的块（除最后一块）；速度越高总时长越短（`estimate_duration_ms` 单调）；空字符串返回空计划。
