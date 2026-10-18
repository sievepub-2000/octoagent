# ADR-0003：Windows 上默认使用 Slint software 渲染器

- 状态：已采纳（2026-09-12，依据 M0 技术验证，附录 F）
- 相关：§6.11.13 `advanced.renderer`、§17 性能预算

## 背景
设计初稿默认使用 femtovg（OpenGL）。M0 实测（Win10 LTSC 2021、Intel HD 4000）发现：
1. femtovg 在无边框、透明的 winit 窗口上内容整体下移约 30 px（标题栏高度）、底部被裁；去掉 `WS_CAPTION` 能修正，但 winit 在窗口激活时会重新写回样式。
2. 同样界面下 femtovg 可见工作集 42.6 MB（私有 35 MB），software 仅 19.8 MB（私有 5 MB）。
3. 吸附跟随延迟 software 更低（p95 1.8 ms vs 3.5 ms）。

面板尺寸小（约 400×720 逻辑像素），Slint software 渲染器支持局部重绘，文字输出与动画的 CPU 开销可以接受；而且不依赖显卡驱动，远程桌面、虚拟机里表现一致。

## 决策
- 工作区的 Slint 同时编译 `renderer-software` 与 `renderer-femtovg`；程序启动时按 `advanced.renderer` 用 `slint::BackendSelector` 选择：`auto` → software；`opengl` → femtovg（实验，标注"可能出现显示错位"）；`software` → software。
- 背景效果（acrylic / blur / mica）与渲染器无关，由平台层在窗口句柄就绪后设置；Windows 10 用圆角窗口区域裁剪背景效果。
- 性能预算中"UI 线程单次任务 ≤ 8 ms"对 software 渲染器同样适用；流式输出时按帧合并刷新（§4.6）。

## 后果
- 正面：内存减半，无 GL 驱动兼容问题，布局正确。
- 负面：大面积动画（如全屏模糊过渡）不适合；界面动效需保持克制（本来就是设计要求 §6.1）。若将来面板尺寸大幅增加，再评估 skia 渲染器。

## 修订（2026-10-18，0.1.22 界面优化 S1）
- `auto` 改为混合选择：远程桌面会话（`SM_REMOTESESSION`）或探测不到真实 OpenGL 3 驱动（无法建立上下文、`GDI Generic` 软件驱动、版本低于 3.0）时用 software；其余情况用 femtovg。femtovg 启动失败时自动退回 software。
- `software`、`opengl` 两个强制选项和 `--renderer` 参数不变。
- 关于页的构建信息行显示本次实际使用的渲染器和原因，方便排查。
- 卡片、菜单和对话框的阴影不再用 `drop-shadow-blur` 实时模糊，改为预先画好的九宫格图片 `crates/oa-ui/ui/images/shadow.png`（由 `tools/ui/make_shadow.py` 生成），两种渲染器下开销都很低；图标悬停阴影去掉，悬停时仍会提亮。
- 待设备验证：M0 记录的 femtovg 内容下移约 30 px 问题在 Slint 1.17 上是否仍存在，以及 femtovg 的内存与空闲 CPU。若下移仍在，`auto` 退回 software（只需改 `auto_renderer`）。

## 再次修订（2026-10-18，设备实测后）
- 4 号机（AMD Radeon 890M，OpenGL 4.6）上同一空闲状态实测：femtovg 875 ms CPU/分钟、工作集 118 MB、私有 226 MB、22 个线程；software 328 ms CPU/分钟、工作集 46 MB、私有 18 MB、17 个线程。
- 因此 `auto` 改回 software；femtovg 只在用户选择 `opengl` 时使用。上面的 OpenGL 探测不再在启动时运行，`oa_platform_windows::gpu` 保留供以后诊断使用。阴影图片的改动保留。
