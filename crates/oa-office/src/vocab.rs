//! Closed vocabularies of the edit operations (D5): chart types, legend placements, pivot
//! aggregates, animation effects and triggers, slide transitions.
//!
//! These used to be free strings the drivers matched by hand, so the model only learned a valid
//! value from a failed call. As [`crate::lenient_enum!`] types they appear as `enum` lists in the
//! schema, and every string accepted before (`"Bar "`, `"饼图"`, `"fly in"`) still parses to the
//! same value. The object-model constants stay in the drivers: the names are the shared contract,
//! the numbers belong to each program.

crate::lenient_enum! {
    /// Excel chart type (`CreateChart` / `FormatChart`).
    pub enum ChartType {
        /// Clustered columns (vertical bars).
        Column = "column" ["bar chart", "columns", "柱形图", "柱状图"],
        /// Stacked columns.
        StackedColumn = "stacked_column" ["column stacked", "堆积柱形图"],
        /// Clustered horizontal bars.
        Bar = "bar" ["bars", "条形图"],
        /// Stacked horizontal bars.
        StackedBar = "stacked_bar" ["bar stacked", "堆积条形图"],
        /// Line.
        Line = "line" ["折线图"],
        /// Line with markers.
        LineMarkers = "line_markers" ["line with markers", "带数据标记的折线图"],
        /// Pie.
        Pie = "pie" ["饼图"],
        /// Doughnut.
        Doughnut = "doughnut" ["donut", "圆环图"],
        /// XY scatter.
        Scatter = "scatter" ["xy", "xy scatter", "散点图"],
        /// Area.
        Area = "area" ["面积图"],
        /// Radar.
        Radar = "radar" ["雷达图"],
        /// Bubble.
        Bubble = "bubble" ["气泡图"],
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
        Count = "count" ["计数"],
        Average = "average" ["avg", "mean", "平均", "平均值"],
        Max = "max" ["maximum", "最大值"],
        Min = "min" ["minimum", "最小值"],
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
}
