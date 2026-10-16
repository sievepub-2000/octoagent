//! Real-Office smoke tests for the COM foundation. Ignored by default; run with
//! `cargo test -p oa-office-com -- --ignored --test-threads=1` on a machine with Office installed.
#![allow(clippy::expect_used, clippy::panic, clippy::print_stdout)] // helpers outside #[test] fns; results are printed for the reader

use std::sync::Arc;

use oa_office::{Progress, RunControl, TypingChunk, TypingProfile, WriteMode};
use serde_json::json;

use crate::dispatch::Arg;
use crate::sta::StaWorker;

pub(crate) fn on_sta<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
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
    let (text, pids) = on_sta(|| {
        // A hidden Word of the test's own, never the user's (it is quit below).
        let app = new_word();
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
        let _ = app.call("Quit", &[]);
        (
            (
                content,
                typed.chars,
                progress_seen.load(std::sync::atomic::Ordering::Relaxed),
            ),
            started_words(),
        )
    });
    assert_words_gone(&pids);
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
        // A hidden Excel of the test's own, never the user's (it is quit below).
        let app = crate::attach::new_instance("Excel.Application").expect("excel");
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
        let _ = app.call("Quit", &[]);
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
        let app = new_word();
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
    let app = new_word();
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
        opened: None,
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
pub(crate) struct HiddenDeck(pub(crate) crate::session::Session);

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
pub(crate) fn hidden_deck(titles: &[&str]) -> HiddenDeck {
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
        opened: None,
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

pub(crate) fn apply_ppt(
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
            opened: None,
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
            opened: None,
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
pub(crate) fn process_alive(pid: u32) -> bool {
    let out = std::process::Command::new("tasklist")
        .args(["/fo", "csv", "/nh", "/fi", &format!("PID eq {pid}")])
        .output()
        .expect("tasklist");
    String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
}

/// Polls until `pid` is gone or `secs` have passed; returns the seconds it took, `None` if alive.
pub(crate) fn wait_exit(pid: u32, secs: u64) -> Option<u64> {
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
///
/// It drives the user's own (foreground, visible) Excel and closes every Excel window through
/// `office_close.ps1`, so it runs only when `OA_TEST_VISIBLE_OFFICE=1` says that is fine; the
/// `--ignored … excel` runs of the hidden-instance tests skip it.
#[test]
#[ignore = "needs Microsoft Excel"]
fn excel_created_by_the_driver_exits_when_the_user_closes_it() {
    use oa_office::{OfficeDriver, OfficeRequest, OfficeResponse};
    if std::env::var("OA_TEST_VISIBLE_OFFICE").as_deref() != Ok("1") {
        println!("skipped: drives the visible Excel of the user; set OA_TEST_VISIBLE_OFFICE=1 to run it");
        return;
    }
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

// ---------------------------------------------------------------------------
// S1: Word long documents, fine formatting, opening RTF / ODT / PDF
// ---------------------------------------------------------------------------

/// A Word session around a document of `app` (the test's own hidden instance).
fn word_session(
    app: crate::dispatch::Dispatch,
    document: crate::dispatch::Dispatch,
    window: crate::dispatch::Dispatch,
    opened: Option<std::rc::Rc<crate::session::Opened>>,
) -> HiddenWord {
    HiddenWord(crate::session::Session {
        id: oa_office::DocSession(1),
        app: oa_core::AppKind::Word,
        kind: oa_core::DocKind::Word,
        application: app,
        document,
        window,
        opened,
    })
}

/// The `WINWORD.EXE` processes running now.
fn winword_pids() -> std::collections::HashSet<u32> {
    let out = std::process::Command::new("tasklist")
        .args(["/fo", "csv", "/nh", "/fi", "IMAGENAME eq WINWORD.EXE"])
        .output()
        .expect("tasklist");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split("\",\"").nth(1)?.parse().ok())
        .collect()
}

thread_local! {
    /// The Word processes this thread's tests started ([`new_word`]).
    static STARTED_WORDS: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A new hidden Word of the test's own; its process is remembered for [`started_words`].
fn new_word() -> crate::dispatch::Dispatch {
    let before = winword_pids();
    let app = crate::attach::new_instance("Word.Application").expect("word");
    let new: Vec<u32> = winword_pids().difference(&before).copied().collect();
    STARTED_WORDS.with(|w| w.borrow_mut().extend(new));
    app
}

/// Wait until every Word this thread started has exited (at most 30 s each). A new instance
/// asked for while the last one is still shutting down can be handed that dying process, whose
/// objects then answer "disconnected".
fn wait_started_words_gone() {
    let started = STARTED_WORDS.with(|w| w.borrow().clone());
    for pid in started {
        let _ = wait_exit(pid, 30);
    }
}

/// The Word processes started on this thread so far (and forgets them).
fn started_words() -> Vec<u32> {
    STARTED_WORDS.with(|w| std::mem::take(&mut *w.borrow_mut()))
}

/// A read through the adapter, as `document.read` does it.
fn word_read(s: &crate::session::Session, query: serde_json::Value) -> serde_json::Value {
    use crate::session::Adapter as _;
    let query: oa_office::ReadQuery = serde_json::from_value(query).expect("query");
    crate::word::WORD.read(s, &query).expect("read").data
}

/// Every paragraph of a `paragraphs` read.
fn word_paragraphs(s: &crate::session::Session) -> Vec<serde_json::Value> {
    word_read(s, json!({ "query": "paragraphs", "from": 1, "to": 1000 }))["paragraphs"]
        .as_array()
        .cloned()
        .expect("paragraphs")
}

/// The number of the first paragraph whose text is `text` (or starts with it).
fn para_no(s: &crate::session::Session, text: &str) -> u64 {
    let all = word_paragraphs(s);
    // A paragraph's text ends with its mark ("\n").
    all.iter()
        .find(|p| p["text"].as_str().map(str::trim) == Some(text))
        .or_else(|| {
            all.iter().find(|p| {
                p["text"]
                    .as_str()
                    .is_some_and(|t| t.trim_start().starts_with(text))
            })
        })
        .and_then(|p| p["index"].as_u64())
        .unwrap_or_else(|| panic!("no paragraph “{text}” in {all:?}"))
}

/// The paragraph item of `text`.
fn para_item(s: &crate::session::Session, text: &str) -> serde_json::Value {
    let n = para_no(s, text);
    word_paragraphs(s)
        .into_iter()
        .find(|p| p["index"].as_u64() == Some(n))
        .expect("item")
}

/// The pieces a thesis-like document is checked on, read the same way before and after the
/// round trip through a file.
fn check_long_document(s: &crate::session::Session, stage: &str) {
    // Numbered chapters: 第1章 / 1.1, generated (not part of the text).
    let intro = para_item(s, "绪论");
    assert_eq!(intro["list"], "第1章", "{stage}: {intro}");
    let background = para_item(s, "研究背景");
    assert_eq!(background["list"], "1.1", "{stage}: {background}");
    assert_eq!(para_item(s, "研究方法")["list"], "第2章", "{stage}");
    // Sections: cover, front matter in roman numbers, body restarting at 1.
    let layout = word_read(s, json!({ "query": "layout" }));
    let sections = layout["sections"].as_array().expect("sections");
    assert_eq!(sections.len(), 3, "{stage}: {layout}");
    assert_eq!(sections[1]["page_number_style"], "roman", "{stage}: {layout}");
    assert_eq!(sections[1]["page_number_start"], 1, "{stage}: {layout}");
    assert_eq!(sections[2]["page_number_style"], "arabic", "{stage}: {layout}");
    assert_eq!(sections[2]["page_number_start"], 1, "{stage}: {layout}");
    let footer = sections[2]["footers"]["primary"].to_string();
    assert!(
        footer.contains("PAGE"),
        "{stage}: the body footer has a page field: {footer}"
    );
    assert_eq!(
        layout["tocs"].as_array().map(Vec::len),
        Some(1),
        "{stage}: {layout}"
    );
    let notes = layout["notes"].as_array().expect("notes");
    assert_eq!(notes.len(), 1, "{stage}: {layout}");
    assert!(
        notes[0]["text"].as_str().unwrap_or("").contains("脚注内容"),
        "{stage}: {layout}"
    );
    let bookmarks = layout["bookmarks"].to_string();
    assert!(
        bookmarks.contains("tab_1"),
        "{stage}: the caption's bookmark: {bookmarks}"
    );
    // The caption and the cross-reference to it.
    let caption = para_item(s, "表 1");
    assert!(
        caption["text"].as_str().unwrap_or("").contains("实验数据"),
        "{stage}: {caption}"
    );
    let reference = word_paragraphs(s)
        .into_iter()
        .find(|p| p["text"].as_str().is_some_and(|t| t.contains("数据见")))
        .expect("the paragraph with the reference");
    assert!(
        reference["text"].as_str().unwrap_or("").contains("表 1"),
        "{stage}: {reference}"
    );
    // Fine formatting: the conclusion one named size up (小四 → 四号), one character red, bold,
    // underlined (the first of "重要" in its paragraph).
    let n = para_no(s, "结论正文");
    let size = word_read(
        s,
        json!({ "query": "format", "target": { "target": "paragraphs", "from": n, "to": n } }),
    );
    let first = &size["runs"][0];
    assert_eq!(first["size"], 14.0, "{stage}: {size}");
    assert_eq!(first["size_name"], "四号", "{stage}: {size}");
    let n = para_no(s, "背景正文");
    let word = word_read(
        s,
        json!({ "query": "format", "target": { "target": "text", "in": { "target": "paragraphs", "from": n, "to": n }, "find": { "text": "重要" }, "chars": { "start": 0, "len": 1 } } }),
    );
    let run = &word["runs"][0];
    assert_eq!(run["text"], "重", "{stage}: one character: {word}");
    assert_eq!(run["color"], "#FF0000", "{stage}: {word}");
    assert_eq!(run["bold"], true, "{stage}: {word}");
    assert_eq!(run["underline"], "single", "{stage}: {word}");
    // The rest of the paragraph kept its own formatting.
    let whole = word_read(
        s,
        json!({ "query": "format", "target": { "target": "paragraphs", "from": n, "to": n } }),
    );
    assert!(
        whole["runs"].as_array().map_or(0, Vec::len) >= 3,
        "{stage}: before, the word and after: {whole}"
    );
    assert_eq!(
        whole["paragraphs"][0]["first_line_indent_chars"], 2.0,
        "{stage}: {whole}"
    );
}

/// The thesis of the S1 plan, built in a hidden Word, saved, exported, closed and checked again
/// in a new hidden Word.
#[test]
#[ignore = "needs Microsoft Word"]
fn word_long_document_end_to_end() {
    let dir = tempfile::tempdir().expect("temp dir");
    let docx = dir.path().join("论文.docx");
    let pdf = dir.path().join("论文.pdf");
    let (docx_s, pdf_s) = (docx.display().to_string(), pdf.display().to_string());
    let pids = on_sta(move || {
        {
            let s = hidden_word_session(&[
                "论文标题",
                "作者：张三",
                "摘要",
                "本文研究一个问题。",
                "绪论",
                "研究背景",
                "背景正文，这是重要的内容，数据见",
                "研究方法",
                "方法正文。",
                "结论",
                "结论正文。",
            ]);
            let p = |t: &str| para_no(&s, t);
            // Styles and numbering.
            apply_ops(&s, json!([
                { "op": "define_style", "name": "Normal", "font": { "east_asian_font": "宋体", "latin_font": "Times New Roman", "size_name": "小四" }, "paragraph": { "line_spacing": 1.5, "first_line_indent_chars": 2 } },
                { "op": "define_style", "name": "Heading 1", "font": { "font": "黑体", "size_name": "三号", "bold": true }, "paragraph": { "alignment": "center", "first_line_indent_chars": 0 } },
                { "op": "define_style", "name": "Heading 2", "font": { "font": "黑体", "size_name": "四号" }, "paragraph": { "first_line_indent_chars": 0 } },
                { "op": "apply_style", "target": { "target": "paragraphs", "from": p("绪论"), "to": p("绪论") }, "style": "Heading 1" },
                { "op": "apply_style", "target": { "target": "paragraphs", "from": p("研究背景"), "to": p("研究背景") }, "style": "Heading 2" },
                { "op": "apply_style", "target": { "target": "paragraphs", "from": p("研究方法"), "to": p("研究方法") }, "style": "Heading 1" },
                { "op": "apply_style", "target": { "target": "paragraphs", "from": p("结论"), "to": p("结论") }, "style": "Heading 1" },
                { "op": "heading_numbering", "preset": "chapter" },
            ]))
            .expect("styles and numbering");
            // Sections: cover | front matter | body.
            apply_ops(&s, json!([
                { "op": "insert_break", "target": { "target": "paragraphs", "from": p("作者：张三"), "to": p("作者：张三") }, "kind": "section" },
                { "op": "insert_break", "target": { "target": "paragraphs", "from": p("本文研究一个问题。"), "to": p("本文研究一个问题。") }, "kind": "section" },
            ]))
            .expect("section breaks");
            let report = apply_ops(&s, json!([
                { "op": "section_setup", "section": 2, "page_number_style": "roman", "page_number_start": 1 },
                { "op": "section_setup", "section": 3, "page_number_style": "arabic", "page_number_start": 1 },
                { "op": "header_footer", "section": 2, "link_to_previous": false, "footer": "{page}" },
                { "op": "header_footer", "section": 3, "link_to_previous": false, "header": "{chapter}", "footer": "第 {page} 页" },
                { "op": "insert_toc", "target": { "target": "paragraphs", "from": p("本文研究一个问题。"), "to": p("本文研究一个问题。") }, "levels": 2, "title": "目录" },
            ]))
            .expect("sections, page numbers, toc");
            println!("sections: {:?}", report.changes);
            // A table with a caption and a cross-reference to it, and a footnote.
            let report = apply_ops(&s, json!([
                { "op": "insert_table", "target": { "target": "paragraphs", "from": p("背景正文"), "to": p("背景正文") }, "at": "after", "rows": [["指标", "数值"], ["A", "1"]] },
            ]))
            .expect("table");
            assert!(!report.changes.is_empty(), "the table is reported: {report:?}");
            let table_para = word_paragraphs(&s)
                .into_iter()
                .find(|p| p["table"] == true)
                .and_then(|p| p["index"].as_u64())
                .expect("a paragraph of the table");
            let report = apply_ops(&s, json!([
                { "op": "insert_caption", "target": { "target": "paragraphs", "from": table_para, "to": table_para }, "label": "表", "text": "实验数据" },
            ]))
            .expect("caption");
            let changes = serde_json::to_string(&report.changes).expect("json");
            assert!(
                changes.contains("tab_1"),
                "the caption names its bookmark: {changes}"
            );
            apply_ops(&s, json!([
                { "op": "insert_cross_reference", "target": { "target": "find", "text": "数据见" }, "at": "end", "bookmark": "tab_1", "show": "text" },
                { "op": "insert_note", "target": { "target": "find", "text": "重要的内容" }, "text": "脚注内容。" },
            ]))
            .expect("cross-reference and footnote");
            // Fine formatting, then the fields.
            let conclusion = p("结论正文");
            let background = p("背景正文");
            apply_ops(&s, json!([
                { "op": "format_text", "target": { "target": "paragraphs", "from": conclusion, "to": conclusion }, "format": { "size_steps": 1 } },
                { "op": "format_text", "target": { "target": "text", "in": { "target": "paragraphs", "from": background, "to": background }, "find": { "text": "重要" }, "chars": { "start": 0, "len": 1 } }, "format": { "color": "red", "bold": true, "underline": true } },
                { "op": "update_fields" },
            ]))
            .expect("fine formatting");
            for p in word_paragraphs(&s) {
                println!("{p}");
            }
            check_long_document(&s, "built");
            let saved = crate::save::word(&s, &oa_office::SaveTarget::SaveAs { path: docx_s.clone() })
                .expect("save docx");
            println!("save: {saved:?}");
            crate::save::word(&s, &oa_office::SaveTarget::ExportPdf { path: pdf_s.clone() })
                .expect("export pdf");
            // `s` drops here: the document is closed and the instance quits.
        }
        wait_started_words_gone();
        {
            use crate::session::Adapter as _;
            let app = new_word();
            let (document, window) = crate::word::WORD
                .open_file(&app, &docx_s, false, false)
                .expect("reopen");
            let s = word_session(app, document, window, None);
            check_long_document(&s, "reopened");
        }
        started_words()
    });
    assert!(docx.is_file(), "the .docx was written");
    let head = std::fs::read(&pdf).expect("pdf");
    assert!(head.starts_with(b"%PDF"), "the PDF was exported");
    assert_words_gone(&pids);
}

/// The Word defects of the S1 plan (word.json), each in a hidden Word.
#[test]
#[ignore = "needs Microsoft Word"]
fn word_defects_of_the_old_ops_are_fixed() {
    let pids = on_sta(|| {
        {
            let s = hidden_word_session(&["P1", "P2", "P3"]);
            // (a) "at the end of paragraph 2" stays in paragraph 2.
            apply_ops(&s, json!([{ "op": "write_text", "target": { "target": "paragraphs", "from": 2, "to": 2 }, "at": "end", "text": "X" }]))
                .expect("append");
            assert_eq!(paragraph_texts(&s), ["P1", "P2X", "P3"]);
            // (b) asking for numbering twice keeps it.
            for _ in 0..2 {
                apply_ops(&s, json!([{ "op": "list_format", "target": { "target": "paragraphs", "from": 1, "to": 1 }, "numbered": true }]))
                    .expect("numbered");
            }
            let list = para_item(&s, "P1");
            assert!(list["list"].as_str().is_some_and(|l| !l.is_empty()), "{list}");
            // (c) indent in characters on mixed sizes (五号 and 小四).
            apply_ops(&s, json!([
                { "op": "format_text", "target": { "target": "text", "in": { "target": "paragraphs", "from": 3, "to": 3 }, "chars": { "start": 0, "len": 1 } }, "format": { "size_name": "五号" } },
                { "op": "format_paragraph", "target": { "target": "paragraphs", "from": 2, "to": 3 }, "format": { "first_line_indent_chars": 2 } },
            ]))
            .expect("indent");
            let f = word_read(
                &s,
                json!({ "query": "format", "target": { "target": "paragraphs", "from": 3, "to": 3 } }),
            );
            assert_eq!(f["paragraphs"][0]["first_line_indent_chars"], 2.0, "{f}");
            assert_eq!(f["runs"][0]["size"], 10.5, "{f}");
            // (d) a paragraph past the end is refused and nothing changes.
            let before = paragraph_texts(&s);
            let e = apply_ops(
                &s,
                json!([{ "op": "delete", "target": { "target": "paragraphs", "from": 50, "to": 50 } }]),
            )
            .expect_err("past the end");
            assert!(e.to_string().contains("3 paragraphs"), "{e}");
            assert_eq!(paragraph_texts(&s), before);
            // (f) a table without a style has lines, whatever the language of Word.
            apply_ops(&s, json!([{ "op": "insert_table", "target": { "target": "paragraphs", "from": 3, "to": 3 }, "at": "after", "rows": [["a", "b"], ["1", "2"]] }]))
                .expect("table");
            let table =
                crate::word_layout::item(&s.document.obj("Tables").expect("tables"), 1).expect("table 1");
            let inside = table
                .obj("Borders")
                .and_then(|b| b.int("InsideLineStyle"))
                .expect("borders");
            assert_ne!(inside, 0, "the table has inside lines");
            // The table did not take a neighbour's style, and no empty paragraph was left behind.
            let cell = para_item(&s, "a");
            assert_eq!(cell["table"], true, "{cell}");
            assert!(cell.get("list").is_none(), "{cell}");
        }
        started_words()
    });
    assert_words_gone(&pids);
}

/// Every Word the test started has exited within 30 s.
fn assert_words_gone(pids: &[u32]) {
    for pid in pids {
        let exited = wait_exit(*pid, 30);
        if exited.is_none() {
            let _ = std::process::Command::new("taskkill")
                .args(["/f", "/pid", &pid.to_string()])
                .output();
        }
        assert!(
            exited.is_some(),
            "WINWORD.EXE {pid} still running 30 s after the test quit it"
        );
    }
}

/// `document.open` on RTF, ODT and PDF: open in a hidden Word, change one word, save in place,
/// close, reopen in a new hidden Word: the change is there and the file kept its format; the PDF
/// was backed up before it was written again.
#[test]
#[ignore = "needs Microsoft Word"]
fn word_opens_rtf_odt_and_pdf_and_saves_them_in_their_format() {
    let dir = tempfile::tempdir().expect("temp dir");
    let base = dir.path().to_path_buf();
    let folder = base.clone();
    let pids = on_sta(move || {
        use crate::session::Adapter as _;
        // The fixtures, made by Word itself.
        {
            let s = hidden_word_session(&["开放格式测试", "第二段有一个关键词。"]);
            for (ext, format) in [("rtf", 6), ("odt", 23)] {
                let path = folder.join(format!("样例.{ext}")).display().to_string();
                s.document
                    .call("SaveAs2", &[Arg::Str(&path), Arg::I32(format)])
                    .expect("fixture");
            }
            let pdf = folder.join("样例.pdf").display().to_string();
            s.document
                .call("ExportAsFixedFormat", &[Arg::Str(&pdf), Arg::I32(17)])
                .expect("pdf fixture");
            println!("STEP fixtures made");
        }
        for ext in ["rtf", "odt", "pdf"] {
            let path = folder.join(format!("样例.{ext}"));
            let path_s = path.display().to_string();
            {
                wait_started_words_gone();
                let app = new_word();
                let (document, window) = crate::word::WORD
                    .open_file(&app, &path_s, false, false)
                    .unwrap_or_else(|e| panic!("open {ext}: {e}"));
                let opened = std::rc::Rc::new(crate::session::Opened {
                    path: path.clone(),
                    from_pdf: ext == "pdf",
                    backup: std::cell::RefCell::new(None),
                });
                println!("STEP {ext}: opened");
                let s = word_session(app, document, window, Some(opened));
                // A PDF comes back reflowed (its two lines may become one paragraph): the edit
                // finds its words instead of counting paragraphs.
                apply_ops(&s, json!([
                    { "op": "format_text", "target": { "target": "text", "in": { "target": "document" }, "find": { "text": "关键词" } }, "format": { "bold": true, "color": "#C00000" } },
                    { "op": "write_text", "target": { "target": "find", "text": "关键词" }, "at": "end", "text": "已修改" },
                ]))
                .unwrap_or_else(|e| panic!("edit {ext}: {e}"));
                println!("STEP {ext}: edited");
                let report = crate::save::word(&s, &oa_office::SaveTarget::Save)
                    .unwrap_or_else(|e| panic!("save {ext}: {e}"));
                println!("STEP {ext}: saved {report:?}");
                if ext == "pdf" {
                    let backup = report.backup.clone().expect("the PDF was backed up");
                    assert!(std::path::Path::new(&backup).is_file(), "{backup}");
                    assert!(
                        report.warnings.iter().any(|w| w == oa_office::FROM_PDF_WARNING),
                        "{report:?}"
                    );
                }
            }
            {
                wait_started_words_gone();
                let app = new_word();
                let (document, window) = crate::word::WORD
                    .open_file(&app, &path_s, true, false)
                    .unwrap_or_else(|e| panic!("reopen {ext}: {e}"));
                println!("STEP {ext}: reopened");
                let s = word_session(app, document, window, None);
                let all = word_paragraphs(&s);
                assert!(
                    all.iter()
                        .any(|p| p["text"].as_str().is_some_and(|t| t.contains("关键词已修改"))),
                    "{ext}: the edit survived: {all:?}"
                );
                if ext != "pdf" {
                    // PDF reflow does not promise run formatting; RTF and ODT keep it.
                    let f = word_read(
                        &s,
                        json!({ "query": "format", "target": { "target": "text", "in": { "target": "document" }, "find": { "text": "关键词" } } }),
                    );
                    assert_eq!(f["runs"][0]["bold"], true, "{ext}: {f}");
                    assert_eq!(f["runs"][0]["color"], "#C00000", "{ext}: {f}");
                }
            }
        }
        started_words()
    });
    let bytes = |ext: &str| std::fs::read(base.join(format!("样例.{ext}"))).expect("file");
    assert!(bytes("rtf").starts_with(b"{\\rtf"), "RTF stays RTF");
    let odt = bytes("odt");
    assert!(odt.starts_with(b"PK"), "ODT is a zip");
    assert!(
        odt.windows(39)
            .any(|w| w == b"application/vnd.oasis.opendocument.text"),
        "ODT keeps its mimetype"
    );
    assert!(bytes("pdf").starts_with(b"%PDF"), "PDF stays PDF");
    let backups: Vec<_> = std::fs::read_dir(&base)
        .expect("dir")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".pdf") && n != "样例.pdf")
        .collect();
    assert_eq!(backups.len(), 1, "one backup of the PDF: {backups:?}");
    assert_words_gone(&pids);
}

// ---------------------------------------------------------------------------
// S1 independent verification: every step goes through the driver's requests (Create, Open,
// Apply, Read, Invoke, Describe, Save, Close) in background mode, so only hidden private Word
// instances of the test's own are used. Raw object-model values are compared with the type
// library's constants, not with the driver's own tables.
// ---------------------------------------------------------------------------

/// A background driver that quits its hidden instances when dropped (also when a check panics).
pub(crate) struct BgDriver(pub(crate) crate::ComDriver);

impl Drop for BgDriver {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

pub(crate) fn bg_ask(
    d: &crate::ComDriver,
    req: oa_office::OfficeRequest,
) -> Result<oa_office::OfficeResponse, oa_office::OfficeError> {
    use oa_office::OfficeDriver as _;
    d.submit(req).blocking_recv().expect("reply")
}

/// One batch; a schema refusal (deserialising the ops) and a driver refusal both come back as text.
pub(crate) fn bg_apply(
    d: &crate::ComDriver,
    session: oa_office::DocSession,
    ops: serde_json::Value,
) -> Result<oa_office::EditReport, String> {
    let ops: Vec<oa_office::EditOp> =
        serde_json::from_value(ops).map_err(|e| format!("schema refused: {e}"))?;
    match bg_ask(
        d,
        oa_office::OfficeRequest::Apply {
            session,
            ops,
            mode: WriteMode::Instant,
            label: "OA verify".into(),
            control: RunControl::new(),
            progress: Arc::new(|_| {}),
        },
    ) {
        Ok(oa_office::OfficeResponse::Applied(r)) => Ok(r),
        Ok(other) => Err(format!("unexpected reply {other:?}")),
        Err(e) => Err(e.to_string()),
    }
}

pub(crate) fn bg_read(
    d: &crate::ComDriver,
    session: oa_office::DocSession,
    query: serde_json::Value,
) -> serde_json::Value {
    let query: oa_office::ReadQuery = serde_json::from_value(query).expect("query");
    match bg_ask(d, oa_office::OfficeRequest::Read { session, query }) {
        Ok(oa_office::OfficeResponse::Read(r)) => r.data,
        other => json!({ "error": format!("{other:?}") }),
    }
}

pub(crate) fn bg_om(
    d: &crate::ComDriver,
    session: oa_office::DocSession,
    kind: oa_office::OmCallKind,
    path: &str,
    member: &str,
    args: Vec<serde_json::Value>,
) -> serde_json::Value {
    let call = oa_office::OmCall {
        path: path.into(),
        member: member.into(),
        kind,
        args,
    };
    match bg_ask(d, oa_office::OfficeRequest::Invoke { session, call }) {
        Ok(oa_office::OfficeResponse::Invoked(v)) => v,
        other => json!({ "error": format!("{other:?}") }),
    }
}

pub(crate) fn bg_get(
    d: &crate::ComDriver,
    s: oa_office::DocSession,
    path: &str,
    member: &str,
) -> serde_json::Value {
    bg_om(d, s, oa_office::OmCallKind::Get, path, member, Vec::new())
}

/// The members of a type-library enumeration with their values.
pub(crate) fn bg_enum(d: &crate::ComDriver, s: oa_office::DocSession, name: &str) -> Vec<(String, i64)> {
    match bg_ask(
        d,
        oa_office::OfficeRequest::Describe {
            session: s,
            type_name: format!("enum:{name}"),
        },
    ) {
        Ok(oa_office::OfficeResponse::Described(doc)) => doc
            .members
            .iter()
            .filter_map(|m| Some((m.name.clone(), m.returns.trim().parse::<i64>().ok()?)))
            .collect(),
        other => panic!("describe {name}: {other:?}"),
    }
}

pub(crate) fn enum_of(members: &[(String, i64)], name: &str) -> Option<i64> {
    members.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
}

pub(crate) fn num(v: &serde_json::Value) -> f64 {
    v.as_f64()
        .or_else(|| v.as_bool().map(|b| if b { -1.0 } else { 0.0 }))
        .unwrap_or(f64::NAN)
}

/// The runs of a format read that hold text (the paragraph mark's own run left out).
fn text_runs(v: &serde_json::Value) -> Vec<serde_json::Value> {
    v["runs"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r["text"].as_str().is_some_and(|t| !t.trim().is_empty()))
        .collect()
}

fn run_with<'a>(runs: &'a [serde_json::Value], text: &str) -> Option<&'a serde_json::Value> {
    runs.iter()
        .find(|r| r["text"].as_str().is_some_and(|t| t.contains(text)))
}

fn bg_texts(d: &crate::ComDriver, s: oa_office::DocSession) -> Vec<String> {
    bg_read(d, s, json!({ "query": "paragraphs", "from": 1, "to": 1000 }))["paragraphs"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|p| p["text"].as_str().unwrap_or("").trim_end().to_owned())
        .collect()
}

fn bg_para_no(d: &crate::ComDriver, s: oa_office::DocSession, text: &str) -> u64 {
    bg_read(d, s, json!({ "query": "paragraphs", "from": 1, "to": 1000 }))["paragraphs"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .find(|p| p["text"].as_str().is_some_and(|t| t.trim() == text))
        .and_then(|p| p["index"].as_u64())
        .unwrap_or_else(|| panic!("no paragraph “{text}”"))
}

/// Independent real-Word check of stage S1 (verification task of 2026-10-09): fine formatting,
/// refusals, live enum values, long-document layout, RTF/ODT/PDF and a .docx round trip.
#[test]
#[ignore = "needs Microsoft Word"]
#[allow(clippy::too_many_lines, clippy::float_cmp)]
fn word_s1_independent_verification() {
    use oa_office::{DocSession, OfficeRequest as Rq, OfficeResponse as Rs, SaveTarget};
    let dir = tempfile::tempdir().expect("temp dir");
    let before = winword_pids();
    let mut started: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut fails: Vec<String> = Vec::new();
    macro_rules! check {
        ($cond:expr, $($arg:tt)*) => {{
            let m = format!($($arg)*);
            if $cond {
                println!("ok   {m}");
            } else {
                println!("FAIL {m}");
                fails.push(m);
            }
        }};
    }
    let create = |d: &crate::ComDriver| -> DocSession {
        match bg_ask(
            d,
            Rq::Create {
                kind: oa_core::DocKind::Word,
                template: None,
                visible: false,
            },
        ) {
            Ok(Rs::Created { session, .. }) => session,
            other => panic!("create: {other:?}"),
        }
    };
    let call =
        |d: &crate::ComDriver, s: DocSession, path: &str, member: &str, args: Vec<serde_json::Value>| {
            bg_om(d, s, oa_office::OmCallKind::Call, path, member, args)
        };
    let in_para = |p: u32, rest: serde_json::Value| {
        let mut t = json!({ "target": "text", "in": { "target": "paragraphs", "from": p, "to": p } });
        for (k, v) in rest.as_object().cloned().unwrap_or_default() {
            t[k] = v;
        }
        t
    };

    let d = BgDriver(crate::ComDriver::background(30_000));
    let a = create(&d.0);
    started.extend(winword_pids().difference(&before).copied());
    println!("started WINWORD.EXE: {started:?}");
    let filled = call(
        &d.0,
        a,
        "Content",
        "InsertAfter",
        vec![json!(
            "S1 核验文档\r五号文字小四文字\r这是一个重要的句子。\rapple pie, an Apple tart and apple juice.\r表情😀测试文字"
        )],
    );
    println!("fill: {filled}");
    println!("paragraphs: {:?}", bg_texts(&d.0, a));
    let underline = bg_enum(&d.0, a, "WdUnderline");
    let colors = bg_enum(&d.0, a, "WdColorIndex");
    let papers = bg_enum(&d.0, a, "WdPaperSize");
    let aligns = bg_enum(&d.0, a, "WdParagraphAlignment");
    let page_styles = bg_enum(&d.0, a, "WdPageNumberStyle");

    // ---- (a) 把第2段增大一号 on mixed 10.5 / 12 pt runs.
    let setup = bg_apply(
        &d.0,
        a,
        json!([
            { "op": "format_text", "target": in_para(2, json!({ "chars": { "start": 0, "len": 4 } })), "format": { "size_name": "五号" } },
            { "op": "format_text", "target": in_para(2, json!({ "chars": { "start": 4, "len": 4 } })), "format": { "size_name": "小四" } },
        ]),
    );
    check!(setup.is_ok(), "(a) setup of mixed sizes: {setup:?}");
    let f = bg_read(
        &d.0,
        a,
        json!({ "query": "format", "target": { "target": "paragraphs", "from": 2, "to": 2 } }),
    );
    println!("(a) before: {f}");
    let r = bg_apply(
        &d.0,
        a,
        json!([{ "op": "format_text", "target": { "target": "paragraphs", "from": 2, "to": 2 }, "format": { "size_steps": 1 } }]),
    );
    check!(r.is_ok(), "(a) size_steps +1 applied: {r:?}");
    let f = bg_read(
        &d.0,
        a,
        json!({ "query": "format", "target": { "target": "paragraphs", "from": 2, "to": 2 } }),
    );
    println!("(a) after: {f}");
    let runs = text_runs(&f);
    let five = run_with(&runs, "五号文字").cloned().unwrap_or_default();
    let four = run_with(&runs, "小四文字").cloned().unwrap_or_default();
    check!(
        five["size"] == 12.0 && five["size_name"] == "小四",
        "(a) 10.5 pt run → 12 pt 小四: {five}"
    );
    check!(
        four["size"] == 14.0 && four["size_name"] == "四号",
        "(a) 12 pt run → 14 pt 四号: {four}"
    );
    let raw1 = num(&bg_get(&d.0, a, "Paragraphs(2).Range.Characters(1).Font", "Size"));
    let raw5 = num(&bg_get(&d.0, a, "Paragraphs(2).Range.Characters(5).Font", "Size"));
    check!(
        raw1 == 12.0 && raw5 == 14.0,
        "(a) raw Font.Size 12 / 14: {raw1} / {raw5}"
    );

    // ---- (b) one character red + bold + double underline.
    let r = bg_apply(
        &d.0,
        a,
        json!([{ "op": "format_text", "target": in_para(3, json!({ "find": { "text": "重要" }, "chars": { "start": 1, "len": 1 } })), "format": { "color": "red", "bold": true, "underline": "double" } }]),
    );
    check!(r.is_ok(), "(b) applied: {r:?}");
    let f = bg_read(
        &d.0,
        a,
        json!({ "query": "format", "target": { "target": "paragraphs", "from": 3, "to": 3 } }),
    );
    println!("(b) {f}");
    let runs = text_runs(&f);
    let yao = runs
        .iter()
        .find(|r| r["text"] == "要")
        .cloned()
        .unwrap_or_default();
    check!(
        yao["bold"] == true && yao["color"] == "#FF0000" && yao["underline"] == "double",
        "(b) the run “要” alone is red, bold, double: {yao}"
    );
    check!(
        runs.iter()
            .filter(|r| r["text"] != "要")
            .all(|r| r.get("bold").is_none() && r.get("underline").is_none()),
        "(b) the other runs are untouched: {runs:?}"
    );
    let ul = num(&bg_get(
        &d.0,
        a,
        "Paragraphs(3).Range.Characters(6).Font",
        "Underline",
    ));
    let col = num(&bg_get(
        &d.0,
        a,
        "Paragraphs(3).Range.Characters(6).Font",
        "Color",
    ));
    let bold5 = num(&bg_get(&d.0, a, "Paragraphs(3).Range.Characters(5).Font", "Bold"));
    let ul7 = num(&bg_get(
        &d.0,
        a,
        "Paragraphs(3).Range.Characters(7).Font",
        "Underline",
    ));
    check!(
        Some(ul as i64) == enum_of(&underline, "wdUnderlineDouble")
            && col == 255.0
            && bold5 == 0.0
            && ul7 == 0.0,
        "(b) raw: Underline {ul} (wdUnderlineDouble = {:?}), Color {col} (255), 重 Bold {bold5}, 的 Underline {ul7}",
        enum_of(&underline, "wdUnderlineDouble")
    );

    // ---- (c) every occurrence of a word highlighted.
    let r = bg_apply(
        &d.0,
        a,
        json!([{ "op": "format_text", "target": in_para(4, json!({ "find": { "text": "apple", "all": true } })), "format": { "highlight": "yellow" } }]),
    );
    check!(
        r.is_ok(),
        "(c) applied: {:?}",
        r.as_ref().map(|r| (&r.summary, &r.affected, &r.changes))
    );
    let f = bg_read(
        &d.0,
        a,
        json!({ "query": "format", "target": { "target": "paragraphs", "from": 4, "to": 4 } }),
    );
    println!("(c) {f}");
    let lit: Vec<String> = text_runs(&f)
        .iter()
        .filter(|r| r["highlight"] == "yellow")
        .map(|r| r["text"].as_str().unwrap_or("").to_owned())
        .collect();
    check!(
        lit == ["apple", "Apple", "apple"],
        "(c) three highlighted words (as read): {lit:?}"
    );
    // The raw highlight of every character, to tell an edit defect from a read defect.
    let text4 = "apple pie, an Apple tart and apple juice.";
    let raw_lit: String = text4
        .chars()
        .enumerate()
        .map(|(i, ch)| {
            let h = num(&bg_get(
                &d.0,
                a,
                &format!("Paragraphs(4).Range.Characters({})", i + 1),
                "HighlightColorIndex",
            ));
            if h == 7.0 { ch } else { '.' }
        })
        .collect();
    let want_lit = format!(
        "apple{}Apple{}apple{}",
        ".".repeat(9),
        ".".repeat(10),
        ".".repeat(7)
    );
    check!(
        raw_lit == want_lit,
        "(c) raw highlighted characters: {raw_lit} (want {want_lit})"
    );
    let h1 = num(&bg_get(
        &d.0,
        a,
        "Paragraphs(4).Range.Characters(1)",
        "HighlightColorIndex",
    ));
    let h6 = num(&bg_get(
        &d.0,
        a,
        "Paragraphs(4).Range.Characters(6)",
        "HighlightColorIndex",
    ));
    check!(
        Some(h1 as i64) == enum_of(&colors, "wdYellow") && h6 == 0.0,
        "(c) raw HighlightColorIndex a={h1} (wdYellow {:?}), space after pie={h6}",
        enum_of(&colors, "wdYellow")
    );

    // ---- (d) a chars span crossing an emoji (surrogate pair).
    let r = bg_apply(
        &d.0,
        a,
        json!([{ "op": "format_text", "target": in_para(5, json!({ "chars": { "start": 1, "len": 3 } })), "format": { "bold": true } }]),
    );
    check!(r.is_ok(), "(d) applied: {r:?}");
    let f = bg_read(
        &d.0,
        a,
        json!({ "query": "format", "target": { "target": "paragraphs", "from": 5, "to": 5 } }),
    );
    println!("(d) {f}");
    let bold: Vec<String> = text_runs(&f)
        .iter()
        .filter(|r| r["bold"] == true)
        .map(|r| r["text"].as_str().unwrap_or("").to_owned())
        .collect();
    // The emoji is its own run (Word gives it Segoe UI Emoji); together the bold runs are the span.
    check!(bold.concat() == "情😀测", "(d) bold exactly 情😀测: {bold:?}");
    let count5 = num(&bg_get(&d.0, a, "Paragraphs(5).Range.Characters", "Count")) as i64;
    let chars5: Vec<(String, bool)> = (1..=count5)
        .map(|c| {
            let p = format!("Paragraphs(5).Range.Characters({c})");
            (
                bg_get(&d.0, a, &p, "Text").as_str().unwrap_or("").to_owned(),
                num(&bg_get(&d.0, a, &format!("{p}.Font"), "Bold")) != 0.0,
            )
        })
        .collect();
    let raw_bold: String = chars5
        .iter()
        .filter(|(_, b)| *b)
        .map(|(t, _)| t.as_str())
        .collect();
    check!(
        raw_bold == "情😀测",
        "(d) raw bold characters: {raw_bold:?} of {chars5:?}"
    );
    let f = bg_read(
        &d.0,
        a,
        json!({ "query": "format", "target": in_para(5, json!({ "chars": { "start": 2, "len": 1 } })) }),
    );
    let one = text_runs(&f)
        .first()
        .map(|r| r["text"].clone())
        .unwrap_or_default();
    check!(one == "😀", "(d) chars 2+1 reads the emoji whole: {one} / {f}");
    let r = bg_apply(
        &d.0,
        a,
        json!([{ "op": "format_text", "target": in_para(5, json!({ "chars": { "start": 6, "len": 3 } })), "format": { "bold": true } }]),
    );
    check!(
        r.is_err(),
        "(d) chars past the paragraph's 7 characters refused: {r:?}"
    );

    // ---- (e) refusals naming the bound or the allowed values; nothing changes.
    let texts = bg_texts(&d.0, a);
    let e1 = bg_apply(
        &d.0,
        a,
        json!([{ "op": "delete", "target": { "target": "paragraphs", "from": 99, "to": 99 } }]),
    );
    println!("(e) paragraph 99: {e1:?}");
    check!(
        e1.as_ref()
            .is_err_and(|e| e.contains('5') && e.contains("paragraph")),
        "(e) paragraph 99 of 5 names 5: {e1:?}"
    );
    let e2 = bg_apply(
        &d.0,
        a,
        json!([{ "op": "format_text", "target": in_para(3, json!({ "find": { "text": "重要", "occurrence": 3 } })), "format": { "bold": true } }]),
    );
    println!("(e) occurrence 3 of 1 (text target): {e2:?}");
    check!(
        e2.as_ref().is_err_and(|e| e.contains('1')),
        "(e) occurrence 3 of 1 names the count: {e2:?}"
    );
    let e2b = bg_apply(
        &d.0,
        a,
        json!([{ "op": "format_text", "target": { "target": "find", "text": "重要", "occurrence": 3 }, "format": { "bold": true } }]),
    );
    println!("(e) occurrence 3 of 1 (find target): {e2b:?}");
    check!(
        e2b.as_ref().is_err_and(|e| e.contains('1')),
        "(e) find target occurrence 3 of 1 names the count: {e2b:?}"
    );
    let e3 = bg_apply(
        &d.0,
        a,
        json!([{ "op": "format_text", "target": in_para(3, json!({})), "format": { "size_name": "十号" } }]),
    );
    println!("(e) 十号: {e3:?}");
    check!(
        e3.as_ref()
            .is_err_and(|e| e.contains("小四") && e.contains("五号") && e.contains("八号")),
        "(e) 十号 refused listing the names: {e3:?}"
    );
    let e4 = bg_apply(
        &d.0,
        a,
        json!([{ "op": "format_paragraph", "target": { "target": "paragraphs", "from": 1, "to": 1 }, "format": { "alignment": "middle" } }]),
    );
    println!("(e) alignment middle: {e4:?}");
    check!(
        e4.as_ref()
            .is_err_and(|e| e.contains("distribute") && e.contains("justify")),
        "(e) unknown alignment refused listing the values: {e4:?}"
    );
    check!(
        bg_texts(&d.0, a) == texts,
        "(e) the document is unchanged after the refusals"
    );

    // ---- (f2) values S0 could not check live.
    for (paper, constant, want) in [
        ("a5", "wdPaperA5", 9),
        ("b5", "wdPaperB5", 11),
        ("a4", "wdPaperA4", 7),
    ] {
        let r = bg_apply(&d.0, a, json!([{ "op": "page_setup", "paper": paper }]));
        let size = num(&bg_get(&d.0, a, "PageSetup", "PaperSize"));
        let (w, h) = (
            num(&bg_get(&d.0, a, "PageSetup", "PageWidth")),
            num(&bg_get(&d.0, a, "PageSetup", "PageHeight")),
        );
        check!(
            r.is_ok() && size as i64 == want && enum_of(&papers, constant) == Some(want),
            "(f2) paper {paper}: PaperSize {size}, {constant} = {:?}, page {w} x {h} pt ({:.1} x {:.1} mm); {r:?}",
            enum_of(&papers, constant),
            w / 72.0 * 25.4,
            h / 72.0 * 25.4
        );
    }
    let r = bg_apply(
        &d.0,
        a,
        json!([{ "op": "format_paragraph", "target": { "target": "paragraphs", "from": 1, "to": 1 }, "format": { "alignment": "分散对齐" } }]),
    );
    let al = num(&bg_get(&d.0, a, "Paragraphs(1)", "Alignment"));
    let read_al = bg_read(
        &d.0,
        a,
        json!({ "query": "format", "target": { "target": "paragraphs", "from": 1, "to": 1 } }),
    )["paragraphs"][0]["alignment"]
        .clone();
    check!(
        r.is_ok()
            && al == 4.0
            && enum_of(&aligns, "wdAlignParagraphDistribute") == Some(4)
            && read_al == "distribute",
        "(f2) distribute: raw Alignment {al}, wdAlignParagraphDistribute = {:?}, read {read_al}; {r:?}",
        enum_of(&aligns, "wdAlignParagraphDistribute")
    );
    for (name, constant, want) in [
        ("dark_blue", "wdDarkBlue", 9),
        ("teal", "wdTeal", 10),
        ("dark_green", "wdGreen", 11),
        ("violet", "wdViolet", 12),
        ("dark_red", "wdDarkRed", 13),
        ("dark_yellow", "wdDarkYellow", 14),
        ("gray50", "wdGray50", 15),
        ("gray25", "wdGray25", 16),
    ] {
        let r = bg_apply(
            &d.0,
            a,
            json!([{ "op": "format_text", "target": in_para(1, json!({ "chars": { "start": 0, "len": 1 } })), "format": { "highlight": name } }]),
        );
        let raw = num(&bg_get(
            &d.0,
            a,
            "Paragraphs(1).Range.Characters(1)",
            "HighlightColorIndex",
        ));
        let back = bg_read(
            &d.0,
            a,
            json!({ "query": "format", "target": in_para(1, json!({ "chars": { "start": 0, "len": 1 } })) }),
        )["runs"][0]["highlight"]
            .clone();
        check!(
            r.is_ok() && raw as i64 == want && enum_of(&colors, constant) == Some(want) && back == name,
            "(f2) highlight {name}: raw {raw}, {constant} = {:?}, read back {back}; {:?}",
            enum_of(&colors, constant),
            r.as_ref().err()
        );
    }
    for (size, ok) in [
        (13.5_f64, true),
        (1638.0, true),
        (10.3, false),
        (1639.0, false),
        (0.5, false),
        (10.25, false),
    ] {
        let r = bg_apply(
            &d.0,
            a,
            json!([{ "op": "format_text", "target": in_para(1, json!({ "chars": { "start": 1, "len": 1 } })), "format": { "size": size } }]),
        );
        let raw = num(&bg_get(&d.0, a, "Paragraphs(1).Range.Characters(2).Font", "Size"));
        if ok {
            check!(
                r.is_ok() && raw == size,
                "(f2) size {size} accepted, raw {raw}: {r:?}"
            );
        } else {
            check!(
                r.is_err(),
                "(f2) size {size} refused (not clamped; raw now {raw}): {r:?}"
            );
        }
    }
    let raw_before = num(&bg_get(&d.0, a, "Paragraphs(1).Range.Characters(4).Font", "Size"));
    let r = bg_apply(
        &d.0,
        a,
        json!([{ "op": "format_text", "target": in_para(1, json!({ "chars": { "start": 3, "len": 1 } })), "format": { "size_delta": 0.3 } }]),
    );
    let raw_after = num(&bg_get(&d.0, a, "Paragraphs(1).Range.Characters(4).Font", "Size"));
    check!(
        r.is_err() || (raw_after - (raw_before + 0.3)).abs() < 1e-6,
        "(f2) size_delta 0.3 on {raw_before} pt (off the 0.5 grid) refused or exact; raw after {raw_after}: {r:?}"
    );
    let r = bg_apply(
        &d.0,
        a,
        json!([{ "op": "format_text", "target": in_para(1, json!({ "chars": { "start": 1, "len": 1 } })), "format": { "size": 12 } }]),
    );
    check!(r.is_ok(), "(f2) size back to 12: {r:?}");

    // ---- (f) heading numbering, TOC, roman then arabic page numbers.
    let b = create(&d.0);
    call(
        &d.0,
        b,
        "Content",
        "InsertAfter",
        vec![json!(
            "封面标题\r摘要\r摘要正文。\r引言\r研究背景\r引言正文。\r方法\r方法正文。"
        )],
    );
    let r = bg_apply(
        &d.0,
        b,
        json!([
            { "op": "apply_style", "target": { "target": "paragraphs", "from": 4, "to": 4 }, "style": "Heading 1" },
            { "op": "apply_style", "target": { "target": "paragraphs", "from": 5, "to": 5 }, "style": "Heading 2" },
            { "op": "apply_style", "target": { "target": "paragraphs", "from": 7, "to": 7 }, "style": "Heading 1" },
            { "op": "heading_numbering", "preset": "chapter" },
        ]),
    );
    check!(r.is_ok(), "(f) headings and numbering: {r:?}");
    let r = bg_apply(
        &d.0,
        b,
        json!([
            { "op": "insert_break", "target": { "target": "paragraphs", "from": 1, "to": 1 }, "kind": "section" },
            { "op": "insert_break", "target": { "target": "paragraphs", "from": 3, "to": 3 }, "kind": "section" },
        ]),
    );
    check!(r.is_ok(), "(f) two section breaks: {r:?}");
    let abs = bg_para_no(&d.0, b, "摘要");
    let r = bg_apply(
        &d.0,
        b,
        json!([
            { "op": "section_setup", "section": 2, "page_number_style": "roman", "page_number_start": 1 },
            { "op": "section_setup", "section": 3, "page_number_style": "arabic", "page_number_start": 1 },
            { "op": "header_footer", "section": 2, "link_to_previous": false, "footer": "{page}" },
            { "op": "header_footer", "section": 3, "link_to_previous": false, "footer": "第 {page} 页" },
            { "op": "insert_toc", "target": { "target": "paragraphs", "from": abs, "to": abs }, "levels": 2, "title": "目录" },
            { "op": "update_fields" },
        ]),
    );
    check!(
        r.is_ok(),
        "(f) sections, footers, toc: {:?}",
        r.as_ref().map(|r| &r.changes)
    );
    let texts_b = bg_texts(&d.0, b);
    println!("(f) paragraphs: {texts_b:?}");
    let sections = num(&bg_get(&d.0, b, "Sections", "Count"));
    check!(sections == 3.0, "(f) 3 sections: {sections}");
    for (sec, style, constant) in [
        (2, "roman", "wdPageNumberStyleLowercaseRoman"),
        (3, "arabic", "wdPageNumberStyleArabic"),
    ] {
        let path = format!("Sections({sec}).Footers(1).PageNumbers");
        let ns = num(&bg_get(&d.0, b, &path, "NumberStyle"));
        let restart = num(&bg_get(&d.0, b, &path, "RestartNumberingAtSection"));
        let start = num(&bg_get(&d.0, b, &path, "StartingNumber"));
        check!(
            Some(ns as i64) == enum_of(&page_styles, constant) && restart != 0.0 && start == 1.0,
            "(f) section {sec} {style}: NumberStyle {ns} ({constant} = {:?}), restart {restart}, start {start}",
            enum_of(&page_styles, constant)
        );
    }
    let footer2 = bg_get(&d.0, b, "Sections(2).Footers(1).Range", "Text");
    let footer3 = bg_get(&d.0, b, "Sections(3).Footers(1).Range", "Text");
    check!(
        footer2.as_str().is_some_and(|t| t.trim() == "i"),
        "(f) section 2 footer shows i: {footer2}"
    );
    check!(
        footer3.as_str().is_some_and(|t| t.contains("第 1 页")),
        "(f) section 3 footer shows 第 1 页: {footer3}"
    );
    let codes2 = bg_get(&d.0, b, "Sections(2).Footers(1).Range.Fields(1).Code", "Text");
    check!(
        codes2.as_str().is_some_and(|t| t.contains("PAGE")),
        "(f) section 2 footer is a PAGE field: {codes2}"
    );
    let tocs = num(&bg_get(&d.0, b, "TablesOfContents", "Count"));
    let toc = bg_get(&d.0, b, "TablesOfContents(1).Range", "Text");
    println!("(f) toc: {toc}");
    check!(
        tocs == 1.0
            && toc
                .as_str()
                .is_some_and(|t| t.contains("引言") && t.contains("研究背景") && t.contains("方法")),
        "(f) one TOC listing the headings: {tocs} {toc}"
    );
    for (text, want) in [("引言", "第1章"), ("研究背景", "1.1"), ("方法", "第2章")] {
        let n = bg_para_no(&d.0, b, text);
        let ls = bg_get(
            &d.0,
            b,
            &format!("Paragraphs({n}).Range.ListFormat"),
            "ListString",
        );
        check!(ls == want, "(f) {text} numbered {want}: {ls}");
    }
    let body = bg_para_no(&d.0, b, "引言");
    let body_page = num(&bg_om(
        &d.0,
        b,
        oa_office::OmCallKind::Get,
        &format!("Paragraphs({body}).Range"),
        "Information",
        vec![json!(1)],
    ));
    let front = bg_para_no(&d.0, b, "摘要正文。");
    let front_page = num(&bg_om(
        &d.0,
        b,
        oa_office::OmCallKind::Get,
        &format!("Paragraphs({front}).Range"),
        "Information",
        vec![json!(1)],
    ));
    check!(
        body_page == 1.0,
        "(f) the body's first heading is on page 1 (wdActiveEndAdjustedPageNumber): {body_page}"
    );
    check!(
        (1.0..=2.0).contains(&front_page),
        "(f) the abstract is on front-matter page 1-2: {front_page}"
    );
    let layout = bg_read(&d.0, b, json!({ "query": "layout" }));
    println!("(f) layout: {layout}");
    let all = bg_read(&d.0, b, json!({ "query": "paragraphs", "from": 1, "to": 1000 }));
    let stray: Vec<String> = all["paragraphs"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter(|p| {
            p["text"].as_str().is_some_and(|t| t.trim().is_empty())
                && p.get("list").is_some_and(|l| !l.is_null())
        })
        .map(ToString::to_string)
        .collect();
    check!(stray.is_empty(), "(f) no empty numbered paragraph: {stray:?}");

    // ---- (f1) RTF / ODT / PDF: open, edit, save in place, close, reopen.
    let c = create(&d.0);
    call(
        &d.0,
        c,
        "Content",
        "InsertAfter",
        vec![json!("开放格式核验\r第二段有一个关键词。")],
    );
    for ext in ["rtf", "odt"] {
        let path = dir.path().join(format!("核验.{ext}")).display().to_string();
        let r = bg_ask(
            &d.0,
            Rq::Save {
                session: c,
                target: SaveTarget::SaveAs { path },
            },
        );
        check!(r.is_ok(), "(f1) fixture .{ext} written: {r:?}");
    }
    let pdf_path = dir.path().join("核验.pdf");
    let r = bg_ask(
        &d.0,
        Rq::Save {
            session: c,
            target: SaveTarget::ExportPdf {
                path: pdf_path.display().to_string(),
            },
        },
    );
    check!(r.is_ok(), "(f1) fixture .pdf written: {r:?}");
    let r = bg_ask(
        &d.0,
        Rq::Close {
            session: c,
            save: false,
        },
    );
    check!(r.is_ok(), "(f1) fixture closed: {r:?}");
    let pdf_original = std::fs::read(&pdf_path).unwrap_or_default();
    for ext in ["rtf", "odt", "pdf"] {
        let path = dir.path().join(format!("核验.{ext}")).display().to_string();
        let opened = bg_ask(
            &d.0,
            Rq::Open {
                kind: oa_core::DocKind::Word,
                path: path.clone(),
                read_only: false,
                visible: false,
            },
        );
        let Ok(Rs::Opened {
            session: o,
            info,
            warnings,
            ..
        }) = opened
        else {
            check!(false, "(f1) open .{ext}: {opened:?}");
            continue;
        };
        println!("(f1) opened .{ext}: {info:?} {warnings:?}");
        if ext == "pdf" {
            check!(
                warnings.iter().any(|w| w == oa_office::FROM_PDF_WARNING),
                "(f1) the PDF open warns: {warnings:?}"
            );
        }
        let r = bg_apply(
            &d.0,
            o,
            json!([
                { "op": "format_text", "target": { "target": "text", "in": { "target": "document" }, "find": { "text": "关键词" } }, "format": { "bold": true, "color": "#C00000" } },
                { "op": "write_text", "target": { "target": "find", "text": "关键词" }, "at": "end", "text": "已核验" },
            ]),
        );
        check!(r.is_ok(), "(f1) .{ext} edited: {r:?}");
        let saved = bg_ask(
            &d.0,
            Rq::Save {
                session: o,
                target: SaveTarget::Save,
            },
        );
        println!("(f1) .{ext} saved: {saved:?}");
        check!(saved.is_ok(), "(f1) .{ext} saved in place: {saved:?}");
        if ext == "pdf" {
            let backup = match &saved {
                Ok(Rs::SavedWith(rep)) => rep.backup.clone(),
                _ => None,
            };
            let same = backup
                .as_ref()
                .and_then(|b| std::fs::read(b).ok())
                .is_some_and(|b| b == pdf_original);
            check!(
                same,
                "(f1) the PDF original was backed up byte for byte: {backup:?}"
            );
        }
        let r = bg_ask(
            &d.0,
            Rq::Close {
                session: o,
                save: false,
            },
        );
        check!(r.is_ok(), "(f1) .{ext} closed: {r:?}");
        let bytes = std::fs::read(&path).unwrap_or_default();
        let magic = match ext {
            "rtf" => bytes.starts_with(b"{\\rtf"),
            "odt" => {
                bytes.starts_with(b"PK")
                    && bytes
                        .windows(39)
                        .any(|w| w == b"application/vnd.oasis.opendocument.text")
            }
            _ => bytes.starts_with(b"%PDF"),
        };
        check!(
            magic,
            "(f1) .{ext} kept its format: {:?}",
            String::from_utf8_lossy(&bytes[..bytes.len().min(16)])
        );
        let opened = bg_ask(
            &d.0,
            Rq::Open {
                kind: oa_core::DocKind::Word,
                path: path.clone(),
                read_only: true,
                visible: false,
            },
        );
        let Ok(Rs::Opened { session: o, .. }) = opened else {
            check!(false, "(f1) reopen .{ext}: {opened:?}");
            continue;
        };
        let texts = bg_texts(&d.0, o);
        check!(
            texts.iter().any(|t| t.contains("关键词已核验")),
            "(f1) .{ext} kept the edit: {texts:?}"
        );
        if ext != "pdf" {
            let f = bg_read(
                &d.0,
                o,
                json!({ "query": "format", "target": { "target": "text", "in": { "target": "document" }, "find": { "text": "关键词" } } }),
            );
            let run = text_runs(&f).first().cloned().unwrap_or_default();
            check!(
                run["bold"] == true && run["color"] == "#C00000",
                "(f1) .{ext} kept the formatting: {run}"
            );
        }
        let r = bg_ask(
            &d.0,
            Rq::Close {
                session: o,
                save: false,
            },
        );
        check!(r.is_ok(), "(f1) .{ext} reopened copy closed: {r:?}");
    }
    let files: Vec<String> = std::fs::read_dir(dir.path())
        .expect("dir")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    println!("(f1) folder: {files:?}");
    check!(
        files.iter().filter(|n| n.ends_with(".pdf")).count() == 2,
        "(f1) the PDF and exactly one backup: {files:?}"
    );

    // ---- (g) save as .docx, close, quit, reopen in a new hidden Word, compare the formatting.
    let docx = dir.path().join("核验.docx").display().to_string();
    let queries: Vec<serde_json::Value> = (1..=5)
        .map(|p| json!({ "query": "format", "target": { "target": "paragraphs", "from": p, "to": p } }))
        .chain([json!({ "query": "format", "target": in_para(3, json!({ "find": { "text": "重要" }, "chars": { "start": 1, "len": 1 } })) })])
        .collect();
    let built: Vec<serde_json::Value> = queries.iter().map(|q| bg_read(&d.0, a, q.clone())).collect();
    let r = bg_ask(
        &d.0,
        Rq::Save {
            session: a,
            target: SaveTarget::SaveAs { path: docx.clone() },
        },
    );
    check!(r.is_ok(), "(g) saved as .docx: {r:?}");
    for s in [a, b] {
        let r = bg_ask(
            &d.0,
            Rq::Close {
                session: s,
                save: false,
            },
        );
        check!(r.is_ok(), "(g) closed {s:?}: {r:?}");
    }
    drop(d);
    for pid in &started {
        let gone = wait_exit(*pid, 30);
        check!(
            gone.is_some(),
            "(g) WINWORD.EXE {pid} quit after the first driver's shutdown ({gone:?} s)"
        );
    }
    let before2 = winword_pids();
    let d2 = BgDriver(crate::ComDriver::background(30_000));
    let opened = bg_ask(
        &d2.0,
        Rq::Open {
            kind: oa_core::DocKind::Word,
            path: docx.clone(),
            read_only: false,
            visible: false,
        },
    );
    let new2: Vec<u32> = winword_pids().difference(&before2).copied().collect();
    println!("(g) second instance: {new2:?}");
    check!(
        !new2.is_empty() && new2.iter().all(|p| !started.contains(p)),
        "(g) the reopen runs in a new process: {new2:?}"
    );
    started.extend(new2);
    match opened {
        Ok(Rs::Opened { session: o, .. }) => {
            for (q, want) in queries.iter().zip(&built) {
                let got = bg_read(&d2.0, o, q.clone());
                check!(
                    &got == want,
                    "(g) format equal after the round trip for {q}:\n  built    {want}\n  reopened {got}"
                );
            }
            let r = bg_ask(
                &d2.0,
                Rq::Close {
                    session: o,
                    save: false,
                },
            );
            check!(r.is_ok(), "(g) reopened .docx closed: {r:?}");
        }
        other => check!(false, "(g) reopen .docx: {other:?}"),
    }
    drop(d2);
    for pid in &started {
        let gone = wait_exit(*pid, 30);
        if gone.is_none() {
            let _ = std::process::Command::new("taskkill")
                .args(["/f", "/pid", &pid.to_string()])
                .output();
        }
        check!(
            gone.is_some(),
            "(g) WINWORD.EXE {pid} started by the test is gone"
        );
    }
    let left: Vec<u32> = winword_pids().difference(&before).copied().collect();
    check!(
        left.is_empty(),
        "(g) no WINWORD.EXE left that was not running before: {left:?}"
    );
    println!("\n{} failure(s)", fails.len());
    for f in &fails {
        println!("  - {f}");
    }
    assert!(
        fails.is_empty(),
        "{} check(s) failed:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// Run `f` on an STA thread, then check that every Word it started has exited.
fn on_sta_word<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (value, pids) = on_sta(move || {
        let value = f();
        (value, started_words())
    });
    assert_words_gone(&pids);
    value
}

// ---------------------------------------------------------------------------
// S1 review fixes (2026-10-09): each test is the reproduction of a finding.
// ---------------------------------------------------------------------------

/// `document.open` is a read: a macro-capable file must not run its AutoOpen macros, so the program's
/// automation security is at "force disable" while the file opens and is put back after (also when
/// the open fails).
#[test]
#[ignore = "needs Microsoft Word"]
fn word_open_turns_macros_off_while_the_file_opens_and_puts_the_setting_back() {
    use crate::session::Adapter as _;
    let dir = tempfile::tempdir().expect("temp dir");
    let folder = dir.path().to_path_buf();
    let (before, inside, after_ok, failed, after_err, after_open, opened) = on_sta_word(move || {
        let app = new_word();
        let level = |app: &crate::dispatch::Dispatch| {
            app.val("AutomationSecurity")
                .expect("AutomationSecurity")
                .as_i64()
                .expect("a number")
        };
        let before = level(&app);
        let inside = crate::word::with_macros_disabled(&app, || Ok(level(&app))).expect("guard");
        let after_ok = level(&app);
        let failed = crate::word::with_macros_disabled::<()>(&app, || {
            Err(oa_office::OfficeError::InvalidArgument("refused".into()))
        })
        .is_err();
        let after_err = level(&app);
        // The same through `open_file`, on a macro-enabled and on a plain file.
        let mut after_open = Vec::new();
        let mut opened = Vec::new();
        for (ext, format) in [("docm", 13), ("docx", 16), ("doc", 0)] {
            let path = folder.join(format!("宏.{ext}")).display().to_string();
            let (document, _) = crate::word::WORD.create(&app, None, false).expect("create");
            document
                .obj("Content")
                .and_then(|c| c.call("InsertAfter", &[Arg::Str("宏测试")]))
                .expect("fill");
            document
                .call("SaveAs2", &[Arg::Str(&path), Arg::I32(format)])
                .expect("fixture");
            document.call("Close", &[Arg::Bool(false)]).expect("close");
            let (doc, _) = crate::word::WORD
                .open_file(&app, &path, false, false)
                .unwrap_or_else(|e| panic!("open {ext}: {e}"));
            opened.push(
                doc.obj("Content")
                    .and_then(|c| c.string("Text"))
                    .expect("Text")
                    .trim()
                    .to_owned(),
            );
            after_open.push(level(&app));
            doc.call("Close", &[Arg::Bool(false)]).expect("close");
        }
        let _ = app.call("Quit", &[]);
        (before, inside, after_ok, failed, after_err, after_open, opened)
    });
    assert_eq!(
        inside, 3,
        "msoAutomationSecurityForceDisable while the file opens"
    );
    assert_eq!(after_ok, before, "the setting is put back");
    assert!(failed);
    assert_eq!(after_err, before, "also when the open fails");
    assert_eq!(
        after_open, [before; 3],
        "open_file leaves the setting as it found it"
    );
    assert_eq!(opened, ["宏测试"; 3]);
}

/// A span of characters never reaches the mark that ends a paragraph: the bound is the visible
/// text, as `document.read` shows it.
#[test]
#[ignore = "needs Microsoft Word"]
fn word_chars_span_does_not_count_the_paragraph_mark() {
    let (refused, refused_in_document, ok, paragraphs, empty_refused) = on_sta_word(|| {
        let s = hidden_word_session(&["表情😀测试文字", "第二段", ""]);
        let write = |container: serde_json::Value, start: u32, len: u32, text: &str| {
            apply_ops(
                &s,
                json!([{
                    "op": "write_text",
                    "target": { "target": "text", "in": container, "chars": { "start": start, "len": len } },
                    "at": "replace", "text": text
                }]),
            )
        };
        let para = |n: u32| json!({ "target": "paragraphs", "from": n, "to": n });
        let refused = write(para(1), 7, 1, "。")
            .expect_err("one past the text")
            .to_string();
        let refused_in_document = apply_ops(&s, json!([{
            "op": "write_text",
            "target": { "target": "text", "in": { "target": "document" }, "paragraph": 1, "chars": { "start": 6, "len": 3 } },
            "at": "replace", "text": "x"
        }]))
        .expect_err("past the text")
        .to_string();
        let ok = write(para(1), 6, 1, "。").is_ok();
        let paragraphs = paragraph_texts(&s);
        let empty_refused = write(para(3), 0, 1, "x").is_err();
        (refused, refused_in_document, ok, paragraphs, empty_refused)
    });
    assert!(refused.contains("has 7 characters"), "{refused}");
    assert!(
        refused_in_document.contains("has 7 characters"),
        "{refused_in_document}"
    );
    assert!(ok);
    assert_eq!(
        paragraphs,
        ["表情😀测试文。", "第二段"],
        "the paragraphs did not merge"
    );
    assert!(empty_refused, "an empty paragraph has no character to select");
}

/// "Paragraph 5 of the document" names the document the model last read, also when an earlier
/// operation of the same batch removes a paragraph.
#[test]
#[ignore = "needs Microsoft Word"]
fn word_text_targets_naming_a_paragraph_keep_the_document_the_model_read() {
    let (bold_in_old_5, bold_in_old_6, texts, refusal, unchanged) = on_sta_word(|| {
        let s = hidden_word_session(&["P1", "P2", "P3", "P4", "P5 重要", "P6 重要"]);
        let in_paragraph = |n: u32| {
            json!({
                "target": "text", "in": { "target": "document" }, "paragraph": n, "find": { "text": "重要" }
            })
        };
        apply_ops(
            &s,
            json!([
                { "op": "delete", "target": { "target": "paragraphs", "from": 2, "to": 2 } },
                { "op": "format_text", "target": in_paragraph(5), "format": { "bold": true } },
            ]),
        )
        .expect("batch");
        let texts = paragraph_texts(&s);
        let bold_of = |n: u32| {
            word_read(&s, json!({
                "query": "format",
                "target": { "target": "text", "in": { "target": "paragraphs", "from": n, "to": n }, "find": { "text": "重要" } }
            }))["runs"][0]["bold"]
                .as_bool()
                .unwrap_or(false)
        };
        // After the delete, the old paragraph 5 is number 4.
        let (bold_in_old_5, bold_in_old_6) = (bold_of(4), bold_of(5));
        // A paragraph the same batch deleted is refused by name, and nothing changes.
        let before = paragraph_texts(&s);
        let refusal = apply_ops(&s, json!([
            { "op": "delete", "target": { "target": "paragraphs", "from": 3, "to": 3 } },
            { "op": "write_text", "target": { "target": "text", "in": { "target": "document" }, "paragraph": 3 }, "at": "replace", "text": "X" },
        ]))
        .expect_err("paragraph 3 is gone")
        .to_string();
        (
            bold_in_old_5,
            bold_in_old_6,
            texts,
            refusal,
            before == paragraph_texts(&s),
        )
    });
    assert_eq!(texts, ["P1", "P3", "P4", "P5 重要", "P6 重要"]);
    assert!(bold_in_old_5, "the bold went to the paragraph the model meant");
    assert!(!bold_in_old_6, "and not to the one that moved into its number");
    assert!(
        refusal.contains("no longer exists") || refusal.contains("undone"),
        "{refusal}"
    );
    assert!(unchanged, "{refusal}");
}

/// The first operation of a batch may change the document before it refuses: that is taken back
/// (the retry would otherwise write twice); a refusal that changed nothing takes back nothing
/// (the user's own last step stays).
#[test]
#[ignore = "needs Microsoft Word"]
fn word_first_operation_refused_after_a_change_is_rolled_back() {
    let (unchanged, message, style_left, user_kept, plain_message) =
        on_sta_word(|| {
            let s = hidden_word_session(&["标题", "正文"]);
            let before = paragraph_texts(&s);
            // The text is written, then its relative size is found to land between two sizes.
            let err = apply_ops(
                &s,
                json!([{
                    "op": "write_text", "target": { "target": "paragraphs", "from": 1, "to": 1 },
                    "at": "after", "text": "新段落", "format": { "size_delta": 0.3 }
                }]),
            )
            .expect_err("0.3 pt is not a step");
            let unchanged = before == paragraph_texts(&s);
            // A character style has no next style: refused before the style is made.
            let style_err = apply_ops(
                &s,
                json!([{
                    "op": "define_style", "name": "标记", "kind": "character", "next": "Normal"
                }]),
            )
            .expect_err("a character style has no next style");
            let style_left = crate::word_layout::find_style(&s.document, "标记").is_some();
            let _ = style_err;
            // The user's own edit, then a first operation that refuses before changing anything.
            s.document
                .obj("Content")
                .and_then(|c| c.call("InsertAfter", &[Arg::Str("用户加的")]))
                .expect("user edit");
            let plain = apply_ops(&s, json!([{
            "op": "write_text", "target": { "target": "find", "text": "不存在的文字", "occurrence": 1 },
            "at": "replace", "text": "x"
        }]))
        .expect_err("not in the document");
            let user_kept = paragraph_texts(&s).iter().any(|p| p.contains("用户加的"));
            (
                unchanged,
                err.to_string(),
                style_left,
                user_kept,
                plain.to_string(),
            )
        });
    assert!(unchanged, "the written paragraph was taken back");
    assert!(message.contains("undone"), "{message}");
    assert!(!style_left, "no half-made style");
    assert!(
        user_kept,
        "a refusal that changed nothing must not undo the user's step"
    );
    assert!(!plain_message.contains("undone"), "{plain_message}");
}

/// A save refreshes the fields inside an undo record of its own, and undoing the batch goes
/// through it: the batch is what comes back, not just the last field update.
#[test]
#[ignore = "needs Microsoft Word"]
fn word_undo_after_a_save_takes_back_the_batch_not_the_field_update() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("题注.docx").display().to_string();
    let (start, deleted, saved, undone) = on_sta_word(move || {
        let s = hidden_word_session(&["Intro", "Body"]);
        apply_ops(&s, json!([
            { "op": "insert_caption", "target": { "target": "paragraphs", "from": 1, "to": 1 }, "label": "图", "text": "一" },
            { "op": "insert_caption", "target": { "target": "paragraphs", "from": 2, "to": 2 }, "label": "图", "text": "二" },
        ]))
        .expect("captions");
        let start = paragraph_texts(&s);
        let report = apply_ops(
            &s,
            json!([{ "op": "delete", "target": { "target": "paragraphs", "from": 2, "to": 2 } }]),
        )
        .expect("delete");
        let deleted = paragraph_texts(&s);
        crate::save::word(&s, &oa_office::SaveTarget::SaveAs { path: path.clone() }).expect("save");
        let saved = paragraph_texts(&s);
        crate::word_edit::undo(&s, &report.undo).expect("undo");
        (start, deleted, saved, paragraph_texts(&s))
    });
    assert_eq!(start, ["Intro", "图 1 一", "Body", "图 2 二"]);
    assert_eq!(
        deleted,
        ["Intro", "Body", "图 2 二"],
        "the number is stale until the save"
    );
    assert_eq!(
        saved,
        ["Intro", "Body", "图 1 二"],
        "the save renumbered the caption"
    );
    assert_eq!(undone, start, "undoing the batch brings the deleted caption back");
}

/// Word leaves spaces out of a multi-character highlight read; the format read splits at them.
#[test]
#[ignore = "needs Microsoft Word"]
fn word_format_read_puts_highlight_boundaries_at_the_spaces() {
    let (words, spaced) = on_sta_word(|| {
        let s = hidden_word_session(&["apple pie, an Apple tart and apple juice.", "aa bb"]);
        apply_ops(&s, json!([
            { "op": "format_text", "target": { "target": "text", "in": { "target": "paragraphs", "from": 1, "to": 1 }, "find": { "text": "apple", "all": true } }, "format": { "highlight": "yellow" } },
            { "op": "format_text", "target": { "target": "text", "in": { "target": "paragraphs", "from": 2, "to": 2 }, "chars": { "start": 0, "len": 2 } }, "format": { "highlight": "yellow" } },
            { "op": "format_text", "target": { "target": "text", "in": { "target": "paragraphs", "from": 2, "to": 2 }, "chars": { "start": 3, "len": 2 } }, "format": { "highlight": "yellow" } },
        ]))
        .expect("highlight");
        let lit = |n: u32| -> Vec<String> {
            word_read(
                &s,
                json!({
                    "query": "format",
                    "target": { "target": "text", "in": { "target": "paragraphs", "from": n, "to": n } }
                }),
            )["runs"]
                .as_array()
                .expect("runs")
                .iter()
                .filter(|r| r["highlight"] == "yellow")
                .map(|r| r["text"].as_str().unwrap_or_default().to_owned())
                .collect()
        };
        (lit(1), lit(2))
    });
    assert_eq!(words, ["apple", "Apple", "apple"]);
    assert_eq!(
        spaced,
        ["aa", "bb"],
        "the unhighlighted space between is not part of either run"
    );
}

/// Reading and sizing a range of another story (here a header) stays in that story.
#[test]
#[ignore = "needs Microsoft Word"]
fn word_format_functions_work_in_the_story_of_the_range() {
    let (header_runs, header_before, header_after, body_before, body_after, paragraphs) = on_sta_word(|| {
        let s = hidden_word_session(&["正文一二三四五"]);
        let header = crate::word_layout::item(&s.document.obj("Sections").expect("Sections"), 1)
            .and_then(|sec| sec.obj("Headers"))
            .and_then(|h| crate::word_layout::item(&h, 1))
            .and_then(|h| h.obj("Range"))
            .expect("header range");
        header.put("Text", Arg::Str("页眉文字")).expect("header text");
        let size_of = |r: &crate::dispatch::Dispatch| {
            r.obj("Font")
                .and_then(|f| f.val("Size"))
                .expect("Size")
                .as_f64()
                .expect("number")
        };
        let body = || crate::word_format::doc_range(&s.document, 0, 4).expect("body range");
        let (header_before, body_before) = (size_of(&header), size_of(&body()));
        let format: oa_office::TextFormat =
            serde_json::from_value(json!({ "size_steps": 1 })).expect("format");
        let plan = crate::word_format::plan_size(&header, &format).expect("plan");
        crate::word_format::format_range(&header, &format, &plan).expect("format");
        let (runs, _) = crate::word_format::read_runs(&header).expect("runs");
        let (paragraphs, _) = crate::word_format::read_paragraphs(&header).expect("paragraphs");
        let header_runs: Vec<String> = runs
            .iter()
            .map(|r| r["text"].as_str().unwrap_or_default().trim().to_owned())
            .collect();
        (
            header_runs,
            header_before,
            size_of(&header),
            body_before,
            size_of(&body()),
            paragraphs.len(),
        )
    });
    assert_eq!(header_runs, ["页眉文字"], "the runs are the header's own text");
    assert!(header_after > header_before, "{header_before} -> {header_after}");
    assert!(
        (body_after - body_before).abs() < f64::EPSILON,
        "the body is untouched"
    );
    assert_eq!(paragraphs, 1);
}

/// A section named without `link_to_previous` gets its own header/footer; unknown `{words}` in
/// the text are written as they are, with a warning.
#[test]
#[ignore = "needs Microsoft Word"]
fn word_header_footer_of_one_section_leaves_the_earlier_ones_alone() {
    let (footers, warnings, literal) = on_sta_word(|| {
        let s = hidden_word_session(&["封面", "前言", "正文"]);
        apply_ops(&s, json!([
            { "op": "insert_break", "target": { "target": "paragraphs", "from": 1, "to": 1 }, "kind": "section" },
            { "op": "insert_break", "target": { "target": "paragraphs", "from": 2, "to": 2 }, "kind": "section" },
        ]))
        .expect("sections");
        apply_ops(
            &s,
            json!([{ "op": "header_footer", "footer": "甲", "section": 1 }]),
        )
        .expect("section 1");
        let report = apply_ops(
            &s,
            json!([{ "op": "header_footer", "footer": "{Confidential} 乙", "section": 3 }]),
        )
        .expect("section 3");
        let footer_of = |n: i64| {
            let sections = s.document.obj("Sections").expect("Sections");
            let footer = crate::word_layout::item(&sections, n)
                .and_then(|sec| sec.obj("Footers"))
                .and_then(|f| crate::word_layout::item(&f, 1))
                .and_then(|f| f.obj("Range"))
                .and_then(|r| r.string("Text"))
                .expect("footer text");
            footer.trim().to_owned()
        };
        let footers = [footer_of(1), footer_of(2), footer_of(3)];
        let literal = footers[2].contains("{Confidential}");
        (footers, report.warnings, literal)
    });
    assert_eq!(footers[0], "甲");
    assert_eq!(footers[1], "甲", "section 2 still continues section 1");
    assert!(
        footers[2].contains('乙') && !footers[2].contains('甲'),
        "{footers:?}"
    );
    assert!(literal, "{footers:?}");
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("Confidential") && w.contains("{page}")),
        "{warnings:?}"
    );
}

/// A document that is already open in the program comes back as it is: editable even when
/// `read_only` was asked for. The driver says so (`session::read_only_not_applied`).
#[test]
#[ignore = "needs Microsoft Word"]
fn word_open_of_an_open_document_gives_that_document_back() {
    use crate::session::Adapter as _;
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("已开.docx").display().to_string();
    let (read_only, said) = on_sta_word(move || {
        let app = new_word();
        let (document, _) = crate::word::WORD.create(&app, None, false).expect("create");
        document
            .call("SaveAs2", &[Arg::Str(&path), Arg::I32(16)])
            .expect("fixture");
        let (again, window) = crate::word::WORD
            .open_file(&app, &path, true, false)
            .expect("open again");
        let s = word_session(app, again, window, None);
        let info = crate::word::WORD.info(&s).expect("info");
        let said = crate::session::read_only_not_applied(true, &info);
        (info.read_only, said)
    });
    assert!(!read_only, "the open document is editable");
    assert!(said.is_some_and(|w| w.contains("already open")));
}
