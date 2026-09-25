---
root: .
allow:
  - crates/oa-core/src/lib.rs
  - crates/oa-office/src/**
  - crates/oa-platform/src/lib.rs
  - crates/oa-platform-windows/src/**
check:
  - cargo clippy -p oa-core -p oa-office -p oa-platform -p oa-platform-windows --all-targets --message-format short -- -D warnings
  - cargo test -p oa-core -p oa-office -p oa-platform -p oa-platform-windows --message-format short
  - cargo check --workspace --message-format short
context:
  - docs/design/11-双模式工作流.md
  - crates/oa-core/src/lib.rs
  - crates/oa-office/src/lib.rs
  - crates/oa-platform/src/lib.rs
  - crates/oa-platform-windows/src/lib.rs
  - crates/oa-platform-windows/src/classify.rs
  - crates/oa-platform-windows/src/windows_sys.rs
  - crates/oa-platform-windows/Cargo.toml
max_iters: 160
---
# 任务卡 w1-F：Office 应用插件注册表 + 吸附即识别版本

## 背景（先读 docs/design/11-双模式工作流.md §11.7）
1. Office 全家桶：Word/Excel/PowerPoint（含 WPS）为完整实现；**Visio、OneNote、Publisher、SharePoint Designer** 先预留插件接口（能识别、能吸附、能读版本；编辑能力"待插件"）。
2. **吸附时立刻精确识别**程序名称与版本、Office 产品与版本。仅支持 Windows 10 及以上。
`oa-platform-windows/Cargo.toml` 已开启 `Win32_Storage_FileSystem`（GetFileVersionInfoW / VerQueryValueW）与 `Win32_System_SystemInformation`；`Win32_System_Registry`、`Win32_System_Threading` 早已开启。不得改 Cargo.toml；`unsafe` 只在 oa-platform-windows，每块 `// SAFETY:`；不要 unwrap。

## 1. oa-core
- `AppKind` 增加 `Visio`、`OneNote`、`Publisher`、`SharePointDesigner`（serde snake_case：`visio`、`one_note`、`publisher`、`share_point_designer`）。`has_object_model()` **不**包含这四个（1.0 不驱动它们）；`family()` 为 None。修好全工作区因此不完整的 `match`（`cargo check --workspace` 会报；若报错位置不在 allow 列表内，把位置写进 summary，由主导者改）。
- 新结构（`oa_core::AppIdentity`）：
```rust
pub struct AppIdentity {
    pub app: AppKind,
    /// "Microsoft Word" / "WPS 文字" / "Microsoft Visio" …
    pub program: String,
    /// File version of the executable, e.g. "16.0.20326.20158".
    pub build: String,
    /// "Office 专业版 2021" / "Office LTSC 专业增强版 2024" / "Microsoft 365 企业应用版" / "WPS Office 2023" / "" when unknown
    pub product: String,
    /// "零售" / "批量" / "订阅" / ""
    pub license: String,
    /// Click-to-Run update channel name when known ("当前通道" / "半年企业通道" …) else "".
    pub channel: String,
    /// 32 or 64.
    pub bitness: u8,
    /// Install technology: "click_to_run" / "msi" / "wps" / "unknown".
    pub install: String,
}
```
  （derive Clone/Debug/PartialEq/Serialize/Deserialize；`fn short_label(&self) -> String`：如 `"Word · Office 专业版 2021 · 16.0.20326.20158 · 64 位"`，空字段跳过。）

## 2. oa-platform 契约
`trait WindowSystem`（或新 trait `AppInfo`，你选更合适的，在 summary 说明）增加：
```rust
/// Identify the program behind a window (executable version, Office product, bitness). Fast: < 50 ms.
fn identify(&self, window: &WindowRef) -> PResult<AppIdentity>;
```
测试用的 fake 实现返回可配置的值。

## 3. oa-platform-windows 实现（新文件 `identity.rs`）
- **进程映像路径**：`OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `QueryFullProcessImageNameW`。
- **文件版本**：`GetFileVersionInfoSizeW` / `GetFileVersionInfoW` / `VerQueryValueW("\\")` → `VS_FIXEDFILEINFO` 的 FileVersion 四段；另取 `\\StringFileInfo\\<lang>\\ProductName`（取 `\\VarFileInfo\\Translation` 的第一个语言代码页）作为程序显示名的候选。
- **位数**：`IsWow64Process2(process)`：`process_machine == IMAGE_FILE_MACHINE_UNKNOWN` 表示非 WOW64 → 取 native machine 判断 64 位；否则 32 位。
- **Office 产品（Click-to-Run）**：读 `HKLM\SOFTWARE\Microsoft\Office\ClickToRun\Configuration` 的 `ProductReleaseIds`（逗号分隔）、`VersionToReport`、`CDNBaseUrl`（或 `UpdateChannel`）；把 ProductReleaseId 映射成中文产品名 + 许可类型（纯函数，**重点测试**）：
  | 前缀/ID | 产品 | 许可 |
  |---|---|---|
  | `O365ProPlusRetail` / `O365BusinessRetail` / `O365HomePremRetail` / `O365AppsBasic…` | Microsoft 365 企业应用版 / 商业应用版 / 家庭版 | 订阅 |
  | `ProPlus2024Volume` / `ProPlus2024Retail` / `Standard2024Volume` / `Home2024Retail` | Office LTSC 专业增强版 2024 / Office 专业增强版 2024 / Office LTSC 标准版 2024 / Office 家庭版 2024 | 批量/零售 |
  | `ProPlus2021Volume` / `ProPlus2021Retail` / `Professional2021Retail` / `HomeBusiness2021Retail` / `HomeStudent2021Retail` / `Standard2021Volume` | 同理（2021） | 批量/零售 |
  | `ProPlus2019Volume` / `Professional2019Retail` / `HomeBusiness2019Retail` / `HomeStudent2019Retail` | 同理（2019） | 批量/零售 |
  | `VisioPro2021Retail` 等 `Visio*`、`Project*` | 按年份同理（仅当识别的是 Visio/Project 时用） | |
  | 其他 | 原样返回 ID | "" |
  规则：后缀 `Volume` → 批量，`Retail` → 零售，`O365` → 订阅。多个 ID 时，选与当前程序匹配的那个（Visio 进程优先 `Visio*`；Word/Excel/PPT/OneNote/Publisher/Outlook 选套件 ID）。
  通道：CDNBaseUrl 的 GUID → 通道名映射（`492350f6-3a01-4f97-b9c0-c7c6ddf67d60` 当前通道；`55336b82-a18d-4dd6-b5f6-9e5095c314a6` 月度企业通道；`7ffbc6bf-bc32-4f92-8982-f9dd17fd3114` 半年企业通道；`b8f9b850-328d-4355-9145-c59439a0c4cf` 半年企业通道（预览）；`64256afe-f5d9-4f86-8936-8840a6a4f5be` 当前通道（预览）；`5440fd1f-7ecb-4221-8110-145efaa6372f` Beta 通道；`f2e724c1-748f-4b47-8fb8-8e0d210e9208` → "长期服务通道（2019）"；`5030841d-c919-4594-8d2d-84ae4f96e58e` → "长期服务通道（2021）"；`7983bac0-e531-40cf-be00-fd24fe66619c` → "长期服务通道（2024）"），**未知 GUID 一律返回 ""，不要猜**（本机实测：`492350f6-…` 对应 Professional2021Retail 的当前通道）。
- **MSI 回退**：C2R 注册表不存在时，读 `HKLM\SOFTWARE\Microsoft\Office\16.0\Common\ProductVersion\LastProduct`（有则 install="msi"，product 用主版本推断"Office 2016/2019（MSI）"），否则 install="unknown"。
- **WPS**：进程名 `wps.exe/et.exe/wpp.exe/wpsoffice.exe` → install="wps"；product 用文件版本资源的 ProductName（如 "WPS Office"）+ 主版本；program 名：文字/表格/演示。
- **程序显示名**：按 AppKind 固定中文：Word→"Microsoft Word"… Visio→"Microsoft Visio"、OneNote→"Microsoft OneNote"、Publisher→"Microsoft Publisher"、SharePointDesigner→"SharePoint Designer"；WPS→"WPS 文字/WPS 表格/WPS 演示"。
- **识别分类**（classify.rs）：`visio.exe`→Visio，`onenote.exe`→OneNote，`mspub.exe`→Publisher，`spdesign.exe`→SharePointDesigner；`is_dockable` 包含这四个。
- 注册表读取、版本资源解析、映射全部拆成可测纯函数；Win32 调用只做取数。

## 4. oa-office 插件注册表（新文件 `plugin.rs`）
```rust
/// What an Office program supports in OctoAgent (design §11.7).
pub struct OfficeAppPlugin {
    pub app: oa_core::AppKind,
    pub display_name: &'static str,
    pub process_names: &'static [&'static str],
    pub prog_id: Option<&'static str>,
    pub extensions: &'static [&'static str],
    /// Implemented = full tools; Planned = recognized/dockable, editing arrives with its plugin.
    pub status: PluginStatus,
}
pub enum PluginStatus { Implemented, Planned }
pub fn plugins() -> &'static [OfficeAppPlugin];               // Word, Excel, PowerPoint, WPS×3 (Implemented), Visio, OneNote, Publisher, SharePoint Designer (Planned), Outlook (Planned)
pub fn plugin_for(app: oa_core::AppKind) -> Option<&'static OfficeAppPlugin>;
/// The error a tool returns for a program whose plugin is not there yet.
pub fn not_yet(app: oa_core::AppKind) -> crate::OfficeError;  // Unsupported("编辑 <名称> 需要尚未安装的插件（计划中）")
```

## 5. 测试（至少 30 个）
ProductReleaseId 映射表每行、多 ID 选择（Visio 与套件并存）、通道 GUID 映射与未知、版本四段格式化、ProductName 取语言代码页、位数判断（纯函数输入 machine 值）、classify 新进程、is_dockable、AppIdentity::short_label 空字段跳过、插件表完整性（每个 AppKind 恰好一个插件；Implemented 的都有 prog_id）、not_yet 文案；以及一个 `#[ignore]` 的真机测试：识别当前进程自身（cargo test 进程）的版本不报错。

done 的 summary：新 API、映射表、需要主导者在 app 里改/接线的位置、测试数量。
