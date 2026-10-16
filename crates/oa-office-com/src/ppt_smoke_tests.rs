//! S3 acceptance in a hidden, windowless PowerPoint of the test's own: shapes with their look,
//! connectors, a whole diagram, arranging, a freeform, a table with merges, a native chart, a
//! background, theme colours, an animation sequence (entrance with direction, emphasis with an
//! amount, exit, motion paths, a trigger), Morph — then save, close, open the file again, read it
//! back, and make sure no POWERPNT.EXE is left behind.
//!
//! `cargo test -p oa-office-com --lib -- --ignored --test-threads=1 ppt_s3`
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr
)] // helpers outside #[test] fns; results are printed for the reader

use serde_json::json;

use crate::dispatch::{Arg, Dispatch};
use crate::smoke_tests::{apply_ppt, hidden_deck, on_sta, wait_exit};

fn powerpoint_pids() -> Vec<u32> {
    let out = std::process::Command::new("tasklist")
        .args(["/fo", "csv", "/nh", "/fi", "IMAGENAME eq POWERPNT.EXE"])
        .output()
        .expect("tasklist");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split(',').nth(1).and_then(|p| p.trim_matches('"').parse().ok()))
        .collect()
}

fn item(c: &Dispatch, i: i64) -> Dispatch {
    c.call("Item", &[Arg::I32(i32::try_from(i).expect("i"))])
        .expect("Item")
        .object("Item")
        .expect("item")
}

fn slide(s: &crate::session::Session, n: i64) -> Dispatch {
    item(&s.document.obj("Slides").expect("Slides"), n)
}

fn named(sl: &Dispatch, name: &str) -> Dispatch {
    sl.obj("Shapes")
        .expect("Shapes")
        .call("Item", &[Arg::Str(name)])
        .expect(name)
        .object("Item")
        .expect(name)
}

fn read_slide(s: &crate::session::Session, n: u32) -> serde_json::Value {
    use crate::session::Adapter as _;
    crate::ppt::PPT
        .read(
            s,
            &serde_json::from_value(json!({ "query": "slide", "index": n })).expect("query"),
        )
        .expect("read")
        .data
}

#[test]
#[ignore = "needs Microsoft PowerPoint"]
fn ppt_s3_shapes_animation_morph_chart_survive_save_and_reopen() {
    if !powerpoint_pids().is_empty() {
        eprintln!("PowerPoint is already running (the user's?); this test needs its own instance — skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("oa-ppt-s3-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let file = dir.join("S3 验收.pptx");
    let path = file.to_string_lossy().into_owned();
    let (checks, reopened, pids) = on_sta(move || {
        let s = hidden_deck(&["封面", "形状", "动画", "图表"]);
        let pids = powerpoint_pids();
        let mut checks = Vec::new();

        // ---- shapes, look, connectors, freeform, arranging ----
        apply_ppt(&s.0, json!([
            { "op": "add_shape", "slide": 2, "shape": "rounded_rectangle", "left_pt": 60, "top_pt": 150, "width_pt": 220, "height_pt": 110,
              "text": "卡片", "name": "卡片", "adjustments": [0.3],
              "style": { "gradient": { "stops": [{ "color": "#5B9BD5", "position_pct": 0 }, { "color": "#1F4E79", "position_pct": 100 }], "angle_deg": 90 },
                         "line": "white", "line_width_pt": 2, "shadow": { "blur_pt": 8, "offset_y_pt": 4, "transparency_pct": 60 },
                         "bevel": "circle", "bevel_width_pt": 6, "material": "metal" },
              "text_frame": { "anchor": "middle", "margins_pt": [10, 6, 10, 6] } },
            { "op": "add_shape", "slide": 2, "shape": "oval", "left_pt": 500, "top_pt": 150, "width_pt": 120, "height_pt": 120, "name": "圆",
              "style": { "fill": "orange", "glow": { "color": "yellow", "radius_pt": 8 } } },
            { "op": "add_shape", "slide": 2, "shape": "heart", "left_pt": 700, "top_pt": 160, "width_pt": 80, "height_pt": 80, "name": "心" },
            { "op": "format_shape", "slide": 2, "shape": "卡片", "rotation_deg": -5, "style": { "soft_edge_pt": 2 } },
            { "op": "add_connector", "slide": 2, "from": "卡片", "to": "圆", "kind": "elbow", "label": "流向", "style": { "arrow_end": "triangle", "line": "#333333" }, "name": "连线" },
            { "op": "add_freeform", "slide": 2, "path": "M 100 420 C 200 330 400 330 500 420 Z", "style": { "fill": "#F4B183" }, "name": "山" },
            { "op": "arrange_shapes", "slide": 2, "shapes": ["圆", "心"], "action": "align", "align": "top" },
            { "op": "insert_table", "target": { "target": "slide", "index": 4 }, "at": "end", "rows": [["地区", "Q1", "Q2"], ["华东", "1", "2"], ["华南", "3", "4"]],
              "left_pt": 40, "top_pt": 300, "width_pt": 400, "merges": [[2, 2, 2, 3]], "cell_fills": [{ "row": 1, "col": 1, "color": "#FFC000" }], "name": "表" },
            { "op": "set_background", "slides": [1], "gradient": { "stops": [{ "color": "#0F2027", "position_pct": 0 }, { "color": "#2C5364", "position_pct": 100 }], "angle_deg": 90 } },
            { "op": "apply_design", "theme_colors": { "accent1": "#C0392B" } },
        ]))
        .expect("shapes batch");
        let card = named(&slide(&s.0, 2), "卡片");
        let fill = card.obj("Fill").expect("Fill");
        checks.push((
            "gradient stops",
            fill.obj("GradientStops")
                .and_then(|g| g.int("Count"))
                .unwrap_or(0)
                == 2,
        ));
        checks.push((
            "bevel circle",
            card.obj("ThreeD")
                .and_then(|t| t.int("BevelTopType"))
                .unwrap_or(0)
                == 3,
        ));
        checks.push((
            "rotation",
            (card.val("Rotation").ok().and_then(|v| v.as_f64()).unwrap_or(0.0) - 355.0).abs() < 0.5,
        ));
        checks.push((
            "text",
            card.obj("TextFrame")
                .and_then(|t| t.obj("TextRange"))
                .and_then(|r| r.string("Text"))
                .unwrap_or_default()
                == "卡片",
        ));
        let line = named(&slide(&s.0, 2), "连线");
        let cf = line.obj("ConnectorFormat").expect("ConnectorFormat");
        checks.push((
            "connector glued",
            cf.int("BeginConnected").unwrap_or(0) != 0 && cf.int("EndConnected").unwrap_or(0) != 0,
        ));
        checks.push((
            "freeform",
            named(&slide(&s.0, 2), "山").int("Type").unwrap_or(0) == 5,
        ));
        let circle_top = named(&slide(&s.0, 2), "圆")
            .val("Top")
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(-1.0);
        let heart_top = named(&slide(&s.0, 2), "心")
            .val("Top")
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(-2.0);
        checks.push(("aligned tops", (circle_top - heart_top).abs() < 0.5));
        let table = named(&slide(&s.0, 4), "表").obj("Table").expect("Table");
        checks.push((
            "table 3x3",
            table.obj("Rows").and_then(|r| r.int("Count")).unwrap_or(0) == 3,
        ));
        checks.push((
            "background off master",
            slide(&s.0, 1).int("FollowMasterBackground").unwrap_or(-1) == 0,
        ));
        let accent =
            s.0.document
                .obj("SlideMaster")
                .and_then(|m| m.obj("Theme"))
                .and_then(|t| t.obj("ThemeColorScheme"))
                .and_then(|c| c.call("Colors", &[Arg::I32(5)]))
                .and_then(|c| c.object("Colors"))
                .and_then(|c| c.int("RGB"))
                .unwrap_or(-1);
        checks.push((
            "accent1",
            accent == i64::from(oa_office::Color::from_rgb(0xC0, 0x39, 0x2B).bgr()),
        ));

        // ---- a diagram on slide 3 ----
        apply_ppt(&s.0, json!([
            { "op": "draw_diagram", "slide": 3, "direction": "right", "name": "流程",
              "nodes": [{ "key": "a", "text": "提交" }, { "key": "b", "text": "审批", "shape": "flowchart_decision" }, { "key": "c", "text": "归档" }],
              "edges": [{ "from": "a", "to": "b" }, { "from": "b", "to": "c", "label": "通过" }, { "from": "b", "to": "a", "label": "退回" }] },
        ]))
        .expect("diagram");
        let group = named(&slide(&s.0, 3), "流程");
        checks.push(("diagram grouped", group.int("Type").unwrap_or(0) == 6));
        checks.push((
            "diagram items",
            group.obj("GroupItems").and_then(|g| g.int("Count")).unwrap_or(0) >= 3 + 3 + 2,
        ));

        // ---- animation sequence on slide 2 ----
        apply_ppt(&s.0, json!([
            { "op": "add_animation", "slide": 2, "shape": "卡片", "effect": "fly_in", "direction": "left" },
            { "op": "add_animation", "slide": 2, "shape": "圆", "effect": "spin", "amount": 360, "trigger": "after_previous", "duration_s": 1.5 },
            { "op": "add_animation", "slide": 2, "shape": "心", "effect": "fade", "kind": "exit", "trigger": "with_previous" },
            { "op": "add_animation", "slide": 2, "shape": "山", "effect": "path_circle" },
            { "op": "add_animation", "slide": 2, "shape": "卡片", "effect": "custom_path", "path_pt": [[0, 0], [200, -60], [400, 0]] },
            { "op": "add_animation", "slide": 2, "shape": "心", "effect": "pulse", "trigger": "on_shape_click", "trigger_shape": "圆" },
            { "op": "move_animation", "slide": 2, "from": 3, "to": 1 },
        ]))
        .expect("animations");
        let seq = slide(&s.0, 2)
            .obj("TimeLine")
            .and_then(|t| t.obj("MainSequence"))
            .expect("MainSequence");
        checks.push(("five in the main sequence", seq.int("Count").unwrap_or(0) == 5));
        checks.push(("moved exit first", item(&seq, 1).int("Exit").unwrap_or(0) != 0));
        let types: Vec<i64> = (1..=seq.int("Count").unwrap_or(0))
            .map(|i| item(&seq, i).int("EffectType").unwrap_or(0))
            .collect();
        eprintln!("effect types: {types:?}");
        checks.push(("spin", types.contains(&61)));
        checks.push((
            "interactive sequence",
            slide(&s.0, 2)
                .obj("TimeLine")
                .and_then(|t| t.obj("InteractiveSequences"))
                .and_then(|q| q.int("Count"))
                .unwrap_or(0)
                == 1,
        ));
        let read = read_slide(&s.0, 2);
        checks.push((
            "read lists animations",
            read["animations"].as_array().map_or(0, Vec::len) == 5,
        ));
        checks.push((
            "read names the effects",
            read["animations"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x["effect"] == "spin")),
        ));
        checks.push((
            "read lists shapes with ids",
            read["shapes"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|x| x["name"] == "卡片" && x["id"].as_i64().unwrap_or(0) > 0)
            }),
        ));

        // ---- transitions and Morph ----
        apply_ppt(&s.0, json!([
            { "op": "set_transition", "all": true, "effect": "fade", "duration_s": 0.7 },
            { "op": "morph_to", "slide": 2, "changes": [{ "shape": "圆", "left_pt": 300, "width_pt": 200, "height_pt": 200, "style": { "fill": "#2E75B6" } }, { "shape": "心", "delete": true }], "duration_s": 1.5 },
        ]))
        .expect("morph");
        let copy = slide(&s.0, 3);
        checks.push((
            "morph transition",
            copy.obj("SlideShowTransition")
                .and_then(|t| t.int("EntryEffect"))
                .unwrap_or(0)
                == 3954,
        ));
        checks.push((
            "morph moved circle",
            (named(&copy, "圆")
                .val("Left")
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
                - 300.0)
                .abs()
                < 0.5,
        ));
        checks.push((
            "morph removed heart",
            copy.obj("Shapes")
                .and_then(|sh| sh.call("Item", &[Arg::Str("心")]))
                .is_err(),
        ));
        checks.push((
            "five slides",
            s.0.document
                .obj("Slides")
                .and_then(|x| x.int("Count"))
                .unwrap_or(0)
                == 5,
        ));

        // Charts and SmartArt need a window: see the next test. Windowless, SmartArt says so.
        let art = apply_ppt(
            &s.0,
            json!([{ "op": "add_smart_art", "slide": 1, "layout": "process", "items": ["调研", "设计", "上线"] }]),
        );
        checks.push((
            "windowless smart art explains itself",
            art.is_err_and(|e| e.to_string().contains("window")),
        ));

        // ---- save, close, open again ----
        s.0.document.call("SaveAs", &[Arg::Str(&path)]).expect("SaveAs");
        drop(s);
        let app = crate::attach::application("PowerPoint.Application").expect("powerpoint");
        let pres = app
            .obj("Presentations")
            .expect("Presentations")
            .call("Open", &[Arg::Str(&path), Arg::I32(-1), Arg::I32(0), Arg::I32(0)])
            .expect("Open")
            .object("Open")
            .expect("presentation");
        let again = crate::session::Session {
            id: oa_office::DocSession(3),
            app: oa_core::AppKind::PowerPoint,
            kind: oa_core::DocKind::PowerPoint,
            application: app.clone(),
            document: pres.clone(),
            window: pres.clone(),
            opened: None,
        };
        let reopened = (
            read_slide(&again, 2)["animations"].as_array().map_or(0, Vec::len),
            read_slide(&again, 3)["transition"]["effect_id"]
                .as_i64()
                .unwrap_or(0),
            pres.obj("Slides").and_then(|x| x.int("Count")).unwrap_or(0),
        );
        let _ = pres.call("Close", &[]);
        let _ = app.call("Quit", &[]);
        (checks, reopened, pids)
    });
    let failed: Vec<&str> = checks.iter().filter(|(_, ok)| !ok).map(|(n, _)| *n).collect();
    assert!(failed.is_empty(), "failed checks: {failed:?}");
    assert_eq!(
        reopened,
        (5, 3954, 5),
        "read back after reopening: animations, morph, slides"
    );
    for pid in pids {
        assert!(
            wait_exit(pid, 30).is_some(),
            "POWERPNT.EXE {pid} is still running"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Charts and SmartArt need a presentation with a window (`AddChart2` fails with E_FAIL, and
/// `SmartArtLayouts` does not exist, in a windowless one). The OctoAgent case is the user's own
/// visible deck; here a window of the test's own is used, minimized, and closed again.
#[test]
#[ignore = "needs Microsoft PowerPoint; shows a minimized PowerPoint window for a few seconds"]
fn ppt_s3_chart_and_smart_art_in_a_deck_with_a_window() {
    if !powerpoint_pids().is_empty() {
        eprintln!("PowerPoint is already running (the user's?); this test needs its own instance — skipped");
        return;
    }
    let (checks, pids) = on_sta(|| {
        let app = crate::attach::application("PowerPoint.Application").expect("powerpoint");
        let pres = app
            .obj("Presentations")
            .expect("Presentations")
            .call("Add", &[Arg::I32(-1)])
            .expect("Add")
            .object("Add")
            .expect("presentation");
        let _ = app.put("WindowState", Arg::I32(2));
        pres.obj("Slides")
            .expect("Slides")
            .call("Add", &[Arg::I32(1), Arg::I32(12)])
            .expect("slide");
        let window = pres
            .obj("Windows")
            .map(|w| item(&w, 1))
            .unwrap_or_else(|_| pres.clone());
        let s = crate::smoke_tests::HiddenDeck(crate::session::Session {
            id: oa_office::DocSession(4),
            app: oa_core::AppKind::PowerPoint,
            kind: oa_core::DocKind::PowerPoint,
            application: app.clone(),
            document: pres.clone(),
            window,
            opened: None,
        });
        let pids = powerpoint_pids();
        let mut checks = Vec::new();
        let r = apply_ppt(
            &s.0,
            json!([
                { "op": "add_chart", "slide": 1, "chart_type": "column", "title": "销量", "name": "柱状图",
                  "data": [["", "2025", "2026"], ["华东", 120, 150], ["华南", 90, 110], ["华北", 70, 95]] },
                { "op": "add_smart_art", "slide": 1, "layout": "hierarchy", "name": "组织",
                  "items": ["总经理", { "text": "市场部", "level": 2 }, { "text": "研发部", "level": 2 }] },
            ]),
        );
        eprintln!("chart + smart art: {r:?}");
        if r.is_ok() {
            let sl = slide(&s.0, 1);
            let chart = named(&sl, "柱状图").obj("Chart").expect("Chart");
            checks.push((
                "chart series",
                chart
                    .call("SeriesCollection", &[])
                    .and_then(|c| c.object("SeriesCollection"))
                    .and_then(|c| c.int("Count"))
                    .unwrap_or(0)
                    == 2,
            ));
            checks.push((
                "chart title",
                chart
                    .obj("ChartTitle")
                    .and_then(|t| t.string("Text"))
                    .unwrap_or_default()
                    == "销量",
            ));
            let nodes = named(&sl, "组织")
                .obj("SmartArt")
                .and_then(|a| a.obj("AllNodes"))
                .and_then(|n| n.int("Count"))
                .unwrap_or(0);
            checks.push(("smart art nodes", nodes == 3));
        } else {
            checks.push(("chart + smart art applied", false));
        }
        let _ = pres.put("Saved", Arg::I32(-1));
        drop(s);
        (checks, pids)
    });
    let failed: Vec<&str> = checks.iter().filter(|(_, ok)| !ok).map(|(n, _)| *n).collect();
    assert!(failed.is_empty(), "failed checks: {failed:?}");
    for pid in pids {
        assert!(
            wait_exit(pid, 30).is_some(),
            "POWERPNT.EXE {pid} is still running"
        );
    }
}

/// document.open for decks (S3): a .pptx opens without a window, is edited, saved in place and
/// reads back. Writing .odp is refused before PowerPoint is asked (it crashes, see
/// `save::ODP_REFUSAL`).
#[test]
#[ignore = "needs Microsoft PowerPoint"]
fn ppt_s3_pptx_opens_edits_and_saves_in_place_and_odp_is_refused() {
    use crate::session::Adapter as _;
    if !powerpoint_pids().is_empty() {
        eprintln!("PowerPoint is already running (the user's?); this test needs its own instance — skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("oa-ppt-open-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let pptx = dir.join("演示.pptx").to_string_lossy().into_owned();
    let odp = dir.join("演示.odp").to_string_lossy().into_owned();
    let (text, refusal, pids) = on_sta({
        let (pptx, odp) = (pptx.clone(), odp.clone());
        move || {
            let s = hidden_deck(&["一", "二"]);
            let pids = powerpoint_pids();
            crate::save::powerpoint(&s.0, &oa_office::SaveTarget::SaveAs { path: pptx.clone() })
                .expect("save as");
            let refusal = crate::save::powerpoint(&s.0, &oa_office::SaveTarget::SaveAs { path: odp })
                .expect_err("odp is refused")
                .to_string();
            drop(s);
            let session = |n: u64, read_only: bool| {
                let app = crate::attach::application("PowerPoint.Application").expect("powerpoint");
                let (document, window) = crate::ppt::PPT
                    .open_file(&app, &pptx, read_only, false)
                    .expect("open");
                crate::smoke_tests::HiddenDeck(crate::session::Session {
                    id: oa_office::DocSession(n),
                    app: oa_core::AppKind::PowerPoint,
                    kind: oa_core::DocKind::PowerPoint,
                    application: app,
                    document,
                    window,
                    opened: None,
                })
            };
            let s = session(5, false);
            apply_ppt(&s.0, json!([{ "op": "add_text_box", "slide": 2, "text": "打开后加的", "left_pt": 50, "top_pt": 300, "width_pt": 300, "height_pt": 40, "name": "新框" }]))
                .expect("edit");
            crate::save::powerpoint(&s.0, &oa_office::SaveTarget::Save).expect("save in place");
            drop(s);
            let again = session(6, true);
            let text = named(&slide(&again.0, 2), "新框")
                .obj("TextFrame")
                .and_then(|t| t.obj("TextRange"))
                .and_then(|r| r.string("Text"))
                .unwrap_or_default();
            (text, refusal, pids)
        }
    });
    assert_eq!(text, "打开后加的");
    assert!(refusal.contains(".pptx"), "{refusal}");
    assert!(!std::path::Path::new(&odp).exists(), "no .odp was written");
    for pid in pids {
        assert!(
            wait_exit(pid, 30).is_some(),
            "POWERPNT.EXE {pid} is still running"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Fine-grained text (S3): one word, every match of a phrase, single characters and a table cell
/// inside a slide, formatted with the full character format, read back run by run.
#[test]
#[ignore = "needs Microsoft PowerPoint"]
fn ppt_s3_text_targets_format_single_characters_and_read_back() {
    if !powerpoint_pids().is_empty() {
        eprintln!("PowerPoint is already running (the user's?); this test needs its own instance — skipped");
        return;
    }
    let (runs, cell_bold, sizes, pids) = on_sta(|| {
        let s = hidden_deck(&["文字"]);
        let pids = powerpoint_pids();
        apply_ppt(&s.0, json!([
            { "op": "add_text_box", "slide": 1, "text": "重要的事说三遍：重要、重要\nSecond line here", "left_pt": 40, "top_pt": 120, "width_pt": 600, "height_pt": 120, "name": "正文",
              "format": { "size": 20 } },
            { "op": "insert_table", "target": { "target": "slide", "index": 1 }, "at": "end", "rows": [["甲", "乙"], ["丙", "丁"]], "name": "表" },
        ]))
        .expect("setup");
        let box_ = json!({ "target": "shape", "slide": 1, "shape": "正文" });
        apply_ppt(&s.0, json!([
            { "op": "format_text", "target": { "target": "text", "in": box_, "find": { "text": "重要", "all": true } }, "format": { "bold": true, "color": "red" } },
            { "op": "format_text", "target": { "target": "text", "in": box_, "paragraph": 1, "chars": { "start": 0, "len": 1 } }, "format": { "size_steps": 2, "underline": "double" } },
            { "op": "format_text", "target": { "target": "text", "in": box_, "paragraph": 2, "word": 2 }, "format": { "strike": true, "caps": "all", "spacing_pt": 2 } },
            { "op": "format_text", "target": { "target": "text", "in": { "target": "shape", "slide": 1, "shape": "表" }, "cell": [2, 2] }, "format": { "bold": true, "east_asian_font": "黑体" } },
        ]))
        .expect("format");
        let read = {
            use crate::session::Adapter as _;
            crate::ppt::PPT
                .read(&s.0, &serde_json::from_value(json!({ "query": "format", "target": { "target": "text", "in": box_, "paragraph": 1 } })).expect("q"))
                .expect("read")
                .data
        };
        let runs = read["ranges"][0]["runs"].as_array().cloned().unwrap_or_default();
        let cell = named(&slide(&s.0, 1), "表")
            .obj("Table")
            .and_then(|t| t.call("Cell", &[Arg::I32(2), Arg::I32(2)]))
            .and_then(|c| c.object("Cell"))
            .and_then(|c| c.obj("Shape"))
            .and_then(|sh| sh.obj("TextFrame"))
            .and_then(|f| f.obj("TextRange"))
            .and_then(|r| r.obj("Font"))
            .and_then(|f| f.int("Bold"))
            .unwrap_or(0);
        let first = named(&slide(&s.0, 1), "正文")
            .obj("TextFrame")
            .and_then(|f| f.obj("TextRange"))
            .expect("range");
        let size_of = |i: i32| {
            first
                .call("Characters", &[Arg::I32(i), Arg::I32(1)])
                .and_then(|c| c.object("Characters"))
                .and_then(|c| c.obj("Font"))
                .and_then(|f| f.val("Size"))
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
        };
        (runs, cell, (size_of(1), size_of(2)), pids)
    });
    eprintln!("runs: {runs:#?}");
    let red_bold: Vec<&serde_json::Value> = runs
        .iter()
        .filter(|r| r["color"] == "#FF0000" && r["bold"] == true)
        .collect();
    assert_eq!(
        red_bold
            .iter()
            .map(|r| r["text"].as_str().unwrap_or_default())
            .collect::<String>()
            .matches("重要")
            .count(),
        3,
        "every 重要 is red and bold"
    );
    assert!(
        runs.iter().any(|r| r["underline"] == 3),
        "a double underline on the first character"
    );
    assert_eq!(
        sizes,
        (24.0, 20.0),
        "one character two sizes up (20 → 22 → 24), the next unchanged"
    );
    assert_ne!(cell_bold, 0, "the table cell is bold");
    for pid in pids {
        assert!(
            wait_exit(pid, 30).is_some(),
            "POWERPNT.EXE {pid} is still running"
        );
    }
}

/// Every call the built-in ppt-animation skill teaches, run in PowerPoint one after the other on a
/// deck that has the shapes they name (a window of the test's own, minimized: charts and SmartArt
/// need one).
#[test]
#[ignore = "needs Microsoft PowerPoint; shows a minimized PowerPoint window for a few seconds"]
fn ppt_s3_every_call_of_the_ppt_animation_skill_runs() {
    if !powerpoint_pids().is_empty() {
        eprintln!("PowerPoint is already running (the user's?); this test needs its own instance — skipped");
        return;
    }
    let skill = include_str!("../../../apps/octoagent/skills/ppt-animation/SKILL.md");
    let (failures, ran, pids) = on_sta(move || {
        let app = crate::attach::application("PowerPoint.Application").expect("powerpoint");
        let pres = app
            .obj("Presentations")
            .expect("Presentations")
            .call("Add", &[Arg::I32(-1)])
            .expect("Add")
            .object("Add")
            .expect("presentation");
        let _ = app.put("WindowState", Arg::I32(2));
        let slides = pres.obj("Slides").expect("Slides");
        for i in 1..=7 {
            slides.call("Add", &[Arg::I32(i), Arg::I32(12)]).expect("slide");
        }
        let window = pres
            .obj("Windows")
            .map(|w| item(&w, 1))
            .unwrap_or_else(|_| pres.clone());
        let s = crate::smoke_tests::HiddenDeck(crate::session::Session {
            id: oa_office::DocSession(7),
            app: oa_core::AppKind::PowerPoint,
            kind: oa_core::DocKind::PowerPoint,
            application: app.clone(),
            document: pres.clone(),
            window,
            opened: None,
        });
        let pids = powerpoint_pids();
        let shape = |slide: u32, name: &str, x: f32, kind: &str| json!({ "op": "add_shape", "slide": slide, "shape": kind, "left_pt": x, "top_pt": 300, "width_pt": 90, "height_pt": 60, "name": name, "text": name });
        apply_ppt(
            &s.0,
            json!([
                shape(2, "结论", 700.0, "rectangle"),
                shape(2, "徽章", 420.0, "oval"),
                shape(2, "火箭", 40.0, "up_arrow"),
                shape(2, "提示", 560.0, "rectangle"),
                shape(3, "问题", 100.0, "rectangle"),
                shape(3, "答案", 300.0, "rectangle"),
                shape(4, "A", 40.0, "rectangle"),
                shape(4, "B", 200.0, "rectangle"),
                shape(4, "C", 600.0, "rectangle"),
                shape(4, "底板", 700.0, "rectangle"),
                shape(4, "挖空", 720.0, "oval"),
            ]),
        )
        .expect("setup");
        let id = named(&slide(&s.0, 2), "结论").int("Id").expect("id");
        let calls: Vec<String> = skill_calls(skill)
            .into_iter()
            .map(|c| c.replace("{\"id\":4}", &format!("{{\"id\":{id}}}")))
            .collect();
        let mut failures = Vec::new();
        for call in &calls {
            let op: serde_json::Value = serde_json::from_str(call).expect("json");
            if let Err(e) = apply_ppt(&s.0, json!([op])) {
                failures.push(format!("{call}\n  → {e}"));
            }
        }
        let _ = pres.put("Saved", Arg::I32(-1));
        drop(s);
        (failures, calls.len(), pids)
    });
    assert!(ran >= 25, "{ran} calls");
    assert!(failures.is_empty(), "calls that failed:\n{}", failures.join("\n"));
    for pid in pids {
        assert!(
            wait_exit(pid, 30).is_some(),
            "POWERPNT.EXE {pid} is still running"
        );
    }
}

/// The `{"op":…}` objects of a skill with more than the tag (a lone tag is a document.capabilities call).
fn skill_calls(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("{\"op\":") {
        let tail = &rest[at..];
        let (mut depth, mut in_str, mut escaped, mut end) = (0i32, false, false, None);
        for (i, c) in tail.char_indices() {
            if in_str {
                match (escaped, c) {
                    (true, _) => escaped = false,
                    (false, '\\') => escaped = true,
                    (false, '"') => in_str = false,
                    _ => {}
                }
                continue;
            }
            match c {
                '"' => in_str = true,
                '{' | '[' => depth += 1,
                '}' | ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        let call = &tail[..end];
        if serde_json::from_str::<serde_json::Value>(call)
            .is_ok_and(|v| v.as_object().is_some_and(|o| o.len() > 1))
        {
            out.push(call.to_owned());
        }
        rest = &tail[end..];
    }
    out
}
