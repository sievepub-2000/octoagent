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
    /// PowerPoint animation effect (`MsoAnimEffect`): entrance / exit, emphasis, motion paths.
    ///
    /// Entrance and exit effects are the same names (kind exit makes one an exit); emphasis
    /// effects (spin, grow_shrink, transparency, teeter, pulse …) and motion paths (path_*,
    /// custom_path with path_pt) set their own kind.
    pub enum AnimEffect {
        Appear = "appear" ["出现"],
        Fade = "fade" ["淡化", "淡入", "淡出", "fade_in", "fade_out"],
        FlyIn = "fly_in" ["fly", "fly_out", "飞入", "飞出"],
        Wipe = "wipe" ["擦除"],
        Zoom = "zoom" ["缩放"],
        FloatIn = "float_in" ["float", "float_out", "浮入", "浮出"],
        Split = "split" ["劈裂"],
        Wheel = "wheel" ["轮子"],
        GrowTurn = "grow_turn" ["grow and turn", "翻转式由远及近"],
        Bounce = "bounce" ["弹跳"],
        Blinds = "blinds" ["百叶窗"],
        Box = "box" ["盒状"],
        Checkerboard = "checkerboard" ["棋盘"],
        Circle = "circle" ["圆形扩展"],
        Crawl = "crawl" ["crawl_in", "缓慢进入"],
        Diamond = "diamond" ["菱形"],
        Dissolve = "dissolve" ["dissolve_in", "向内溶解"],
        FlashOnce = "flash_once" ["闪烁一次"],
        Peek = "peek" ["peek_in", "切入"],
        Plus = "plus" ["十字形扩展"],
        RandomBars = "random_bars" ["随机线条"],
        Spiral = "spiral" ["螺旋飞入"],
        Stretch = "stretch" ["伸展"],
        Strips = "strips" ["阶梯状"],
        Swivel = "swivel" ["旋转"],
        Wedge = "wedge" ["楔入"],
        RandomEffects = "random_effects" ["random", "随机效果"],
        Boomerang = "boomerang" ["回旋"],
        ColorReveal = "color_reveal" ["颜色打字机"],
        Credits = "credits" ["字幕式"],
        EaseIn = "ease_in" ["渐入"],
        LightSpeed = "light_speed" ["光速"],
        Pinwheel = "pinwheel" ["玩具风车"],
        RiseUp = "rise_up" ["升起"],
        Swish = "swish" ["挥鞭式"],
        ThinLine = "thin_line" ["细线"],
        Unfold = "unfold" ["展开"],
        Whip = "whip" ["鞭打"],
        Ascend = "ascend" ["上升"],
        CenterRevolve = "center_revolve" ["中心旋转"],
        FadedSwivel = "faded_swivel" ["淡化旋转"],
        Descend = "descend" ["下降"],
        Sling = "sling" ["掷出"],
        Spinner = "spinner" ["回旋式"],
        Stretchy = "stretchy" ["伸缩"],
        Zip = "zip" ["压缩"],
        ArcUp = "arc_up" ["向上弧线"],
        FadedZoom = "faded_zoom" ["淡化缩放"],
        Glide = "glide" ["滑翔"],
        Expand = "expand" ["扩展"],
        Flip = "flip" ["翻转"],
        Fold = "fold" ["折叠"],
        // ---- emphasis ----
        /// Emphasis: spin (amount = degrees, default 360).
        Spin = "spin" ["陀螺旋", "旋转强调"],
        /// Emphasis: grow or shrink (amount = percent, default 150).
        GrowShrink = "grow_shrink" ["grow", "shrink", "放大/缩小", "放大缩小", "放大"],
        /// Emphasis: transparency (amount = percent, default 50).
        Transparency = "transparency" ["透明"],
        /// Emphasis: teeter.
        Teeter = "teeter" ["跷跷板"],
        /// Emphasis: pulse (PowerPoint's Pulse / Flash Bulb).
        Pulse = "pulse" ["flash_bulb", "flashbulb", "脉冲"],
        /// Emphasis: wave.
        Wave = "wave" ["波浪形"],
        /// Emphasis: change the fill colour (color).
        ChangeFillColor = "change_fill_color" ["fill_color", "填充颜色"],
        /// Emphasis: change the line colour (color).
        ChangeLineColor = "change_line_color" ["line_color", "线条颜色"],
        /// Emphasis: change the font colour (color).
        ChangeFontColor = "change_font_color" ["font_color", "字体颜色"],
        /// Emphasis: change the font size (amount = percent).
        ChangeFontSize = "change_font_size" ["font_size", "字号"],
        /// Emphasis: shimmer.
        Shimmer = "shimmer" ["闪光"],
        /// Emphasis: bold flash.
        BoldFlash = "bold_flash" ["加粗闪烁"],
        /// Emphasis: bold reveal.
        BoldReveal = "bold_reveal" ["加粗展示"],
        /// Emphasis: blast.
        Blast = "blast" ["爆炸"],
        /// Emphasis: colour pulse (color).
        ColorPulse = "color_pulse" ["color_blend", "彩色脉冲"],
        /// Emphasis: colour wave (color).
        ColorWave = "color_wave" ["彩色波纹"],
        /// Emphasis: complementary colour.
        ComplementaryColor = "complementary_color" ["补色"],
        /// Emphasis: contrasting colour.
        ContrastingColor = "contrasting_color" ["对比色"],
        /// Emphasis: darken.
        Darken = "darken" ["加深"],
        /// Emphasis: lighten.
        Lighten = "lighten" ["变淡"],
        /// Emphasis: desaturate.
        Desaturate = "desaturate" ["不饱和"],
        /// Emphasis: flicker.
        Flicker = "flicker" ["闪动"],
        /// Emphasis: grow with colour.
        GrowWithColor = "grow_with_color" ["彩色延伸"],
        /// Emphasis: brush on colour.
        BrushOnColor = "brush_on_color" ["画笔颜色"],
        /// Emphasis: brush on underline.
        BrushOnUnderline = "brush_on_underline" ["下划线"],
        /// Emphasis: vertical grow.
        VerticalGrow = "vertical_grow" ["垂直突出显示"],
        // ---- motion paths ----
        /// Motion path: a custom path through path_pt.
        CustomPath = "custom_path" ["custom", "自定义路径"],
        PathLeft = "path_left" ["向左"],
        PathRight = "path_right" ["向右"],
        PathUp = "path_up" ["向上"],
        PathDown = "path_down" ["向下"],
        PathDiagonalUpRight = "path_diagonal_up_right" ["对角线向右上"],
        PathDiagonalDownRight = "path_diagonal_down_right" ["对角线向右下"],
        PathArcUp = "path_arc_up" ["弧形向上"],
        PathArcDown = "path_arc_down" ["弧形向下"],
        PathArcLeft = "path_arc_left" ["弧形向左"],
        PathArcRight = "path_arc_right" ["弧形向右"],
        PathTurnRight = "path_turn_right" ["向右转"],
        PathTurnUp = "path_turn_up" ["向上转"],
        PathTurnDown = "path_turn_down" ["向下转"],
        PathTurnUpRight = "path_turn_up_right" ["向右上转"],
        PathBounceLeft = "path_bounce_left" ["向左弹跳"],
        PathBounceRight = "path_bounce_right" ["向右弹跳"],
        PathSCurve1 = "path_s_curve_1" ["s_curve", "s形曲线1"],
        PathSCurve2 = "path_s_curve_2" ["s形曲线2"],
        PathSineWave = "path_sine_wave" ["正弦波"],
        PathDecayingWave = "path_decaying_wave" ["衰减波"],
        PathWave = "path_wave" ["波浪"],
        PathZigzag = "path_zigzag" ["锯齿"],
        PathSpiralLeft = "path_spiral_left" ["向左螺旋"],
        PathSpiralRight = "path_spiral_right" ["向右螺旋"],
        PathSpring = "path_spring" ["弹簧"],
        PathStairsDown = "path_stairs_down" ["阶梯向下"],
        PathFunnel = "path_funnel" ["漏斗"],
        PathHeartbeat = "path_heartbeat" ["心跳"],
        PathCurvyLeft = "path_curvy_left" ["向左弯曲"],
        PathCurvyRight = "path_curvy_right" ["向右弯曲"],
        PathCircle = "path_circle" ["圆形路径", "圆"],
        PathDiamond = "path_diamond" ["菱形路径"],
        PathSquare = "path_square" ["正方形"],
        PathRightTriangle = "path_right_triangle" ["直角三角形"],
        PathEqualTriangle = "path_equal_triangle" ["等边三角形"],
        PathHexagon = "path_hexagon" ["六边形"],
        PathOctagon = "path_octagon" ["八边形"],
        PathPentagon = "path_pentagon" ["五边形"],
        PathParallelogram = "path_parallelogram" ["平行四边形"],
        PathTrapezoid = "path_trapezoid" ["梯形"],
        PathHeart = "path_heart" ["心形"],
        PathTeardrop = "path_teardrop" ["泪滴形"],
        PathCrescentMoon = "path_crescent_moon" ["新月形"],
        PathFootball = "path_football" ["橄榄球形"],
        PathFourPointStar = "path_4_point_star" ["四角星"],
        PathFivePointStar = "path_5_point_star" ["五角星"],
        PathSixPointStar = "path_6_point_star" ["六角星"],
        PathEightPointStar = "path_8_point_star" ["八角星"],
        PathCurvedSquare = "path_curved_square" ["弯曲的正方形"],
        PathCurvedX = "path_curved_x" ["弯曲的x"],
        PathCurvyStar = "path_curvy_star" ["弯曲星形"],
        PathLoopDeLoop = "path_loop_de_loop" ["loop", "环形"],
        PathFigure8Horizontal = "path_horizontal_figure_8" ["横向数字8"],
        PathFigure8Vertical = "path_vertical_figure_8" ["垂直数字8"],
        PathFigure8Four = "path_figure_8_four" ["双八串"],
        PathPeanut = "path_peanut" ["花生"],
        PathBean = "path_bean" ["豆荚"],
        PathBuzzsaw = "path_buzzsaw" ["圆锯"],
        PathNeutron = "path_neutron" ["中子"],
        PathSwoosh = "path_swoosh" ["嗖"],
        PathPlus = "path_plus" ["加号"],
        PathPointyStar = "path_pointy_star" ["尖角星"],
        PathInvertedTriangle = "path_inverted_triangle" ["倒三角形"],
        PathInvertedSquare = "path_inverted_square" ["倒正方形"],
    }
}

/// What kind of animation an effect is by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimClass {
    /// Entrance or exit (the `kind` field decides; entrance by default).
    EntranceExit,
    /// Emphasis only.
    Emphasis,
    /// A motion path.
    Path,
}

impl AnimEffect {
    /// The class of the effect (the kind it has when `kind` is left out).
    pub fn class(self) -> AnimClass {
        use AnimEffect as E;
        match self {
            E::Spin
            | E::GrowShrink
            | E::Transparency
            | E::Teeter
            | E::Pulse
            | E::Wave
            | E::ChangeFillColor
            | E::ChangeLineColor
            | E::ChangeFontColor
            | E::ChangeFontSize
            | E::Shimmer
            | E::BoldFlash
            | E::BoldReveal
            | E::Blast
            | E::ColorPulse
            | E::ColorWave
            | E::ComplementaryColor
            | E::ContrastingColor
            | E::Darken
            | E::Lighten
            | E::Desaturate
            | E::Flicker
            | E::GrowWithColor
            | E::BrushOnColor
            | E::BrushOnUnderline
            | E::VerticalGrow => AnimClass::Emphasis,
            other if other.as_str().starts_with("path_") || other == E::CustomPath => AnimClass::Path,
            _ => AnimClass::EntranceExit,
        }
    }

    /// The effects a schema shows when the full list is too long for every request.
    pub const COMMON: &'static [AnimEffect] = &[
        AnimEffect::Appear,
        AnimEffect::Fade,
        AnimEffect::FlyIn,
        AnimEffect::Wipe,
        AnimEffect::Zoom,
        AnimEffect::FloatIn,
        AnimEffect::Split,
        AnimEffect::Wheel,
        AnimEffect::GrowTurn,
        AnimEffect::Bounce,
        AnimEffect::Spin,
        AnimEffect::GrowShrink,
        AnimEffect::Transparency,
        AnimEffect::Teeter,
        AnimEffect::Pulse,
        AnimEffect::ChangeFillColor,
        AnimEffect::CustomPath,
        AnimEffect::PathRight,
        AnimEffect::PathLeft,
        AnimEffect::PathUp,
        AnimEffect::PathDown,
        AnimEffect::PathCircle,
        AnimEffect::PathArcUp,
    ];
}

crate::lenient_enum! {
    /// Entrance, emphasis, exit or motion path.
    pub enum AnimKind {
        /// The shape appears (default for entrance/exit effects).
        Entrance = "entrance" ["enter", "in", "进入"],
        /// The shape is emphasised where it is.
        Emphasis = "emphasis" ["强调"],
        /// The shape leaves.
        Exit = "exit" ["out", "退出"],
        /// The shape moves along a path.
        Path = "path" ["motion", "motion_path", "动作路径", "路径"],
    }
}

crate::lenient_enum! {
    /// How a shape's text or a chart is built up.
    pub enum AnimBy {
        /// The shape at once (default).
        Shape = "shape" ["object", "as_one_object", "整体", "作为一个对象"],
        /// Paragraph by paragraph (bullets one by one).
        Paragraph = "paragraph" ["paragraphs", "by_paragraph", "bullet", "按段落"],
        /// Word by word.
        Word = "word" ["by_word", "按词"],
        /// Letter by letter.
        Letter = "letter" ["character", "char", "by_letter", "按字母", "按字"],
        /// A chart series by series.
        Series = "series" ["by_series", "按系列"],
        /// A chart category by category.
        Category = "category" ["by_category", "按类别"],
        /// Each series' elements one by one.
        SeriesElement = "series_element" ["by_element_in_series", "按系列中的元素"],
        /// Each category's elements one by one.
        CategoryElement = "category_element" ["by_element_in_category", "按类别中的元素"],
    }
}

crate::lenient_enum! {
    /// Direction of an effect (`MsoAnimDirection`): fly_in from the left = left.
    pub enum AnimDirection {
        Up = "up" ["上"],
        Right = "right" ["右"],
        Down = "down" ["下"],
        Left = "left" ["左"],
        UpLeft = "up_left" ["左上"],
        UpRight = "up_right" ["右上"],
        DownRight = "down_right" ["右下"],
        DownLeft = "down_left" ["左下"],
        Top = "top" ["from_top", "自顶部"],
        Bottom = "bottom" ["from_bottom", "自底部"],
        TopLeft = "top_left" ["自左上部"],
        TopRight = "top_right" ["自右上部"],
        BottomRight = "bottom_right" ["自右下部"],
        BottomLeft = "bottom_left" ["自左下部"],
        Horizontal = "horizontal" ["水平"],
        Vertical = "vertical" ["垂直"],
        Across = "across" ["跨越"],
        In = "in" ["inward", "内"],
        Out = "out" ["outward", "外"],
        Clockwise = "clockwise" ["顺时针"],
        Counterclockwise = "counterclockwise" ["counter_clockwise", "逆时针"],
        HorizontalIn = "horizontal_in" ["左右向中央收缩"],
        HorizontalOut = "horizontal_out" ["中央向左右展开"],
        VerticalIn = "vertical_in" ["上下向中央收缩"],
        VerticalOut = "vertical_out" ["中央向上下展开"],
        Center = "center" ["centre", "中央"],
    }
}

crate::lenient_enum! {
    /// What happens to a shape after its animation.
    pub enum AfterEffect {
        /// Dim it to after_color (default gray).
        Dim = "dim" ["变暗", "变色"],
        /// Hide it.
        Hide = "hide" ["hide_after", "播放动画后隐藏"],
        /// Hide it on the next click.
        HideOnClick = "hide_on_click" ["hide_on_next_click", "下次单击后隐藏"],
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
        /// When trigger_shape is clicked (an interactive trigger).
        OnShapeClick = "on_shape_click" ["on_shape", "trigger", "单击某对象时", "触发器"],
    }
}

crate::lenient_enum! {
    /// Slide transition (`PpEntryEffect`), Morph included.
    ///
    /// Directional families have one name per direction (push_up, wipe_down …); the bare name is
    /// the left / default one. morph (平滑) needs PowerPoint 2019 or Microsoft 365.
    pub enum TransitionEffect {
        /// No transition.
        None = "none" ["无"],
        Cut = "cut" ["切出"],
        Fade = "fade" ["淡出"],
        FadeSmoothly = "fade_smoothly" ["smooth fade", "平滑淡出"],
        Push = "push" ["push_left", "推入"],
        Wipe = "wipe" ["wipe_left", "擦除"],
        Split = "split" ["分割"],
        Reveal = "reveal" ["显示"],
        Cover = "cover" ["cover_left", "覆盖"],
        /// Morph by objects (平滑): shapes of the same name glide to their new place and size.
        Morph = "morph" ["morph_by_object", "morph_objects", "平滑"],
        /// Morph word by word.
        MorphByWord = "morph_by_word" ["morph_words", "平滑字词"],
        /// Morph character by character.
        MorphByChar = "morph_by_char" ["morph_characters", "morph_by_character", "平滑字符"],
        CutThroughBlack = "cut_through_black" ["全黑切出"],
        Random = "random" ["随机"],
        Dissolve = "dissolve" ["溶解"],
        Appear = "appear" ["出现"],
        PushUp = "push_up",
        PushRight = "push_right",
        PushDown = "push_down",
        WipeUp = "wipe_up",
        WipeRight = "wipe_right",
        WipeDown = "wipe_down",
        CoverUp = "cover_up",
        CoverRight = "cover_right",
        CoverDown = "cover_down",
        Uncover = "uncover" ["uncover_left", "揭开"],
        UncoverUp = "uncover_up",
        UncoverRight = "uncover_right",
        UncoverDown = "uncover_down",
        SplitVertical = "split_vertical" ["split_vertical_out"],
        BlindsHorizontal = "blinds" ["blinds_horizontal", "百叶窗"],
        BlindsVertical = "blinds_vertical",
        Checkerboard = "checkerboard" ["棋盘"],
        RandomBars = "random_bars" ["随机线条"],
        Shape = "shape" ["circle", "形状"],
        Diamond = "diamond" ["菱形"],
        Plus = "plus" ["加号"],
        Comb = "comb" ["梳理"],
        Wedge = "wedge" ["楔入"],
        Wheel = "wheel" ["时钟", "轮辐图案"],
        BoxOut = "box_out" ["zoom", "缩放"],
        BoxIn = "box_in",
        Newsflash = "newsflash" ["新闻快报"],
        Vortex = "vortex" ["vortex_left", "涡流"],
        VortexUp = "vortex_up",
        VortexRight = "vortex_right",
        VortexDown = "vortex_down",
        Ripple = "ripple" ["涟漪"],
        Glitter = "glitter" ["闪耀"],
        Honeycomb = "honeycomb" ["蜂巢"],
        Shred = "shred" ["切换"],
        Switch = "switch" ["switch_left"],
        Flip = "flip" ["flip_left", "翻转"],
        Gallery = "gallery" ["gallery_left", "库"],
        GalleryRight = "gallery_right",
        Cube = "cube" ["cube_left", "立方体"],
        CubeUp = "cube_up",
        CubeRight = "cube_right",
        CubeDown = "cube_down",
        Doors = "doors" ["doors_vertical", "门"],
        Box = "box" ["box_left", "框"],
        Rotate = "rotate" ["rotate_left", "旋转"],
        Orbit = "orbit" ["orbit_left", "轨道"],
        FlyThrough = "fly_through" ["飞过"],
        Conveyor = "conveyor" ["conveyor_left", "传送带"],
        Window = "window" ["窗口"],
        FerrisWheel = "ferris_wheel" ["ferris_wheel_left", "摩天轮"],
        Pan = "pan" ["pan_left", "平移"],
        Flashbulb = "flashbulb" ["flash", "闪光"],
        FallOver = "fall_over" ["fall_over_left", "跌落"],
        Drape = "drape" ["drape_left", "悬挂"],
        Curtains = "curtains" ["窗帘"],
        Wind = "wind" ["wind_left", "风"],
        Prestige = "prestige" ["威望"],
        Fracture = "fracture" ["折断"],
        Crush = "crush" ["压碎"],
        PeelOff = "peel_off" ["peel_off_left", "剥离"],
        PageCurl = "page_curl" ["page_curl_left", "页面卷曲"],
        Airplane = "airplane" ["airplane_left", "飞机"],
        Origami = "origami" ["origami_left", "折纸"],
    }
}

impl TransitionEffect {
    /// The transitions a schema shows when the full list is too long for every request.
    pub const COMMON: &'static [TransitionEffect] = &[
        TransitionEffect::None,
        TransitionEffect::Fade,
        TransitionEffect::FadeSmoothly,
        TransitionEffect::Morph,
        TransitionEffect::Push,
        TransitionEffect::Wipe,
        TransitionEffect::Split,
        TransitionEffect::Reveal,
        TransitionEffect::Cover,
        TransitionEffect::Cut,
        TransitionEffect::Vortex,
        TransitionEffect::Ripple,
        TransitionEffect::Curtains,
        TransitionEffect::PageCurl,
        TransitionEffect::Origami,
        TransitionEffect::Cube,
        TransitionEffect::Gallery,
    ];
}

// ---- PowerPoint shapes and graphics (S3) ----

crate::lenient_enum! {
    /// Dash pattern of a line (`MsoLineDashStyle`).
    pub enum DashStyle {
        Solid = "solid" ["实线"],
        SquareDot = "square_dot" ["方点"],
        RoundDot = "round_dot" ["dot", "dotted", "圆点"],
        Dash = "dash" ["dashed", "短划线", "虚线"],
        DashDot = "dash_dot" ["点划线"],
        DashDotDot = "dash_dot_dot" ["双点划线"],
        LongDash = "long_dash" ["长划线"],
        LongDashDot = "long_dash_dot" ["长划线-点"],
    }
}

crate::lenient_enum! {
    /// Arrowhead at an end of a line or connector (`MsoArrowheadStyle`).
    pub enum ArrowHead {
        None = "none" ["无"],
        Triangle = "triangle" ["arrow", "箭头", "三角"],
        Open = "open" ["open_arrow", "开放型箭头"],
        Stealth = "stealth" ["燕尾箭头"],
        Diamond = "diamond" ["菱形箭头"],
        Oval = "oval" ["round", "圆形箭头"],
    }
}

crate::lenient_enum! {
    /// How a gradient runs.
    pub enum GradientKind {
        /// Along a straight line at angle_deg (default).
        Linear = "linear" ["线性"],
        /// From the centre outwards.
        Radial = "radial" ["from_center", "射线", "径向"],
        /// From a corner.
        Rectangular = "rectangular" ["from_corner", "矩形"],
        /// Following the shape's outline.
        Path = "path" ["shape", "路径"],
    }
}

crate::lenient_enum! {
    /// Bevel of a 3-D top face (`MsoBevelType`).
    pub enum Bevel {
        None = "none" ["无"],
        Circle = "circle" ["圆"],
        RelaxedInset = "relaxed_inset" ["松散嵌入"],
        Slope = "slope" ["斜面"],
        Cross = "cross" ["十字形"],
        Angle = "angle" ["角度"],
        SoftRound = "soft_round" ["柔圆"],
        Convex = "convex" ["凸起"],
        CoolSlant = "cool_slant" ["冷色斜面"],
        Divot = "divot" ["草皮"],
        Riblet = "riblet" ["棱纹"],
        HardEdge = "hard_edge" ["硬边缘"],
        ArtDeco = "art_deco" ["艺术装饰"],
    }
}

crate::lenient_enum! {
    /// Surface material of a 3-D shape (`MsoPresetMaterial`).
    pub enum Material {
        Matte = "matte" ["亚光"],
        WarmMatte = "warm_matte" ["暖色粗糙"],
        Plastic = "plastic" ["塑料"],
        Metal = "metal" ["金属"],
        SoftMetal = "soft_metal" ["柔和金属"],
        DarkEdge = "dark_edge" ["深色边缘"],
        SoftEdge = "soft_edge" ["柔边缘"],
        Flat = "flat" ["平面"],
        Clear = "clear" ["透明材料"],
        Powder = "powder" ["粉"],
        TranslucentPowder = "translucent_powder" ["半透明粉"],
        WireFrame = "wire_frame" ["wireframe", "线框"],
    }
}

crate::lenient_enum! {
    /// Mirror a shape.
    pub enum Flip {
        /// Left-right.
        Horizontal = "horizontal" ["水平翻转"],
        /// Top-bottom.
        Vertical = "vertical" ["垂直翻转"],
    }
}

crate::lenient_enum! {
    /// How a connector runs between two shapes (`MsoConnectorType`).
    pub enum ConnectorKind {
        /// Right angles (default).
        Elbow = "elbow" ["肘形", "折线"],
        /// A straight line.
        Straight = "straight" ["line", "直线"],
        /// A curve.
        Curved = "curved" ["curve", "曲线"],
    }
}

crate::lenient_enum! {
    /// Where a diagram's layers run.
    pub enum FlowDirection {
        /// From the top down (default).
        Down = "down" ["top_down", "vertical", "向下", "纵向"],
        /// From the left to the right.
        Right = "right" ["left_right", "horizontal", "向右", "横向"],
    }
}

crate::lenient_enum! {
    /// What arrange_shapes does with the shapes.
    pub enum ArrangeAction {
        /// Group them into one (name: the group's name).
        Group = "group" ["组合"],
        /// Ungroup one group.
        Ungroup = "ungroup" ["取消组合"],
        /// Align them (align: left … bottom).
        Align = "align" ["对齐"],
        /// Space them evenly (direction: horizontal or vertical).
        Distribute = "distribute" ["分布"],
        /// In front of everything.
        BringToFront = "bring_to_front" ["front", "置于顶层"],
        /// Behind everything.
        SendToBack = "send_to_back" ["back", "置于底层"],
        /// One step forward.
        BringForward = "bring_forward" ["forward", "上移一层"],
        /// One step backward.
        SendBackward = "send_backward" ["backward", "下移一层"],
        /// Merge them into one shape (merge: union … fragment).
        Merge = "merge" ["merge_shapes", "合并形状"],
    }
}

crate::lenient_enum! {
    /// An edge or centre line shapes are aligned on.
    pub enum AlignTo {
        Left = "left" ["lefts", "左对齐"],
        Center = "center" ["centers", "centre", "水平居中"],
        Right = "right" ["rights", "右对齐"],
        Top = "top" ["tops", "顶端对齐"],
        Middle = "middle" ["middles", "垂直居中"],
        Bottom = "bottom" ["bottoms", "底端对齐"],
    }
}

crate::lenient_enum! {
    /// How shapes are merged (`MsoMergeCmd`).
    pub enum MergeMode {
        Union = "union" ["结合"],
        Combine = "combine" ["组合合并"],
        Intersect = "intersect" ["相交"],
        Subtract = "subtract" ["剪除"],
        Fragment = "fragment" ["拆分"],
    }
}

crate::lenient_enum! {
    /// How text and its shape fit each other (`MsoAutoSize`).
    pub enum AutoFit {
        /// Neither changes.
        None = "none" ["off", "不自动调整"],
        /// The shape grows to the text.
        ShapeToFitText = "shape_to_fit_text" ["resize_shape", "根据文字调整形状大小"],
        /// The text shrinks to the shape.
        ShrinkText = "shrink_text" ["text_to_fit_shape", "shrink_text_on_overflow", "溢出时缩排文字"],
    }
}

crate::lenient_enum! {
    /// Direction of the text in a shape (`MsoTextOrientation`).
    pub enum TextOrientation {
        Horizontal = "horizontal" ["横排"],
        /// East Asian vertical text, top to bottom, columns right to left (竖排).
        Vertical = "vertical" ["vertical_far_east", "竖排"],
        /// Rotated 90° up (reads bottom to top).
        Upward = "upward" ["rotate_270", "所有文字旋转270°"],
        /// Rotated 90° down (reads top to bottom).
        Downward = "downward" ["rotate_90", "所有文字旋转90°"],
        /// Letters stacked one under another.
        Stacked = "stacked" ["堆积"],
    }
}

crate::lenient_enum! {
    /// How Morph matches what moves between two slides.
    pub enum MorphMode {
        /// Shapes (default).
        Objects = "objects" ["object", "对象"],
        /// Words.
        Words = "words" ["word", "字词"],
        /// Characters.
        Characters = "characters" ["chars", "character", "字符"],
    }
}

/// The well-known SmartArt layouts accepted by name in `add_smart_art` (any other layout of
/// PowerPoint is matched by its id or its name as PowerPoint shows it).
pub const SMART_ART_LAYOUTS: &str = "list, process, cycle, hierarchy, org_chart, venn, pyramid, radial, matrix, relationship, chevron, timeline, funnel, gear, target";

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
/// interchangeable, case does not matter), for the field documentation and error messages. A
/// layout of the deck's own slide master is also accepted by its name.
pub const SLIDE_LAYOUTS: &str = "title, text (title and content), two_content, comparison, content_with_caption, picture_with_caption, table, title_only, section_header, blank, picture, content_only, vertical_text";

/// PowerPoint shape names accepted by `add_shape` (the common ones; every `MsoAutoShapeType` works
/// by its name without the msoShape prefix, e.g. folded_corner, block_arc, 5_point_star).
pub const SHAPE_NAMES: &str = "rectangle, rounded_rectangle, oval (circle), diamond, triangle, right_triangle, parallelogram, trapezoid, pentagon, hexagon, octagon, cross, cylinder, cube, arrow (right_arrow), left_arrow, up_arrow, down_arrow, left_right_arrow, chevron, star, flowchart_process, flowchart_decision, line, heart, folded_corner, donut, block_arc, sun, moon, wave, cloud, up_ribbon, down_ribbon, explosion_1, explosion_2, rectangular_callout, oval_callout, cloud_callout, 4_point_star … 32_point_star, pie, chord, tear, frame, gear_6, funnel, circular_arrow, snip_1_rectangle, round_1_rectangle, smiley_face, lightning_bolt, can";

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
        assert_eq!(TransitionEffect::parse("morph"), Ok(TransitionEffect::Morph));
        let e = TransitionEffect::parse("wobble").unwrap_err();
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
