//! Real-Publisher checks for `publisher.edit` (`cargo test -p oa-office-com publisher_live -- --ignored`).
//!
//! Each test starts a private hidden Publisher, builds a whole design in one call (an origami
//! poster, a movie poster, a three-chapter novel from cover to back cover), reads it back through
//! the object model, exports a PDF, saves the .pub, closes it and quits — then checks that the
//! Publisher it started has exited. Page pictures go to `OA_SHOT_DIR` when it is set, for a human
//! (or a model) to look at.

use serde_json::{Value, json};

use super::AppHost;
use crate::dispatch::{Arg, Dispatch};

/// Publisher processes running now.
fn mspub_count() -> usize {
    std::process::Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq MSPUB.EXE", "/NH"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).matches("MSPUB.EXE").count())
        .unwrap_or(0)
}

/// Run `body` against a fresh hidden Publisher with a new blank publication, then export, save,
/// close and quit; returns what `body` returned.
fn with_publisher(
    name: &str,
    body: impl FnOnce(&Dispatch) -> Result<Value, oa_office::OfficeError> + Send + 'static,
) -> Value {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("temp dir: {e}"));
    let pdf = dir.path().join(format!("{name}.pdf"));
    let publication = dir.path().join(format!("{name}.pub"));
    let shots = std::env::var("OA_SHOT_DIR").ok();
    let before = mspub_count();
    let host = AppHost::new(60_000);
    let (pdf_s, pub_s, tag) = (
        pdf.display().to_string(),
        publication.display().to_string(),
        name.to_owned(),
    );
    let result = host
        .submit(move |_st| {
            let app = crate::attach::new_instance("Publisher.Application")?;
            let outcome = (|| {
                app.call("NewDocument", &[])?;
                let v = body(&app)?;
                super::publisher::export(&app, &json!({ "path": pdf_s }))?;
                super::publisher::save_doc(&app, &json!({ "path": pub_s }))?;
                if let Some(dir) = &shots {
                    let pages = app.obj("ActiveDocument")?.obj("Pages")?;
                    for i in 1..=pages.int("Count")?.min(12) {
                        let png = format!("{dir}\\{tag}-{i:02}.png");
                        let page = pages
                            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
                            .object("Page")?;
                        let _ = page.call("SaveAsPicture", &[Arg::Str(&png)]);
                    }
                }
                Ok::<_, oa_office::OfficeError>(v)
            })();
            if let Ok(doc) = app.obj("ActiveDocument") {
                let _ = doc.call("Close", &[]);
            }
            let _ = app.call("Quit", &[]);
            outcome
        })
        .blocking_recv()
        .unwrap_or(Err(oa_office::OfficeError::Disconnected));
    drop(host);
    let v = result.unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(
        std::fs::metadata(&pdf).is_ok_and(|m| m.len() > 1000),
        "{name}: PDF written"
    );
    assert!(publication.is_file(), "{name}: .pub written");
    // The Publisher this test started has gone.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while mspub_count() > before && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    assert!(mspub_count() <= before, "{name}: Publisher exited");
    v
}

fn edit(app: &Dispatch, ops: Value) -> Result<Value, oa_office::OfficeError> {
    super::publisher_edit::run(app, &json!({ "ops": ops })).map(|d| d.content)
}

fn shape(app: &Dispatch, page: i32, name: &str) -> Result<Dispatch, oa_office::OfficeError> {
    app.obj("ActiveDocument")?
        .obj("Pages")?
        .call("Item", &[Arg::I32(page)])?
        .object("Page")?
        .obj("Shapes")?
        .call("Item", &[Arg::Str(name)])?
        .object("Shape")
}

/// A two-stop gradient as JSON.
fn grad(a: &str, b: &str, angle: i32) -> Value {
    json!({"stops": [{"color": a, "position_pct": 0}, {"color": b, "position_pct": 100}], "angle_deg": angle})
}

#[test]
#[ignore = "needs Microsoft Publisher installed"]
fn publisher_builds_an_origami_poster() {
    let v = with_publisher("origami", |app| {
        let fold = |name: &str, pts: Value, a: &str, b: &str, angle: i32| {
            json!({"op": "add_freeform", "page": 1, "points_pt": pts, "name": name,
                   "style": {"gradient": grad(a, b, angle), "no_line": true,
                             "shadow": {"blur_pt": 10, "offset_x_pt": 4, "offset_y_pt": 6, "transparency_pct": 70, "color": "#5D4037"}}})
        };
        let ops = json!([
            {"op": "page_setup", "paper": "a3"},
            {"op": "background", "pages": [1], "gradient": grad("#FBF7EF", "#EADFCB", 90)},
            {"op": "add_shape", "page": 1, "shape": "diamond", "left_pt": -60, "top_pt": -60, "width_pt": 260, "height_pt": 260, "name": "角饰1",
             "style": {"gradient": grad("#F9E79F", "#F5B041", 45), "no_line": true, "fill_transparency_pct": 10, "soft_edge_pt": 2}},
            {"op": "add_shape", "page": 1, "shape": "diamond", "left_pt": 660, "top_pt": 1000, "width_pt": 240, "height_pt": 240, "name": "角饰2",
             "style": {"gradient": grad("#AED6F1", "#2E86C1", 135), "no_line": true}},
            fold("左翼", json!([[421, 470], [235, 260], [392, 545]]), "#F5B7B1", "#E74C3C", 45),
            fold("右翼", json!([[421, 470], [625, 245], [455, 545]]), "#C0392B", "#7B241C", 135),
            fold("身体", json!([[300, 560], [421, 470], [542, 560], [421, 640]]), "#EC7063", "#B03A2E", 90),
            fold("脖子", json!([[310, 560], [190, 360], [345, 548]]), "#E74C3C", "#943126", 45),
            fold("头", json!([[190, 360], [150, 392], [205, 385]]), "#922B21", "#641E16", 0),
            fold("尾巴", json!([[532, 560], [680, 420], [512, 585]]), "#CB4335", "#78281F", 135),
            {"op": "add_text_box", "page": 1, "text": "折 · 纸", "left_pt": 60, "top_pt": 720, "width_pt": 722, "height_pt": 150, "name": "标题",
             "style": {"no_fill": true, "shadow": {"blur_pt": 4, "offset_y_pt": 3, "transparency_pct": 70}},
             "text_style": {"font": "黑体", "size_pt": 110, "bold": true, "color": "#2C3E50", "align": "center", "tracking": 1.5}},
            {"op": "format_text", "page": 1, "shape": "标题", "part": {"find": "·"}, "text_style": {"color": "#E74C3C"}},
            {"op": "add_text_box", "page": 1, "text": "ORIGAMI EXHIBITION 2026", "left_pt": 60, "top_pt": 880, "width_pt": 722, "height_pt": 40, "name": "副标题",
             "text_style": {"font": "Arial", "size_pt": 22, "color": "#7F8C8D", "align": "center", "tracking": 3, "caps": true}},
            {"op": "add_shape", "page": 1, "shape": "rectangle", "left_pt": 321, "top_pt": 935, "width_pt": 200, "height_pt": 2, "name": "分隔线",
             "style": {"fill": "#E74C3C", "no_line": true}},
            {"op": "add_text_box", "page": 1, "text": "11月8日—11月30日\n城市美术馆 · 二层展厅\n一张纸，折出整个世界", "left_pt": 120, "top_pt": 955, "width_pt": 602, "height_pt": 120, "name": "信息",
             "text_style": {"font": "微软雅黑", "size_pt": 18, "color": "#34495E", "align": "center", "line_spacing": 1.4},
             "frame": {"anchor": "top", "margins_pt": [0, 0, 0, 0]}},
            {"op": "format_text", "page": 1, "shape": "信息", "part": {"paragraphs": [3, 3]}, "text_style": {"italic": true, "color": "#C0392B", "size_pt": 20}},
            {"op": "word_art", "page": 1, "text": "Fold the World", "preset": 2, "font": "Georgia", "size_pt": 28, "left_pt": 560, "top_pt": 60, "name": "艺术字",
             "style": {"fill": "#2E86C1"}, "rotation_deg": 8},
            {"op": "format_shape", "page": 1, "shape": "角饰1", "z_order": "back"}
        ]);
        let done = edit(app, ops)?;
        let title = shape(app, 1, "标题")?.obj("TextFrame")?.obj("TextRange")?;
        let dot = title
            .get("Characters", &[Arg::I32(3), Arg::I32(1)])?
            .object("Characters")?;
        let wing = shape(app, 1, "右翼")?;
        let info = shape(app, 1, "信息")?.obj("TextFrame")?.obj("TextRange")?;
        let p3 = info
            .get("Paragraphs", &[Arg::I32(3), Arg::I32(1)])?
            .object("Paragraphs")?;
        let setup = app.obj("ActiveDocument")?.obj("PageSetup")?;
        Ok(json!({
            "done": done,
            "width": setup.val("PageWidth")?,
            "dot_rgb": dot.obj("Font")?.obj("Color")?.int("RGB")?,
            "title_rgb": title.get("Characters", &[Arg::I32(1), Arg::I32(1)])?.object("Characters")?.obj("Font")?.obj("Color")?.int("RGB")?,
            "align": title.obj("ParagraphFormat")?.int("Alignment")?,
            "wing_fore": wing.obj("Fill")?.obj("ForeColor")?.int("RGB")?,
            "wing_back": wing.obj("Fill")?.obj("BackColor")?.int("RGB")?,
            "wing_shadow": wing.obj("Shadow")?.int("Visible")?,
            "p3_italic": p3.obj("Font")?.int("Italic")?,
            "shapes": app.obj("ActiveDocument")?.obj("Pages")?.call("Item", &[Arg::I32(1)])?.object("Page")?.obj("Shapes")?.int("Count")?,
        }))
    });
    assert_eq!(v["done"]["ok"], true, "{v}");
    assert!(
        (v["width"].as_f64().unwrap_or(0.0) - 841.9).abs() < 0.5,
        "A3: {v}"
    );
    assert_eq!(
        v["dot_rgb"], 0x003C_4CE7,
        "the dot is red (#E74C3C as COLORREF): {v}"
    );
    assert_eq!(v["title_rgb"], 0x0050_3E2C, "the rest stays #2C3E50: {v}");
    assert_eq!(v["align"], 1, "centred: {v}");
    assert_eq!(v["wing_fore"], 0x002B_39C0, "{v}");
    assert_eq!(v["wing_back"], 0x001C_247B, "{v}");
    assert_eq!(v["wing_shadow"], -1, "{v}");
    assert_eq!(v["p3_italic"], -1, "{v}");
    assert_eq!(v["shapes"], 13, "{v}");
}

/// A 600 × 900 BMP: a dusk sky from deep blue to orange with a pale sun (no image crate needed).
fn dusk_bmp(path: &std::path::Path) {
    let (w, h) = (600u32, 900u32);
    let row = w * 3;
    let size = 54 + row * h;
    let mut b = Vec::with_capacity(size as usize);
    b.extend_from_slice(b"BM");
    b.extend_from_slice(&size.to_le_bytes());
    b.extend_from_slice(&[0, 0, 0, 0]);
    b.extend_from_slice(&54u32.to_le_bytes());
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&w.to_le_bytes());
    b.extend_from_slice(&h.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    b.extend_from_slice(&[0; 24]);
    for y in 0..h {
        // Rows go bottom-up; t = 0 at the top of the picture.
        let t = 1.0 - f64::from(y) / f64::from(h);
        for x in 0..w {
            let (dx, dy) = (f64::from(x) - 300.0, (1.0 - t) * 900.0 - 560.0);
            let sun = (dx * dx + dy * dy).sqrt() < 70.0;
            let (r, g, bl) = if sun {
                (255.0, 236.0, 190.0)
            } else {
                (12.0 + 230.0 * t * t, 18.0 + 110.0 * t * t, 60.0 - 20.0 * t)
            };
            b.extend_from_slice(&[bl as u8, g as u8, r as u8]);
        }
    }
    std::fs::write(path, b).unwrap_or_else(|e| panic!("bmp: {e}"));
}

#[test]
#[ignore = "needs Microsoft Publisher installed"]
fn publisher_builds_a_movie_poster() {
    let art = tempfile::Builder::new()
        .suffix(".bmp")
        .tempfile()
        .unwrap_or_else(|e| panic!("bmp: {e}"));
    dusk_bmp(art.path());
    let art_path = art.path().display().to_string();
    let v = with_publisher("movie", move |app| {
        let ops = json!([
            {"op": "page_setup", "width_pt": 720, "height_pt": 1066},
            {"op": "background", "pages": [1], "color": "black"},
            {"op": "picture", "page": 1, "path": art_path, "left_pt": 0, "top_pt": 0, "width_pt": 720, "height_pt": 1066, "name": "天空"},
            {"op": "add_freeform", "page": 1, "name": "城市",
             "path": "M 0 900 L 0 760 L 60 760 L 60 700 L 110 700 L 110 780 L 170 780 L 170 640 L 230 640 L 230 760 L 300 760 L 300 690 L 340 690 L 340 600 L 380 600 L 380 690 L 430 690 L 430 770 L 500 770 L 500 660 L 560 660 L 560 740 L 620 740 L 620 700 L 720 700 L 720 900 Z",
             "style": {"fill": "#05070D", "no_line": true}},
            {"op": "add_shape", "page": 1, "shape": "rectangle", "left_pt": 0, "top_pt": 880, "width_pt": 720, "height_pt": 186, "name": "底栏",
             "style": {"gradient": grad("#05070D", "#000000", 90), "no_line": true}},
            {"op": "add_text_box", "page": 1, "text": "夜  航", "left_pt": 40, "top_pt": 90, "width_pt": 640, "height_pt": 190, "name": "片名",
             "style": {"no_fill": true, "shadow": {"blur_pt": 12, "offset_y_pt": 6, "transparency_pct": 40}},
             "text_style": {"font": "黑体", "size_pt": 150, "bold": true, "color": "white", "align": "center",
                            "glow": {"color": "#FF9F43", "radius_pt": 12, "transparency_pct": 40}}},
            {"op": "add_text_box", "page": 1, "text": "当城市睡去，有人正在穿越黑夜", "left_pt": 40, "top_pt": 290, "width_pt": 640, "height_pt": 50, "name": "标语",
             "text_style": {"font": "微软雅黑", "size_pt": 26, "color": "#FFE7C2", "align": "center", "tracking": 1.6}},
            {"op": "add_text_box", "page": 1, "text": "导演 林远   编剧 苏青   主演 陈默 / 许晴 / 周野\n摄影 王川   剪辑 赵一   音乐 何深   出品 远航影业",
             "left_pt": 60, "top_pt": 905, "width_pt": 600, "height_pt": 70, "name": "演职员",
             "text_style": {"font": "微软雅黑", "size_pt": 12, "color": "#BFC5D2", "align": "center", "line_spacing": 1.3, "tracking": 1.2}},
            {"op": "add_text_box", "page": 1, "text": "12.24 午夜启航", "left_pt": 60, "top_pt": 985, "width_pt": 600, "height_pt": 50, "name": "上映",
             "text_style": {"font": "黑体", "size_pt": 30, "bold": true, "color": "#FF9F43", "align": "center", "tracking": 2}},
            {"op": "format_text", "page": 1, "shape": "上映", "part": {"chars": [1, 5]}, "text_style": {"color": "white"}},
            {"op": "add_shape", "page": 1, "shape": "5_point_star", "left_pt": 330, "top_pt": 50, "width_pt": 60, "height_pt": 60, "name": "星",
             "style": {"fill": "#FFD166", "no_line": true, "glow": {"color": "#FFD166", "radius_pt": 10, "transparency_pct": 50}}}
        ]);
        let done = edit(app, ops)?;
        let sky = shape(app, 1, "天空")?;
        let crop = sky.obj("PictureFormat")?;
        Ok(json!({
            "done": done,
            "sky": [sky.val("Left")?, sky.val("Top")?, sky.val("Width")?, sky.val("Height")?],
            "crop_lr": [crop.val("CropLeft")?, crop.val("CropRight")?],
            "glow": shape(app, 1, "片名")?.obj("TextFrame")?.obj("TextRange")?.obj("Font")?.obj("Glow")?.val("Radius")?,
        }))
    });
    assert_eq!(v["done"]["ok"], true, "{v}");
    let sky: Vec<f64> = v["sky"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default();
    assert_eq!(sky.len(), 4, "{v}");
    assert!(
        sky[0].abs() < 0.5 && sky[1].abs() < 0.5,
        "the picture stays at the top-left: {v}"
    );
    assert!(
        (sky[2] - 720.0).abs() < 1.0 && (sky[3] - 1066.0).abs() < 1.0,
        "the picture fills the page: {v}"
    );
    assert!(v["glow"].as_f64().is_some_and(|g| (g - 12.0).abs() < 0.5), "{v}");
}

#[test]
#[ignore = "needs Microsoft Publisher installed"]
fn publisher_typesets_a_novel_from_cover_to_back_cover() {
    let para = "雨从傍晚开始下，一直没有停。林舟站在码头的灯下，看着最后一班渡轮慢慢靠岸。";
    let chapter = move |n: usize| {
        (0..(14 + n * 6))
            .map(|i| format!("{para}这是第{n}章的第{}段。{para}", i + 1))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let v = with_publisher("novel", move |app| {
        let ops = json!([{
            "op": "book", "title": "雨夜渡口", "subtitle": "一部关于等待的小说", "author": "OctoAgent 著",
            "paper": "32k",
            "chapters": [
                {"title": "第一章　渡轮", "text": chapter(1)},
                {"title": "第二章　灯塔", "text": chapter(2)},
                {"title": "第三章　归航", "text": chapter(3)}
            ],
            "back_cover": "有些人一生都在等一班船。\n这是他们的故事。"
        }]);
        let done = edit(app, ops)?;
        let doc = app.obj("ActiveDocument")?;
        let pages = doc.obj("Pages")?;
        let count = pages.int("Count")?;
        let ignore: Vec<bool> = (1..=count)
            .map(|i| {
                pages
                    .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                    .and_then(|p| p.object("Page"))
                    .and_then(|p| p.val("IgnoreMaster"))
                    .is_ok_and(|v| v == json!(true) || v.as_i64().is_some_and(|n| n != 0))
            })
            .collect();
        // No chapter text is left over: the last frame of each chapter does not overflow.
        let mut overflowing = 0;
        for i in 1..=count {
            let shapes = pages
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
                .object("Page")?
                .obj("Shapes")?;
            for s in 1..=shapes.int("Count")? {
                let sh = shapes
                    .call("Item", &[Arg::I32(i32::try_from(s).unwrap_or(1))])?
                    .object("Shape")?;
                if sh.int("HasTextFrame").unwrap_or(0) == -1
                    && sh.obj("TextFrame")?.int("Overflowing").unwrap_or(0) == -1
                {
                    overflowing += 1;
                }
            }
        }
        let first = done["results"][0]["chapters"][0]["page"].as_i64().unwrap_or(0);
        let shown = super::text_of(
            &pages
                .call("Item", &[Arg::I32(i32::try_from(first).unwrap_or(1))])?
                .object("Page")?,
            "PageNumber",
        )?;
        let toc = pages
            .call("Item", &[Arg::I32(2)])?
            .object("Page")?
            .obj("Shapes")?
            .call("Item", &[Arg::I32(2)])?
            .object("Shape")?
            .obj("TextFrame")?
            .obj("TextRange")?
            .string("Text")?;
        Ok(json!({
            "done": done, "count": count, "ignore": ignore, "overflowing": overflowing,
            "shown": shown, "toc": toc, "sections": doc.obj("Sections")?.int("Count")?,
        }))
    });
    let book = &v["done"]["results"][0];
    assert_eq!(book["cover_page"], 1, "{v}");
    assert_eq!(book["contents_pages"], 1, "{v}");
    let chapters = book["chapters"].as_array().cloned().unwrap_or_default();
    assert_eq!(chapters.len(), 3, "{v}");
    assert_eq!(chapters[0]["shown_as"], 1, "{v}");
    let pages: Vec<i64> = chapters.iter().filter_map(|c| c["page"].as_i64()).collect();
    assert!(
        pages.windows(2).all(|p| p[1] - p[0] >= 2),
        "each chapter runs over pages: {v}"
    );
    let count = v["count"].as_i64().unwrap_or(0);
    assert_eq!(
        count % 2,
        0,
        "cover to back cover is an even number of pages: {v}"
    );
    assert_eq!(book["back_cover_page"], count, "{v}");
    let ignore: Vec<bool> = v["ignore"]
        .as_array()
        .map(|a| a.iter().map(|b| b.as_bool() == Some(true)).collect())
        .unwrap_or_default();
    assert!(
        ignore[0] && ignore[1] && ignore[ignore.len() - 1],
        "cover, contents and back cover ignore the master: {v}"
    );
    assert!(
        !ignore[usize::try_from(pages[0] - 1).unwrap_or(0)],
        "chapter pages show page numbers: {v}"
    );
    assert_eq!(v["overflowing"], 0, "all text placed: {v}");
    assert_eq!(v["shown"], "1", "the first chapter page is page 1: {v}");
    assert_eq!(v["sections"], 2, "{v}");
    let toc = v["toc"].as_str().unwrap_or_default();
    assert!(toc.contains("第二章　灯塔\t") && toc.contains("第三章"), "{toc}");
}

#[test]
#[ignore = "needs Microsoft Publisher installed"]
fn a_failing_publisher_batch_is_undone_entirely() {
    let v = with_publisher("rollback", |app| {
        let count = |app: &Dispatch| -> Result<i64, oa_office::OfficeError> {
            app.obj("ActiveDocument")?
                .obj("Pages")?
                .call("Item", &[Arg::I32(1)])?
                .object("Page")?
                .obj("Shapes")?
                .int("Count")
        };
        edit(
            app,
            json!([{"op": "add_text_box", "text": "留下", "left_pt": 72, "top_pt": 72, "width_pt": 200, "height_pt": 40}]),
        )?;
        let before = count(app)?;
        let err = edit(app, json!([
            {"op": "add_shape", "shape": "oval", "left_pt": 10, "top_pt": 10, "width_pt": 50, "height_pt": 50},
            {"op": "add_pages", "count": 2},
            {"op": "format_text", "shape": "不存在", "text_style": {"bold": true}}
        ]))
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
        Ok(json!({
            "before": before, "after": count(app)?, "err": err,
            "pages": app.obj("ActiveDocument")?.obj("Pages")?.int("Count")?,
        }))
    });
    let err = v["err"].as_str().unwrap_or_default();
    assert!(
        err.contains("ops[3] (format_text)") && err.contains("undone"),
        "{v}"
    );
    assert_eq!(v["after"], v["before"], "{v}");
    assert_eq!(v["pages"], 1, "{v}");
}
