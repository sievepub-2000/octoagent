---
name: excel-analysis
description: Excel 数据分析与报表：描述统计（均值、中位数、标准差、分位数、频数分布）、饼图/条形图/折线图/组合图与次坐标轴、数据透视表、排序筛选、数据验证、名称、条件格式、动态数组公式；"把B3里的'合计'两个字加粗标红"这类单元格内精细格式；不开 VBA 时用 script.run 和 office.invoke 做脚本；打开和保存 xlsx/xls/csv/ods。用 Excel 做统计、图表或改表格格式时使用。
apps: excel, wpssheets
license: OctoAgent (built-in)
---

# Excel 统计、图表、透视表与精细格式

先 `document.read {"query":{"query":"summary"}}` 看有哪些表、第一张表的内容；要看图表、透视表、表格、名称、数据验证和条件格式，读 `{"query":{"query":"sheets"}}`。
schema 里 "More operations" 一项只列名字、没有字段的操作（format_chart、format_series、data_validation、auto_filter、conditional_format、create_table、freeze_panes、rename_sheet、delete_sheet、find_replace、define_name、delete_name、run_macro、add_macro_module），第一次用前先 `document.capabilities {"op":"<名字>"}` 看字段。
每一步一次 `document.edit`（一个撤销步），`label` 用用户的语言。地址用 A1 写法；不写 `sheet` 就是当前工作表，别的表写 `"sheet":"数据"` 或 `"数据!B2:B101"`。

## 一、数据与公式

- 写一整块：`{"op":"write_range","top_left":"A1","values":[["月份","销售额","成本"],["1月",120,80],["2月",135,90]]}`（一次写完，不要逐格写；`"=…"` 字符串是公式，null 清空）。
- 公式（英文函数名、逗号分隔）：`{"op":"set_formula","address":"D2","formula":"=B2-C2","fill_to":"D2:D13"}`（向下填充，引用自动调整；不该动的引用写 `$`）。
- 动态数组会自动溢出：`{"op":"set_formula","address":"F2","formula":"=SORT(UNIQUE(A2:A200))"}`；`FILTER`、`SEQUENCE`、`SORTBY` 同理。结果出现 `#SPILL!` 说明下方单元格不空，先清空。旧式数组公式：`"array":true` 加 `fill_to` 指定整块。
- 读回核对：`{"query":"range","address":"F1:G12"}`（数值），`"values":"formula"`（公式），`"values":"text"`（显示的文本，如 12.5%）。

## 二、描述统计

一次写出整块**活公式**（数据改了结果跟着变）：
```json
{"op":"statistics","source":"B1:C101","dest":"F1","measures":["count","mean","median","stdev","min","max","q1","q3"],"percentiles":[0.1,0.9],"bins":[60,70,80,90,100]}
```
- `source` 第一行是表头（列名成为结果的列标题）；每列一组结果；不写 `measures` 时默认 计数、求和、平均值、中位数、标准差、最小值、最大值、Q1、Q3。还有 mode、stdev_p、var、var_p、range、iqr、skew、kurt、cv（变异系数）。
- `bins` 是各组上限（升序），结果下方多出频数表（COUNTIFS），最后一行是"大于最后上限"；用它画直方图：对频数表做 `create_chart` 柱形图（`"chart_type":"column"`，`gap_width` 设小）。
- 结果在 `changes` 里给出区域；用 `{"query":"range","address":"F1:H12"}` 读出数值再向用户汇报。
- 单个统计也可以直接 `set_formula`：`=AVERAGEIFS(C:C,A:A,"华东")`、`=CORREL(B2:B101,C2:C101)`、`=FORECAST.LINEAR(13,B2:B13,A2:A13)`。

## 三、图表

`create_chart` 的结果 `changes` 里有图表名（`{"sheet":"数据","chart":"占比"}`），之后 `format_chart`、`format_series` 用这个名字；最好自己起名 `"name":"…"`。

- **饼图 + 百分比标签**：
  ```json
  {"ops":[
   {"op":"create_chart","source":"A1:B6","chart_type":"pie","title":"各地区销售占比","name":"占比","anchor":"E2"},
   {"op":"format_chart","chart":"占比","labels":{"percent":true,"category":true,"number_format":"0.0%","position":"best_fit"},"legend":"none"}
  ],"label":"饼图"}
  ```
  圆环图 `doughnut`（`hole_size` 10-90），分离饼图 `pie_exploded`，复合饼图 `pie_of_pie` / `bar_of_pie`，三维饼图 `pie_3d`。百分比标签只有饼图和圆环图有。
- **条形图**（横向）：`{"op":"create_chart","source":"A1:C6","chart_type":"bar","title":"各产品销量","name":"销量"}`；纵向柱形图 `column`；堆积 `stacked_column` / `stacked_bar`，百分比堆积 `stacked_column_100`。系列在行里时 `"plot_by":"rows"`。
- **折线图带数据点**：`{"op":"create_chart","source":"A1:B13","chart_type":"line_markers","title":"月度趋势","name":"趋势"}`；平滑线：`{"op":"format_series","chart":"趋势","series":1,"smooth":true,"marker":"circle","line_width_pt":2.25}`。
- **组合图：柱形 + 次坐标轴折线**：
  ```json
  {"op":"create_chart","chart_type":"combo","name":"销售与增长","anchor":"E2","series":[
    {"name":"销售额","values":"B2:B13","x_values":"A2:A13","chart_type":"column"},
    {"name":"增长率","values":"C2:C13","x_values":"A2:A13","chart_type":"line_markers","axis":"secondary"}]}
  ```
  再设坐标轴：`{"op":"format_chart","chart":"销售与增长","y_title":"万元","x_title":"月份"}`，`{"op":"format_chart","chart":"销售与增长","axis":"secondary","y_number_format":"0%","y_min":0}`。
- 散点图 `scatter`（`x_values` 是横坐标），面积图 `area`，雷达图 `radar`，气泡图 `bubble`。中文名也可以：饼图、柱状图、条形图、折线图、带数据标记的折线图、圆环图、散点图、组合图。
- 其他格式（`format_chart`）：`legend`（right/bottom/top/left/none）、`gridlines`、`y_max`、`y_major_unit`、`y_log`、`gap_width`（0-500）、`overlap`（-100..100）、`style`、`title_font`（`{"bold":true,"size":14}`）、移动缩放 `left_pt/top_pt/width_pt/height_pt`。
- 系列（`format_series`，series 用序号或名字）：`color`、`line_color`、`point_colors`（饼图每块的颜色）、`labels`、`axis`、`chart_type`、趋势线 `"trendline":{"kind":"linear","show_r2":true,"show_equation":true}`（polynomial 加 `order`，moving_average 加 `period`）。
- 单独一张图表工作表：`"new_sheet":"销售图表"`。
- 画完读 `{"query":"sheets"}` 核对：每个图表的类型、标题、各系列的名称、类型和坐标轴（primary/secondary）。

## 四、数据透视表

1. 先建目标表：`{"op":"add_sheet","name":"透视"}`。
2. 再建透视表（字段名必须和源数据第一行的列名一致）：
   ```json
   {"op":"create_pivot","source":"A1:E500","source_sheet":"数据","dest_sheet":"透视","rows":["地区"],"columns":["季度"],"filters":["产品"],
    "values":[{"field":"金额","aggregate":"sum","caption":"销售额","number_format":"#,##0"},
              {"field":"金额","show_as":"percent_of_total","caption":"占比","number_format":"0.0%"},
              {"field":"订单号","aggregate":"count","caption":"订单数"}],
    "name":"地区汇总","chart":"column"}
   ```
   - `aggregate`：sum、count、average、max、min、count_nums、stdev、stdev_p、var、var_p、product（透视表没有中位数，中位数用 `statistics` 或 `=MEDIAN(IF(...))`）。
   - `show_as`：percent_of_total、percent_of_row、percent_of_column、running_total、rank_desc、rank_asc、index。
   - 按日期分组：`"group":[{"field":"日期","by":["years","quarters","months"]}]`（字段要先放在 rows）；按数值分段：`{"field":"年龄","step":10}`。
   - 计算字段：`"calculated":[{"name":"利润率","formula":"=利润/销售额"}]`，再把它放进 values。
   - `chart` 给出透视图的类型。
3. 读 `{"query":"sheets"}` 核对透视表的行、列、筛选和值字段。

## 五、整理数据

- 多键排序：`{"op":"sort","address":"A1:E500","keys":[{"column":1},{"column":5,"descending":true}]}`（含表头）。
- 筛选：`{"op":"auto_filter","address":"A1:E500","field":2,"filter":"values","values":["华东","华南"]}`；前 10 名 `"filter":"top","count":10`；高于平均 `above_average`；区间 `"filter":"between","min":60,"max":90`；包含文字 `"filter":"contains","text":"北京"`；`"on":false` 取消筛选。
- 下拉列表：`{"op":"data_validation","address":"C2:C200","kind":"list","values":["是","否"],"error_message":"请从列表中选择"}`；整数范围：`{"kind":"whole","operator":"between","formula1":"1","formula2":"100"}`；日期：`{"kind":"date","operator":"greater_equal","formula1":"=DATE(2026,1,1)"}`；自定义：`{"kind":"custom","formula1":"=COUNTIF($A:$A,A2)=1"}`；输入提示 `input_title` / `input_message`；`"kind":"any"` 去掉验证。
- 名称：`{"op":"define_name","name":"销售额","refers_to":"数据!C2:C101"}`，之后公式里写 `=SUM(销售额)`；删除 `delete_name`。
- 条件格式：`{"op":"conditional_format","address":"C2:C200","rule":"<0"}`（默认浅红底深红字）；公式规则按区域左上角单元格写：`"rule":"=$D2>$C2"`；数据条 `"kind":"data_bar","colors":["#5B9BD5"]`；色阶 `"kind":"color_scale","colors":["#F8696B","#FFEB84","#63BE7B"]`；图标集 `"kind":"icon_set","icons":"3_arrows"`；重复值 `"kind":"duplicates"`；前 N 名 `"kind":"top","count":5`；包含文字 `"kind":"text_contains","text":"逾期"`。自定义外观：`fill`、`font_color`、`bold`。
- 冻结首行首列：`{"op":"freeze_panes","cell":"B2"}`（不会移动用户的选择）。
- 变成真正的表格：`{"op":"create_table","address":"A1:E500","name":"销售表","style":"TableStyleMedium2"}`。

## 六、精细格式

- **单元格里的一部分文字**——"把 B3 里的'合计'两个字加粗标红"：
  ```json
  {"op":"format_text","target":{"target":"text","in":{"target":"range","address":"B3"},"find":{"text":"合计"}},"format":{"bold":true,"color":"red"}}
  ```
  前 2 个字：`"chars":{"start":0,"len":2}`；单元格里的第 2 行（Alt+Enter 换行）：`"paragraph":2`；区域里每处都改：`"find":{"text":"合计","all":true}`，`"in":{"target":"range","address":"A1:D20"}`；第 2 处：`"occurrence":2`；在区域里指定单元格：`"cell":[3,2]`（第 3 行第 2 列）。只有手写的文字能改一部分；公式或数字的结果只能整格改（range 目标）。
- 整格字体：`{"op":"format_text","target":{"target":"range","address":"A1:D1"},"format":{"font":"微软雅黑","size_name":"小四","bold":true}}`；"增大一号"：`"size_steps":1`（每格按自己的字号升一号）；`strike`、`superscript`、`subscript`、`underline`（single / double）、`color`。
- 单元格格式（`format_cells`）：
  ```json
  {"op":"format_cells","address":"A1:E20","format":{"number_format":"#,##0.00","h_align":"center","v_align":"center","wrap":true,
   "borders":[{"edge":"outline","weight":"medium"},{"edge":"inside_horizontal","style":"dot","color":"gray"}],
   "fill":"#DDEBF7","row_height_pt":20,"column_width_chars":14}}
  ```
  数字格式：`"0.0%"`、`"#,##0"`、`"yyyy-mm-dd"`、`"[$¥-804]#,##0.00"`；合并 `"merge":true`（只保留左上角的值）/ 取消 `false`；缩进 `indent`；自动列宽 `"autofit":true`、自动行高 `"autofit_rows":true`；渐变填充 `"gradient":["#FFFFFF","#5B9BD5"]`；文字角度 `orientation_deg`。
- 改完读回核对：`{"query":"format","target":{"target":"range","address":"B3"}}`——每格的字体、填充、数字格式、对齐；一格里混合格式时给出 `runs`（每段文字及其字体）。

## 七、脚本：什么时候用哪一种

1. **首选 document.edit**：上面的操作都可撤销，参数先检查再执行。
2. **重复很多次的同类修改**（每张表、每个分组、每一行）：用 `script.run` 循环调用 document.edit，中间数据不进对话：
   ```json
   {"code":"const r = oa.call('document.read', {query: {query: 'sheets'}}); for (const s of r.data.sheets) oa.call('document.edit', {label: '合计', ops: [{op: 'set_formula', sheet: s.name, address: 'E2', formula: '=SUM(B2:D2)', fill_to: 'E2:E50'}]}); print(r.data.sheets.length);"}
   ```
   需要在代码里算的值：先读 `range`，在 JS 里计算，再一次 `write_range` 写回。
3. **document.edit 没有的单个对象模型属性**：先 `office.describe` 查成员，再 `office.invoke`（每次都要用户确认）：`{"path":"Worksheets(\"数据\").ChartObjects(\"销售\").Chart","member":"ChartStyle","kind":"put","args":[209]}`。
4. **VBA 宏**：只有 `{"query":"sheets"}` 返回 `"vba_access": true`（用户自己在信任中心开了"信任对 VBA 工程对象模型的访问"）时才用 `add_macro_module` + `run_macro`。这台电脑上通常是关着的：`add_macro_module` 会被拒绝、什么都不改——这时改用 2、3，**不要**让用户为此改安全设置，也不要自己去改。含宏的工作簿保存为 .xlsm（原地保存 .xlsx 时会自动另存为同名 .xlsm 并提示）。
   Office Scripts 和 Excel 里的 Python 无法从这里自动化。

## 八、打开与保存

- `document.open {"path":"D:\\报表\\销售.xlsx"}` 打开 xlsx、xlsm、xls、xlsb、csv、ods（必须在允许的文件夹内；只看：`"read_only":true`）。CSV 按系统的分隔符读，UTF-8 中文不会乱码。
- 原地保存 `document.save {"where":"in_place"}` 保持原格式：ods 还是 OpenDocument，csv 还是 csv（结果里会提示：CSV 只保存当前工作表的值，格式、公式、图表、其他工作表都不在里面——要告诉用户，需要时另存 xlsx：`document.save {"where":"as","path":"销售.xlsx"}`）。
- 导出 PDF：`document.save {"where":"pdf","path":"销售报表.pdf"}`。

## 注意

- 写数据用 write_range 整块写，不要逐格写；读数据用 range 整块读。
- 图表、透视表引用的列名、图表名以最后一次 `sheets` 读到的为准。
- 用户没要求的格式不要改；改格式不要动数据。
