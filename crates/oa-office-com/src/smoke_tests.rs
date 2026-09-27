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
