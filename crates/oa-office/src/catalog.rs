//! One catalog of what `document.edit` and `document.read` can do in each program (D8): the
//! source of `document.capabilities`, of the per-program tool schemas and of the examples.
//!
//! Three things make up the catalog, and nothing is written twice:
//! * the JSON Schema of [`EditOp`] and [`ReadQuery`], generated from the types, whose doc comments
//!   carry every field's type, unit, range, default and allowed values (the first paragraph of a
//!   description is the terse line the tool schemas show, the rest is shown here only);
//! * the support matrix below ([`OPS`], [`TARGETS`], [`QUERIES`]) and the formatting tables of
//!   [`crate::format_caps`]: which program does what today;
//! * one or more examples per operation, target and read query ([`OP_EXAMPLES`] …), each of
//!   which a unit test parses and validates, so an example can never rot.
//!
//! The matrix states what the drivers do now. An operation, target or query a program does not
//! support yet is still described (with no programs), so the model learns it exists and that it
//! is not available, instead of guessing.

use std::sync::OnceLock;

use oa_core::DocKind;
use serde_json::{Map, Value, json};

use crate::edit::EditOp;
use crate::format_caps::{self, FormatCaps};
use crate::read::ReadQuery;

const W: DocKind = DocKind::Word;
const X: DocKind = DocKind::Excel;
const P: DocKind = DocKind::PowerPoint;
const WXP: &[DocKind] = &[W, X, P];
const WP: &[DocKind] = &[W, P];
const WX: &[DocKind] = &[W, X];
const WORD: &[DocKind] = &[W];
const EXCEL: &[DocKind] = &[X];
const PPT: &[DocKind] = &[P];

/// The programs that support one operation, target or read query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Support {
    /// The name as written in JSON (`"write_text"`, `"paragraphs"` …).
    pub name: &'static str,
    /// The document families whose drivers handle it today (WPS uses the same drivers).
    pub programs: &'static [DocKind],
}

const fn s(name: &'static str, programs: &'static [DocKind]) -> Support {
    Support { name, programs }
}

/// Every `EditOp`, with the programs whose driver applies it (word_edit / excel_edit / ppt_edit).
pub const OPS: &[Support] = &[
    s("write_text", WXP),
    s("delete", WXP),
    s("format_text", WXP),
    s("format_paragraph", WP),
    s("apply_style", WP),
    s("list_format", WP),
    s("find_replace", WXP),
    s("insert_table", WP),
    s("insert_image", WP),
    s("insert_break", WORD),
    s("header_footer", WP),
    s("page_setup", WP),
    s("insert_toc", WORD),
    s("comment", WP),
    s("track_changes", WORD),
    s("define_style", WORD),
    s("heading_numbering", WORD),
    s("section_setup", WORD),
    s("insert_caption", WORD),
    s("insert_cross_reference", WORD),
    s("bookmark", WORD),
    s("hyperlink", WORD),
    s("insert_note", WORD),
    s("update_fields", WORD),
    s("write_range", EXCEL),
    s("set_formula", EXCEL),
    s("format_cells", EXCEL),
    s("sort", EXCEL),
    s("auto_filter", EXCEL),
    s("conditional_format", EXCEL),
    s("create_table", EXCEL),
    s("create_chart", EXCEL),
    s("format_chart", EXCEL),
    s("create_pivot", EXCEL),
    s("format_series", EXCEL),
    s("statistics", EXCEL),
    s("data_validation", EXCEL),
    s("define_name", EXCEL),
    s("delete_name", EXCEL),
    s("add_sheet", EXCEL),
    s("rename_sheet", EXCEL),
    s("delete_sheet", EXCEL),
    s("freeze_panes", EXCEL),
    s("add_slide", PPT),
    s("add_text_box", PPT),
    s("add_shape", PPT),
    s("set_notes", PPT),
    s("delete_slide", PPT),
    s("move_slide", PPT),
    s("duplicate_slide", PPT),
    s("apply_design", PPT),
    s("add_animation", PPT),
    s("clear_animations", PPT),
    s("set_transition", PPT),
    s("format_shape", PPT),
    s("add_connector", PPT),
    s("draw_diagram", PPT),
    s("arrange_shapes", PPT),
    s("add_freeform", PPT),
    s("add_smart_art", PPT),
    s("add_chart", PPT),
    s("set_background", PPT),
    s("morph_to", PPT),
    s("move_animation", PPT),
    s("run_macro", WXP),
    s("add_macro_module", WXP),
];

/// Operations the per-request schema shows by name and summary only: their fields (and an example)
/// come from `document.capabilities`, which keeps the schema the model receives with every request
/// within its budget. These are the long-document and setup operations a task uses a few times
/// at most, normally following a skill that spells the call out.
pub const BRIEF_OPS: &[&str] = &[
    "page_setup",
    "header_footer",
    "comment",
    "track_changes",
    "define_style",
    "heading_numbering",
    "section_setup",
    "insert_caption",
    "insert_cross_reference",
    "bookmark",
    "hyperlink",
    "insert_note",
    "run_macro",
    "add_macro_module",
    "define_name",
    "delete_name",
];

/// Further operations shown without fields when every program's vocabulary is shown at once (no
/// document docked yet): once a document is docked, its program's schema has their fields.
pub const BRIEF_OPS_ALL_PROGRAMS: &[&str] = &[
    "insert_toc",
    "insert_break",
    "conditional_format",
    "create_pivot",
    "format_chart",
    "freeze_panes",
    "auto_filter",
    "format_series",
    "statistics",
    "data_validation",
    "add_animation",
    "clear_animations",
    "set_transition",
    "apply_design",
    "set_notes",
    "move_slide",
];

/// Further operations shown without fields while docked to Excel (S2): its chart, validation,
/// filter and sheet-setup vocabulary is the largest of any program; the excel-analysis skill
/// spells these calls out, and `document.capabilities` gives their fields.
pub const BRIEF_OPS_EXCEL: &[&str] = &[
    "format_chart",
    "format_series",
    "data_validation",
    "auto_filter",
    "conditional_format",
    "create_table",
    "freeze_panes",
    "rename_sheet",
    "delete_sheet",
    "find_replace",
];

/// Further operations shown without fields while docked to PowerPoint (S3): its diagram, chart,
/// SmartArt, background and Morph vocabulary is used a few times per deck, following the
/// ppt-animation and ppt-design skills; `document.capabilities` gives their fields.
pub const BRIEF_OPS_PPT: &[&str] = &[
    "add_connector",
    "draw_diagram",
    "arrange_shapes",
    "add_freeform",
    "add_smart_art",
    "add_chart",
    "set_background",
    "morph_to",
    "move_animation",
    "apply_design",
    "set_notes",
    "move_slide",
    "find_replace",
    "set_transition",
    "clear_animations",
    "insert_table",
    "insert_image",
];

/// The operations a schema for `kind` (every program when `None`) shows by name only.
pub fn brief_ops_for(kind: Option<DocKind>) -> Vec<&'static str> {
    let mut brief = BRIEF_OPS.to_vec();
    match kind {
        None => {
            brief.extend_from_slice(BRIEF_OPS_ALL_PROGRAMS);
            brief.extend(
                BRIEF_OPS_PPT
                    .iter()
                    .filter(|o| !BRIEF_OPS_ALL_PROGRAMS.contains(o) && **o != "find_replace"),
            );
            brief.extend(["format_shape", "duplicate_slide", "add_shape", "add_text_box"]);
        }
        Some(DocKind::Excel) => brief.extend_from_slice(BRIEF_OPS_EXCEL),
        Some(DocKind::PowerPoint) => brief.extend_from_slice(BRIEF_OPS_PPT),
        Some(_) => {}
    }
    brief
}

/// Every `Target` kind, with the programs whose driver resolves it.
pub const TARGETS: &[Support] = &[
    s("selection", WXP),
    s("paragraphs", WORD),
    s("document", WORD),
    s("find", WX),
    s("range", EXCEL),
    s("shape", PPT),
    s("slide", PPT),
    s("text", WXP),
];

/// Every `ReadQuery`, with the programs whose driver answers it.
pub const QUERIES: &[Support] = &[
    s("summary", WXP),
    s("selection", WXP),
    s("paragraphs", WORD),
    s("section", WORD),
    s("table", WORD),
    s("review", WORD),
    s("range", EXCEL),
    s("sheets", EXCEL),
    s("slide", PPT),
    s("find", WXP),
    s("format", WXP),
    s("layout", WORD),
    s("styles", WORD),
];

/// Valid examples of every operation (parsed and validated by a test; shown by
/// `document.capabilities`).
pub const OP_EXAMPLES: &[(&str, &str)] = &[
    (
        "write_text",
        r##"{"op":"write_text","target":{"target":"document"},"at":"end","text":"# 第一章\n正文第一段。"}"##,
    ),
    (
        "write_text",
        r#"{"op":"write_text","target":{"target":"range","address":"B2"},"at":"replace","text":"已完成"}"#,
    ),
    (
        "delete",
        r#"{"op":"delete","target":{"target":"paragraphs","from":4,"to":5}}"#,
    ),
    (
        "format_text",
        r##"{"op":"format_text","target":{"target":"paragraphs","from":2,"to":2},"format":{"bold":true,"color":"#C00000","size":14}}"##,
    ),
    (
        "format_text",
        r#"{"op":"format_text","target":{"target":"paragraphs","from":3,"to":3},"format":{"size_steps":1}}"#,
    ),
    (
        "format_text",
        r#"{"op":"format_text","target":{"target":"text","in":{"target":"document"},"find":{"text":"重要","all":true}},"format":{"color":"red","bold":true,"underline":"wavy"}}"#,
    ),
    (
        "format_text",
        r#"{"op":"format_text","target":{"target":"text","in":{"target":"range","address":"B3"},"find":{"text":"合计"}},"format":{"bold":true,"color":"red"}}"#,
    ),
    (
        "format_paragraph",
        r#"{"op":"format_paragraph","target":{"target":"paragraphs","from":2,"to":9},"format":{"alignment":"justify","first_line_indent_chars":2,"line_spacing":1.5}}"#,
    ),
    (
        "apply_style",
        r#"{"op":"apply_style","target":{"target":"paragraphs","from":1,"to":1},"style":"Heading 1"}"#,
    ),
    (
        "list_format",
        r#"{"op":"list_format","target":{"target":"paragraphs","from":3,"to":6},"numbered":true}"#,
    ),
    (
        "find_replace",
        r#"{"op":"find_replace","find":"2025年","replace":"2026年"}"#,
    ),
    (
        "insert_table",
        r#"{"op":"insert_table","target":{"target":"paragraphs","from":3,"to":3},"at":"after","rows":[["地区","销售额"],["华东","120"]]}"#,
    ),
    (
        "insert_image",
        r#"{"op":"insert_image","target":{"target":"paragraphs","from":2,"to":2},"at":"after","path":"C:\\Users\\me\\Pictures\\chart.png","width_pt":360}"#,
    ),
    (
        "insert_break",
        r#"{"op":"insert_break","target":{"target":"paragraphs","from":12,"to":12},"kind":"page"}"#,
    ),
    (
        "insert_break",
        r#"{"op":"insert_break","target":{"target":"paragraphs","from":5,"to":5},"kind":"odd_page"}"#,
    ),
    (
        "header_footer",
        r#"{"op":"header_footer","header":"年度报告","page_numbers":true}"#,
    ),
    (
        "header_footer",
        r#"{"op":"header_footer","section":3,"link_to_previous":false,"header":"{chapter}","footer":"第 {page} 页 共 {pages} 页"}"#,
    ),
    (
        "page_setup",
        r#"{"op":"page_setup","orientation":"landscape","paper":"a4","margins_cm":[2.54,3.17,2.54,3.17]}"#,
    ),
    (
        "insert_toc",
        r#"{"op":"insert_toc","target":{"target":"paragraphs","from":2,"to":2},"levels":3,"title":"目录","leader":"dots"}"#,
    ),
    (
        "insert_toc",
        r#"{"op":"insert_toc","target":{"target":"paragraphs","from":3,"to":3},"figures":"图"}"#,
    ),
    (
        "comment",
        r#"{"op":"comment","target":{"target":"find","text":"预算"},"text":"请核对这个数字"}"#,
    ),
    ("track_changes", r#"{"op":"track_changes","on":true}"#),
    (
        "define_style",
        r#"{"op":"define_style","name":"Heading 1","font":{"font":"黑体","size_name":"三号","bold":true},"paragraph":{"alignment":"center","space_before_lines":1,"space_after_lines":1,"page_break_before":true}}"#,
    ),
    (
        "define_style",
        r#"{"op":"define_style","name":"Normal","font":{"east_asian_font":"宋体","latin_font":"Times New Roman","size_name":"小四"},"paragraph":{"line_spacing":1.5,"first_line_indent_chars":2}}"#,
    ),
    (
        "heading_numbering",
        r#"{"op":"heading_numbering","preset":"chapter"}"#,
    ),
    (
        "heading_numbering",
        r#"{"op":"heading_numbering","levels":[{"format":"第%1章","numerals":"chinese"},{"format":"%1.%2","numerals":"legal"},{"format":"%1.%2.%3","numerals":"legal"}]}"#,
    ),
    (
        "section_setup",
        r#"{"op":"section_setup","section":2,"page_number_style":"roman","page_number_start":1}"#,
    ),
    (
        "section_setup",
        r#"{"op":"section_setup","size_cm":[18.5,26],"margins_cm":[2.5,2,2.5,2],"gutter_cm":0.5,"mirror_margins":true}"#,
    ),
    (
        "insert_caption",
        r#"{"op":"insert_caption","target":{"target":"paragraphs","from":12,"to":12},"label":"图","text":"系统结构"}"#,
    ),
    (
        "insert_cross_reference",
        r#"{"op":"insert_cross_reference","target":{"target":"find","text":"如所示"},"at":"end","bookmark":"fig_1","show":"text"}"#,
    ),
    (
        "bookmark",
        r#"{"op":"bookmark","target":{"target":"paragraphs","from":20,"to":20},"name":"结论"}"#,
    ),
    (
        "hyperlink",
        r#"{"op":"hyperlink","target":{"target":"find","text":"官方网站"},"url":"https://www.example.com"}"#,
    ),
    (
        "insert_note",
        r#"{"op":"insert_note","target":{"target":"find","text":"龙山文化"},"text":"见《考古》1990 年第 3 期。"}"#,
    ),
    ("update_fields", r#"{"op":"update_fields"}"#),
    (
        "write_range",
        r#"{"op":"write_range","sheet":"Sheet1","top_left":"A1","values":[["月份","销售额"],["7月",120],["合计","=SUM(B2:B2)"]]}"#,
    ),
    (
        "set_formula",
        r#"{"op":"set_formula","address":"D2","formula":"=B2*C2","fill_to":"D2:D20"}"#,
    ),
    (
        "set_formula",
        r#"{"op":"set_formula","address":"F2","formula":"=SORT(UNIQUE(A2:A200))"}"#,
    ),
    (
        "format_cells",
        r##"{"op":"format_cells","address":"A1:D1","format":{"text":{"bold":true},"fill":"#DDEBF7","border":"thin","h_align":"center"}}"##,
    ),
    (
        "format_cells",
        r#"{"op":"format_cells","address":"A1:D20","format":{"borders":[{"edge":"outline","weight":"medium"},{"edge":"inside_horizontal","style":"dot","color":"gray"}],"v_align":"center","row_height_pt":20}}"#,
    ),
    (
        "sort",
        r#"{"op":"sort","address":"A1:D20","key_column":2,"descending":true}"#,
    ),
    (
        "sort",
        r#"{"op":"sort","address":"A1:D200","keys":[{"column":1},{"column":4,"descending":true}]}"#,
    ),
    ("auto_filter", r#"{"op":"auto_filter","address":"A1:D20"}"#),
    (
        "auto_filter",
        r#"{"op":"auto_filter","address":"A1:D200","field":2,"filter":"values","values":["华东","华南"]}"#,
    ),
    (
        "conditional_format",
        r#"{"op":"conditional_format","address":"C2:C20","rule":"<0"}"#,
    ),
    (
        "conditional_format",
        r##"{"op":"conditional_format","address":"C2:C20","kind":"data_bar","colors":["#5B9BD5"]}"##,
    ),
    (
        "create_table",
        r#"{"op":"create_table","address":"A1:D20","name":"Sales","style":"TableStyleMedium2"}"#,
    ),
    (
        "create_chart",
        r#"{"op":"create_chart","source":"A1:B7","chart_type":"pie","title":"占比","anchor":"E2"}"#,
    ),
    (
        "create_chart",
        r#"{"op":"create_chart","chart_type":"combo","name":"销售与增长","series":[{"name":"销售额","values":"B2:B13","x_values":"A2:A13","chart_type":"column"},{"name":"增长率","values":"C2:C13","x_values":"A2:A13","chart_type":"line_markers","axis":"secondary"}],"anchor":"E2"}"#,
    ),
    (
        "format_chart",
        r#"{"op":"format_chart","chart":1,"legend":"bottom","data_labels":true,"y_title":"万元"}"#,
    ),
    (
        "format_chart",
        r#"{"op":"format_chart","chart":"占比","labels":{"percent":true,"category":true,"number_format":"0.0%","position":"best_fit"}}"#,
    ),
    (
        "create_pivot",
        r#"{"op":"create_pivot","source":"A1:D200","dest_sheet":"汇总","rows":["地区"],"values":["销售额"],"aggregate":"sum"}"#,
    ),
    (
        "create_pivot",
        r##"{"op":"create_pivot","source":"A1:E500","dest_sheet":"透视","rows":["地区"],"filters":["产品"],"values":[{"field":"金额","aggregate":"sum","number_format":"#,##0"},{"field":"金额","show_as":"percent_of_total","caption":"占比"}],"chart":"column"}"##,
    ),
    (
        "format_series",
        r#"{"op":"format_series","chart":"销售与增长","series":2,"marker":"circle","line_width_pt":2.25,"trendline":{"kind":"linear","show_r2":true}}"#,
    ),
    (
        "statistics",
        r#"{"op":"statistics","source":"B1:C101","dest":"F1","measures":["count","mean","median","stdev","min","max"],"bins":[60,70,80,90,100]}"#,
    ),
    (
        "data_validation",
        r#"{"op":"data_validation","address":"C2:C200","kind":"list","values":["华东","华南","华北"],"error_message":"请从列表中选择"}"#,
    ),
    (
        "define_name",
        r#"{"op":"define_name","name":"销售额","refers_to":"数据!C2:C101"}"#,
    ),
    ("delete_name", r#"{"op":"delete_name","name":"销售额"}"#),
    ("add_sheet", r#"{"op":"add_sheet","name":"汇总"}"#),
    (
        "rename_sheet",
        r#"{"op":"rename_sheet","from":"Sheet1","to":"明细"}"#,
    ),
    ("delete_sheet", r#"{"op":"delete_sheet","name":"Sheet3"}"#),
    ("freeze_panes", r#"{"op":"freeze_panes","cell":"B2"}"#),
    (
        "add_slide",
        r#"{"op":"add_slide","layout":"text","title":"回顾","body":["要点一","要点二"]}"#,
    ),
    (
        "add_text_box",
        r#"{"op":"add_text_box","slide":2,"text":"注：数据截至九月","left_pt":40,"top_pt":480,"width_pt":400,"height_pt":30,"format":{"size":12}}"#,
    ),
    (
        "add_shape",
        r##"{"op":"add_shape","slide":2,"shape":"rounded_rectangle","left_pt":100,"top_pt":150,"width_pt":200,"height_pt":80,"fill":"#4472C4"}"##,
    ),
    (
        "set_notes",
        r#"{"op":"set_notes","slide":1,"notes":"开场白：先讲结论。"}"#,
    ),
    ("delete_slide", r#"{"op":"delete_slide","index":5}"#),
    ("move_slide", r#"{"op":"move_slide","from":5,"to":2}"#),
    ("duplicate_slide", r#"{"op":"duplicate_slide","index":3}"#),
    ("apply_design", r#"{"op":"apply_design","font":"微软雅黑"}"#),
    (
        "add_animation",
        r#"{"op":"add_animation","slide":2,"shape":"Title 1","effect":"fly_in","trigger":"after_previous"}"#,
    ),
    ("clear_animations", r#"{"op":"clear_animations","slide":2}"#),
    (
        "format_shape",
        r##"{"op":"format_shape","slide":2,"shape":"卡片","left_pt":80,"rotation_deg":-5,"style":{"gradient":{"stops":[{"color":"#5B9BD5","position_pct":0},{"color":"#1F4E79","position_pct":100}],"angle_deg":90},"shadow":{"blur_pt":8,"offset_y_pt":4,"transparency_pct":60}}}"##,
    ),
    (
        "add_connector",
        r##"{"op":"add_connector","slide":2,"from":"开始","to":"审批","kind":"elbow","style":{"arrow_end":"triangle"}}"##,
    ),
    (
        "draw_diagram",
        r##"{"op":"draw_diagram","slide":2,"direction":"right","nodes":[{"key":"a","text":"提交"},{"key":"b","text":"审批","shape":"flowchart_decision"},{"key":"c","text":"归档"}],"edges":[{"from":"a","to":"b"},{"from":"b","to":"c","label":"通过"},{"from":"b","to":"a","label":"退回"}]}"##,
    ),
    (
        "arrange_shapes",
        r##"{"op":"arrange_shapes","slide":1,"shapes":["A","B","C"],"action":"distribute","direction":"horizontal"}"##,
    ),
    (
        "add_freeform",
        r##"{"op":"add_freeform","slide":1,"path":"M 100 300 C 200 100 400 100 500 300 Z","style":{"fill":"#F4B183"},"name":"山"}"##,
    ),
    (
        "add_smart_art",
        r##"{"op":"add_smart_art","slide":3,"layout":"hierarchy","items":["总经理",{"text":"市场部","level":2},{"text":"研发部","level":2}]}"##,
    ),
    (
        "add_chart",
        r##"{"op":"add_chart","slide":4,"chart_type":"pie","title":"市场份额","data":[["","占比"],["A",40],["B",35],["C",25]]}"##,
    ),
    (
        "set_background",
        r##"{"op":"set_background","all":true,"gradient":{"stops":[{"color":"#0F2027","position_pct":0},{"color":"#2C5364","position_pct":100}],"angle_deg":90}}"##,
    ),
    (
        "morph_to",
        r##"{"op":"morph_to","slide":2,"changes":[{"shape":"圆","left_pt":600,"width_pt":200,"height_pt":200,"style":{"fill":"orange"}}],"duration_s":1.5}"##,
    ),
    (
        "move_animation",
        r#"{"op":"move_animation","slide":2,"from":3,"to":1}"#,
    ),
    (
        "set_transition",
        r#"{"op":"set_transition","slide":2,"effect":"fade","duration_s":0.7}"#,
    ),
    ("run_macro", r#"{"op":"run_macro","name":"Module1.FormatReport"}"#),
    (
        "add_macro_module",
        r#"{"op":"add_macro_module","module":"Report","code":"Public Function Total() As String\nTotal = \"ok\"\nEnd Function"}"#,
    ),
];

/// Valid examples of every target.
pub const TARGET_EXAMPLES: &[(&str, &str)] = &[
    ("selection", r#"{"target":"selection"}"#),
    ("paragraphs", r#"{"target":"paragraphs","from":3,"to":3}"#),
    ("document", r#"{"target":"document"}"#),
    ("find", r#"{"target":"find","text":"预算","occurrence":2}"#),
    (
        "range",
        r#"{"target":"range","sheet":"Sheet1","address":"B2:D9"}"#,
    ),
    ("shape", r#"{"target":"shape","slide":2,"shape":"Title 1"}"#),
    ("slide", r#"{"target":"slide","index":2}"#),
    (
        "text",
        r#"{"target":"text","in":{"target":"paragraphs","from":3,"to":3},"find":{"text":"重要","occurrence":2}}"#,
    ),
    (
        "text",
        r#"{"target":"text","in":{"target":"paragraphs","from":2,"to":2},"sentence":1,"chars":{"start":0,"len":3}}"#,
    ),
    (
        "text",
        r#"{"target":"text","in":{"target":"range","sheet":"汇总","address":"B3"},"chars":{"start":0,"len":2}}"#,
    ),
];

/// Valid examples of every read query.
pub const QUERY_EXAMPLES: &[(&str, &str)] = &[
    ("summary", r#"{"query":"summary"}"#),
    ("selection", r#"{"query":"selection"}"#),
    ("paragraphs", r#"{"query":"paragraphs","from":1,"to":50}"#),
    ("section", r#"{"query":"section","index":2}"#),
    ("table", r#"{"query":"table","index":1}"#),
    ("review", r#"{"query":"review"}"#),
    (
        "range",
        r#"{"query":"range","sheet":"Sheet1","address":"A1:D20"}"#,
    ),
    (
        "range",
        r#"{"query":"range","address":"F1:G12","values":"formula"}"#,
    ),
    ("sheets", r#"{"query":"sheets"}"#),
    ("slide", r#"{"query":"slide","index":2}"#),
    ("find", r#"{"query":"find","text":"预算"}"#),
    (
        "format",
        r#"{"query":"format","target":{"target":"paragraphs","from":2,"to":2}}"#,
    ),
    (
        "format",
        r#"{"query":"format","target":{"target":"range","address":"B3"}}"#,
    ),
    ("layout", r#"{"query":"layout"}"#),
    ("styles", r#"{"query":"styles"}"#),
];

/// The name a program goes by in the catalog and in `document.capabilities`.
pub fn program_name(kind: DocKind) -> &'static str {
    match kind {
        DocKind::Word => "word",
        DocKind::Excel => "excel",
        DocKind::PowerPoint => "powerpoint",
    }
}

/// The program a name stands for: `word`, `excel`, `powerpoint` (also `ppt`, WPS and Chinese
/// names); `None` for anything else.
pub fn program_of(name: &str) -> Option<DocKind> {
    match crate::values::normalize_name(name).as_str() {
        "word" | "wps_writer" | "wps文字" | "wps_文字" | "文字" | "docx" => Some(DocKind::Word),
        "excel" | "wps_sheets" | "wps表格" | "wps_表格" | "表格" | "xlsx" => Some(DocKind::Excel),
        "powerpoint" | "power_point" | "ppt" | "pptx" | "wps_presentation" | "wps演示" | "wps_演示"
        | "演示" => Some(DocKind::PowerPoint),
        _ => None,
    }
}

fn supports(entry: &Support, kind: Option<DocKind>) -> bool {
    match kind {
        Some(k) => entry.programs.contains(&k),
        None => !entry.programs.is_empty(),
    }
}

fn names_for(table: &[Support], kind: Option<DocKind>) -> Vec<&'static str> {
    table
        .iter()
        .filter(|e| supports(e, kind))
        .map(|e| e.name)
        .collect()
}

/// The operations `kind`'s driver applies; `None`: those any program applies.
pub fn ops_for(kind: Option<DocKind>) -> Vec<&'static str> {
    names_for(OPS, kind)
}

/// The targets `kind`'s driver resolves; `None`: those any program resolves.
pub fn targets_for(kind: Option<DocKind>) -> Vec<&'static str> {
    names_for(TARGETS, kind)
}

/// The read queries `kind`'s driver answers; `None`: those any program answers.
pub fn queries_for(kind: Option<DocKind>) -> Vec<&'static str> {
    names_for(QUERIES, kind)
}

/// The formatting tables of `kind`, or of every document program.
fn caps_of(kind: Option<DocKind>) -> Vec<&'static FormatCaps> {
    match kind {
        Some(k) => vec![format_caps::for_kind(k)],
        None => vec![&format_caps::WORD, &format_caps::EXCEL, &format_caps::POWERPOINT],
    }
}

/// `TextFormat` fields `kind` sets today (`None`: any program), in the schema's order.
pub fn text_fields_for(kind: Option<DocKind>) -> Vec<String> {
    let caps = caps_of(kind);
    def_properties("TextFormat")
        .into_iter()
        .filter(|f| caps.iter().any(|c| c.text.contains(&f.as_str())))
        .collect()
}

/// `ParagraphFormat` fields `kind` sets today (`None`: any program), in the schema's order.
pub fn paragraph_fields_for(kind: Option<DocKind>) -> Vec<String> {
    let caps = caps_of(kind);
    def_properties("ParagraphFormat")
        .into_iter()
        .filter(|f| caps.iter().any(|c| c.paragraph.contains(&f.as_str())))
        .collect()
}

/// The programs that set a `TextFormat` (`paragraph == false`) or `ParagraphFormat` field.
fn format_field_programs(field: &str, paragraph: bool) -> Vec<&'static str> {
    [DocKind::Word, DocKind::Excel, DocKind::PowerPoint]
        .into_iter()
        .filter(|k| {
            let caps = format_caps::for_kind(*k);
            if paragraph {
                caps.paragraph.contains(&field)
            } else {
                caps.text.contains(&field)
            }
        })
        .map(program_name)
        .collect()
}

/// The full schema of [`EditOp`] (descriptions in full, every definition).
pub fn edit_schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(|| serde_json::to_value(schemars::schema_for!(EditOp)).unwrap_or(Value::Null))
}

/// The full schema of [`ReadQuery`].
pub fn read_schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(|| serde_json::to_value(schemars::schema_for!(ReadQuery)).unwrap_or(Value::Null))
}

/// Property names of a definition of the edit schema.
fn def_properties(def: &str) -> Vec<String> {
    edit_schema()
        .pointer(&format!("/$defs/{def}/properties"))
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

/// The first paragraph of a description, on one line: the terse line tool schemas show.
pub fn terse(description: &str) -> String {
    let first = description.split("\n\n").next().unwrap_or_default();
    let one_line = first.split_whitespace().collect::<Vec<_>>().join(" ");
    match one_line.find("Example") {
        Some(at) => one_line[..at].trim_end().to_owned(),
        None => one_line,
    }
}

/// A description with its line breaks inside paragraphs joined (paragraphs stay apart).
fn full(description: &str) -> String {
    description
        .split("\n\n")
        .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The variant of a tagged enum's schema (`oneOf`) whose `tag` property is `name`.
fn variant<'a>(schema: &'a Value, tag: &str, name: &str) -> Option<&'a Value> {
    schema.get("oneOf")?.as_array()?.iter().find(|v| {
        v.pointer(&format!("/properties/{tag}/const"))
            .and_then(Value::as_str)
            == Some(name)
    })
}

/// Follow `$ref`s inside `root`.
fn resolve<'a>(root: &'a Value, mut schema: &'a Value) -> &'a Value {
    for _ in 0..8 {
        let Some(pointer) = schema
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix('#'))
        else {
            break;
        };
        match root.pointer(pointer) {
            Some(next) => schema = next,
            None => break,
        }
    }
    schema
}

/// `Option<T>`'s `anyOf: [T, null]` as T.
fn non_null(schema: &Value) -> &Value {
    match schema.get("anyOf").and_then(Value::as_array) {
        Some(alts) if alts.len() == 2 && alts.iter().any(|a| a.get("type") == Some(&json!("null"))) => alts
            .iter()
            .find(|a| a.get("type") != Some(&json!("null")))
            .unwrap_or(schema),
        _ => schema,
    }
}

/// The values of a closed set (`enum`, or `oneOf` of constants).
fn enum_values(schema: &Value) -> Option<Value> {
    if let Some(values) = schema.get("enum") {
        return Some(values.clone());
    }
    let alts = schema.get("oneOf")?.as_array()?;
    let consts: Vec<Value> = alts.iter().filter_map(|a| a.get("const").cloned()).collect();
    (consts.len() == alts.len() && !consts.is_empty()).then_some(Value::Array(consts))
}

/// A short type name: `string`, `integer`, `array of string`, `TextFormat` …
fn type_name(root: &Value, schema: &Value) -> String {
    let schema = non_null(schema);
    if let Some(name) = schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.rsplit('/').next())
    {
        let def = resolve(root, schema);
        if enum_values(def).is_some() {
            return "string".into();
        }
        return match name {
            "Color" => "colour".into(),
            other => other.to_owned(),
        };
    }
    match schema.get("type") {
        Some(Value::String(t)) if t == "array" => match schema.get("items") {
            Some(items) if items.is_object() => format!("array of {}", type_name(root, items)),
            _ => "array".into(),
        },
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(ts)) => ts
            .iter()
            .filter_map(Value::as_str)
            .filter(|t| *t != "null")
            .collect::<Vec<_>>()
            .join(" or "),
        _ if schema.get("anyOf").is_some() => "one of several forms".into(),
        _ => "any".into(),
    }
}

/// One field of an operation, query or target, for a capability card.
fn field_doc(root: &Value, name: &str, prop: &Value, required: bool) -> Value {
    let inner = non_null(prop);
    let def = resolve(root, inner);
    let mut out = Map::new();
    out.insert("name".into(), json!(name));
    out.insert("type".into(), json!(type_name(root, prop)));
    if required {
        out.insert("required".into(), json!(true));
    }
    if let Some(d) = prop.get("default").filter(|d| !d.is_null()) {
        out.insert("default".into(), d.clone());
    }
    if let Some(values) = enum_values(def) {
        out.insert("values".into(), values);
    }
    for (key, short) in [("minimum", "min"), ("maximum", "max")] {
        if let Some(v) = inner.get(key).or_else(|| def.get(key)) {
            out.insert(short.into(), v.clone());
        }
    }
    let description = prop
        .get("description")
        .or_else(|| def.get("description"))
        .and_then(Value::as_str)
        .map(full)
        .unwrap_or_default();
    out.insert("description".into(), json!(description));
    Value::Object(out)
}

/// The fields of a variant or definition, the tag left out.
fn fields_of(root: &Value, schema: &Value, tag: Option<&str>) -> Vec<Value> {
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|props| {
            props
                .iter()
                .filter(|(name, _)| Some(name.as_str()) != tag)
                .map(|(name, prop)| field_doc(root, name, prop, required.contains(&name.as_str())))
                .collect()
        })
        .unwrap_or_default()
}

fn programs_json(programs: &[DocKind]) -> Value {
    json!(programs.iter().map(|k| program_name(*k)).collect::<Vec<_>>())
}

fn examples_of(table: &[(&str, &str)], name: &str) -> Vec<Value> {
    table
        .iter()
        .filter(|(n, _)| *n == name)
        .filter_map(|(_, e)| serde_json::from_str(e).ok())
        .collect()
}

fn lookup(table: &'static [Support], name: &str) -> Option<&'static Support> {
    table.iter().find(|e| e.name == name)
}

/// Why `name` is not in `table`, listing what is (for `kind`, when given).
fn unknown(what: &str, name: &str, table: &[Support], kind: Option<DocKind>) -> String {
    let names: Vec<&str> = match kind {
        Some(k) => names_for(table, Some(k)),
        None => table.iter().map(|e| e.name).collect(),
    };
    let scope = kind.map_or(String::new(), |k| format!(" in {}", program_name(k)));
    format!(
        "unknown {what} “{name}”; the {what}s{scope} are: {}",
        names.join(", ")
    )
}

/// What a program can do, one line each: its operations, targets and read queries, and the
/// formatting fields it sets. `None`: every document program, each entry with its programs.
pub fn overview(kind: Option<DocKind>) -> Value {
    let edit = edit_schema();
    let read = read_schema();
    let list = |table: &[Support], schema: &Value, root_def: Option<&str>, tag: &str| -> Vec<Value> {
        let source = match root_def {
            Some(def) => schema.pointer(&format!("/$defs/{def}")).unwrap_or(&Value::Null),
            None => schema,
        };
        table
            .iter()
            .filter(|e| supports(e, kind))
            .map(|e| {
                let summary = variant(source, tag, e.name)
                    .and_then(|v| v.get("description"))
                    .and_then(Value::as_str)
                    .map(terse)
                    .unwrap_or_default();
                let mut row = json!({ tag: e.name, "summary": summary });
                if kind.is_none() {
                    row["programs"] = programs_json(e.programs);
                }
                row
            })
            .collect()
    };
    let not_yet = |table: &[Support]| -> Vec<&str> {
        table
            .iter()
            .filter(|e| !supports(e, kind))
            .map(|e| e.name)
            .collect()
    };
    let mut out = json!({
        "program": kind.map_or("all", program_name),
        "ops": list(OPS, edit, None, "op"),
        "targets": list(TARGETS, edit, Some("Target"), "target"),
        "queries": list(QUERIES, read, None, "query"),
        "text_format": text_fields_for(kind),
        "paragraph_format": paragraph_fields_for(kind),
        "not_available": {
            "ops": not_yet(OPS),
            "targets": not_yet(TARGETS),
            "queries": not_yet(QUERIES),
        },
        "next": "call again with op, query, target or format (text, paragraph, cell) for the fields and an example",
    });
    if kind == Some(DocKind::Excel) {
        out["cell_format"] = json!(def_properties("CellFormat"));
        out["scripts"] = excel_scripts();
    }
    out
}

/// Excel's script routes (S2), best first: VBA needs a Trust Center setting the user must turn on
/// themselves (read sheets says `vba_access`), so the work is done without it whenever possible.
pub const EXCEL_SCRIPTS: &[(&str, &str, &str)] = &[
    (
        "the same change on many sheets, rows or files: loop over document.edit in script.run",
        "script.run",
        r#"{"code":"const r = oa.call('document.read', {query: {query: 'sheets'}}); for (const s of r.data.sheets) oa.call('document.edit', {label: '合计', ops: [{op: 'set_formula', sheet: s.name, address: 'E2', formula: '=SUM(B2:D2)', fill_to: 'E2:E50'}]}); print(r.data.sheets.length);"}"#,
    ),
    (
        "values computed in code: read a block, compute, write the result back in one write_range",
        "script.run",
        r#"{"code":"const r = oa.call('document.read', {query: {query: 'range', address: 'A2:B100'}}); const rows = r.data.rows.filter(x => x[0] !== null).map(x => [x[0], x[1] * 1.13]); oa.call('document.edit', {label: '含税价', ops: [{op: 'write_range', top_left: 'D2', values: rows}]}); print(rows.length);"}"#,
    ),
    (
        "one object-model property no operation has (look it up with office.describe first)",
        "office.invoke",
        r#"{"path":"Worksheets(\"数据\").ChartObjects(\"销售\").Chart","member":"ChartStyle","kind":"put","args":[209]}"#,
    ),
    (
        "VBA only when read sheets says vba_access true (the user enabled it): add_macro_module, then run_macro",
        "document.edit",
        r#"{"label":"宏","ops":[{"op":"add_macro_module","module":"Report","code":"Public Function Total() As Double\nTotal = Application.WorksheetFunction.Sum(ThisWorkbook.Worksheets(1).Range(\"B:B\"))\nEnd Function"},{"op":"run_macro","name":"Report.Total"}]}"#,
    ),
];

/// [`EXCEL_SCRIPTS`] as the overview lists them.
fn excel_scripts() -> Value {
    json!(
        EXCEL_SCRIPTS
            .iter()
            .map(|(when, tool, example)| json!({
                "when": when,
                "tool": tool,
                "example": serde_json::from_str::<Value>(example).unwrap_or(Value::Null),
            }))
            .collect::<Vec<_>>()
    )
}

/// The full card of one operation: what it does, which programs have it, every field (type,
/// unit and range in the description, default, allowed values), the targets and formatting
/// fields it takes in `kind`, and valid examples.
pub fn op_card(name: &str, kind: Option<DocKind>) -> Result<Value, String> {
    let entry = lookup(OPS, name).ok_or_else(|| unknown("op", name, OPS, kind))?;
    let edit = edit_schema();
    let v = variant(edit, "op", name).ok_or_else(|| format!("op “{name}” has no schema"))?;
    let mut card = json!({
        "op": name,
        "programs": programs_json(entry.programs),
        "description": v.get("description").and_then(Value::as_str).map(full).unwrap_or_default(),
        "fields": fields_of(edit, v, Some("op")),
        "examples": examples_of(OP_EXAMPLES, name),
    });
    if let Some(k) = kind
        && !entry.programs.contains(&k)
    {
        card["note"] = json!(format!(
            "{} does not have this operation; it is listed for reference",
            program_name(k)
        ));
    }
    let props = v.get("properties").and_then(Value::as_object);
    if props.is_some_and(|p| p.contains_key("target")) {
        card["targets"] = json!(
            TARGETS
                .iter()
                .filter(|e| supports(e, kind))
                .map(target_summary)
                .collect::<Vec<_>>()
        );
    }
    let refs = serde_json::to_string(v).unwrap_or_default();
    if refs.contains("#/$defs/TextFormat") {
        card["text_format"] = format_fields("TextFormat", kind);
    }
    if refs.contains("#/$defs/ParagraphFormat") {
        card["paragraph_format"] = format_fields("ParagraphFormat", kind);
    }
    if refs.contains("#/$defs/CellFormat") {
        card["cell_format"] = format_fields("CellFormat", kind);
        card["text_format"] = format_fields("TextFormat", Some(DocKind::Excel));
    }
    Ok(card)
}

/// One target kind, briefly: name, programs, summary, fields.
fn target_summary(entry: &Support) -> Value {
    let edit = edit_schema();
    let targets = edit.pointer("/$defs/Target").unwrap_or(&Value::Null);
    let v = variant(targets, "target", entry.name);
    json!({
        "target": entry.name,
        "programs": programs_json(entry.programs),
        "summary": v.and_then(|v| v.get("description")).and_then(Value::as_str).map(terse).unwrap_or_default(),
        "fields": v.map(|v| fields_of(edit, v, Some("target"))).unwrap_or_default(),
    })
}

/// The fields of a format definition, each with the programs that set it today.
fn format_fields(def: &str, kind: Option<DocKind>) -> Value {
    let edit = edit_schema();
    let Some(schema) = edit.pointer(&format!("/$defs/{def}")) else {
        return json!([]);
    };
    let fields = fields_of(edit, schema, None)
        .into_iter()
        .map(|mut f| {
            let name = f["name"].as_str().unwrap_or_default().to_owned();
            let programs: Vec<&str> = match def {
                "TextFormat" => format_field_programs(&name, false),
                "ParagraphFormat" => format_field_programs(&name, true),
                _ => vec!["excel"],
            };
            if let Some(k) = kind
                && !programs.contains(&program_name(k))
            {
                f["available"] = json!(false);
            }
            f["programs"] = json!(programs);
            f
        })
        .collect::<Vec<_>>();
    json!(fields)
}

/// The card of one read query.
pub fn query_card(name: &str, kind: Option<DocKind>) -> Result<Value, String> {
    let entry = lookup(QUERIES, name).ok_or_else(|| unknown("query", name, QUERIES, kind))?;
    let read = read_schema();
    let v = variant(read, "query", name).ok_or_else(|| format!("query “{name}” has no schema"))?;
    Ok(json!({
        "query": name,
        "programs": programs_json(entry.programs),
        "description": v.get("description").and_then(Value::as_str).map(full).unwrap_or_default(),
        "fields": fields_of(read, v, Some("query")),
        "examples": examples_of(QUERY_EXAMPLES, name),
    }))
}

/// The card of one target kind.
pub fn target_card(name: &str, kind: Option<DocKind>) -> Result<Value, String> {
    let entry = lookup(TARGETS, name).ok_or_else(|| unknown("target", name, TARGETS, kind))?;
    let edit = edit_schema();
    let targets = edit.pointer("/$defs/Target").unwrap_or(&Value::Null);
    let v = variant(targets, "target", name).ok_or_else(|| format!("target “{name}” has no schema"))?;
    let mut card = json!({
        "target": name,
        "programs": programs_json(entry.programs),
        "description": v.get("description").and_then(Value::as_str).map(full).unwrap_or_default(),
        "fields": fields_of(edit, v, Some("target")),
        "examples": examples_of(TARGET_EXAMPLES, name),
    });
    if name == "text" {
        card["find"] = json!(def_fields("FindSpan"));
        card["chars"] = json!(def_fields("CharSpan"));
    }
    Ok(card)
}

fn def_fields(def: &str) -> Vec<Value> {
    let edit = edit_schema();
    edit.pointer(&format!("/$defs/{def}"))
        .map(|d| fields_of(edit, d, None))
        .unwrap_or_default()
}

/// The fields of a formatting object: `text`, `paragraph` or `cell`.
pub fn format_card(which: &str, kind: Option<DocKind>) -> Result<Value, String> {
    let def = match crate::values::normalize_name(which).as_str() {
        "text" | "text_format" | "character" | "font" => "TextFormat",
        "paragraph" | "paragraph_format" => "ParagraphFormat",
        "cell" | "cell_format" | "cells" => "CellFormat",
        _ => {
            return Err(format!(
                "unknown format “{which}”; the formats are: text, paragraph, cell"
            ));
        }
    };
    let edit = edit_schema();
    let description = edit
        .pointer(&format!("/$defs/{def}/description"))
        .and_then(Value::as_str)
        .map(full)
        .unwrap_or_default();
    Ok(json!({
        "format": def,
        "description": description,
        "fields": format_fields(def, kind),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(schema: &Value, tag: &str) -> Vec<String> {
        schema["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["properties"][tag]["const"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn the_matrix_names_every_operation_target_and_query_exactly_once() {
        let mut ops: Vec<String> = OPS.iter().map(|e| e.name.to_owned()).collect();
        let mut schema_ops = tags(edit_schema(), "op");
        ops.sort();
        schema_ops.sort();
        assert_eq!(ops, schema_ops);
        let mut targets: Vec<String> = TARGETS.iter().map(|e| e.name.to_owned()).collect();
        let mut schema_targets = tags(&edit_schema()["$defs"]["Target"], "target");
        targets.sort();
        schema_targets.sort();
        assert_eq!(targets, schema_targets);
        let mut queries: Vec<String> = QUERIES.iter().map(|e| e.name.to_owned()).collect();
        let mut schema_queries = tags(read_schema(), "query");
        queries.sort();
        schema_queries.sort();
        assert_eq!(queries, schema_queries);
    }

    #[test]
    fn every_operation_has_an_example_that_parses_validates_and_names_itself() {
        for e in OPS {
            assert!(
                OP_EXAMPLES.iter().any(|(n, _)| *n == e.name),
                "{} has no example",
                e.name
            );
        }
        for (name, text) in OP_EXAMPLES {
            let op: EditOp = serde_json::from_str(text).unwrap_or_else(|e| panic!("{name}: {e}: {text}"));
            assert_eq!(op.tag(), *name, "{text}");
            op.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(
                crate::strict::unit_variant_fields(&serde_json::from_str(text).unwrap()).is_ok(),
                "{text}"
            );
        }
    }

    #[test]
    fn excel_s_script_routes_are_listed_with_examples_that_parse() {
        let o = overview(Some(DocKind::Excel));
        let scripts = o["scripts"].as_array().unwrap();
        assert_eq!(scripts.len(), EXCEL_SCRIPTS.len());
        for s in scripts {
            assert!(s["example"].is_object(), "{s}");
            if s["tool"] == "document.edit" {
                for op in s["example"]["ops"].as_array().unwrap() {
                    let op: EditOp = serde_json::from_value(op.clone()).unwrap();
                    assert!(op.validate().is_ok(), "{op:?}");
                }
            }
            if s["tool"] == "script.run" {
                assert!(
                    s["example"]["code"]
                        .as_str()
                        .unwrap()
                        .contains("oa.call('document.edit'")
                );
            }
        }
        assert!(scripts.iter().any(|s| s["tool"] == "office.invoke"));
        assert!(overview(Some(DocKind::Word)).get("scripts").is_none());
    }

    #[test]
    fn every_target_and_query_has_an_example_that_parses() {
        for e in TARGETS {
            let (_, text) = TARGET_EXAMPLES
                .iter()
                .find(|(n, _)| *n == e.name)
                .unwrap_or_else(|| panic!("{} has no example", e.name));
            let t: crate::Target = serde_json::from_str(text).unwrap_or_else(|err| panic!("{text}: {err}"));
            assert_eq!(t.kind(), e.name);
            t.validate().unwrap();
        }
        for e in QUERIES {
            let (_, text) = QUERY_EXAMPLES
                .iter()
                .find(|(n, _)| *n == e.name)
                .unwrap_or_else(|| panic!("{} has no example", e.name));
            let q: ReadQuery = serde_json::from_str(text).unwrap_or_else(|err| panic!("{text}: {err}"));
            let back = serde_json::to_value(&q).unwrap();
            assert_eq!(back["query"], e.name);
        }
    }

    #[test]
    fn examples_in_the_schema_descriptions_parse_too() {
        // "Example: {…}" inside a doc comment reaches document.capabilities (and the schema).
        fn walk(v: &Value, out: &mut Vec<String>) {
            match v {
                Value::Object(m) => {
                    if let Some(d) = m.get("description").and_then(Value::as_str) {
                        out.push(d.to_owned());
                    }
                    m.values().for_each(|x| walk(x, out));
                }
                Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
                _ => {}
            }
        }
        let mut descriptions = Vec::new();
        walk(edit_schema(), &mut descriptions);
        walk(read_schema(), &mut descriptions);
        let mut checked = 0;
        for d in descriptions {
            let mut rest = d.as_str();
            while let Some(at) = rest.find('{') {
                let text = &rest[at..];
                let end = object_end(text).unwrap_or(text.len());
                let json = &text[..end];
                rest = &text[end.max(1)..];
                let Ok(value) = serde_json::from_str::<Value>(json) else {
                    continue;
                };
                checked += 1;
                if value.get("op").is_some() {
                    let op: EditOp = serde_json::from_value(value).unwrap_or_else(|e| panic!("{json}: {e}"));
                    op.validate().unwrap();
                } else if value.get("query").is_some() {
                    let _: ReadQuery =
                        serde_json::from_value(value).unwrap_or_else(|e| panic!("{json}: {e}"));
                } else if value.get("target").is_some() {
                    let _: crate::Target =
                        serde_json::from_value(value).unwrap_or_else(|e| panic!("{json}: {e}"));
                }
            }
        }
        assert!(checked >= 5, "only {checked} examples found in the descriptions");
    }

    /// The byte length of the JSON object `text` starts with.
    fn object_end(text: &str) -> Option<usize> {
        let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
        for (i, c) in text.char_indices() {
            if in_string {
                match c {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '"' => in_string = false,
                    _ => {}
                }
                continue;
            }
            match c {
                '"' => in_string = true,
                '{' | '[' => depth += 1,
                '}' | ']' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(i + c.len_utf8());
                    }
                }
                _ => {}
            }
        }
        None
    }

    #[test]
    fn each_program_sees_its_own_operations() {
        let word = ops_for(Some(DocKind::Word));
        assert!(
            word.contains(&"insert_toc") && !word.contains(&"create_pivot") && !word.contains(&"add_slide")
        );
        let excel = ops_for(Some(DocKind::Excel));
        assert!(excel.contains(&"create_chart") && !excel.contains(&"insert_toc"));
        let ppt = ops_for(Some(DocKind::PowerPoint));
        assert!(ppt.contains(&"add_animation") && !ppt.contains(&"write_range"));
        assert_eq!(ops_for(None).len(), OPS.len());
        assert!(targets_for(Some(DocKind::Word)).contains(&"text"));
        assert!(
            targets_for(Some(DocKind::PowerPoint)).contains(&"text"),
            "PowerPoint resolves text targets inside shapes (S3)"
        );
        assert!(
            targets_for(Some(DocKind::Excel)).contains(&"text")
                && targets_for(Some(DocKind::Excel)).contains(&"find"),
            "Excel resolves text and find targets (S2)"
        );
        assert!(queries_for(Some(DocKind::Word)).contains(&"format"));
        assert!(queries_for(Some(DocKind::Excel)).contains(&"format"));
        assert!(queries_for(Some(DocKind::PowerPoint)).contains(&"format"));
        assert!(word.contains(&"heading_numbering") && !ppt.contains(&"section_setup"));
        assert!(
            excel.contains(&"statistics")
                && excel.contains(&"format_series")
                && !word.contains(&"data_validation")
        );
        assert_eq!(
            text_fields_for(Some(DocKind::Excel)),
            vec![
                "bold",
                "color",
                "font",
                "italic",
                "size",
                "size_delta",
                "size_name",
                "size_steps",
                "strike",
                "subscript",
                "superscript",
                "underline"
            ]
        );
        assert!(text_fields_for(None).contains(&"highlight".to_owned()));
        assert!(paragraph_fields_for(Some(DocKind::Excel)).is_empty());
    }

    #[test]
    fn cards_list_fields_programs_and_examples() {
        let card = op_card("create_pivot", Some(DocKind::Excel)).unwrap();
        assert_eq!(card["programs"], json!(["excel"]));
        let fields = card["fields"].as_array().unwrap();
        let aggregate = fields.iter().find(|f| f["name"] == "aggregate").unwrap();
        assert_eq!(aggregate["default"], "sum");
        assert!(
            aggregate["values"]
                .as_array()
                .unwrap()
                .contains(&json!("average"))
        );
        let values = fields.iter().find(|f| f["name"] == "values").unwrap();
        assert_eq!(values["required"], true);
        assert_eq!(card["examples"][0]["op"], "create_pivot");
        let card = op_card("format_text", Some(DocKind::PowerPoint)).unwrap();
        let highlight = card["text_format"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == "highlight")
            .unwrap()
            .clone();
        assert_eq!(highlight["available"], false);
        assert_eq!(highlight["programs"], json!(["word"]));
        assert!(
            card["targets"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["target"] == "shape")
        );
        let e = op_card("draw_chart", Some(DocKind::Excel)).unwrap_err();
        assert!(e.contains("create_chart") && !e.contains("insert_toc"), "{e}");
        let q = query_card("range", None).unwrap();
        assert_eq!(q["examples"][0]["address"], "A1:D20");
        let t = target_card("text", None).unwrap();
        assert_eq!(t["programs"], json!(["word", "excel", "powerpoint"]));
        assert!(format_card("paragraph", Some(DocKind::Word)).is_ok());
        assert!(format_card("border", None).is_err());
    }

    #[test]
    #[allow(clippy::print_stdout)] // the sizes, for `--nocapture`
    fn the_overview_stays_short() {
        for kind in [
            Some(DocKind::Word),
            Some(DocKind::Excel),
            Some(DocKind::PowerPoint),
            None,
        ] {
            let text = serde_json::to_string(&overview(kind)).unwrap();
            // Word's long-document operations and its full format vocabulary (S1) roughly doubled
            // its overview; it is an on-demand answer, not part of every request. Excel's statistics,
            // series, validation and name operations (S2) took the all-programs list past 10 KB;
            // Excel's own overview also carries its script routes (`scripts`, about 1.3 KB).
            // PowerPoint's shapes, diagrams, charts, SmartArt, backgrounds and Morph (S3) add
            // ten operations to the all-programs list.
            let limit = match kind {
                Some(DocKind::Excel) => 7500,
                Some(_) => 6000,
                None => 12_500,
            };
            println!("overview {kind:?}: {} bytes", text.len());
            assert!(text.len() <= limit, "{kind:?}: {} bytes", text.len());
        }
        assert_eq!(program_of("PPT"), Some(DocKind::PowerPoint));
        assert_eq!(program_of("WPS 表格"), Some(DocKind::Excel));
        assert_eq!(program_of("visio"), None);
    }
}
