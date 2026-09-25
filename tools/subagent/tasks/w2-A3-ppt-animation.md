---
root: .
allow:
  - crates/oa-office/src/edit.rs
  - crates/oa-office-com/src/ppt_edit.rs
  - crates/oa-office-com/src/ppt.rs
  - crates/oa-office-com/src/word_edit.rs
  - crates/oa-office-com/src/excel_edit.rs
check:
  - cargo clippy -p oa-office -p oa-office-com -p oa-tools --all-targets --message-format short -- -D warnings
  - cargo test -p oa-office -p oa-office-com --message-format short
context:
  - crates/oa-office/src/edit.rs
max_iters: 80
---
# 任务卡 w2-A3：PowerPoint 动画与切换

## 通用规则
- 新增 `EditOp` 变体写在 `crates/oa-office/src/edit.rs`，每个变体带英文 `///` 文档（模型看到的就是这些）；op 名 serde 为 snake_case，与已有变体一致。
- 各程序的执行入口是 `*_edit.rs` 里对 `EditOp` 的 `match`，末尾已有 `other => Err(OfficeError::Unsupported(..))`，**只在需要的程序里加分支**。若编译器报某处 `match` 不完整（如 `op_name`、描述函数），补上对应分支即可。
- 你**无法真机运行 Office**：测试只测纯逻辑（常量映射、参数校验、serde 往返、错误文案）。把映射写成独立的纯函数（`fn effect_id(name) -> Result<i32, OfficeError>` 之类）以便测试。
- 不改 Cargo.toml；非测试代码不 `unwrap`；先 `run_check`，让编译器告诉你缺什么，不要长时间翻代码。大文件只按需 `read_file` 局部（给 start_line）。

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

完成标准：至少 10 个测试（effect / trigger / transition 映射与未知值报错且列出可选值、serde 往返）。
