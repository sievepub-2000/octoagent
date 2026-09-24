---
root: .
allow:
  - crates/oa-theme/src/**
  - crates/oa-theme/themes/**
  - crates/oa-theme/tests/**
check:
  - cargo clippy -p oa-theme --all-targets --message-format short -- -D warnings
  - cargo test -p oa-theme --message-format short
context:
  - crates/oa-theme/Cargo.toml
  - crates/oa-core/src/error.rs
  - docs/design/05-界面与主题.md
max_iters: 80
---
# 任务卡 v1-A4：主题引擎与标准主题包（oa-theme）

## 背景
设计文档 §6.12（预读）定义了内置主题、令牌、`.octheme` 主题包与透明度滑块规则。本 crate 与界面无关，输出 `ResolvedTheme` 由 `oa-ui` 写入 Slint。

## 公共 API（逐字一致）
```rust
pub mod pack;   pub mod contrast;   mod error;   pub use error::ThemeError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct Rgba { pub r: u8, pub g: u8, pub b: u8, pub a: u8 }
impl Rgba { pub fn parse(hex: &str) -> Result<Rgba, ThemeError>;   /* #RGB #RRGGBB #RRGGBBAA */  pub fn to_hex(self) -> String; pub fn with_alpha(self, a: u8) -> Rgba; }

#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum BackdropKind { Auto, Acrylic, Blur, Mica, Vibrancy, None }

/// Fully resolved theme: every token has a value. Field names map 1:1 to the Slint `Theme` global.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedTheme {
    pub id: String, pub name: String, pub dark: bool, pub is_glass: bool,
    // colors (semantic layer, §6.12.2)
    pub surface_glass: Rgba, pub surface_card: Rgba, pub surface_card_hover: Rgba, pub surface_overlay: Rgba, pub surface_sidebar: Rgba,
    pub border_subtle: Rgba, pub border_strong: Rgba, pub text_primary: Rgba, pub text_secondary: Rgba, pub text_muted: Rgba, pub text_on_accent: Rgba,
    pub accent: Rgba, pub accent_hover: Rgba, pub accent_pressed: Rgba, pub accent_focus: Rgba,
    pub status_success: Rgba, pub status_warning: Rgba, pub status_danger: Rgba, pub status_info: Rgba,
    pub chat_bubble_user: Rgba, pub chat_bubble_agent: Rgba, pub input_bg: Rgba, pub input_border: Rgba,
    pub rail_icon: Rgba, pub rail_icon_active: Rgba, pub rail_active_bg: Rgba,
    pub tile_word: Rgba, pub tile_excel: Rgba, pub tile_ppt: Rgba, pub tile_pdf: Rgba, pub tile_ocr: Rgba,
    // effect
    pub backdrop: BackdropKind, pub glass_opacity: f32 /* 着色层不透明度 0..1 */, pub noise_opacity: f32, pub highlight: Rgba,
    // shape / type / motion
    pub radius_window: f32, pub radius_card: f32, pub radius_control: f32,
    pub font_family_ui: String, pub font_family_mono: String,
    pub size_caption: f32, pub size_small: f32, pub size_body: f32, pub size_title: f32, pub size_heading: f32,
    pub motion_fast_ms: u32, pub motion_normal_ms: u32, pub motion_slow_ms: u32,
}

#[derive(Clone, Debug, PartialEq)] pub struct ThemeMeta { pub id: String, pub name: String, pub author: String, pub version: String, pub builtin: bool, pub dark: bool, pub is_glass: bool, pub preview_png: Option<std::path::PathBuf> }

pub struct ThemeRegistry { /* builtins + installed */ }
impl ThemeRegistry {
    pub fn new(themes_dir: std::path::PathBuf) -> ThemeRegistry;   // 载入内置主题 + 扫描已安装主题（坏包记录 warn 并跳过）
    pub fn list(&self) -> Vec<ThemeMeta>;                           // 内置在前：glass-dark, glass-light, solid-dark, solid-light, high-contrast；然后已安装
    /// 解析主题并应用用户透明度：`user_transparency_percent`（0 = 不透明，100 = 最通透）换算为 glass_opacity = 1 - p/100，
    /// 并同时把 surface_glass 的 alpha 设为 round(glass_opacity*255)。`follow_theme = true` 时改用主题自带值。
    /// 对**所有主题**（含第三方、含实心主题）都生效：实心主题的默认透明度为 0，但用户调高后同样变透明（is_glass 置 true）。
    pub fn resolve(&self, id: &str, user_transparency_percent: u8, follow_theme: bool) -> Result<ResolvedTheme, ThemeError>;
    pub fn install(&mut self, pack: &std::path::Path) -> Result<ThemeMeta, ThemeError>;
    pub fn uninstall(&mut self, id: &str) -> Result<(), ThemeError>;   // 内置主题不可卸载
    pub fn export(&self, id: &str, to: &std::path::Path) -> Result<(), ThemeError>;   // 写出 .octheme（含完整 theme.toml）
}
/// "system" 主题：dark → glass-dark，否则 glass-light。
pub fn system_theme_id(os_dark: bool) -> &'static str;
```
- **theme.toml 格式**：`[meta]` id / name / author / version / base / app_version / license；`[color]` 键名用点号语义名（`"surface.glass" = "#0F1522B3"`，与 §6.12.2 一致）；`[effect]` backdrop / glass_opacity / noise_opacity / highlight；`[shape]`、`[type]`、`[motion]`。第三方包只写覆盖项，其余从 `base`（必须是内置主题 id）继承。
- **内置主题**：以 `themes/<id>.toml` 文件编写并 `include_str!` 编入：glass-dark（§6.12.2 的值）、glass-light、solid-dark、solid-light（取值见任务卡 spike-T2 同名主题的颜色，或自行按同一色系设计，要求对比度达标）、high-contrast（纯黑底白字、黄色 `#FFD400` 强调与焦点、实心、glass_opacity 1.0）。
- **contrast.rs**：`pub fn relative_luminance(c: Rgba) -> f64`、`pub fn contrast_ratio(fg: Rgba, bg: Rgba) -> f64`（WCAG 2.x）、`pub fn composite(top: Rgba, bottom: Rgba) -> Rgba`（alpha 合成）、`pub fn validate(theme: &ResolvedTheme) -> Vec<ThemeIssue>`：玻璃主题在最坏背景（纯黑 `#000000` 与纯白 `#FFFFFF` 两种桌面）上合成 surface_glass 后，text_primary ≥ 4.5、text_secondary ≥ 4.5、text_muted ≥ 3.0；`ThemeIssue { token: String, ratio: f64, required: f64, backdrop: String }`。
- **pack.rs**（.octheme zip）：必须含 theme.toml；可选 preview.png、fonts/、LICENSE；≤ 20 MB；拒绝 zip-slip；id 为反向域名格式 `^[a-z0-9]+(\.[a-z0-9-]+)+$`；version SemVer；app_version 匹配本程序版本；安装前以其 base 解析并跑 `validate`，**text_primary 不达标即拒绝**（错误中指出令牌名与比值）；安装到 `themes_dir/<id>/`；同 id 版本更高才覆盖。
- 错误 `ThemeError`（Parse、Io、Zip、InvalidPack、Incompatible、ContrastFailed { token, ratio }、AlreadyInstalled、UnknownTheme、BuiltinLocked）实现 `HasErrorCode`（OA-THEME-0001 起）。

## 测试（至少 16 个）
Rgba 解析三种格式与错误；五个内置主题都能 resolve 且 `validate` 在透明度 30% 时无 text_primary 问题；透明度换算（0% → alpha 255，100% → alpha 0）；follow_theme 行为；实心主题调高透明度后 is_glass 为 true；第三方包继承 base 并覆盖一个令牌；zip-slip 拒绝；对比度不足拒绝；卸载内置被拒；export 后可再 install（往返）。
