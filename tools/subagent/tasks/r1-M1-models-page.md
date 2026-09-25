---
root: .
allow:
  - crates/oa-ui/ui/views/models.slint
  - crates/oa-ui/ui/vm.slint
  - crates/oa-ui/ui/types.slint
  - crates/oa-ui/ui/app.slint
  - crates/oa-ui/src/lib.rs
  - apps/octoagent/src/bridge/models.rs
  - apps/octoagent/src/bridge/mod.rs
check:
  - cargo clippy -p oa-ui -p octoagent --all-targets --message-format short -- -D warnings
  - cargo test -p octoagent --message-format short
context:
  - crates/oa-ui/ui/vm.slint
  - crates/oa-ui/ui/types.slint
  - crates/oa-ui/ui/app.slint
  - crates/oa-ui/ui/views/quick.slint
  - crates/oa-ui/ui/views/docinfo.slint
  - crates/oa-ui/ui/components/basics.slint
  - crates/oa-ui/ui/components/overlays.slint
  - docs/modules/slint-cheatsheet.md
  - apps/octoagent/src/bridge/mod.rs
  - apps/octoagent/src/agent_host.rs
  - crates/oa-core/src/settings.rs
  - crates/oa-llm/src/catalog.rs
  - crates/oa-llm/src/compat.rs
max_iters: 160
---
# 任务卡 r1-M1：模型配置页（厂商/模型选择、密钥、思考档位）

## 背景
设置页"模型"组里的 `llm.profiles` 目前只显示摘要，点"编辑"（`SettingsVM.edit-list("llm.profiles")`）没有界面。本任务做一个**模型配置浮层**（`Nav.overlay == "models"`）：左侧是已配置的模型列表，右侧是编辑表单。控制器接线（把回调接到 Rust、读写钥匙串、发网络请求）由主导者做——你只做 **Slint 界面 + 纯逻辑桥接模块**。
**严禁 read_file 读取 `crates/oa-llm/catalog/snapshot.json`**（单行 258 KB）。界面文字一律 `I18n.tr("English", I18n.rev)`（中文由语言包提供），风格与 quick.slint / docinfo.slint 一致（`Theme.*` 令牌、`Card`、`Button`、`Select`、`TextField`、`Toggle`）。

## 1. 类型（types.slint）
```slint
export struct ModelProfileRow { id: string, name: string, provider: string /* 显示名 */, model: string, base-url: string, is-default: bool, has-key: bool, health: string /* "ok"|"down"|"unknown" */ }
export struct ProviderOption { id: string, name: string, group: string /* "local" | "cn" | "global" | "custom" */, protocol: string /* "openai"|"anthropic"|"gemini"|"responses" */ }
export struct ModelEditor {
    visible: bool, is-new: bool, id: string, name: string, provider-id: string, protocol: string,
    base-url: string, model: string, key-placeholder: string /* "已保存（留空则不修改）" 或 "" */,
    thinking: string /* "default"|"off"|"low"|"medium"|"high"|"max" */, context-k: int, max-output-k: int,
    temperature: float, vision: bool, tools: bool, test-result: string, testing: bool, error: string }
```

## 2. 视图模型（vm.slint）
```slint
export global ModelsVM {
    in property <[ModelProfileRow]> profiles;
    in property <[ProviderOption]> providers;      // 已按 group 排序：local, cn, global, custom
    in property <[string]> models;                 // 当前厂商的模型 id 列表
    in property <string> catalog-status: "";       // "模型目录：27 家 / 576 个，更新于 09-25"
    in property <bool> refreshing: false;
    in-out property <ModelEditor> editor;
    callback open-editor(id: string);              // "" = 新建
    callback provider-selected(id: string);        // 控制器据此回填 protocol/base-url/models
    callback refresh-models();                     // 在线更新 models.dev 目录 + 当前厂商 GET /models
    callback discover-local();                     // 探测本机/局域网 Ollama/LM Studio/vLLM…
    callback test(key: string);                    // 用表单当前值（key 为刚输入的密钥，可空）测试
    callback save(key: string);                    // 保存表单；key 为空表示不改密钥
    callback cancel-editor();
    callback delete(id: string);
    callback set-default(id: string);
    callback close();
}
```

## 3. 视图（新文件 views/models.slint，`export component ModelsOverlay`）
- 模态浮层：半透明遮罩 + 居中卡片（宽 `min(parent.width - 24px, 560px)`，高 `min(parent.height - 24px, 640px)`），标题"Models"，右上角关闭（`ModelsVM.close()`），Esc 关闭。
- 上部状态行：`catalog-status` + "Update model list" 按钮（refreshing 时显示 Spinner 并禁用）+ "Find local models" 按钮。
- 列表区（编辑器未显示时）：每行 `name`、`provider · model`、默认徽章（`is-default`）、无密钥时的提示徽章（has-key 为 false 且 protocol 不是本地 → "No key"）、健康点（StatusDot）；行尾按钮：设为默认、编辑、删除（删除走 `ModelsVM.delete`，确认框由控制器弹）。底部"Add model"按钮 → `open-editor("")`。
- 编辑表单（`editor.visible` 为 true 时替换列表）：
  1. 名称（TextField）
  2. 厂商（Select，选项为 providers 的 name，按 group 分段显示分组标题：本地 / 国内 / 国际 / 自定义；选中 → `provider-selected(id)`）
  3. 协议（Select：OpenAI compatible / Anthropic / Gemini / OpenAI Responses，默认随厂商，允许改）
  4. 接口地址（TextField，base-url）
  5. 模型（可编辑：Select 列出 `models`，旁边 TextField 允许手填；二者任一改动写入 editor.model）
  6. API 密钥（TextField password；placeholder = key-placeholder）
  7. 思考档位（Select：Provider default / Off / Low / Medium / High / Max）
  8. 高级（可折叠）：上下文 K、最大输出 K（数字框）、温度（OaSlider 0–2 步长 0.1）、支持图片（Toggle）、支持工具（Toggle）
  9. 测试结果行：`testing` 时 Spinner；否则显示 `test-result`；`error` 非空时红色显示
  10. 按钮：Test、Cancel、Save（Save 在 name/base-url/model 任一为空时禁用）
  表单里输入的密钥保存在视图本地属性里，按 Test/Save 时作为参数传出，**不要写进 editor 结构体**（避免密钥进入视图模型的属性）。
- app.slint：`if Nav.overlay == "models": ModelsOverlay { }`，放在其他 overlay 旁边。

## 4. 纯逻辑桥接（apps/octoagent/src/bridge/models.rs，`pub mod models;`）
不依赖 Slint 运行时的函数（控制器调用它们，全部要有单元测试）：
```rust
pub struct ProviderChoice { pub id: String, pub name: String, pub group: &'static str, pub protocol: &'static str, pub base_url: Option<String> }
/// 本地预设（oa_llm::catalog::LOCAL_PRESETS，group "local"）+ 目录厂商（按 id 归到 cn/global：deepseek、alibaba-cn、moonshotai-cn、zhipuai、volcengine、minimax-cn、tencent-tokenhub、siliconflow-cn、stepfun、xiaomi、modelscope、longcat、bailing → "cn"，其余 → "global"）+ 末尾 "custom"。协议来自 catalog::protocol_for（Unsupported 的厂商不列出）。
pub fn provider_choices(catalog: &oa_llm::catalog::Catalog) -> Vec<ProviderChoice>;
/// 厂商的模型 id 列表（目录里的，按发布日期降序；本地预设返回空，由控制器探测）。
pub fn model_ids(catalog: &oa_llm::catalog::Catalog, provider_id: &str) -> Vec<String>;
/// 协议字符串 ↔ settings::ProviderKind
pub fn protocol_kind(p: &str) -> oa_core::settings::ProviderKind;
pub fn protocol_name(k: oa_core::settings::ProviderKind) -> &'static str;
/// 思考档位字符串 ↔ ThinkingSetting
pub fn thinking_setting(s: &str) -> oa_core::settings::ThinkingSetting;
pub fn thinking_name(t: oa_core::settings::ThinkingSetting) -> &'static str;
/// 表单 → LlmProfile。id 为空时由 name 生成（小写、非字母数字换 '-'、去重：已存在则加 -2/-3…）。
/// 目录里查得到该模型时用其 context / max_output / attachment / tool_call 作为默认值（表单值为 0 时）。
pub struct EditorValues { pub id: String, pub name: String, pub provider_id: String, pub protocol: String, pub base_url: String,
    pub model: String, pub thinking: String, pub context_k: i32, pub max_output_k: i32, pub temperature: f32, pub vision: bool, pub tools: bool }
pub fn to_profile(v: &EditorValues, existing: &[oa_core::settings::LlmProfile], catalog: &oa_llm::catalog::Catalog) -> Result<oa_core::settings::LlmProfile, String>;
pub fn from_profile(p: &oa_core::settings::LlmProfile) -> EditorValues;
/// 校验：name/base_url/model 非空；base_url 以 http:// 或 https:// 开头；context_k 1..=4096；max_output_k 1..=1024；temperature 0..=2。错误信息英文、给用户看（控制器翻译）。
pub fn validate(v: &EditorValues) -> Result<(), String>;
```
`to_profile` 写入 `preset = provider_id`（custom 时为空串），`provider = protocol_kind(protocol)`。

## 5. 测试（至少 18 个）
provider_choices 含 local/cn/global/custom 各组、deepseek 在 cn、openai 在 global、google 协议 gemini、minimax-cn 协议 anthropic；model_ids 降序；协议/思考往返；to_profile 生成 id 与去重、目录默认值回填、preset 与 provider；from_profile→to_profile 往返不变；validate 每条规则。

done 的 summary：新文件、ModelsVM 各回调的语义、需要主导者接线的点、测试数量。
