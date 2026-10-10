//! Closed vocabularies of the edit operations (D5): chart types, legend placements, pivot
//! aggregates, animation effects and triggers, slide transitions.
//!
//! These used to be free strings the drivers matched by hand, so the model only learned a valid
//! value from a failed call. As [`crate::lenient_enum!`] types they appear as `enum` lists in the
//! schema, and every string accepted before (`"Bar "`, `"饼图"`, `"fly in"`) still parses to the
//! same value. The object-model constants stay in the drivers: the names are the shared contract,
//! the numbers belong to each program.

crate::lenient_enum! {
    /// Excel chart type (`CreateChart` / `FormatChart` / `FormatSeries`).
    pub enum ChartType {
        /// Clustered columns (vertical bars).
        Column = "column" ["bar chart", "columns", "clustered column", "柱形图", "柱状图", "簇状柱形图"],
        /// Stacked columns.
        StackedColumn = "stacked_column" ["column stacked", "堆积柱形图"],
        /// 100% stacked columns (shares of each category).
        StackedColumn100 = "stacked_column_100" ["column stacked 100", "100% stacked column", "percent stacked column", "百分比堆积柱形图"],
        /// 3-D clustered columns.
        Column3d = "column_3d" ["3d column", "三维柱形图", "三维簇状柱形图"],
        /// Clustered horizontal bars.
        Bar = "bar" ["bars", "clustered bar", "条形图", "簇状条形图"],
        /// Stacked horizontal bars.
        StackedBar = "stacked_bar" ["bar stacked", "堆积条形图"],
        /// 100% stacked horizontal bars.
        StackedBar100 = "stacked_bar_100" ["bar stacked 100", "100% stacked bar", "percent stacked bar", "百分比堆积条形图"],
        /// Line.
        Line = "line" ["折线图"],
        /// Line with markers.
        LineMarkers = "line_markers" ["line with markers", "带数据标记的折线图"],
        /// Stacked line.
        StackedLine = "stacked_line" ["line stacked", "堆积折线图"],
        /// 100% stacked line.
        StackedLine100 = "stacked_line_100" ["line stacked 100", "百分比堆积折线图"],
        /// Pie.
        Pie = "pie" ["饼图"],
        /// Exploded pie (slices pulled apart).
        PieExploded = "pie_exploded" ["exploded pie", "分离型饼图"],
        /// Pie of pie (small slices in a second pie).
        PieOfPie = "pie_of_pie" ["复合饼图", "子母饼图"],
        /// Bar of pie (small slices in a stacked bar).
        BarOfPie = "bar_of_pie" ["复合条饼图"],
        /// 3-D pie.
        Pie3d = "pie_3d" ["3d pie", "三维饼图"],
        /// Doughnut.
        Doughnut = "doughnut" ["donut", "圆环图", "环形图"],
        /// Exploded doughnut.
        DoughnutExploded = "doughnut_exploded" ["exploded doughnut", "分离型圆环图"],
        /// XY scatter (markers only).
        Scatter = "scatter" ["xy", "xy scatter", "散点图"],
        /// Scatter with straight lines and markers.
        ScatterLines = "scatter_lines" ["xy lines", "带直线和数据标记的散点图"],
        /// Scatter with straight lines, no markers.
        ScatterLinesNoMarkers = "scatter_lines_no_markers" ["带直线的散点图"],
        /// Scatter with smooth lines and markers.
        ScatterSmooth = "scatter_smooth" ["带平滑线和数据标记的散点图"],
        /// Scatter with smooth lines, no markers.
        ScatterSmoothNoMarkers = "scatter_smooth_no_markers" ["带平滑线的散点图"],
        /// Area.
        Area = "area" ["面积图"],
        /// Stacked area.
        StackedArea = "stacked_area" ["area stacked", "堆积面积图"],
        /// 100% stacked area.
        StackedArea100 = "stacked_area_100" ["area stacked 100", "百分比堆积面积图"],
        /// Radar.
        Radar = "radar" ["雷达图"],
        /// Radar with markers.
        RadarMarkers = "radar_markers" ["带数据标记的雷达图"],
        /// Filled radar.
        RadarFilled = "radar_filled" ["filled radar", "填充雷达图"],
        /// Bubble (x, y and size).
        Bubble = "bubble" ["气泡图"],
        /// Combination: every series gives its own chart_type (e.g. columns + a line).
        Combo = "combo" ["combination", "组合图"],
    }
}

impl ChartType {
    /// Pie-like charts: one series, no axes, percentages make sense.
    pub fn is_pie(self) -> bool {
        matches!(
            self,
            ChartType::Pie
                | ChartType::PieExploded
                | ChartType::PieOfPie
                | ChartType::BarOfPie
                | ChartType::Pie3d
                | ChartType::Doughnut
                | ChartType::DoughnutExploded
        )
    }

    /// Charts that draw lines through their points (markers, smoothing and trendlines apply).
    pub fn has_lines(self) -> bool {
        matches!(
            self,
            ChartType::Line
                | ChartType::LineMarkers
                | ChartType::StackedLine
                | ChartType::StackedLine100
                | ChartType::ScatterLines
                | ChartType::ScatterLinesNoMarkers
                | ChartType::ScatterSmooth
                | ChartType::ScatterSmoothNoMarkers
                | ChartType::Radar
                | ChartType::RadarMarkers
        )
    }
}

crate::lenient_enum! {
    /// Whether a chart's series run along the rows or the columns of its source.
    pub enum PlotBy {
        /// Each row is a series.
        Rows = "rows" ["row", "按行"],
        /// Each column is a series (Excel's usual choice for a tall table).
        Columns = "columns" ["column", "cols", "按列"],
    }
}

crate::lenient_enum! {
    /// Which value axis a series is plotted on.
    pub enum AxisGroup {
        /// The main (left) value axis.
        Primary = "primary" ["main", "主坐标轴", "主轴"],
        /// The secondary (right) value axis: a rate next to amounts.
        Secondary = "secondary" ["second", "次坐标轴", "次轴"],
    }
}

crate::lenient_enum! {
    /// Where data labels sit.
    pub enum LabelPosition {
        /// Excel picks (pie charts).
        BestFit = "best_fit" ["best", "auto", "最佳位置"],
        /// Outside the end of the bar or slice.
        OutsideEnd = "outside_end" ["outside", "数据标签外"],
        /// Inside the end.
        InsideEnd = "inside_end" ["inside", "数据标签内"],
        /// Inside, at the base.
        InsideBase = "inside_base" ["base", "轴内侧"],
        /// Centred.
        Center = "center" ["centre", "middle", "居中"],
        /// Above the point (lines).
        Above = "above" ["top", "上方"],
        /// Below the point.
        Below = "below" ["bottom", "下方"],
        /// Left of the point.
        Left = "left" ["靠左"],
        /// Right of the point.
        Right = "right" ["靠右"],
    }
}

crate::lenient_enum! {
    /// Marker drawn at each point of a line or scatter series.
    pub enum MarkerStyle {
        /// No markers.
        None = "none" ["无"],
        /// Excel's choice.
        Auto = "auto" ["automatic", "自动"],
        Circle = "circle" ["round", "圆形"],
        Square = "square" ["方形"],
        Triangle = "triangle" ["三角形"],
        Diamond = "diamond" ["菱形"],
        X = "x" ["cross", "叉形"],
        Plus = "plus" ["加号"],
        Star = "star" ["星形"],
        Dash = "dash" ["短划线"],
        Dot = "dot" ["圆点"],
    }
}

crate::lenient_enum! {
    /// Kind of a trendline.
    pub enum TrendlineKind {
        Linear = "linear" ["线性"],
        Exponential = "exponential" ["exp", "指数"],
        Logarithmic = "logarithmic" ["log", "对数"],
        /// Polynomial of `order` 2-6.
        Polynomial = "polynomial" ["poly", "多项式"],
        Power = "power" ["幂"],
        /// Moving average over `period` points.
        MovingAverage = "moving_average" ["moving avg", "ma", "移动平均"],
    }
}

crate::lenient_enum! {
    /// How a pivot value field is shown besides its plain value.
    pub enum ShowAs {
        /// The value itself.
        Normal = "normal" ["none", "无计算"],
        /// Share of the grand total.
        PercentOfTotal = "percent_of_total" ["% of total", "of total", "总计的百分比", "占比"],
        /// Share of its row's total.
        PercentOfRow = "percent_of_row" ["% of row", "行汇总的百分比"],
        /// Share of its column's total.
        PercentOfColumn = "percent_of_column" ["% of column", "列汇总的百分比"],
        /// Running total along the first row field.
        RunningTotal = "running_total" ["cumulative", "累计"],
        /// Rank, smallest first, within the first row field.
        RankAsc = "rank_asc" ["rank ascending", "升序排列"],
        /// Rank, largest first, within the first row field.
        RankDesc = "rank_desc" ["rank", "rank descending", "降序排列", "排名"],
        /// Excel's index ((cell × grand total) / (row total × column total)).
        Index = "index" ["指数"],
    }
}

crate::lenient_enum! {
    /// Date part a pivot field is grouped by.
    pub enum GroupBy {
        Days = "days" ["day", "日"],
        Months = "months" ["month", "月"],
        Quarters = "quarters" ["quarter", "季度"],
        Years = "years" ["year", "年"],
    }
}

crate::lenient_enum! {
    /// What a cell accepts (data validation).
    pub enum ValidationKind {
        /// Anything: removes the validation.
        Any = "any" ["none", "remove", "off", "任何值", "清除"],
        /// One of a list (a drop-down).
        List = "list" ["dropdown", "下拉", "序列", "列表"],
        /// Whole numbers.
        Whole = "whole" ["integer", "whole number", "整数"],
        /// Numbers.
        Decimal = "decimal" ["number", "小数"],
        Date = "date" ["日期"],
        Time = "time" ["时间"],
        /// Text of a length.
        TextLength = "text_length" ["length", "文本长度"],
        /// A formula that must be TRUE.
        Custom = "custom" ["formula", "自定义"],
    }
}

crate::lenient_enum! {
    /// A comparison (validation, conditional format).
    pub enum CompareOp {
        Between = "between" ["介于"],
        NotBetween = "not_between" ["未介于"],
        Equal = "equal" ["eq", "=", "==", "等于"],
        NotEqual = "not_equal" ["ne", "<>", "!=", "不等于"],
        Greater = "greater" ["gt", ">", "大于"],
        Less = "less" ["lt", "<", "小于"],
        GreaterEqual = "greater_equal" ["ge", ">=", "大于或等于"],
        LessEqual = "less_equal" ["le", "<=", "小于或等于"],
    }
}

crate::lenient_enum! {
    /// What a validation does with a wrong entry.
    pub enum AlertStyle {
        /// Refuse it.
        Stop = "stop" ["停止"],
        /// Warn, allow on confirmation.
        Warning = "warning" ["警告"],
        /// Inform only.
        Information = "information" ["info", "信息"],
    }
}

crate::lenient_enum! {
    /// Kind of a conditional format besides a `rule`.
    pub enum ConditionKind {
        /// 2- or 3-colour scale (colors: low[, mid], high).
        ColorScale = "color_scale" ["colour scale", "色阶"],
        /// Data bars (colors: the bar colour).
        DataBar = "data_bar" ["databar", "数据条"],
        /// Icon set (icons).
        IconSet = "icon_set" ["icons", "图标集"],
        /// Values that occur more than once.
        Duplicates = "duplicates" ["duplicate", "重复值"],
        /// Values that occur once.
        Unique = "unique" ["唯一值"],
        /// The top `count` values (or percent).
        Top = "top" ["top n", "前n项"],
        /// The bottom `count` values (or percent).
        Bottom = "bottom" ["bottom n", "后n项"],
        AboveAverage = "above_average" ["高于平均值"],
        BelowAverage = "below_average" ["低于平均值"],
        /// Text containing `text`.
        TextContains = "text_contains" ["contains", "文本包含"],
        /// Values from `min` to `max`.
        Between = "between" ["介于"],
        /// Empty cells.
        Blanks = "blanks" ["blank", "empty", "空值"],
    }
}

crate::lenient_enum! {
    /// Icon set of an icon-set conditional format.
    pub enum IconSet {
        ThreeArrows = "3_arrows" ["three arrows", "三向箭头"],
        ThreeArrowsGray = "3_arrows_gray",
        ThreeFlags = "3_flags" ["三色旗"],
        ThreeTrafficLights = "3_traffic_lights" ["traffic lights", "红绿灯", "三色交通灯"],
        ThreeSigns = "3_signs" ["三标志"],
        ThreeSymbols = "3_symbols" ["三个符号"],
        ThreeStars = "3_stars" ["三颗星"],
        ThreeTriangles = "3_triangles" ["三个三角形"],
        FourArrows = "4_arrows" ["四向箭头"],
        FourRatings = "4_ratings" ["四等级"],
        FiveArrows = "5_arrows" ["五向箭头"],
        FiveRatings = "5_ratings" ["五等级"],
        FiveQuarters = "5_quarters" ["五象限图"],
        FiveBoxes = "5_boxes" ["五个框"],
    }
}

crate::lenient_enum! {
    /// How an AutoFilter column filters.
    pub enum FilterKind {
        /// Keep rows whose value is one of `values`.
        Values = "values" ["list", "in", "等于其中之一"],
        /// The `count` largest items.
        Top = "top" ["top items", "前n项"],
        /// The `count` smallest items.
        Bottom = "bottom" ["bottom items", "后n项"],
        /// The largest `count` percent.
        TopPercent = "top_percent" ["前百分比"],
        /// The smallest `count` percent.
        BottomPercent = "bottom_percent" ["后百分比"],
        AboveAverage = "above_average" ["高于平均值"],
        BelowAverage = "below_average" ["低于平均值"],
        /// From `min` to `max` (inclusive).
        Between = "between" ["介于"],
        /// Greater than `min`.
        Greater = "greater" ["gt", "大于"],
        /// Less than `max`.
        Less = "less" ["lt", "小于"],
        /// Text containing `text`.
        Contains = "contains" ["包含"],
        /// Equal to `text`.
        Equals = "equals" ["equal", "等于"],
    }
}

crate::lenient_enum! {
    /// A descriptive statistic (`statistics`); each becomes a live formula.
    pub enum StatMeasure {
        /// COUNT: how many numbers.
        Count = "count" ["n", "计数", "个数"],
        Sum = "sum" ["total", "求和", "合计"],
        /// AVERAGE.
        Mean = "mean" ["average", "avg", "平均值", "均值"],
        Median = "median" ["中位数"],
        /// MODE.SNGL.
        Mode = "mode" ["众数"],
        /// Sample standard deviation (STDEV.S).
        Stdev = "stdev" ["std", "stdev_s", "标准差"],
        /// Population standard deviation (STDEV.P).
        StdevP = "stdev_p" ["总体标准差"],
        /// Sample variance (VAR.S).
        Var = "var" ["variance", "var_s", "方差"],
        /// Population variance (VAR.P).
        VarP = "var_p" ["总体方差"],
        Min = "min" ["minimum", "最小值"],
        Max = "max" ["maximum", "最大值"],
        /// MAX - MIN.
        Range = "range" ["极差", "全距"],
        /// First quartile (QUARTILE.INC 1).
        Q1 = "q1" ["quartile1", "第一四分位数", "下四分位数"],
        /// Third quartile (QUARTILE.INC 3).
        Q3 = "q3" ["quartile3", "第三四分位数", "上四分位数"],
        /// Q3 - Q1.
        Iqr = "iqr" ["四分位距"],
        Skew = "skew" ["skewness", "偏度"],
        Kurt = "kurt" ["kurtosis", "峰度"],
        /// Coefficient of variation (STDEV.S / AVERAGE).
        Cv = "cv" ["变异系数"],
    }
}

crate::lenient_enum! {
    /// Which edges of a cell range a border goes on.
    pub enum BorderEdge {
        /// Every edge of every cell.
        All = "all" ["every", "全部", "所有框线"],
        /// The outline of the range.
        Outline = "outline" ["outside", "外框", "外边框"],
        /// The lines between the cells.
        Inside = "inside" ["内部"],
        Top = "top" ["上"],
        Bottom = "bottom" ["下"],
        Left = "left" ["左"],
        Right = "right" ["右"],
        /// Lines between rows.
        InsideHorizontal = "inside_horizontal" ["内部横线"],
        /// Lines between columns.
        InsideVertical = "inside_vertical" ["内部竖线"],
        /// From top-left to bottom-right inside each cell.
        DiagonalDown = "diagonal_down" ["斜线"],
        /// From bottom-left to top-right.
        DiagonalUp = "diagonal_up",
    }
}

crate::lenient_enum! {
    /// Line style of a border.
    pub enum BorderLine {
        Continuous = "continuous" ["solid", "实线"],
        Dash = "dash" ["dashed", "虚线"],
        Dot = "dot" ["dotted", "点线"],
        DashDot = "dash_dot" ["点划线"],
        Double = "double" ["双线"],
        /// No line: removes the border.
        None = "none" ["无"],
    }
}

crate::lenient_enum! {
    /// Where a chart's legend goes; `none` hides it.
    pub enum LegendPosition {
        Right = "right" ["右"],
        Bottom = "bottom" ["下", "底部"],
        Top = "top" ["上", "顶部"],
        Left = "left" ["左"],
        /// No legend.
        None = "none" ["hidden", "off", "无"],
    }
}

crate::lenient_enum! {
    /// How a pivot table summarises its value fields.
    pub enum Aggregate {
        Sum = "sum" ["total", "求和", "合计"],
        /// Count of entries (text too).
        Count = "count" ["计数"],
        Average = "average" ["avg", "mean", "平均", "平均值"],
        Max = "max" ["maximum", "最大值"],
        Min = "min" ["minimum", "最小值"],
        /// Count of numbers.
        CountNums = "count_nums" ["countnums", "count numbers", "数值计数"],
        /// Sample standard deviation.
        Stdev = "stdev" ["std", "standard deviation", "标准差"],
        /// Population standard deviation.
        StdevP = "stdev_p" ["stdevp", "总体标准差"],
        /// Sample variance.
        Var = "var" ["variance", "方差"],
        /// Population variance.
        VarP = "var_p" ["varp", "总体方差"],
        Product = "product" ["乘积"],
    }
}

crate::lenient_enum! {
    /// PowerPoint entrance animation.
    pub enum AnimEffect {
        Appear = "appear" ["出现"],
        Fade = "fade" ["淡化", "淡入"],
        FlyIn = "fly_in" ["fly", "飞入"],
        Wipe = "wipe" ["擦除"],
        Zoom = "zoom" ["缩放"],
        FloatIn = "float_in" ["float", "浮入"],
        Split = "split" ["劈裂"],
        Wheel = "wheel" ["轮子"],
        GrowTurn = "grow_turn" ["grow and turn", "翻转式由远及近"],
        Bounce = "bounce" ["弹跳"],
    }
}

crate::lenient_enum! {
    /// When an animation starts.
    pub enum AnimTrigger {
        /// On the presenter's click (default).
        OnClick = "on_click" ["click", "单击时"],
        /// Together with the previous animation.
        WithPrevious = "with_previous" ["与上一动画同时"],
        /// After the previous animation ends.
        AfterPrevious = "after_previous" ["上一动画之后"],
    }
}

crate::lenient_enum! {
    /// Slide transition (`PpEntryEffect`). Morph is not part of this set yet.
    pub enum TransitionEffect {
        /// No transition.
        None = "none" ["无"],
        Cut = "cut" ["切出"],
        Fade = "fade" ["淡出"],
        FadeSmoothly = "fade_smoothly" ["smooth fade", "平滑淡出"],
        Push = "push" ["推入"],
        Wipe = "wipe" ["擦除"],
        Split = "split" ["分割"],
        Reveal = "reveal" ["显示"],
        Cover = "cover" ["覆盖"],
    }
}

// ---- Word long documents (S1) ----

crate::lenient_enum! {
    /// Which header or footer of a section.
    pub enum HeaderFooterKind {
        /// Every page (the usual one).
        Primary = "primary" ["default", "all_pages", "every_page", "主页眉"],
        /// The section's first page (needs different_first_page).
        FirstPage = "first_page" ["first", "首页"],
        /// Even pages (needs odd_even_pages).
        EvenPages = "even_pages" ["even", "偶数页"],
    }
}

crate::lenient_enum! {
    /// How a section starts.
    pub enum SectionStart {
        /// On a new page.
        NewPage = "new_page" ["next_page", "page", "下一页"],
        /// On the same page.
        Continuous = "continuous" ["连续"],
        /// On the next odd (right-hand) page: book chapters.
        OddPage = "odd_page" ["odd", "奇数页"],
        /// On the next even page.
        EvenPage = "even_page" ["even", "偶数页"],
    }
}

crate::lenient_enum! {
    /// How page numbers are written.
    pub enum PageNumberStyle {
        /// 1, 2, 3.
        Arabic = "arabic" ["decimal", "阿拉伯数字"],
        /// i, ii, iii (front matter).
        Roman = "roman" ["lower_roman", "小写罗马数字", "罗马数字"],
        /// I, II, III.
        UpperRoman = "upper_roman" ["大写罗马数字"],
        /// a, b, c.
        Letter = "letter" ["lower_letter"],
        /// A, B, C.
        UpperLetter = "upper_letter",
        /// 一, 二, 三.
        Chinese = "chinese" ["中文数字", "汉字"],
        /// - 1 -.
        Dash = "dash" ["number_in_dash"],
    }
}

crate::lenient_enum! {
    /// How the number of one heading level is written.
    pub enum Numerals {
        /// 1, 2, 3.
        Arabic = "arabic" ["decimal", "阿拉伯数字"],
        /// 一, 二, 三.
        Chinese = "chinese" ["中文数字", "汉字"],
        /// 壹, 贰, 叁.
        ChineseUpper = "chinese_upper" ["大写汉字", "大写中文数字"],
        /// i, ii, iii.
        Roman = "roman" ["lower_roman"],
        /// I, II, III.
        UpperRoman = "upper_roman",
        /// a, b, c.
        Letter = "letter" ["lower_letter"],
        /// A, B, C.
        UpperLetter = "upper_letter",
        /// ①, ②, ③.
        Circled = "circled" ["number_in_circle", "圈码"],
        /// 01, 02, 03.
        ZeroPadded = "zero_padded" ["leading_zero", "arabic_lz"],
        /// Arabic digits, and the higher levels this level shows in Arabic digits too ("1.1" under
        /// "第一章").
        Legal = "legal" ["arabic_legal"],
    }
}

crate::lenient_enum! {
    /// A ready-made heading numbering.
    pub enum NumberingPreset {
        /// 第1章 / 1.1 / 1.1.1.
        Chapter = "chapter" ["第1章"],
        /// 第一章 / 1.1 / 1.1.1.
        ChapterCn = "chapter_cn" ["第一章"],
        /// 1 / 1.1 / 1.1.1.
        Decimal = "decimal" ["numeric", "1.1"],
        /// 一、/ （一）/ 1. / （1） (Chinese reports and official documents).
        ReportCn = "report_cn" ["公文", "一、"],
        /// Remove the numbering from Heading 1-9.
        None = "none" ["off", "remove", "无"],
    }
}

crate::lenient_enum! {
    /// The line between a table-of-contents entry and its page number.
    pub enum TabLeader {
        /// ……… (the usual one).
        Dots = "dots" ["dot", "点"],
        /// - - - -.
        Dashes = "dashes" ["dash"],
        /// ____.
        Line = "line" ["lines", "underline"],
        /// Blank.
        None = "none" ["spaces", "无"],
    }
}

crate::lenient_enum! {
    /// Vertical alignment of the text on a page (Word) or in a cell (Excel).
    pub enum VerticalAlign {
        Top = "top" ["顶端"],
        /// Centred on the page (a cover).
        Center = "center" ["centre", "middle", "居中"],
        /// Spread over the page.
        Justify = "justify" ["两端对齐"],
        Bottom = "bottom" ["底端"],
    }
}

crate::lenient_enum! {
    /// Kind of a new style.
    pub enum StyleKind {
        /// A paragraph style (headings, body text …).
        Paragraph = "paragraph" ["段落"],
        /// A character style (for words inside a paragraph).
        Character = "character" ["字符"],
    }
}

crate::lenient_enum! {
    /// Where a caption goes.
    pub enum CaptionPosition {
        /// Above (tables).
        Above = "above" ["before", "上方"],
        /// Below (pictures).
        Below = "below" ["after", "下方"],
    }
}

crate::lenient_enum! {
    /// What a cross-reference shows.
    pub enum RefShow {
        /// The bookmarked text: "图 1" for a caption, the heading's text for a heading.
        Text = "text" ["label_number", "content", "文字"],
        /// The heading's or list paragraph's number, e.g. "1.2".
        Number = "number" ["paragraph_number", "编号"],
        /// The page number.
        Page = "page" ["page_number", "页码"],
        /// "above" or "below" (上方 / 下方 in Chinese Word).
        AboveBelow = "above_below" ["上方/下方"],
    }
}

/// PowerPoint layout names accepted by `add_slide` (spaces, hyphens and underscores are
/// interchangeable, case does not matter), for the field documentation and error messages.
pub const SLIDE_LAYOUTS: &str = "title, text (title and content), two_content, comparison, table, title_only, section_header, blank, picture, content_only, vertical_text";

/// PowerPoint shape names accepted by `add_shape`.
pub const SHAPE_NAMES: &str = "rectangle, rounded_rectangle, oval (circle), diamond, triangle, right_triangle, parallelogram, trapezoid, pentagon, hexagon, octagon, cross, cylinder, cube, arrow (right_arrow), left_arrow, up_arrow, down_arrow, left_right_arrow, chevron, star, flowchart_process, flowchart_decision, line";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_chart_name_accepted_before_still_parses() {
        let cases = [
            ("column", ChartType::Column),
            ("bar chart", ChartType::Column),
            ("柱形图", ChartType::Column),
            ("column stacked", ChartType::StackedColumn),
            ("stacked column", ChartType::StackedColumn),
            ("stacked_column", ChartType::StackedColumn),
            ("  Bar ", ChartType::Bar),
            ("条形图", ChartType::Bar),
            ("stacked_bar", ChartType::StackedBar),
            ("bar stacked", ChartType::StackedBar),
            ("line", ChartType::Line),
            ("折线图", ChartType::Line),
            ("line markers", ChartType::LineMarkers),
            ("pie", ChartType::Pie),
            ("饼图", ChartType::Pie),
            ("doughnut", ChartType::Doughnut),
            ("donut", ChartType::Doughnut),
            ("scatter", ChartType::Scatter),
            ("xy", ChartType::Scatter),
            ("散点图", ChartType::Scatter),
            ("area", ChartType::Area),
            ("面积图", ChartType::Area),
            ("radar", ChartType::Radar),
            ("bubble", ChartType::Bubble),
            (" STACKED_COLUMN ", ChartType::StackedColumn),
        ];
        for (raw, want) in cases {
            assert_eq!(ChartType::parse(raw), Ok(want), "{raw}");
        }
        let e = ChartType::parse("sunburst").unwrap_err();
        assert!(e.contains("sunburst") && e.contains("stacked_column"), "{e}");
    }

    #[test]
    fn legends_aggregates_and_animation_names_parse_as_before() {
        assert_eq!(LegendPosition::parse("Bottom"), Ok(LegendPosition::Bottom));
        assert_eq!(LegendPosition::parse("none"), Ok(LegendPosition::None));
        assert!(LegendPosition::parse("middle").is_err());
        assert_eq!(Aggregate::parse("AVG"), Ok(Aggregate::Average));
        assert_eq!(Aggregate::parse("求和"), Ok(Aggregate::Sum));
        assert!(Aggregate::parse("median").is_err());
        assert_eq!(AnimEffect::parse("  Fade  "), Ok(AnimEffect::Fade));
        assert_eq!(AnimEffect::parse("fly in"), Ok(AnimEffect::FlyIn));
        assert!(AnimEffect::parse("teleport").is_err());
        assert_eq!(
            AnimTrigger::parse("after-previous"),
            Ok(AnimTrigger::AfterPrevious)
        );
        assert_eq!(
            TransitionEffect::parse("fade_smoothly"),
            Ok(TransitionEffect::FadeSmoothly)
        );
        let e = TransitionEffect::parse("morph").unwrap_err();
        assert!(e.contains("cover"), "{e}");
    }

    #[test]
    fn word_long_document_names_parse_leniently_and_refuse_the_unknown() {
        assert_eq!(SectionStart::parse("next page"), Ok(SectionStart::NewPage));
        assert_eq!(SectionStart::parse("奇数页"), Ok(SectionStart::OddPage));
        assert_eq!(PageNumberStyle::parse("Lower-Roman"), Ok(PageNumberStyle::Roman));
        assert_eq!(PageNumberStyle::parse("罗马数字"), Ok(PageNumberStyle::Roman));
        assert_eq!(Numerals::parse("圈码"), Ok(Numerals::Circled));
        assert_eq!(NumberingPreset::parse("第一章"), Ok(NumberingPreset::ChapterCn));
        assert_eq!(TabLeader::parse("dot"), Ok(TabLeader::Dots));
        assert_eq!(HeaderFooterKind::parse("首页"), Ok(HeaderFooterKind::FirstPage));
        assert_eq!(RefShow::parse("page number"), Ok(RefShow::Page));
        assert_eq!(CaptionPosition::parse("below"), Ok(CaptionPosition::Below));
        for e in [
            SectionStart::parse("sideways").unwrap_err(),
            PageNumberStyle::parse("klingon").unwrap_err(),
            Numerals::parse("hex").unwrap_err(),
        ] {
            assert!(e.contains("use one of"), "{e}");
        }
    }
}
