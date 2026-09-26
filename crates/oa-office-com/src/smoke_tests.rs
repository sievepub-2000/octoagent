//! Real-Office smoke tests for the COM foundation. Ignored by default; run with
//! `cargo test -p oa-office-com -- --ignored --test-threads=1` on a machine with Office installed.
#![allow(clippy::expect_used)] // test helpers outside #[test] fns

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
        let doc = docs.call("Add", &[]).expect("Add").object("Document").expect("doc");
        let selection = app.obj("Selection").expect("Selection");
        let profile = TypingProfile { cps: 400, jitter: 0.2, chunk: TypingChunk::Word, instant_threshold: 10_000, pause_on_user_input: false, show_status: false };
        let progress_seen = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let seen = progress_seen.clone();
        let sink: oa_office::ProgressSink = Arc::new(move |p| {
            if let Progress::Typing { done_chars, .. } = p {
                seen.store(done_chars, std::sync::atomic::Ordering::Relaxed);
            }
        });
        let typed = crate::typing::run("你好，OctoAgent！Hello world.", &WriteMode::Typed(profile), &RunControl::new(), &sink, oa_office::pace::WORD_PAGE_CHARS_PER_SEC, |chunk| {
            selection.call("TypeText", &[Arg::Str(chunk)]).map(|_| ())
        })
        .expect("typed");
        let content = doc.obj("Content").expect("Content").string("Text").expect("Text");
        let _ = doc.call("Close", &[Arg::Bool(false)]);
        (content, typed.chars, progress_seen.load(std::sync::atomic::Ordering::Relaxed))
    });
    assert!(text.0.starts_with("你好，OctoAgent！Hello world."), "got {:?}", text.0);
    assert_eq!(text.1, 25);
    assert_eq!(text.2, 25);
}

#[test]
#[ignore = "needs Microsoft Excel"]
fn excel_value2_array_roundtrip() {
    let (read, err_cell) = on_sta(|| {
        let app = crate::attach::application("Excel.Application").expect("excel");
        let wb = app.obj("Workbooks").expect("Workbooks").call("Add", &[]).expect("Add").object("wb").expect("wb");
        let sheet = wb.obj("ActiveSheet").expect("sheet");
        let range = sheet.get("Range", &[Arg::Str("A1:C2")]).expect("range").object("Range").expect("r");
        let data = json!([["名称", 1, 2.5], [true, "x", null]]);
        range.put("Value2", Arg::Json(&data)).expect("put Value2");
        let back = range.val("Value2").expect("get Value2");
        let e = sheet.get("Range", &[Arg::Str("D1")]).expect("D1").object("D1").expect("D1");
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
    let call = oa_office::OmCall { path: "VBProject".into(), member: "Name".into(), kind: oa_office::OmCallKind::Get, args: vec![] };
    assert!(matches!(crate::policy::check(&call), Err(oa_office::OfficeError::Blocked(_))));
}

#[test]
#[ignore = "needs Microsoft Word"]
fn word_batch_is_one_undo_step() {
    // A hidden instance of our own: the user's Word is never touched.
    let (before, after) = on_sta(|| {
        let app = crate::attach::new_instance("Word.Application").expect("word");
        let doc = app.obj("Documents").expect("Documents").call("Add", &[]).expect("Add").object("Document").expect("doc");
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
