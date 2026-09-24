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
