//! Integration tests for the local store (task card v1-A5).
//
// Integration tests live in their own crate, so the workspace lints apply here as well:
// expect on a Result is how test setup reports failures.
#![allow(clippy::expect_used)]

use oa_core::{SessionId, StepId};
use oa_store::{Role, SearchHit, Store, StoreError, ToolCallRow, now_unix};

fn store() -> Store {
    // Startup-style expect: an in-memory database must always open.
    Store::open_in_memory().expect("in-memory store opens")
}

fn session(store: &Store, title: &str) -> SessionId {
    // Same expect rationale as above.
    store
        .create_session(title, None, None, None)
        .expect("create session")
        .id
}

#[test]
fn migration_sets_schema_version() {
    let s = store();
    assert_eq!(s.schema_version().expect("version"), 3);
}

#[test]
fn open_file_and_reopen_keeps_data() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("octoagent.db");
    {
        let s = Store::open(&path).expect("open");
        let id = session(&s, "hello");
        s.append_message(id, Role::User, "第一条", None).expect("append");
    }
    let s = Store::open(&path).expect("reopen");
    let id = {
        let list = s.list_sessions(10, false).expect("list");
        list[0].id
    };
    let msgs = s.list_messages(id).expect("messages");
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].content, "第一条");
    assert_eq!(s.schema_version().expect("version"), 3);
}

#[test]
fn session_crud_and_pinned_ordering() {
    let s = store();
    let a = s
        .create_session("A", Some("doc:a"), Some("word"), Some("fast"))
        .expect("a");
    let b = session(&s, "B");
    let c = session(&s, "C");

    let got = s.get_session(a.id).expect("get").expect("present");
    assert_eq!(got, a);
    assert_eq!(got.doc_key.as_deref(), Some("doc:a"));
    assert_eq!(got.model_profile.as_deref(), Some("fast"));

    s.set_pinned(c, true).expect("pin");
    let list = s.list_sessions(10, false).expect("list");
    assert_eq!(list[0].id, c, "pinned first");

    s.rename_session(b, "B-renamed").expect("rename");
    assert_eq!(
        s.get_session(b).expect("get").expect("present").title,
        "B-renamed"
    );

    // Unknown ids report NotFound.
    assert!(matches!(
        s.set_pinned(SessionId::new(), true),
        Err(StoreError::NotFound)
    ));
    assert!(s.get_session(SessionId::new()).expect("get").is_none());

    s.delete_session(b).expect("delete");
    assert!(s.get_session(b).expect("get").is_none());
    assert!(matches!(s.delete_session(b), Err(StoreError::NotFound)));
}

#[test]
fn list_sessions_respects_limit_and_archived() {
    let s = store();
    for i in 0..5 {
        session(&s, &format!("s{i}"));
    }
    assert_eq!(s.list_sessions(3, false).expect("list").len(), 3);
    // Nothing archived yet: both flags give the same count.
    assert_eq!(s.list_sessions(10, true).expect("list").len(), 5);
}

#[test]
fn message_seq_increments_and_touches_session() {
    let s = store();
    let id = session(&s, "seq");
    let before = s.get_session(id).expect("get").expect("present").updated_at;
    let m1 = s
        .append_message(id, Role::User, "one", Some("{\"k\":1}"))
        .expect("m1");
    let m2 = s.append_message(id, Role::Assistant, "two", None).expect("m2");
    assert_eq!(m1.seq, 1);
    assert_eq!(m2.seq, 2);
    assert_eq!(m1.role, Role::User);
    assert_eq!(m1.meta_json.as_deref(), Some("{\"k\":1}"));

    let msgs = s.list_messages(id).expect("list");
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs, vec![m1.clone(), m2]);

    let after = s.get_session(id).expect("get").expect("present").updated_at;
    assert!(after >= before, "updated_at must not go backwards");

    // Appending to a missing session fails.
    assert!(matches!(
        s.append_message(SessionId::new(), Role::User, "x", None),
        Err(StoreError::NotFound)
    ));
}

#[test]
fn delete_session_cascades() {
    let s = store();
    let sid = session(&s, "cascade");
    let msg = s.append_message(sid, Role::User, "hi", None).expect("msg");
    let step = StepId::new();
    s.insert_tool_call(&running_call(step, msg.id))
        .expect("insert call");
    s.put_snapshot(step, "doc", "dk", b"payload", 60)
        .expect("snapshot");

    s.delete_session(sid).expect("delete");
    assert!(s.tool_calls_for_message(msg.id).expect("calls").is_empty());
    assert_eq!(
        s.purge_expired(now_unix() + 1000).expect("purge"),
        0,
        "snapshot cascaded"
    );
}

fn running_call(step: StepId, message_id: uuid::Uuid) -> ToolCallRow {
    ToolCallRow {
        id: step,
        message_id,
        tool: "doc.replace".into(),
        args_json: "{\"range\":\"p1\"}".into(),
        risk: "medium".into(),
        status: "running".into(),
        result_json: None,
        undo_token: None,
        started_at: now_unix(),
        finished_at: None,
    }
}

#[test]
fn tool_call_insert_and_finish() {
    let s = store();
    let sid = session(&s, "tools");
    let msg = s
        .append_message(sid, Role::Assistant, "working", None)
        .expect("msg");
    let step = StepId::new();
    s.insert_tool_call(&running_call(step, msg.id)).expect("insert");

    let calls = s.tool_calls_for_message(msg.id).expect("calls");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, "running");
    assert_eq!(calls[0].finished_at, None);

    s.finish_tool_call(step, "done", Some("{\"ok\":true}"), Some("undo-1"))
        .expect("finish");
    let calls = s.tool_calls_for_message(msg.id).expect("calls");
    assert_eq!(calls[0].status, "done");
    assert_eq!(calls[0].result_json.as_deref(), Some("{\"ok\":true}"));
    assert_eq!(calls[0].undo_token.as_deref(), Some("undo-1"));
    assert!(calls[0].finished_at.is_some());

    assert!(matches!(
        s.finish_tool_call(StepId::new(), "done", None, None),
        Err(StoreError::NotFound)
    ));
}

#[test]
fn snapshot_put_get_and_purge() {
    let s = store();
    let sid = session(&s, "snap");
    let msg = s.append_message(sid, Role::User, "x", None).expect("msg");
    let step = StepId::new();
    s.insert_tool_call(&running_call(step, msg.id)).expect("call");

    let id = s
        .put_snapshot(step, "docx", "dk", b"zstd-bytes", 60)
        .expect("put");
    assert_eq!(
        s.get_snapshot(id).expect("get").as_deref(),
        Some(&b"zstd-bytes"[..])
    );
    assert!(s.get_snapshot(uuid::Uuid::new_v4()).expect("get").is_none());

    // Nothing expired yet.
    assert_eq!(s.purge_expired(now_unix()).expect("purge"), 0);
    // Far in the future: everything with a 60s TTL is gone.
    assert_eq!(s.purge_expired(now_unix() + 3600).expect("purge"), 1);
    assert!(s.get_snapshot(id).expect("get").is_none());
}

#[test]
fn purge_sessions_older_than_skips_pinned() {
    let s = store();
    let old = session(&s, "old");
    let pinned = session(&s, "pinned");
    s.set_pinned(pinned, true).expect("pin");
    // Push both sessions into the past by renaming far-future cutoff logic:
    // updated_at is "now", so cutoff = now+10 selects both.
    let n = s.purge_sessions_older_than(now_unix() + 10).expect("purge");
    assert_eq!(n, 1, "only the unpinned session is removed");
    assert!(s.get_session(old).expect("get").is_none());
    assert!(s.get_session(pinned).expect("get").is_some());
}

#[test]
fn latest_session_for_doc() {
    let s = store();
    let a = s.create_session("a", Some("doc:x"), None, None).expect("a").id;
    let _ = s.create_session("b", Some("doc:y"), None, None).expect("b");
    // Touch doc:x session via a message so it becomes the most recent.
    s.append_message(a, Role::User, "hello", None).expect("msg");
    let latest = s.latest_session_for_doc("doc:x").expect("latest").expect("found");
    assert_eq!(latest.id, a);
    assert!(s.latest_session_for_doc("doc:none").expect("latest").is_none());
}

#[test]
fn chinese_substring_search_hits() {
    let s = store();
    let sid = session(&s, "报告");
    s.append_message(sid, Role::User, "季度销售报告已经生成", None)
        .expect("msg");
    s.append_message(sid, Role::Assistant, "好的，已保存。", None)
        .expect("msg");

    let hits = s.search("销售", 10).expect("search");
    assert_eq!(hits.len(), 1);
    let hit: &SearchHit = &hits[0];
    assert_eq!(hit.session_id, sid);
    assert!(hit.snippet.contains("销售"), "snippet: {}", hit.snippet);

    // FTS5 trigram path (>= 3 chars) also works for Chinese.
    let hits = s.search("季度销售", 10).expect("search");
    assert_eq!(hits.len(), 1);
    // No match returns empty.
    assert!(s.search("不存在", 10).expect("search").is_empty());
}

#[test]
fn two_char_query_uses_like_fallback() {
    let s = store();
    let sid = session(&s, "like");
    s.append_message(sid, Role::User, "abracadabra", None)
        .expect("msg");
    // "ca" is 2 chars -> LIKE path.
    let hits = s.search("ca", 10).expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, sid);
    // LIKE wildcards in the query must be treated literally.
    assert!(s.search("a%", 10).expect("search").is_empty());
}

#[test]
fn usage_totals_aggregate_and_filter_by_profile() {
    let s = store();
    s.record_usage("fast", 100, 20, 300, 900).expect("u1");
    s.record_usage("fast", 50, 10, 100, 400).expect("u2");
    s.record_usage("smart", 1000, 200, 900, 5000).expect("u3");

    let all = s.usage_totals(None, 0).expect("totals");
    assert_eq!(all.requests, 3);
    assert_eq!(all.prompt_tokens, 1150);
    assert_eq!(all.completion_tokens, 230);
    assert!(
        (all.avg_ttft_ms - (1300.0 / 3.0)).abs() < 1e-6,
        "avg {}",
        all.avg_ttft_ms
    );

    let fast = s.usage_totals(Some("fast"), 0).expect("totals");
    assert_eq!(fast.requests, 2);
    assert_eq!(fast.prompt_tokens, 150);
    assert!((fast.avg_ttft_ms - 200.0).abs() < 1e-6);

    // Future cutoff excludes everything.
    let none = s.usage_totals(None, now_unix() + 3600).expect("totals");
    assert_eq!(none, oa_store::UsageTotals::default());
}

#[test]
fn clear_all_empties_everything() {
    let s = store();
    let sid = session(&s, "wipe");
    let msg = s
        .append_message(sid, Role::User, "季度销售报告", None)
        .expect("msg");
    let step = StepId::new();
    s.insert_tool_call(&running_call(step, msg.id)).expect("call");
    s.put_snapshot(step, "docx", "dk", b"x", 60).expect("snapshot");
    s.record_usage("fast", 1, 1, 1, 1).expect("usage");

    s.clear_all().expect("clear");
    assert!(s.list_sessions(10, true).expect("sessions").is_empty());
    assert!(s.list_messages(sid).expect("messages").is_empty());
    assert!(s.tool_calls_for_message(msg.id).expect("calls").is_empty());
    assert_eq!(s.usage_totals(None, 0).expect("usage").requests, 0);
    // FTS index was rebuilt empty: no stale hits after clear.
    assert!(s.search("销售", 10).expect("search").is_empty());
    // Store stays usable.
    session(&s, "after clear");
}

#[test]
fn error_codes_are_stable() {
    use oa_core::error::HasErrorCode;
    assert_eq!(StoreError::Sqlite("x".into()).code().to_string(), "OA-STORE-0001");
    assert_eq!(
        StoreError::Migration("x".into()).code().to_string(),
        "OA-STORE-0002"
    );
    assert_eq!(StoreError::NotFound.code().to_string(), "OA-STORE-0003");
    assert_eq!(
        StoreError::Corrupt("x".into()).code().to_string(),
        "OA-STORE-0004"
    );
}

#[test]
fn a_conversation_summary_is_kept_replaced_and_deleted_with_it() {
    let s = store();
    let id = session(&s, "long");
    assert_eq!(s.get_summary(id).expect("get"), None);
    s.put_summary(id, 10, 30, "earlier: weekly report").expect("put");
    s.put_summary(id, 20, 50, "earlier: weekly report, then the table")
        .expect("replace");
    assert_eq!(
        s.get_summary(id).expect("get"),
        Some((20, 50, "earlier: weekly report, then the table".to_owned()))
    );
    s.delete_session(id).expect("delete");
    assert_eq!(
        s.get_summary(id).expect("get"),
        None,
        "goes with its conversation"
    );
}

#[test]
fn session_state_round_trips_replaces_cascades_and_clears() {
    let s = Store::open_in_memory().expect("open");
    let a = s.create_session("a", None, None, None).expect("a");
    assert!(s.get_state(a.id).expect("get").is_none());
    s.put_state(a.id, Some(r#"{"objective":"书"}"#), "[]")
        .expect("put");
    s.put_state(a.id, None, r#"[{"kind":"denied"}]"#)
        .expect("replace");
    let row = s.get_state(a.id).expect("get").expect("row");
    assert_eq!(row.goal_json, None);
    assert_eq!(row.abandoned_json, r#"[{"kind":"denied"}]"#);
    s.delete_session(a.id).expect("delete");
    assert!(
        s.get_state(a.id).expect("get").is_none(),
        "cascades with the session"
    );
    let b = s.create_session("b", None, None, None).expect("b");
    s.put_state(b.id, Some("{}"), "[]").expect("put");
    s.clear_all().expect("clear");
    assert!(s.get_state(b.id).expect("get").is_none());
    assert!(matches!(
        s.put_state(b.id, None, "[]"),
        Err(oa_store::StoreError::NotFound)
    ));
}
