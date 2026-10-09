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
    /// Vertical alignment of the text on a page.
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
