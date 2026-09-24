---
root: .
allow:
  - crates/oa-platform-windows/src/**
  - crates/oa-platform-windows/Cargo.toml
check:
  - cargo clippy -p oa-platform-windows --all-targets --message-format short -- -D warnings
  - cargo test -p oa-platform-windows --message-format short
context:
  - crates/oa-platform/src/lib.rs
  - crates/oa-core/src/lib.rs
  - crates/oa-platform-windows/Cargo.toml
read_only:
  - windows-0.62.2/src/Windows/Win32/UI/WindowsAndMessaging
  - windows-0.62.2/src/Windows/Win32/UI/Input/KeyboardAndMouse
  - windows-0.62.2/src/Windows/Win32/UI/Accessibility
  - windows-0.62.2/src/Windows/Win32/Graphics/Dwm
  - windows-0.62.2/src/Windows/Win32/Graphics/Gdi
  - windows-0.62.2/src/Windows/Win32/System/Threading
  - windows-0.62.2/src/Windows/Media/Ocr
  - windows-0.62.2/src/Windows/Graphics/Imaging
  - uiautomation-0.25.1
  - window-vibrancy-0.8.0
max_iters: 120
---
# 任务卡 v1-B2：Windows 平台层（oa-platform-windows）

## 背景
`oa-platform`（预读）定义了平台 trait。本 crate 实现其中的 Windows 版本（窗口跟踪 `WindowTracker` 由吸附引擎另行实现，本任务**不做**）。本 crate 允许 `unsafe`：在 `lib.rs` 顶部写 `#![allow(unsafe_code)]` 并说明原因；每个 unsafe 块写 `// SAFETY:`。

## 要写的结构（每个 trait 一个文件）
```rust
pub struct WinWindows;        impl oa_platform::WindowSystem for WinWindows   // windows.rs
pub struct WinBackdrop;       impl oa_platform::Backdrop for WinBackdrop      // backdrop.rs
pub struct WinInput;          impl oa_platform::Input for WinInput            // input.rs
pub struct WinReader;         impl oa_platform::AccessibilityReader for WinReader  // reader.rs（uiautomation crate）
pub struct WinOcr;            impl oa_platform::Ocr for WinOcr                // ocr.rs（Windows.Media.Ocr）
pub struct WinCapture;        impl oa_platform::ScreenCapture for WinCapture  // capture.rs（GDI BitBlt，足够 1.0 使用）
pub struct WinAutostart;      impl oa_platform::Autostart for WinAutostart   // autostart.rs（HKCU Run 键，值名 "OctoAgent"）
pub fn platform() -> oa_platform::Platform;   // 组装以上实现
pub fn classify_app(process: &str, class: &str) -> oa_core::AppKind;          // classify.rs，纯函数
```

## 行为
- **classify_app**（§7.6）：`winword.exe`+`OpusApp`→Word；`excel.exe`+`XLMAIN`→Excel；`powerpnt.exe`+`PPTFrameClass`→PowerPoint；`outlook.exe`→Outlook；`wps.exe`→WpsWriter；`et.exe`→WpsSheets；`wpp.exe`→WpsPresentation；`acrord32.exe`/`acrobat.exe`/`sumatrapdf.exe`→PdfViewer；`chrome.exe`/`msedge.exe`/`firefox.exe`→Browser；`notepad.exe`/`notepad++.exe`/`code.exe`→TextEditor；其他 Other。进程名大小写不敏感。
- **WinWindows**：`enumerate`（`EnumWindows`；排除不可见、最小化、`WS_EX_TOOLWINDOW`、`DWMWA_CLOAKED` 非 0、无标题、`exclude_pid`、尺寸小于 `min_size`、类名 `Shell_TrayWnd`/`Progman`/`WorkerW`；`office_only` 时只留有对象模型的应用）；`describe`（标题、类名、进程名 `QueryFullProcessImageNameW` 取文件名、pid、`classify_app`）；`frame` 用 `DWMWA_EXTENDED_FRAME_BOUNDS`；`work_area` 用 `MonitorFromWindow`+`GetMonitorInfoW` 的 `rcWork`；`scale_factor` = `GetDpiForWindow / 96`；`foreground`；`state`（`IsIconic`→Minimized、`IsZoomed`→Maximized、不可见→Hidden、窗口矩形覆盖整个显示器→FullScreen）；`set_frame`（`SetWindowPos`，`no_activate`→`SWP_NOACTIVATE`，`keep_z_order`→`SWP_NOZORDER|SWP_NOOWNERZORDER`）；`set_owner`（`SetWindowLongPtrW(GWLP_HWNDPARENT)`）；`show`（`ShowWindow` SW_SHOWNOACTIVATE / SW_HIDE）；`set_topmost`；`bring_to_front`（`SetForegroundWindow`，失败时先 `AllowSetForegroundWindow(ASFW_ANY)`）；`current_pid`。窗口句柄无效时返回 `PlatformError::WindowGone`。
- **WinBackdrop**：用 `window-vibrancy`（先 search 其 `apply_acrylic/apply_blur/apply_mica/clear_*` 实际签名）。`apply` 需要一个实现 `HasWindowHandle` 的对象：自己写一个包装 `struct RawHwndHandle(isize)` 实现 `raw_window_handle::HasWindowHandle`（构造 `Win32WindowHandle::new(NonZeroIsize)`）。先清除全部效果再应用；Mica 失败（Win10）→ 回退 Acrylic；返回实际效果。`prefers_opaque`：读 `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\EnableTransparency` 为 0、`GetSystemMetrics(SM_REMOTESESSION)` 非 0、或 `GetSystemPowerStatus` 的 `SystemStatusFlag & 1`（节电模式）时返回 true。
- **WinInput**：`type_text`：`bring_to_front(target)` 后用 `SendInput` 发送 `KEYEVENTF_UNICODE` 按下/抬起对（代理对要拆成两个 UTF-16 单元，`\n` 发 `VK_RETURN`）；`monitor_user`：安装 `WH_KEYBOARD_LL` 与 `WH_MOUSE_LL` 低级钩子（**必须在一个自有线程上**，该线程运行 `GetMessageW` 循环），过滤掉 `LLKHF_INJECTED` / `LLMHF_INJECTED` 的注入事件，只在前台窗口属于 `target_pid` 时回调 `sink`（鼠标只报点击和滚轮，不报移动）；返回的 `WatchHandle` 在 drop 时 `PostThreadMessageW(WM_QUIT)` 并 join 线程、卸载钩子。`ime_composing`：`ImmGetContext(GetForegroundWindow())` + `ImmGetCompositionStringW(GCS_COMPSTR)` 长度 > 0。
- **WinReader**：用 `uiautomation` crate：`UIAutomation::new()` → `element_from_handle` → 查找支持 `TextPattern` 的后代（先找 Document 控件类型，找不到用窗口本身），`get_document_range().get_text(limit)`；选区 `get_selection()`；失败回退 `ValuePattern`；都没有返回 `Ok(None)`。注意 `uiautomation` 需要 COM 初始化：在调用线程上 `CoInitializeEx(COINIT_MULTITHREADED)` 一次（忽略 RPC_E_CHANGED_MODE）。
- **WinOcr**：`Windows.Media.Ocr.OcrEngine`：`langs` 为空用 `TryCreateFromUserProfileLanguages`，否则对第一个可用语言 `TryCreateFromLanguage(Language::CreateLanguage(tag))`；图片用 `SoftwareBitmap::Create(BitmapPixelFormat::Bgra8, w, h)` 写入像素（RGBA→BGRA 交换）；`RecognizeAsync(&bitmap)?.get()?`（阻塞等待，调用方在非 UI 线程）；每行 `OcrLine.Text` 与其单词包围盒合并出矩形。`languages` 返回 `OcrEngine::AvailableRecognizerLanguages` 的标签。
- **WinCapture**：`GetDC(None)` + `CreateCompatibleDC` + `CreateCompatibleBitmap` + `BitBlt(SRCCOPY)` + `GetDIBits`（32 位自顶向下）→ RGBA；`capture_window` 用窗口的 DWM 边框矩形截取。
- **WinAutostart**：`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 值 `OctoAgent` = `"<exe>" --autostart`（带引号）。
- `Cargo.toml`：本任务允许修改本 crate 的 Cargo.toml 以添加所需的 `windows` feature（包括 `Media_Ocr`、`Graphics_Imaging`、`Globalization`、`Foundation`、`Win32_UI_Input_Ime`、`Win32_System_Registry`、`Win32_System_Power`、`Win32_UI_Input_KeyboardAndMouse` 等）与 `uiautomation`、`window-vibrancy`、`raw-window-handle` 依赖（均用 `workspace = true`）。

## 测试
纯函数 `classify_app`（至少 10 个用例）；Unicode→INPUT 序列转换函数 `unicode_inputs(text) -> Vec<INPUT>` 的数量与代理对拆分（至少 4 个）；RGBA↔BGRA 转换；其余需要桌面环境的功能写 `#[ignore]` 测试（enumerate 非空、foreground 有值、OCR 识别一张现场绘制的含文字位图可跳过）。
