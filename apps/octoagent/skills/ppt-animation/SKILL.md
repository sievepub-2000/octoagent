---
name: ppt-animation
description: PowerPoint 的形状、图示、图表、动画与平滑切换：画有质感的形状、连线和整张流程图，做原生图表和 SmartArt，编排进入/强调/退出/路径动画，用 Morph 做平滑过渡。做复杂图形、动态演示时使用。
apps: powerpoint, wpspresentation
license: OctoAgent (built-in)
---

# PPT 图形与动画

所有调用都是 `document.edit` 的 `ops`，一次调用就是用户撤销时的一步。坐标单位是磅（pt），从幻灯片左上角算起；16:9 的页面是 960 × 540。

## 1. 先看清页面
- `document.read {"query":"slide","index":2}` 会返回这一页的 `shapes`（编号 `shape`、`id`、`name`、类型、位置、尺寸、文字）、`animations`（按播放顺序编号）和 `transition`。
- 引用形状时，可以写编号、名字，或者 `{"id": n}`。在同一批操作里先加形状再引用它时，先给它起名字（`name`）。

## 2. 画形状
形状名可以用任何自选图形，例如 `rounded_rectangle`、`oval`、`heart`、`cloud`、`flowchart_decision`、`5_point_star`。`style` 里只写需要改的部分：

{"op":"add_shape","slide":2,"shape":"rounded_rectangle","left_pt":80,"top_pt":140,"width_pt":240,"height_pt":120,"name":"卡片","text":"核心观点","adjustments":[0.2],"style":{"gradient":{"stops":[{"color":"#5B9BD5","position_pct":0},{"color":"#1F4E79","position_pct":100}],"angle_deg":90},"line":"white","line_width_pt":1.5,"shadow":{"blur_pt":8,"offset_y_pt":4,"transparency_pct":60}},"text_frame":{"anchor":"middle","margins_pt":[12,6,12,6]}}

立体按钮：`bevel`（倒角）加 `material`（材质）：

{"op":"format_shape","slide":2,"shape":"卡片","rotation_deg":-3,"style":{"bevel":"circle","bevel_width_pt":6,"material":"plastic","glow":{"color":"orange","radius_pt":6,"transparency_pct":40}}}

移动、缩放、翻转、隐藏、改名、改字、换形状类型，都用 `format_shape`，只写要改的字段：

{"op":"format_shape","slide":2,"shape":{"id":4},"left_pt":520,"width_pt":180,"flip":"horizontal","shape_type":"oval"}

任意轮廓（山、波浪、地图块）用路径画，路径里可以有 M、L、C、Z：

{"op":"add_freeform","slide":3,"path":"M 60 420 C 200 300 360 300 480 420 L 480 500 L 60 500 Z","style":{"fill":"#A9D18E","no_line":true},"name":"山丘"}

## 3. 连线与整张图示
两个形状之间的连接线会粘在形状上，形状移动时线跟着走：

{"op":"add_connector","slide":2,"from":"卡片","to":"结论","kind":"elbow","label":"推出","style":{"arrow_end":"triangle","line":"#404040","line_width_pt":1.5}}

流程图或架构图一次画完：给出节点和连线，按层自动排版；回头的线照常画出，但不影响排版：

{"op":"draw_diagram","slide":4,"direction":"right","name":"审批流程","nodes":[{"key":"a","text":"提交申请"},{"key":"b","text":"主管审批","shape":"flowchart_decision"},{"key":"c","text":"财务复核"},{"key":"d","text":"归档"}],"edges":[{"from":"a","to":"b"},{"from":"b","to":"c","label":"通过"},{"from":"b","to":"a","label":"退回"},{"from":"c","to":"d"}],"style":{"fill":"#DEEBF7","line":"#2E75B6"}}

对齐、分布、组合、合并形状和调整叠放次序：

{"op":"arrange_shapes","slide":4,"shapes":["A","B","C"],"action":"distribute","direction":"horizontal"}

{"op":"arrange_shapes","slide":4,"shapes":["底板","挖空"],"action":"merge","merge":"subtract","name":"镂空"}

## 4. 图表、SmartArt、表格、背景
原生图表：第一行是表头（第一格留空，后面是系列名），之后每行一个类别：

{"op":"add_chart","slide":5,"chart_type":"column","title":"各区销量","data":[["","2025","2026"],["华东",120,150],["华南",90,110],["华北",70,95]],"name":"销量图"}

SmartArt 的条目可以带层级：

{"op":"add_smart_art","slide":6,"layout":"hierarchy","items":["总经理",{"text":"市场部","level":2},{"text":"研发部","level":2},{"text":"测试组","level":3}]}

表格可以指定位置、列宽、合并单元格和单元格底色：

{"op":"insert_table","target":{"target":"slide","index":7},"at":"end","rows":[["地区","Q1","Q2"],["华东","120","150"],["华南","90","110"]],"left_pt":60,"top_pt":140,"width_pt":600,"col_widths_pt":[200,200,200],"merges":[[1,2,1,3]],"cell_fills":[{"row":1,"col":1,"color":"#FFC000"}]}

背景和主题色：

{"op":"set_background","all":true,"gradient":{"stops":[{"color":"#0F2027","position_pct":0},{"color":"#2C5364","position_pct":100}],"angle_deg":90}}

{"op":"apply_design","theme_colors":{"accent1":"#C0392B","accent2":"#2E75B6"},"heading_font":"微软雅黑","body_font":"微软雅黑"}

## 5. 动画
动画分四类：进入（默认）、强调、退出（`"kind":"exit"`）和路径（`path_*` 或 `custom_path`）。`trigger` 决定什么时候开始：单击时（`on_click`，默认）、与上一项同时（`with_previous`）、上一项之后（`after_previous`），或者单击某个形状时（`on_shape_click` 加 `trigger_shape`）。

一个完整的动画序列：

{"op":"add_animation","slide":2,"shape":"卡片","effect":"fly_in","direction":"left","duration_s":0.6}

{"op":"add_animation","slide":2,"shape":"卡片","effect":"wipe","by":"paragraph","trigger":"after_previous"}

{"op":"add_animation","slide":2,"shape":"徽章","effect":"spin","amount":360,"trigger":"with_previous","duration_s":1.2}

{"op":"add_animation","slide":2,"shape":"徽章","effect":"pulse","trigger":"after_previous","repeat":2}

{"op":"add_animation","slide":2,"shape":"火箭","effect":"custom_path","path_pt":[[0,0],[200,-120],[420,-60]],"duration_s":2}

{"op":"add_animation","slide":2,"shape":"提示","effect":"fade","kind":"exit","trigger":"after_previous"}

点击问题时显示答案：

{"op":"add_animation","slide":3,"shape":"答案","effect":"appear","trigger":"on_shape_click","trigger_shape":"问题"}

图表整体出现（PowerPoint 不允许程序把图表设成按系列或类别逐个出现；需要逐个出现时，把每个系列做成一张图表，再依次加动画）：

{"op":"add_animation","slide":5,"shape":"销量图","effect":"wipe","direction":"down"}

调整顺序、删除某一项（编号按幻灯片回读里 `animations` 的顺序）：

{"op":"move_animation","slide":2,"from":5,"to":1}

{"op":"clear_animations","slide":2,"index":3}

常用效果：`appear`、`fade`、`fly_in`、`float_in`、`wipe`、`zoom`、`split`、`wheel`、`grow_turn`、`bounce`（进入/退出）；`pulse`、`spin`、`grow_shrink`、`teeter`、`transparency`、`color_pulse`（强调）；`path_circle`、`path_down`、`path_arc_up`、`path_zigzag`（路径）。其余效果用 `document.capabilities {"op":"add_animation"}` 查。

## 6. 平滑切换（Morph）
`morph_to` 会复制当前页，在副本上改形状（移动、缩放、换色、换字、删除），再给副本设置平滑切换。放映时，形状会从原来的样子滑到新的样子：

{"op":"morph_to","slide":2,"changes":[{"shape":"卡片","left_pt":560,"width_pt":320,"style":{"fill":"#2E75B6"}},{"shape":"徽章","delete":true}],"duration_s":1.5}

也可以给已有的两页之间设置平滑切换（两页里同名的形状会配对）：

{"op":"set_transition","slide":4,"effect":"morph","duration_s":1.2}

全篇统一一种切换：

{"op":"set_transition","all":true,"effect":"fade","duration_s":0.7}

## 7. 克制
- 一页最多用 3 到 4 个动画，同一页里同类元素用同一种效果。
- 强调效果只用在一个关键数字或结论上。
- 全篇切换保持统一；平滑切换只在讲同一组形状变化时使用。
- 做完后用 `document.read` 回读这一页，核对形状、动画顺序和切换是否和计划一致。
