---
name: word-long-document
description: Word 长文档排版（论文、报告、书稿）：样式、标题编号、分节与页码、题注与交叉引用、脚注、目录、更新域、保存/导出；以及"把第3段增大一号""把某几个字标红加粗"这类精细格式；打开和保存 RTF/ODT/PDF。用 Word 写 3 页以上的正式文档或改格式时使用。
apps: word, wpswriter
license: OctoAgent (built-in)
---

# Word 长文档与精细格式

先 `document.read {"query":{"query":"summary"}}` 看结构；改格式前用 `paragraphs` 或 `format` 读一遍，段落号以最后一次读到的为准。
schema 里 "More operations" 一项只列了名字、没有字段的操作（define_style、heading_numbering、section_setup、header_footer、page_setup、insert_caption、insert_cross_reference、bookmark、hyperlink、insert_note 等），第一次用前先 `document.capabilities {"op":"<名字>"}` 看字段。
每一步一次 `document.edit`（一个撤销步），`label` 用用户的语言。

## 一、整篇排版的顺序

1. **样式**（先定样式，正文和标题统一跟着变，不要逐段改）：
   ```json
   {"ops":[
    {"op":"define_style","name":"Normal","font":{"east_asian_font":"宋体","latin_font":"Times New Roman","size_name":"小四"},"paragraph":{"line_spacing":1.5,"first_line_indent_chars":2}},
    {"op":"define_style","name":"Heading 1","font":{"font":"黑体","size_name":"三号","bold":true},"paragraph":{"alignment":"center","first_line_indent_chars":0,"space_before_lines":1,"space_after_lines":1,"page_break_before":true}},
    {"op":"define_style","name":"Heading 2","font":{"font":"黑体","size_name":"四号"},"paragraph":{"first_line_indent_chars":0}},
    {"op":"define_style","name":"Caption","font":{"font":"宋体","size_name":"五号"},"paragraph":{"alignment":"center","first_line_indent_chars":0}}
   ],"label":"设置样式"}
   ```
   内置样式用英文名（Normal、Heading 1-9、Title、Caption、TOC 1、Header、Footer），任何语言的 Word 都认。
2. **标题编号**：`{"op":"heading_numbering","preset":"chapter"}`（第1章 / 1.1 / 1.1.1）；`chapter_cn` 是 第一章；`report_cn` 是 一、/（一）/1.；自定义：`"levels":[{"format":"第%1章","numerals":"chinese"},{"format":"%1.%2","numerals":"legal"}]`。标题文字里**不要**再写"第1章"，编号自动生成，目录和交叉引用里都会有。摘要、参考文献这类不编号的标题：之后对它 `{"op":"list_format","target":…}`（不给 numbered）。
3. **正文**：每章一次 `write_text`，追加在文末：`{"op":"write_text","target":{"target":"document"},"at":"end","text":"# 绪论\n## 研究背景\n正文……"}`。`#`…`######` 变成标题 1-6，`- `/`1. ` 变成列表，`> ` 变成引用，`| a | b |` 管道表格变成真正的表格，`**粗体**` 变成粗体。
4. **分节与页码**（封面 | 前言、摘要、目录用罗马页码 | 正文从 1 开始）：
   - 在封面最后一段后、目录所在部分最后一段后各插一个分节符：`{"op":"insert_break","target":{"target":"paragraphs","from":2,"to":2},"kind":"section"}`（书稿章首在奇数页：`"kind":"odd_page"`）。
   - 读 `{"query":"layout"}` 确认节号，然后：
   ```json
   {"op":"section_setup","section":2,"page_number_style":"roman","page_number_start":1}
   {"op":"section_setup","section":3,"page_number_style":"arabic","page_number_start":1}
   {"op":"header_footer","section":2,"link_to_previous":false,"footer":"{page}"}
   {"op":"header_footer","section":3,"link_to_previous":false,"header":"{chapter}","footer":"第 {page} 页 共 {pages} 页"}
   ```
   页眉页脚里 `{page}` `{pages}` `{section}` `{section_pages}` `{chapter}`（当前一级标题）会变成域。首页不同：`section_setup` 的 `different_first_page`，再用 `header_footer` 的 `"which":"first_page"`；奇偶页不同：`odd_even_pages` + `"which":"even_pages"`。
   - 版面：`{"op":"section_setup","paper":"a4","margins_cm":[2.54,3.17,2.54,3.17]}`；书的开本 `"size_cm":[18.5,26]`，装订线 `"gutter_cm":0.5`，双面 `"mirror_margins":true`，分栏 `"columns":2`，封面垂直居中 `"vertical_align":"center"`。
5. **图表与引用**：
   - 表格：`{"op":"insert_table","target":{"target":"paragraphs","from":12,"to":12},"at":"after","rows":[["指标","数值"],["A","1"]]}`。
   - 题注（表在上、图在下，默认如此）：`{"op":"insert_caption","target":{"target":"paragraphs","from":13,"to":13},"label":"表","text":"实验数据"}`，target 是表格里任一段或图片所在段；结果的 `changes` 里给出书签名（tab_1、fig_1…）。按章编号：`"chapter":true`（表 2-1）。
   - 交叉引用：`{"op":"insert_cross_reference","target":{"target":"find","text":"数据见"},"at":"end","bookmark":"tab_1","show":"text"}` → "数据见表 1"；`"show":"page"` 给页码。任意位置可先 `bookmark` 命名再引用；`hyperlink` 做网址或书签链接。
   - 脚注：`{"op":"insert_note","target":{"target":"find","text":"龙山文化"},"text":"见《考古》1990 年第 3 期。"}`；尾注加 `"endnote":true`。
6. **目录**：放在摘要之后、正文第一章之前那一段前面：`{"op":"insert_toc","target":{"target":"paragraphs","from":5,"to":5},"levels":3,"title":"目录"}`。图表目录：`"figures":"图"`。再插一次只会更新已有的目录。
7. **更新域**：大改之后 `{"op":"update_fields"}`（目录页码、题注编号、交叉引用）；保存和导出 PDF 前会自动更新一次。
8. **检查**：`{"query":"layout"}`（节、页码格式、页眉页脚、目录、书签、脚注），`{"query":"styles"}`，`{"query":"paragraphs","from":1,"to":80}`（每段的样式、级别、生成的编号 list）。
9. **保存/导出**：`document.save {"where":"in_place"}`；PDF：`document.save {"where":"pdf","path":"论文.pdf"}`（带标题书签）。

## 二、精细格式

- "把第3段增大一号"：`{"op":"format_text","target":{"target":"paragraphs","from":3,"to":3},"format":{"size_steps":1}}`（每段文字按自己的字号各升一号；`size_delta`:2 是加 2 磅，`size_name`:"四号" 是改成固定字号）。
- "把"重要"两个字标红加粗"：`{"op":"format_text","target":{"target":"text","in":{"target":"document"},"find":{"text":"重要","all":true}},"format":{"color":"red","bold":true}}`；只要第 2 处：`"find":{"text":"重要","occurrence":2}`；限定在第 3 段：`"in":{"target":"paragraphs","from":3,"to":3}`。
- 段内更细：`{"target":"text","in":{"target":"paragraphs","from":3,"to":3},"sentence":2}`（第 2 句），`"word":1`，`"chars":{"start":0,"len":4}`（前 4 个字），表格单元格 `"cell":[2,3]`。
- 字体：`font`（中文字体同时设中西文）、`east_asian_font`、`latin_font`；`underline`：true 或 single/double/thick/dotted/dash/wavy/words，`underline_color`；`strike`、`double_strike`、`superscript`、`subscript`、`caps`、`spacing_pt`（字间距）、`scale_percent`（字符缩放）、`position_pt`（提升/降低）、`emphasis`（着重号 dot）、`highlight`（yellow…）、`shading`。
- 段落：`alignment`（justify 两端对齐，distribute 分散对齐），`first_line_indent_chars`:2（首行缩进 2 字符），`hanging_indent_chars`，`left_indent_chars`，`line_spacing`:1.5 或 `line_spacing_pt`:28 +`line_rule`:"exact"（固定值 28 磅），`space_before_lines`:0.5（段前 0.5 行），`keep_with_next`，`keep_together`，`page_break_before`，`widow_control`，`outline_level`。
- 改完用 `{"query":"format","target":<同一个 target>}` 读回核对：返回每段文字的分段格式（runs）和段落格式。

## 三、打开与保存其他格式

- `document.open {"path":"D:\\资料\\初稿.rtf"}` 打开 docx、doc、rtf、odt、txt、html、pdf（必须在允许的文件夹内）。只看不改：`"read_only":true`。
- 原地保存保持原格式：rtf 还是 rtf，odt 还是 odt。
- PDF 会被 Word 转成可编辑文档；原地保存时先自动备份原 PDF，再重新导出 PDF，结果里有备份路径和提示"版式可能与原文件不同"——要告诉用户。想要 Word 文件：`document.save {"where":"as","path":"初稿.docx"}`。
- Excel 文件（xlsx、xls、csv、ods）同样用 `document.open` 打开，做法见 excel-analysis 技能；PowerPoint 文件的打开在后续版本提供。

## 注意

- 段落号会因插入分节符、表格、目录而变化：每批操作后重新读一次再用新的段落号。
- 不要用空格或空行排版；对齐、缩进、分页都用上面的字段。
- 用户没要求的格式不要改；改格式不要动文字内容。
