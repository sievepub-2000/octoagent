---
name: poster-design
description: 用 Publisher 做海报：折纸风格、电影海报、展览和活动海报。从页面尺寸、背景、主视觉、标题字到信息区，一次 publisher.edit 画完，用户在 Publisher 窗口里看着它成形。做海报、宣传单、封面时使用。
apps: publisher
license: OctoAgent (built-in)
---

# Publisher 海报

所有修改都写在一次 `publisher.edit` 的 `ops` 里，用户撤销时是一步；中间有一项失败，整次调用会全部撤回，并指出是第几项出错。单位是磅（pt），从页面左上角算起；A3 竖版是 842 × 1191，A4 是 595 × 842。

## 1. 先定版面
- 没有打开的出版物时先 `publisher.new`。
- 尺寸：`{"op":"page_setup","paper":"a3"}`；电影海报常用 27 × 40 英寸的比例，可以写 `{"op":"page_setup","width_pt":720,"height_pt":1066}`。
- 版面从上到下分三块：主视觉（约占一半）、标题、信息区。四周留 40 到 60 磅的边。

## 2. 背景
Publisher 的渐变只有两种颜色，方向用 `angle_deg`（0 从左到右，90 从上到下，45 和 135 是斜向）：

{"op":"background","pages":[1],"gradient":{"stops":[{"color":"#FBF7EF","position_pct":0},{"color":"#EADFCB","position_pct":100}],"angle_deg":90}}

整张图片做背景时，用 `picture` 给出宽和高，图片会等比放大并裁掉多余部分铺满，再放到最底层：

{"op":"picture","page":1,"path":"C:\\图片\\夜空.png","left_pt":0,"top_pt":0,"width_pt":720,"height_pt":1066,"name":"背景图"}

{"op":"format_shape","page":1,"shape":"背景图","z_order":"back"}

主视觉图片可以先用 `image.generate` 生成，再用 `picture` 放进来。

## 3. 折纸风格
折纸感来自三点：每一面是一个三角或四边形；相邻两面一亮一暗；每面带一点柔和的投影。用 `add_freeform` 的 `points_pt` 画每一面：

{"op":"add_freeform","page":1,"name":"左翼","points_pt":[[421,470],[235,260],[392,545]],"style":{"gradient":{"stops":[{"color":"#F5B7B1","position_pct":0},{"color":"#E74C3C","position_pct":100}],"angle_deg":45},"no_line":true,"shadow":{"blur_pt":10,"offset_x_pt":4,"offset_y_pt":6,"transparency_pct":70,"color":"#5D4037"}}}

{"op":"add_freeform","page":1,"name":"右翼","points_pt":[[421,470],[625,245],[455,545]],"style":{"gradient":{"stops":[{"color":"#C0392B","position_pct":0},{"color":"#7B241C","position_pct":100}],"angle_deg":135},"no_line":true,"shadow":{"blur_pt":10,"offset_x_pt":4,"offset_y_pt":6,"transparency_pct":70}}}

一只纸鹤大约要 6 面：两翼、身体（菱形）、脖子、头、尾。角落可以放几个旋转的菱形色块做点缀：

{"op":"add_shape","page":1,"shape":"diamond","left_pt":-60,"top_pt":-60,"width_pt":260,"height_pt":260,"style":{"gradient":{"stops":[{"color":"#F9E79F","position_pct":0},{"color":"#F5B041","position_pct":100}],"angle_deg":45},"no_line":true}}

## 4. 电影海报
- 天空、城市剪影这类轮廓用 `add_freeform` 的 `path`（M、L、C、Z），填深色、不要边线。
- 片名要大（120 到 160 磅），用粗黑体，加发光让它从背景里跳出来；投影加在文本框上（文本框不填充时，投影落在文字上）：

{"op":"add_text_box","page":1,"text":"夜  航","left_pt":40,"top_pt":90,"width_pt":640,"height_pt":190,"name":"片名","style":{"no_fill":true,"shadow":{"blur_pt":12,"offset_y_pt":6,"transparency_pct":40}},"text_style":{"font":"黑体","size_pt":150,"bold":true,"color":"white","align":"center","glow":{"color":"#FF9F43","radius_pt":12,"transparency_pct":40}}}

- 底部演职员表：小字号（11 到 13 磅）、浅灰、加宽字距（`tracking` 1.2，1 是正常）、居中，两三行。
- 上映日期单独一行，用强调色；一行里换颜色用 `format_text` 的 `part`：

{"op":"format_text","page":1,"shape":"上映","part":{"chars":[1,5]},"text_style":{"color":"white"}}

## 5. 标题和文字
- `text_style` 只写要改的：`font`、`size_pt`、`bold`、`color`、`align`、`tracking`、`line_spacing`、`glow`、`outline`、`caps`。
- 只改一部分文字：`part` 写 `paragraphs`（[起, 止]）、`chars`（[起, 个数]）或 `find`（加 `"all":true` 改全部）。
- 艺术字：`{"op":"word_art","page":1,"text":"Fold the World","preset":2,"font":"Georgia","size_pt":28,"left_pt":560,"top_pt":60,"style":{"fill":"#2E86C1"},"rotation_deg":8}`，`preset` 是 Publisher 艺术字库里的 0 到 29 号样式。

## 6. 克制
- 全篇最多三种颜色加黑白；强调色只用在一两个地方。
- 字体最多两种：标题一种、正文一种。
- 做完用 `publisher.list_shapes` 核对每个形状的位置和大小，没有超出页面、没有互相压住文字；需要时用 `publisher.export` 导出 PDF 给用户。
