---
root: .
allow:
  - crates/oa-core/src/settings.rs
check:
  - cargo clippy -p oa-core --all-targets --message-format short -- -D warnings
  - cargo test -p oa-core --message-format short
context:
  - crates/oa-core/src/lib.rs
  - crates/oa-core/src/bus.rs
  - docs/design/05-界面与主题.md
max_iters: 80
---
# 任务卡 v1-A1：设置模型（oa-core/src/settings.rs）

## 背景
把设计文档 §6.11（预读文件 `05-界面与主题.md` 的"6.11 设置页（全部配置项）"一节）中的**全部配置项**翻译成 Rust 结构体。这是整个程序的配置契约，`oa-config` 负责读写 TOML，界面负责展示。

## 要求
1. 顶层 `pub struct Settings`，字段 `schema_version: u32`（当前 1）及分组：`general`、`ui`、`theme`、`launcher`、`dock`、`agent`、`mcp`、`llm`、`typing`、`office`、`composer`、`shortcuts`、`privacy`、`security`、`data`、`update`、`advanced`。每组一个结构体（如 `GeneralSettings`），键名与文档中的键一致（`general.autostart` → `settings.general.autostart`）。
2. 所有结构体派生 `Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema`，并加 `#[serde(default)]`；**每个字段的默认值必须等于文档中的"默认"列**，用手写 `impl Default` 实现（不要用 `#[derive(Default)]` 得到 0/false 这种错误默认值）。
3. 取值是有限集合的用枚举（`#[serde(rename_all = "snake_case")]`），例如 `CloseButtonAction { Hide, Quit }`、`Backdrop { Auto, Acrylic, Blur, Mica, None }`、`ApprovalPolicy { EveryStep, DangerousOnly, FullAuto }`、`TypingMode { Typed, Instant }`、`TypingChunk { Char, Word, Sentence }`、`PreferredSuite { Auto, Microsoft, Wps }`、`MaximizedBehavior { Overlay, Squeeze }`、`SendKey { Enter, CtrlEnter }`、`Notifications { All, ApprovalsAndErrors, Off }`、`UpdateChannel { Stable, Preview }` 等。
4. 模型配置：`pub struct LlmProfile { id: String, name: String, provider: ProviderKind /* OpenAiCompatible | Anthropic | Gemini */, base_url: String, model: String, context_tokens: u32, max_output_tokens: u32, temperature: f32, supports_tools: bool, supports_vision: bool, timeout_s: u32 }`（**不含 API Key**，密钥存凭据库）。`LlmSettings { profiles: Vec<LlmProfile>, default_profile: String, timeout_s: u32, retry: u32, proxy: Option<String>, role_mapping: RoleMapping }`，默认预置一个 profile：`id = "local-qwen"`、`name = "本地 · qwen3.8-flash-next"`、`OpenAiCompatible`、`base_url = "http://192.168.10.2:8080/v1"`、`model = "qwen3.8-flash-next"`、`context_tokens = 131072`、`max_output_tokens = 8192`、`temperature = 0.3`、`supports_tools = true`、`supports_vision = false`、`timeout_s = 120`。
5. 主题：`ThemeSettings { id: String /* 默认 "glass-dark" */, follow_system: bool, backdrop: Backdrop, glass_opacity: u8 /* 透明度百分比 0..=100，默认 30 */, glass_opacity_follow_theme: bool, accent: String /* "amber" */ }`。注意 `glass_opacity` 是**透明度**（0 = 完全不透明）。
6. 快捷键：`ShortcutSettings` 每个动作一个 `String`（如 `"Ctrl+Shift+O"`），默认值取文档 Windows 列。
7. 安全：`allowed_dirs: Vec<String>` 默认 `["%USERPROFILE%\\Documents", "%USERPROFILE%\\Desktop", "%USERPROFILE%\\Downloads"]`，`network_allowlist: Vec<String>` 默认空（表示仅模型地址）。
8. `impl Settings { pub fn validate(&mut self) -> Vec<String> }`：把越界值夹回文档给出的范围（如 `dock.snap_threshold` 8..=64、`typing.cps` 10..=200、`theme.glass_opacity` 0..=100、`ui.max_panels` 1..=5），返回被修正项的说明列表（英文）。
9. 单元测试（写在同一文件 `#[cfg(test)] mod tests`，至少 10 个）：默认值抽查（至少 8 个关键项与文档一致）、`serde_json` 往返相等、缺字段的 JSON 反序列化后得到默认值、`validate` 夹取范围、未知字段被忽略。

## 规则
不引入新依赖（可用 `serde`、`serde_json`、`schemars`、`thiserror`）；不写 `unwrap`（测试里可用）；公开类型写一行英文 rustdoc。
