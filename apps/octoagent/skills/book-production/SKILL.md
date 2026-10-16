---
name: book-production
description: 用 Publisher 排一本书：封面、目录、每章另起一页、正文跨页自动排下去、页码从第一章算起、封底。小说、诗集、作品集、手册都适用；写完正文后一次排好，再导出 PDF。
apps: publisher
license: OctoAgent (built-in)
---

# Publisher 排书

## 1. 一次排完整本书
先写好每一章的标题和正文（段落之间换行），然后一次 `publisher.edit`：

{"ops":[{"op":"book","title":"雨夜渡口","subtitle":"一部关于等待的小说","author":"林舟 著","paper":"32k","chapters":[{"title":"第一章　渡轮","text":"第一段……\n第二段……"},{"title":"第二章　灯塔","text":"……"}],"back_cover":"有些人一生都在等一班船。\n这是他们的故事。"}]}

它会做这些事：
- 封面：深色两色渐变（可用 `cover` 换成 `color`、`gradient` 或整页 `picture`，`text_color` 改文字颜色），书名、分隔线、副标题、作者；
- 目录：章名、点线和页码，页码右对齐；章节很多时目录自动占多页；
- 每章另起一页，章名在上，正文在下；一页放不下就自动加页，文字接着排；
- 页码在页脚居中，从第一章算 1；封面、目录、封底不显示页码；
- 封底：简介文字和书名；如果总页数是单数，封底前会加一张空白页，保证封面到封底是双数页。

纸张常用 `32k`（小说）、`a5`、`b5`、`16k`。中文正文默认宋体 10.5 磅、1.5 倍行距、首行缩进两字；英文默认 Georgia 11 磅。可以用 `body_font`、`heading_font`、`body_size_pt`、`margins_pt`（[左, 上, 右, 下]）调整。

## 2. 排完以后
- `publisher.read` 回读全书文字，`publisher.list_shapes {"page":n}` 看某一页的框。
- 改某一章的字：`{"op":"format_text","page":3,"shape":"Chapter 1 Text","text_style":{"line_spacing":1.6}}`（正文框按 `Chapter n Text` 命名，章名框是 `Chapter n Title`）。
- 换页码样式或位置：`{"op":"page_numbers","place":"bottom_right","style":"roman"}`；`place` 可用 bottom_center、bottom_left、bottom_right、top_center、top_left、top_right。
- 导出：`publisher.export {"path":"C:\\…\\雨夜渡口.pdf"}`，再 `publisher.save` 存成 .pub。

## 3. 只要长文排版、不要整本书
`flow_text` 把一段长文放进一个框，放不下就在后面加页、加同样的框并连起来：

{"op":"flow_text","start_page":2,"text":"……很长的正文……","frame_pt":[54,54,312,480],"first_frame_pt":[54,160,312,374],"columns":1,"text_style":{"font":"宋体","size_pt":10.5,"line_spacing":1.5,"first_indent_chars":2}}

## 4. 注意
- 正文里不要手动加空行分段；段落间距由样式决定。
- 首字下沉：`{"op":"format_text","page":3,"shape":"Chapter 1 Text","part":{"paragraphs":[1,1]},"text_style":{"drop_cap_lines":3}}`。
- 排完核对：目录里的页码和正文页脚一致；最后一页正文没有溢出（`publisher.edit` 的返回里每章都有 `page` 和 `shown_as`）。
