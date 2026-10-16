//! Every `document.edit` operation and `document.read` query a model could write before the
//! 2026-10-05 vocabulary (TextFormat v2, typed enums, unknown fields refused) still parses.
//!
//! The corpus is gathered from what models and our own tooling actually send: the tool
//! descriptions and examples, the driver smoke tests, the offline tool tests, the harness's mock
//! model, the old free-string names the drivers matched by hand, and the habits of real models
//! (explicit nulls for optional fields, every optional bool spelled out, odd capitalisation).

use oa_office::{EditOp, ReadQuery};

/// Operations as they were written before, one JSON object per entry.
const EDIT_OPS: &[&str] = &[
    // tool description and document_tools tests
    r##"{"op":"write_text","target":{"target":"document"},"at":"end","text":"Chapter 1","style":null,"format":null}"##,
    r##"{"op":"write_text","target":{"target":"document"},"at":"end","text":"第一章","style":null,"format":null}"##,
    r##"{"op":"delete_sheet","name":"Sheet2"}"##,
    r##"{"op":"delete_slide","index":2}"##,
    r##"{"op":"delete","target":{"target":"document"}}"##,
    r##"{"op":"delete","target":{"target":"selection"}}"##,
    r##"{"op":"insert_toc","target":{"target":"document"},"levels":3}"##,
    // Word smoke tests
    r##"{"op":"delete","target":{"target":"paragraphs","from":2,"to":2}}"##,
    r##"{"op":"write_text","target":{"target":"paragraphs","from":5,"to":5},"at":"replace","text":"P5 new"}"##,
    r##"{"op":"write_text","target":{"target":"paragraphs","from":6,"to":6},"at":"after","text":"P7"}"##,
    r##"{"op":"write_text","target":{"target":"find","text":"不存在的文字","occurrence":1},"at":"replace","text":"x"}"##,
    r##"{"op":"find_replace","find":"旧词","replace":"新词","match_case":false,"whole_word":false,"all":true}"##,
    r##"{"op":"find_replace","find":"^p","replace":"","match_case":false,"whole_word":false,"all":true}"##,
    // PowerPoint smoke tests
    r##"{"op":"write_text","target":{"target":"shape","slide":5,"shape":1},"at":"replace","text":"S5 new"}"##,
    r##"{"op":"add_text_box","slide":6,"text":"note on six","left_pt":50.0,"top_pt":300.0,"width_pt":300.0,"height_pt":40.0}"##,
    r##"{"op":"add_slide","after":1,"layout":"title_only","title":"新页","body":[]}"##,
    r##"{"op":"write_text","target":{"target":"slide","index":9},"at":"replace","text":"x"}"##,
    r##"{"op":"add_slide","after":3,"layout":"title only","title":"D","body":[]}"##,
    // Excel smoke tests and the harness's mock model
    r##"{"op":"write_range","top_left":"A1","values":[["月份","销售额"],["7月",120],["8月",135]]}"##,
    r##"{"op":"write_range","sheet":null,"top_left":"A1","values":[["月份","销售额"],["9月",150]]}"##,
    r##"{"op":"set_formula","sheet":null,"address":"B5","formula":"=SUM(B2:B4)","fill_to":null}"##,
    r##"{"op":"add_slide","after":null,"layout":"text","title":"第三季度回顾","body":["安装布局","新引擎","驻守程序"],"notes":null}"##,
    // driver unit tests (serde round trips)
    r##"{"op":"run_macro","name":"'Book1.xlsm'!Foo","args":[3,"x"]}"##,
    r##"{"op":"add_macro_module","module":"ModUtil","code":"Sub Hi()\nEnd Sub"}"##,
    r##"{"op":"format_chart","sheet":"Sheet1","chart":"Chart 2","chart_type":"line","title":"Trend","x_title":null,"y_title":"Y","legend":"none","data_labels":false,"style":-1}"##,
    r##"{"op":"format_chart","chart":3}"##,
    r##"{"op":"format_chart","chart":0}"##,
    r##"{"op":"add_animation","slide":2,"shape":"标题 1","effect":"fly_in","trigger":"after_previous","delay_s":0.5,"duration_s":1.5}"##,
    r##"{"op":"clear_animations","slide":3,"shape":1}"##,
    r##"{"op":"clear_animations","slide":2}"##,
    r##"{"op":"set_transition","slide":1,"effect":"fade","duration_s":null,"advance_after_s":5.0}"##,
    // every field spelled out, as small models do
    r##"{"op":"format_text","target":{"target":"paragraphs","from":1,"to":1},"format":{"font":"黑体","size":16,"bold":true,"italic":false,"underline":false,"color":"#C00000","highlight":"yellow"}}"##,
    r##"{"op":"format_text","target":{"target":"document"},"format":{"font":null,"size":null,"bold":null,"italic":null,"underline":null,"color":null,"highlight":null}}"##,
    r##"{"op":"format_text","target":{"target":"range","sheet":"数据","address":"A1:D1"},"format":{"bold":true,"color":"#1F4E79"}}"##,
    r##"{"op":"format_text","target":{"target":"shape","slide":1,"shape":"Title 1"},"format":{"size":40,"color":"FFFFFF"}}"##,
    r##"{"op":"format_paragraph","target":{"target":"paragraphs","from":2,"to":9},"format":{"alignment":"justify","first_line_indent_chars":2,"left_indent_pt":null,"space_before_pt":0,"space_after_pt":6,"line_spacing":1.5}}"##,
    // 悬挂缩进: Word's FirstLineIndent is negative for a hanging indent
    r##"{"op":"format_paragraph","target":{"target":"paragraphs","from":2,"to":5},"format":{"left_indent_pt":21,"first_line_indent_chars":-2}}"##,
    r##"{"op":"format_paragraph","target":{"target":"paragraphs","from":1,"to":1},"format":{"alignment":"Center"}}"##,
    r##"{"op":"format_paragraph","target":{"target":"paragraphs","from":1,"to":1},"format":{"alignment":"centre"}}"##,
    r##"{"op":"format_paragraph","target":{"target":"paragraphs","from":1,"to":1},"format":{"alignment":"both"}}"##,
    r##"{"op":"format_paragraph","target":{"target":"slide","index":2},"format":{"alignment":"distribute"}}"##,
    r##"{"op":"apply_style","target":{"target":"paragraphs","from":1,"to":1},"style":"Heading 1"}"##,
    r##"{"op":"list_format","target":{"target":"paragraphs","from":3,"to":6},"numbered":true}"##,
    r##"{"op":"list_format","target":{"target":"paragraphs","from":3,"to":6},"numbered":null}"##,
    r##"{"op":"insert_table","target":{"target":"document"},"at":"end","rows":[["姓名","分数"],["张三","90"]],"header":true,"style":null}"##,
    r##"{"op":"insert_image","target":{"target":"paragraphs","from":4,"to":4},"at":"after","path":"C:\\pics\\a.png","width_pt":300}"##,
    r##"{"op":"insert_break","target":{"target":"paragraphs","from":10,"to":10},"kind":"page"}"##,
    r##"{"op":"insert_break","target":{"target":"document"},"kind":"section"}"##,
    r##"{"op":"header_footer","header":"公司内部","footer":null,"page_numbers":true}"##,
    r##"{"op":"page_setup","orientation":"landscape","paper":"A4","margins_cm":[2.54,3.17,2.54,3.17]}"##,
    r##"{"op":"page_setup","orientation":"portrait","paper":null,"margins_cm":null}"##,
    r##"{"op":"page_setup","orientation":null,"paper":"16:9","margins_cm":null}"##,
    r##"{"op":"comment","target":{"target":"find","text":"预算","occurrence":2},"text":"请核对"}"##,
    r##"{"op":"track_changes","on":true}"##,
    r##"{"op":"format_cells","sheet":null,"address":"A1:D1","format":{"number_format":null,"text":{"bold":true},"fill":"#DDEBF7","border":"thin","h_align":"center","wrap":true,"column_width":14,"autofit":false}}"##,
    r##"{"op":"format_cells","address":"B2:B9","format":{"number_format":"0.00%","border":"medium","h_align":"right"}}"##,
    r##"{"op":"format_cells","address":"B2:B9","format":{"border":"none","h_align":"left"}}"##,
    r##"{"op":"sort","sheet":null,"address":"A1:D20","key_column":2,"descending":true,"has_header":true}"##,
    r##"{"op":"auto_filter","sheet":null,"address":"A1:D20","on":true}"##,
    r##"{"op":"conditional_format","sheet":null,"address":"C2:C20","rule":">100"}"##,
    r##"{"op":"create_table","sheet":null,"address":"A1:D20","name":"销售表","style":"TableStyleMedium2"}"##,
    r##"{"op":"create_chart","sheet":null,"source":"A1:B7","chart_type":"pie","title":"占比","anchor":"E2"}"##,
    r##"{"op":"create_chart","source":"A1:C13","chart_type":"Column","title":null,"anchor":null}"##,
    r##"{"op":"create_chart","source":"A1:C13","chart_type":"stacked column"}"##,
    r##"{"op":"create_chart","source":"A1:C13","chart_type":"柱形图"}"##,
    r##"{"op":"create_chart","source":"A1:C13","chart_type":"line markers"}"##,
    r##"{"op":"create_chart","source":"A1:C13","chart_type":"bar chart"}"##,
    r##"{"op":"create_chart","source":"A1:C13","chart_type":"xy"}"##,
    r##"{"op":"create_chart","source":"A1:C13","chart_type":"donut"}"##,
    r##"{"op":"create_pivot","source_sheet":null,"source":"A1:D200","dest_sheet":"汇总","rows":["地区"],"columns":[],"values":["金额"],"aggregate":"sum"}"##,
    r##"{"op":"create_pivot","source":"A1:D200","dest_sheet":"汇总","rows":["地区"],"columns":["月份"],"values":["金额"],"aggregate":"AVG"}"##,
    r##"{"op":"create_pivot","source":"A1:D200","dest_sheet":"汇总","rows":[],"columns":[],"values":["金额"],"aggregate":"计数"}"##,
    r##"{"op":"add_sheet","name":"汇总"}"##,
    r##"{"op":"rename_sheet","from":"Sheet1","to":"数据"}"##,
    r##"{"op":"freeze_panes","sheet":null,"cell":"B2"}"##,
    r##"{"op":"add_slide","after":0,"layout":"Title Slide","title":"年度总结","body":[],"notes":"开场"}"##,
    r##"{"op":"add_slide","layout":"blank","body":[]}"##,
    r##"{"op":"add_shape","slide":2,"shape":"rounded rectangle","left_pt":100,"top_pt":120,"width_pt":200,"height_pt":80,"fill":"#1F4E79"}"##,
    r##"{"op":"add_shape","slide":2,"shape":"star","left_pt":10,"top_pt":10,"width_pt":50,"height_pt":50,"fill":null}"##,
    r##"{"op":"set_notes","slide":1,"notes":"讲稿"}"##,
    r##"{"op":"move_slide","from":4,"to":1}"##,
    r##"{"op":"move_slide","from":2,"to":99}"##,
    r##"{"op":"duplicate_slide","index":3}"##,
    r##"{"op":"apply_design","theme_path":null,"font":"微软雅黑"}"##,
    r##"{"op":"add_animation","slide":1,"shape":2,"effect":"Fade","trigger":null,"delay_s":null,"duration_s":null}"##,
    r##"{"op":"add_animation","slide":1,"shape":2,"effect":"zoom","trigger":"with_previous"}"##,
    r##"{"op":"add_animation","slide":1,"shape":2,"effect":"grow_turn","trigger":"on_click"}"##,
    r##"{"op":"set_transition","slide":2,"effect":"push","duration_s":1.0,"advance_after_s":null}"##,
    r##"{"op":"set_transition","slide":2,"effect":"fade_smoothly"}"##,
    r##"{"op":"set_transition","slide":2,"effect":"none"}"##,
    // Word long documents (S1): the shapes the word-long-document skill and the tool examples
    // teach; from now on they are calls written before the next change, so they stay here.
    r##"{"op":"define_style","name":"Heading 1","font":{"font":"黑体","size_name":"三号"},"paragraph":{"alignment":"center"}}"##,
    r##"{"op":"heading_numbering","preset":"chapter"}"##,
    r##"{"op":"section_setup","section":2,"page_number_style":"roman","page_number_start":1}"##,
    r##"{"op":"insert_caption","target":{"target":"paragraphs","from":4,"to":4},"label":"图","text":"系统结构","position":null,"chapter":false,"bookmark":null}"##,
    r##"{"op":"insert_cross_reference","target":{"target":"find","text":"如所示"},"at":"end","bookmark":"fig_1","show":"text"}"##,
    r##"{"op":"bookmark","target":{"target":"paragraphs","from":9,"to":9},"name":"结论"}"##,
    r##"{"op":"hyperlink","target":{"target":"find","text":"官网"},"url":"https://example.com","bookmark":null}"##,
    r##"{"op":"insert_note","target":{"target":"find","text":"龙山文化"},"text":"出处。","endnote":false}"##,
    r##"{"op":"update_fields"}"##,
    // Excel (S2): the shapes the excel-analysis skill and the tool examples teach.
    r##"{"op":"statistics","source":"B1:C101","dest":"F1","measures":["mean","median","stdev"],"bins":[60,70,80,90,100]}"##,
    r##"{"op":"create_chart","chart_type":"combo","series":[{"name":"销售额","values":"B2:B13","x_values":"A2:A13","chart_type":"column"},{"name":"增长率","values":"C2:C13","chart_type":"line_markers","axis":"secondary"}]}"##,
    r##"{"op":"format_chart","chart":"占比","labels":{"percent":true,"number_format":"0.0%","position":"best_fit"}}"##,
    r##"{"op":"format_series","chart":1,"series":2,"marker":"circle","trendline":{"kind":"linear","show_r2":true}}"##,
    r##"{"op":"create_pivot","source":"A1:E500","dest_sheet":"透视","rows":["地区"],"values":[{"field":"金额","aggregate":"sum"},{"field":"金额","show_as":"percent_of_total"}]}"##,
    r##"{"op":"data_validation","address":"C2:C200","kind":"list","values":["是","否"]}"##,
    r##"{"op":"define_name","name":"销售额","refers_to":"数据!C2:C101"}"##,
    r##"{"op":"delete_name","name":"销售额"}"##,
    r##"{"op":"format_text","target":{"target":"text","in":{"target":"range","address":"B3"},"find":{"text":"合计"}},"format":{"bold":true,"color":"red"}}"##,
    // PowerPoint (S3): the shapes the ppt-animation skill and the tool examples teach.
    r##"{"op":"format_shape","slide":2,"shape":"卡片","left_pt":80,"rotation_deg":-5,"style":{"gradient":{"stops":[{"color":"#5B9BD5","position_pct":0},{"color":"#1F4E79","position_pct":100}],"angle_deg":90},"shadow":{"blur_pt":8,"offset_y_pt":4}}}"##,
    r##"{"op":"add_connector","slide":2,"from":"开始","to":{"id":5},"kind":"elbow","style":{"arrow_end":"triangle"}}"##,
    r##"{"op":"draw_diagram","slide":2,"direction":"right","nodes":[{"key":"a","text":"提交"},{"key":"b","shape":"flowchart_decision"}],"edges":[{"from":"a","to":"b","label":"是"}]}"##,
    r##"{"op":"arrange_shapes","slide":1,"shapes":["A","B"],"action":"group","name":"组"}"##,
    r##"{"op":"add_freeform","slide":1,"points_pt":[[100,100],[200,100],[150,180]],"style":{"fill":"orange"}}"##,
    r##"{"op":"add_smart_art","slide":3,"layout":"process","items":["调研","设计","上线"]}"##,
    r##"{"op":"add_chart","slide":4,"chart_type":"column","data":[["","2025","2026"],["华东",120,150],["华南",90,110]]}"##,
    r##"{"op":"set_background","slides":[2],"color":"#102030"}"##,
    r##"{"op":"morph_to","slide":2,"changes":[{"shape":"Circle","left_pt":600,"width_pt":200,"height_pt":200}]}"##,
    r##"{"op":"move_animation","slide":2,"from":3,"to":1}"##,
    r##"{"op":"set_transition","all":true,"effect":"morph","duration_s":1.2}"##,
    r##"{"op":"add_animation","slide":2,"shape":"答案","effect":"appear","trigger":"on_shape_click","trigger_shape":"问题"}"##,
];

/// Queries as they were written before.
const READ_QUERIES: &[&str] = &[
    r##"{"query":"summary"}"##,
    r##"{"query":"selection"}"##,
    r##"{"query":"paragraphs","from":1,"to":5,"max_chars":500}"##,
    r##"{"query":"paragraphs","from":2,"to":5,"max_chars":4000}"##,
    r##"{"query":"paragraphs","from":1,"to":200,"max_chars":20000}"##,
    r##"{"query":"section","index":2,"max_chars":8000}"##,
    r##"{"query":"table","index":1}"##,
    r##"{"query":"review"}"##,
    r##"{"query":"range","sheet":null,"address":"A1:B2","formulas":false,"max_cells":100}"##,
    r##"{"query":"range","sheet":"Sheet1","address":"A1:D20","formulas":true,"max_cells":2000}"##,
    r##"{"query":"sheets"}"##,
    r##"{"query":"slide","index":4}"##,
    r##"{"query":"find","text":"预算","match_case":false,"max_hits":5}"##,
];

#[test]
fn every_operation_written_before_still_parses_and_validates() {
    for raw in EDIT_OPS {
        let op: EditOp = serde_json::from_str(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
        assert_eq!(op.validate(), Ok(()), "{raw}");
        // What parses also serialises back into something that parses to the same operation.
        let again: EditOp = serde_json::from_str(&serde_json::to_string(&op).unwrap())
            .unwrap_or_else(|e| panic!("{raw}: {e}"));
        assert_eq!(again, op, "{raw}");
    }
}

#[test]
fn every_operation_written_before_passes_the_check_of_a_program_that_has_it() {
    // The drivers check every batch against their program's table before anything changes
    // (`format_caps::preflight`); what a driver did before must still pass there. A negative
    // first-line indent (a hanging indent in Word) was refused for a while, 2026-10-09.
    for raw in EDIT_OPS {
        let op: EditOp = serde_json::from_str(raw).unwrap();
        let entry = oa_office::catalog::OPS
            .iter()
            .find(|e| e.name == op.tag())
            .unwrap_or_else(|| panic!("{raw}: not in the catalog"));
        let outcomes: Vec<Result<(), String>> = entry
            .programs
            .iter()
            .map(|kind| {
                let caps = oa_office::format_caps::for_kind(*kind);
                oa_office::format_caps::preflight(std::slice::from_ref(&op), caps)
                    .map_err(|e| format!("{}: {e}", caps.program))
            })
            .collect();
        assert!(outcomes.iter().any(Result::is_ok), "{raw}: {outcomes:?}");
    }
}

#[test]
fn every_query_written_before_still_parses() {
    for raw in READ_QUERIES {
        let _: ReadQuery = serde_json::from_str(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
    }
}

#[test]
fn the_corpus_covers_every_operation() {
    let mut seen: Vec<&'static str> = EDIT_OPS
        .iter()
        .map(|raw| serde_json::from_str::<EditOp>(raw).unwrap().tag())
        .collect();
    seen.sort_unstable();
    seen.dedup();
    let schema = serde_json::to_value(schemars::schema_for!(EditOp)).unwrap();
    let all: Vec<&str> = schema["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["properties"]["op"]["const"].as_str().unwrap())
        .collect();
    let missing: Vec<&&str> = all.iter().filter(|t| !seen.contains(t)).collect();
    assert!(missing.is_empty(), "no legacy example for {missing:?}");
}
