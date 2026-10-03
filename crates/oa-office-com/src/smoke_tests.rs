//! Real-Office smoke tests for the COM foundation. Ignored by default; run with
//! `cargo test -p oa-office-com -- --ignored --test-threads=1` on a machine with Office installed.
#![allow(clippy::expect_used, clippy::print_stdout)] // helpers outside #[test] fns; results are printed for the reader

use std::sync::Arc;

use oa_office::{Progress, RunControl, TypingChunk, TypingProfile, WriteMode};
use serde_json::json;

use crate::dispatch::Arg;
use crate::sta::StaWorker;

fn on_sta<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    let w = StaWorker::spawn("smoke".into(), 15_000).expect("spawn");
    w.run(Box::new(move |_| {
        let _ = tx.send(f());
    }));
    rx.recv().expect("sta result")
}

#[test]
#[ignore = "needs Microsoft Word"]
fn word_typed_write_roundtrip() {
    let text = on_sta(|| {
        let app = crate::attach::application("Word.Application").expect("word");
        let docs = app.obj("Documents").expect("Documents");
        let doc = docs
            .call("Add", &[])
            .expect("Add")
            .object("Document")
            .expect("doc");
        let selection = app.obj("Selection").expect("Selection");
        let profile = TypingProfile {
            cps: 400,
            jitter: 0.2,
            chunk: TypingChunk::Word,
            instant_threshold: 10_000,
            pause_on_user_input: false,
            show_status: false,
        };
        let progress_seen = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let seen = progress_seen.clone();
        let sink: oa_office::ProgressSink = Arc::new(move |p| {
            if let Progress::Typing { done_chars, .. } = p {
                seen.store(done_chars, std::sync::atomic::Ordering::Relaxed);
            }
        });
        let typed = crate::typing::run(
            "你好，OctoAgent！Hello world.",
            &WriteMode::Typed(profile),
            &RunControl::new(),
            &sink,
            oa_office::pace::WORD_PAGE_CHARS_PER_SEC,
            |chunk| selection.call("TypeText", &[Arg::Str(chunk)]).map(|_| ()),
        )
        .expect("typed");
        let content = doc.obj("Content").expect("Content").string("Text").expect("Text");
        let _ = doc.call("Close", &[Arg::Bool(false)]);
        (
            content,
            typed.chars,
            progress_seen.load(std::sync::atomic::Ordering::Relaxed),
        )
    });
    assert!(
        text.0.starts_with("你好，OctoAgent！Hello world."),
        "got {:?}",
        text.0
    );
    assert_eq!(text.1, 25);
    assert_eq!(text.2, 25);
}

#[test]
#[ignore = "needs Microsoft Excel"]
fn excel_value2_array_roundtrip() {
    let (read, err_cell) = on_sta(|| {
        let app = crate::attach::application("Excel.Application").expect("excel");
        let wb = app
            .obj("Workbooks")
            .expect("Workbooks")
            .call("Add", &[])
            .expect("Add")
            .object("wb")
            .expect("wb");
        let sheet = wb.obj("ActiveSheet").expect("sheet");
        let range = sheet
            .get("Range", &[Arg::Str("A1:C2")])
            .expect("range")
            .object("Range")
            .expect("r");
        let data = json!([["名称", 1, 2.5], [true, "x", null]]);
        range.put("Value2", Arg::Json(&data)).expect("put Value2");
        let back = range.val("Value2").expect("get Value2");
        let e = sheet
            .get("Range", &[Arg::Str("D1")])
            .expect("D1")
            .object("D1")
            .expect("D1");
        e.put("Formula", Arg::Str("=1/0")).expect("formula");
        let err = e.val("Value2").expect("err value");
        let _ = wb.call("Close", &[Arg::Bool(false)]);
        (back, err)
    });
    assert_eq!(read, json!([["名称", 1, 2.5], [true, "x", null]]));
    assert_eq!(err_cell, json!("#DIV/0!"));
}

#[test]
#[ignore = "needs Microsoft Word"]
fn policy_blocks_before_reaching_office() {
    let call = oa_office::OmCall {
        path: "VBProject".into(),
        member: "Name".into(),
        kind: oa_office::OmCallKind::Get,
        args: vec![],
    };
    assert!(matches!(
        crate::policy::check(&call),
        Err(oa_office::OfficeError::Blocked(_))
    ));
}

#[test]
#[ignore = "needs Microsoft Word"]
fn word_batch_is_one_undo_step() {
    // A hidden instance of our own: the user's Word is never touched.
    let (before, after) = on_sta(|| {
        let app = crate::attach::new_instance("Word.Application").expect("word");
        let doc = app
            .obj("Documents")
            .expect("Documents")
            .call("Add", &[])
            .expect("Add")
            .object("Document")
            .expect("doc");
        let content = || doc.obj("Content").expect("Content");
        let record = crate::word_edit::UndoRecord::start(&app, "OA batch");
        for piece in ["one ", "two ", "three"] {
            content().call("InsertAfter", &[Arg::Str(piece)]).expect("insert");
        }
        record.end();
        let before = content().string("Text").expect("Text");
        doc.call("Undo", &[Arg::I32(1)]).expect("Undo");
        let after = content().string("Text").expect("Text");
        let _ = doc.call("Close", &[Arg::Bool(false)]);
        let _ = app.call("Quit", &[]);
        (before, after)
    });
    assert_eq!(before.trim(), "one two three");
    assert_eq!(after.trim(), "", "one Undo must roll back the whole batch");
}

/// A hidden Word of our own, closed and quit when dropped — also when an assertion panics,
/// which otherwise leaves the instance running (three were left behind on 2026-09-27).
struct HiddenWord(crate::session::Session);

impl std::ops::Deref for HiddenWord {
    type Target = crate::session::Session;
    fn deref(&self) -> &crate::session::Session {
        &self.0
    }
}

impl Drop for HiddenWord {
    fn drop(&mut self) {
        let _ = self.0.document.call("Close", &[Arg::Bool(false)]);
        let _ = self.0.application.call("Quit", &[]);
    }
}

/// A hidden Word of our own with one document holding `paragraphs`, as an editing session.
fn hidden_word_session(paragraphs: &[&str]) -> HiddenWord {
    use crate::session::Adapter as _;
    let app = crate::attach::new_instance("Word.Application").expect("word");
    let (document, window) = crate::word::WORD.create(&app, None, false).expect("create");
    let text = paragraphs.join("\r");
    document
        .obj("Content")
        .expect("Content")
        .call("InsertAfter", &[Arg::Str(&text)])
        .expect("fill");
    HiddenWord(crate::session::Session {
        id: oa_office::DocSession(1),
        app: oa_core::AppKind::Word,
        kind: oa_core::DocKind::Word,
        application: app,
        document,
        window,
    })
}

fn paragraph_texts(s: &crate::session::Session) -> Vec<String> {
    let text = s
        .document
        .obj("Content")
        .expect("Content")
        .string("Text")
        .expect("Text");
    text.split('\r')
        .map(str::to_owned)
        .filter(|p| !p.is_empty())
        .collect()
}

fn apply_ops(
    s: &crate::session::Session,
    ops: serde_json::Value,
) -> Result<oa_office::EditReport, oa_office::OfficeError> {
    let ops: Vec<oa_office::EditOp> = serde_json::from_value(ops).expect("ops");
    let (mode, control) = (WriteMode::Instant, RunControl::new());
    let progress: oa_office::ProgressSink = Arc::new(|_| {});
    let ctx = crate::session::ApplyCtx {
        mode: &mode,
        control: &control,
        progress: &progress,
        label: "OA test",
        snapshot_cells: 200_000,
    };
    crate::word_edit::apply(s, &ops, &ctx)
}

#[test]
#[ignore = "needs Microsoft Word"]
fn word_paragraph_numbers_in_a_batch_name_the_document_before_it() {
    let (after, removed) = on_sta(|| {
        let s = hidden_word_session(&["P1", "P2", "P3", "P4", "P5", "P6"]);
        // Delete 2 and 4, rewrite 5, write after 6 — all numbered as the document stood before.
        apply_ops(&s, json!([
            { "op": "delete", "target": { "target": "paragraphs", "from": 2, "to": 2 } },
            { "op": "delete", "target": { "target": "paragraphs", "from": 4, "to": 4 } },
            { "op": "write_text", "target": { "target": "paragraphs", "from": 5, "to": 5 }, "at": "replace", "text": "P5 new" },
            { "op": "write_text", "target": { "target": "paragraphs", "from": 6, "to": 6 }, "at": "after", "text": "P7" },
        ]))
        .expect("batch");
        let after = paragraph_texts(&s);
        // Naming a paragraph the same batch already deleted is refused, and nothing changes.
        let before_refusal = paragraph_texts(&s);
        let err = apply_ops(&s, json!([
            { "op": "delete", "target": { "target": "paragraphs", "from": 1, "to": 1 } },
            { "op": "write_text", "target": { "target": "paragraphs", "from": 1, "to": 1 }, "at": "replace", "text": "X" },
        ]))
        .expect_err("second op names a deleted paragraph");
        let removed = (before_refusal == paragraph_texts(&s), err.to_string());
        (after, removed)
    });
    assert_eq!(after, ["P1", "P3", "P5 new", "P6", "P7"]);
    assert!(removed.0, "a failed batch must leave the document unchanged");
    assert!(removed.1.contains("undone"), "{}", removed.1);
}

#[test]
#[ignore = "needs Microsoft Word"]
fn word_failed_batch_is_rolled_back() {
    let (unchanged, message) = on_sta(|| {
        let s = hidden_word_session(&["标题", "正文一", "正文二"]);
        let before = paragraph_texts(&s);
        let err = apply_ops(&s, json!([
            { "op": "write_text", "target": { "target": "paragraphs", "from": 2, "to": 2 }, "at": "after", "text": "新增段落" },
            { "op": "write_text", "target": { "target": "find", "text": "不存在的文字", "occurrence": 1 }, "at": "replace", "text": "x" },
        ]))
        .expect_err("the find target does not exist");
        let unchanged = before == paragraph_texts(&s);
        (unchanged, err.to_string())
    });
    assert!(unchanged, "the first write must be undone with the failed batch");
    assert!(message.contains("undone"), "{message}");
}

#[test]
#[ignore = "needs Microsoft Word"]
fn word_replace_all_is_counted_and_bounded() {
    let (replaced, after, merge_refused, unchanged, missing) = on_sta(|| {
        let many: Vec<String> = (1..=60).map(|i| format!("第{i}段 旧词")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let s = hidden_word_session(&many);
        let report = apply_ops(&s, json!([{ "op": "find_replace", "find": "旧词", "replace": "新词", "match_case": false, "whole_word": false, "all": true }]))
            .expect("replace all");
        let after = paragraph_texts(&s);
        // Merging 60 paragraphs by replacing the paragraph mark is refused and changes nothing.
        let before = paragraph_texts(&s);
        let merge = apply_ops(
            &s,
            json!([{ "op": "find_replace", "find": "^p", "replace": "", "match_case": false, "whole_word": false, "all": true }]),
        );
        let unchanged = before == paragraph_texts(&s);
        let missing = apply_ops(
            &s,
            json!([{ "op": "find_replace", "find": "不存在", "replace": "x", "match_case": false, "whole_word": false, "all": true }]),
        );
        (
            report.affected,
            after,
            merge.is_err(),
            unchanged,
            missing.map(|_| ()).map_err(|e| e.to_string()),
        )
    });
    assert_eq!(replaced, ["replaced “旧词” ×60"]);
    assert_eq!(after.len(), 60);
    assert!(after.iter().all(|p| p.ends_with("新词")), "{after:?}");
    assert!(
        merge_refused,
        "a structural replace over more than the limit must be refused"
    );
    assert!(unchanged);
    assert!(missing.is_err_and(|e| e.contains("not in the document")));
}

/// A windowless presentation of our own. PowerPoint runs one instance per user, so this may be
/// the user's PowerPoint: only our presentation is closed, and PowerPoint quits only when nothing
/// else is open in it.
struct HiddenDeck(crate::session::Session);

impl std::ops::Deref for HiddenDeck {
    type Target = crate::session::Session;
    fn deref(&self) -> &crate::session::Session {
        &self.0
    }
}

impl Drop for HiddenDeck {
    fn drop(&mut self) {
        let _ = self.0.document.call("Close", &[]);
        let others = self
            .0
            .application
            .obj("Presentations")
            .and_then(|p| p.int("Count"))
            .unwrap_or(1);
        if others == 0 {
            let _ = self.0.application.call("Quit", &[]);
        }
    }
}

/// A windowless deck whose slides carry the titles `titles` (title-only layout).
fn hidden_deck(titles: &[&str]) -> HiddenDeck {
    use crate::session::Adapter as _;
    let app = crate::attach::application("PowerPoint.Application").expect("powerpoint");
    let (document, window) = crate::ppt::PPT.create(&app, None, false).expect("create");
    let slides = document.obj("Slides").expect("Slides");
    // `create` adds one slide; make it the first of ours, then add the rest (ppLayoutTitleOnly = 11).
    for (i, title) in titles.iter().enumerate() {
        let index = i32::try_from(i + 1).expect("index");
        let slide = if i == 0 {
            slides
                .call("Item", &[Arg::I32(1)])
                .expect("Item")
                .object("Item")
                .expect("slide")
        } else {
            slides
                .call("Add", &[Arg::I32(index), Arg::I32(11)])
                .expect("Add")
                .object("Add")
                .expect("slide")
        };
        slide
            .obj("Shapes")
            .and_then(|s| s.obj("Title"))
            .and_then(|t| t.obj("TextFrame"))
            .and_then(|f| f.obj("TextRange"))
            .expect("title")
            .put("Text", Arg::Str(title))
            .expect("set title");
    }
    HiddenDeck(crate::session::Session {
        id: oa_office::DocSession(2),
        app: oa_core::AppKind::PowerPoint,
        kind: oa_core::DocKind::PowerPoint,
        application: app,
        document,
        window,
    })
}

/// Title text of every slide, in order.
fn slide_titles(s: &crate::session::Session) -> Vec<String> {
    let slides = s.document.obj("Slides").expect("Slides");
    (1..=slides.int("Count").expect("Count"))
        .map(|i| {
            let slide = slides
                .call("Item", &[Arg::I32(i32::try_from(i).expect("i"))])
                .expect("Item")
                .object("Item")
                .expect("slide");
            slide
                .obj("Shapes")
                .and_then(|s| s.obj("Title"))
                .and_then(|t| t.obj("TextFrame"))
                .and_then(|f| f.obj("TextRange"))
                .and_then(|r| r.string("Text"))
                .unwrap_or_default()
        })
        .collect()
}

fn apply_ppt(
    s: &crate::session::Session,
    ops: serde_json::Value,
) -> Result<oa_office::EditReport, oa_office::OfficeError> {
    let ops: Vec<oa_office::EditOp> = serde_json::from_value(ops).expect("ops");
    let (mode, control) = (WriteMode::Instant, RunControl::new());
    let progress: oa_office::ProgressSink = Arc::new(|_| {});
    let ctx = crate::session::ApplyCtx {
        mode: &mode,
        control: &control,
        progress: &progress,
        label: "OA test",
        snapshot_cells: 200_000,
    };
    crate::ppt_edit::apply(s, &ops, &ctx)
}

#[test]
#[ignore = "needs Microsoft PowerPoint"]
fn ppt_slide_numbers_in_a_batch_name_the_deck_before_it() {
    let (after, text_on_six) = on_sta(|| {
        let s = hidden_deck(&["S1", "S2", "S3", "S4", "S5", "S6"]);
        apply_ppt(&s, json!([
            { "op": "delete_slide", "index": 2 },
            { "op": "delete_slide", "index": 4 },
            { "op": "write_text", "target": { "target": "shape", "slide": 5, "shape": 1 }, "at": "replace", "text": "S5 new" },
            { "op": "add_text_box", "slide": 6, "text": "note on six", "left_pt": 50.0, "top_pt": 300.0, "width_pt": 300.0, "height_pt": 40.0 },
        ]))
        .expect("batch");
        let after = slide_titles(&s);
        let last = s
            .document
            .obj("Slides")
            .and_then(|sl| sl.int("Count"))
            .expect("count");
        let shapes = s
            .document
            .obj("Slides")
            .expect("Slides")
            .call("Item", &[Arg::I32(i32::try_from(last).expect("last"))])
            .expect("Item")
            .object("Item")
            .expect("slide")
            .obj("Shapes")
            .expect("Shapes");
        let texts: Vec<String> = (1..=shapes.int("Count").expect("n"))
            .filter_map(|i| {
                shapes
                    .call("Item", &[Arg::I32(i32::try_from(i).ok()?)])
                    .ok()?
                    .object("Item")
                    .ok()?
                    .obj("TextFrame")
                    .ok()?
                    .obj("TextRange")
                    .ok()?
                    .string("Text")
                    .ok()
            })
            .collect();
        (after, texts.iter().any(|t| t == "note on six"))
    });
    assert_eq!(after, ["S1", "S3", "S5 new", "S6"]);
    assert!(text_on_six, "the text box must land on the old slide 6");
}

#[test]
#[ignore = "needs Microsoft PowerPoint"]
fn ppt_bad_batch_changes_nothing() {
    let (unchanged, message) = on_sta(|| {
        let s = hidden_deck(&["A", "B", "C"]);
        let before = slide_titles(&s);
        let err = apply_ppt(&s, json!([
            { "op": "delete_slide", "index": 1 },
            { "op": "add_slide", "after": 1, "layout": "title_only", "title": "新页", "body": [] },
            { "op": "write_text", "target": { "target": "slide", "index": 9 }, "at": "replace", "text": "x" },
        ]))
        .expect_err("slide 9 does not exist");
        (before == slide_titles(&s), err.to_string())
    });
    assert!(unchanged, "a refused batch must leave the deck as it was");
    assert!(!message.is_empty());
}

#[test]
#[ignore = "needs Microsoft PowerPoint"]
fn ppt_batch_failing_midway_is_taken_back() {
    let (before, after, message) = on_sta(move || {
        let s = hidden_deck(&["A", "B", "C"]);
        // A picture on slide 3: writing text into it passes the pre-check (the shape exists) and
        // fails inside PowerPoint (a picture has no text frame).
        let picture = r"C:\Windows\Web\Screen\img100.jpg";
        s.document
            .obj("Slides")
            .expect("Slides")
            .call("Item", &[Arg::I32(3)])
            .expect("Item")
            .object("Item")
            .expect("slide")
            .obj("Shapes")
            .expect("Shapes")
            .call(
                "AddPicture",
                &[
                    Arg::Str(picture),
                    Arg::I32(0),
                    Arg::I32(-1),
                    Arg::F64(100.0),
                    Arg::F64(150.0),
                    Arg::F64(200.0),
                    Arg::F64(120.0),
                ],
            )
            .expect("picture");
        let before = slide_titles(&s);
        let err = apply_ppt(&s, json!([
            { "op": "write_text", "target": { "target": "shape", "slide": 1, "shape": 1 }, "at": "replace", "text": "A new" },
            { "op": "add_slide", "after": 3, "layout": "title only", "title": "D", "body": [] },
            { "op": "delete_slide", "index": 2 },
            { "op": "write_text", "target": { "target": "shape", "slide": 3, "shape": 2 }, "at": "replace", "text": "into a picture" },
        ]))
        .expect_err("a picture takes no text");
        (before, slide_titles(&s), err.to_string())
    });
    assert_eq!(
        after, before,
        "everything the batch did must be taken back: {message}"
    );
}

/// `(name, value text)` of an enumeration's members that contain `filter`.
fn enum_members(doc: &oa_office::OmTypeDoc, filter: &str) -> Vec<(String, String)> {
    doc.members
        .iter()
        .filter(|m| m.name.to_lowercase().contains(&filter.to_lowercase()))
        .map(|m| (m.name.clone(), format!("{} {}", m.returns, m.doc)))
        .collect()
}

#[test]
#[ignore = "needs Microsoft Word"]
fn describe_reads_word_objects_and_enums() {
    let (breaks, document) = on_sta(|| {
        let s = hidden_word_session(&["x"]);
        let breaks = crate::describe::describe(&s, "enum:WdBreakType").expect("WdBreakType");
        let document = crate::describe::describe(&s, "").expect("document");
        (breaks, document)
    });
    let page = enum_members(&breaks, "wdPageBreak");
    println!("WdBreakType page: {page:?}");
    assert!(
        page.iter().any(|(n, v)| n == "wdPageBreak" && v.contains('7')),
        "{page:?}"
    );
    let names: Vec<&str> = document.members.iter().map(|m| m.name.as_str()).collect();
    assert!(
        names.contains(&"Range") && names.contains(&"Paragraphs") && names.contains(&"SaveAs2"),
        "{names:?}"
    );
}

#[test]
#[ignore = "needs Microsoft PowerPoint"]
fn describe_follows_the_office_library_for_mso_enums() {
    let (effects, sequence) = on_sta(|| {
        let s = hidden_deck(&["A"]);
        let effects = crate::describe::describe(&s, "enum:MsoAnimEffect").expect("MsoAnimEffect");
        let sequence =
            crate::describe::describe(&s, "Slides(1).TimeLine.MainSequence").expect("MainSequence");
        (effects, sequence)
    });
    let fade = enum_members(&effects, "fade");
    println!("MsoAnimEffect fade: {fade:?}");
    assert!(
        fade.iter()
            .any(|(n, v)| n == "msoAnimEffectFade" && v.contains("10")),
        "{fade:?}"
    );
    let names: Vec<&str> = sequence.members.iter().map(|m| m.name.as_str()).collect();
    assert!(names.contains(&"AddEffect"), "{names:?}");
}

#[test]
#[ignore = "needs Microsoft Excel"]
fn describe_reads_excel_enums() {
    let charts = on_sta(|| {
        let app = crate::attach::new_instance("Excel.Application").expect("excel");
        let document = app
            .obj("Workbooks")
            .expect("Workbooks")
            .call("Add", &[])
            .expect("Add")
            .object("Add")
            .expect("book");
        let window = document
            .obj("Windows")
            .expect("Windows")
            .call("Item", &[Arg::I32(1)])
            .expect("Item")
            .object("Item")
            .expect("window");
        let s = crate::session::Session {
            id: oa_office::DocSession(3),
            app: oa_core::AppKind::Excel,
            kind: oa_core::DocKind::Excel,
            application: app,
            document,
            window,
        };
        let charts = crate::describe::describe(&s, "enum:XlChartType");
        let _ = s.document.call("Close", &[Arg::Bool(false)]);
        let _ = s.application.call("Quit", &[]);
        charts.expect("XlChartType")
    });
    let clustered = enum_members(&charts, "xlColumnClustered");
    println!("XlChartType clustered: {clustered:?}");
    assert!(
        clustered
            .iter()
            .any(|(n, v)| n == "xlColumnClustered" && v.contains("51")),
        "{clustered:?}"
    );
}

#[test]
#[ignore = "needs Microsoft Excel"]
fn excel_snapshot_limit_is_the_configured_one() {
    let (summary, written) = on_sta(|| {
        let app = crate::attach::new_instance("Excel.Application").expect("excel");
        let document = app
            .obj("Workbooks")
            .expect("Workbooks")
            .call("Add", &[])
            .expect("Add")
            .object("Add")
            .expect("book");
        let window = document
            .obj("Windows")
            .expect("Windows")
            .call("Item", &[Arg::I32(1)])
            .expect("Item")
            .object("Item")
            .expect("window");
        let s = crate::session::Session {
            id: oa_office::DocSession(4),
            app: oa_core::AppKind::Excel,
            kind: oa_core::DocKind::Excel,
            application: app,
            document,
            window,
        };
        let rows: Vec<Vec<serde_json::Value>> = (0..40)
            .map(|r| (0..40).map(|c| json!(r * 40 + c)).collect())
            .collect();
        let ops: Vec<oa_office::EditOp> =
            serde_json::from_value(json!([{ "op": "write_range", "top_left": "A1", "values": rows }]))
                .expect("ops");
        let (mode, control) = (WriteMode::Instant, RunControl::new());
        let progress: oa_office::ProgressSink = Arc::new(|_| {});
        // 1 600 cells against a 1 000-cell limit: written, but reported as not undoable.
        let ctx = crate::session::ApplyCtx {
            mode: &mode,
            control: &control,
            progress: &progress,
            label: "OA test",
            snapshot_cells: 1_000,
        };
        let report = crate::excel_edit::apply(&s, &ops, &ctx).expect("write");
        let last = s
            .document
            .obj("Worksheets")
            .expect("ws")
            .call("Item", &[Arg::I32(1)])
            .expect("Item")
            .object("Item")
            .expect("sheet")
            .call("Range", &[Arg::Str("AN40")])
            .expect("Range")
            .object("Range")
            .expect("cell")
            .val("Value")
            .expect("Value");
        let _ = s.document.call("Close", &[Arg::Bool(false)]);
        let _ = s.application.call("Quit", &[]);
        (report.summary, format!("{last:?}"))
    });
    println!("summary: {summary}");
    println!("AN40 = {written}");
    assert!(
        written.contains("1599"),
        "the values are written even when they cannot be undone: {written}"
    );
    assert!(
        summary.contains("1000") || summary.contains("1 000") || summary.contains("undo"),
        "{summary}"
    );
}

/// Is process `pid` still running?
fn process_alive(pid: u32) -> bool {
    let out = std::process::Command::new("tasklist")
        .args(["/fo", "csv", "/nh", "/fi", &format!("PID eq {pid}")])
        .output()
        .expect("tasklist");
    String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
}

/// Polls until `pid` is gone or `secs` have passed; returns the seconds it took, `None` if alive.
fn wait_exit(pid: u32, secs: u64) -> Option<u64> {
    let t0 = std::time::Instant::now();
    while t0.elapsed().as_secs() < secs {
        if !process_alive(pid) {
            return Some(t0.elapsed().as_secs());
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    None
}

/// The Excel tile (2026-10-02 install test): a workbook created through the driver must not keep
/// EXCEL.EXE alive once the user closes Excel — here through the object model from another
/// process, as `tools/harness/office_close.ps1` does — while the driver still holds its sessions.
#[test]
#[ignore = "needs Microsoft Excel"]
fn excel_created_by_the_driver_exits_when_the_user_closes_it() {
    use oa_office::{OfficeDriver, OfficeRequest, OfficeResponse};
    let driver = crate::ComDriver::new(15_000, false);
    let created = driver
        .submit(OfficeRequest::Create {
            kind: oa_core::DocKind::Excel,
            template: None,
            visible: true,
        })
        .blocking_recv()
        .expect("reply")
        .expect("create");
    let OfficeResponse::Created { session, window, .. } = created else {
        panic!("unexpected reply {created:?}");
    };
    let window = window.expect("window of the new workbook");
    let pid = crate::watchdog::pid_of_window(i64::try_from(window.id.0).expect("hwnd")).expect("pid");
    let ask = |req| driver.submit(req).blocking_recv().expect("reply");
    // The session still works with `Application` and `Window` looked up per request: an edit (it
    // selects and scrolls through the window), a read of the selection, and an attach through the
    // window as the panel does when it docks.
    let ops: Vec<oa_office::EditOp> =
        serde_json::from_value(json!([{ "op": "write_range", "top_left": "B2", "values": [["linger"]] }]))
            .expect("ops");
    ask(OfficeRequest::Apply {
        session,
        ops,
        mode: WriteMode::Instant,
        label: "OA test".into(),
        control: RunControl::new(),
        progress: Arc::new(|_| {}),
    })
    .expect("apply");
    let read = ask(OfficeRequest::Read {
        session,
        query: oa_office::ReadQuery::Selection,
    })
    .expect("read selection");
    assert!(format!("{read:?}").contains("linger"), "{read:?}");
    let attached = ask(OfficeRequest::Attach {
        window: oa_core::WindowRef { pid, ..window },
    })
    .expect("attach");
    println!("attached: {attached:?}");
    std::thread::sleep(std::time::Duration::from_secs(2));
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tools/harness/office_close.ps1"
    );
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            script,
            "-App",
            "excel",
            "-Discard",
        ])
        .output()
        .expect("office_close.ps1");
    println!("close: {}", String::from_utf8_lossy(&out.stdout).trim());
    let exited = wait_exit(pid, 30);
    if exited.is_none() {
        // Leave nothing behind for the next test.
        let _ = std::process::Command::new("taskkill")
            .args(["/f", "/pid", &pid.to_string()])
            .output();
    }
    println!("EXCEL.EXE {pid} exited after {exited:?} s");
    drop(driver);
    assert!(
        exited.is_some(),
        "EXCEL.EXE {pid} still running 30 s after the user closed Excel"
    );
}
