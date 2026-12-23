//! Cold Queue handoff on the built binary. A queued send to a session that is not loaded in
//! the native runtime is restored under the lease and sent once; an unknown outcome stays
//! pending and is never repeated; a stopped session never reaches the native server; a
//! refused attach keeps the owned draft. The fake native server is `support/zcode_fake.rs`.
#[path = "support/zcode_fake.rs"]
mod zcode_fake;

use serde_json::{Value, json};
use zcode_fake::*;

fn queue_send(session: &str, input: &str) -> Value {
    send_request(session, json!({"inputId": input, "message": "hi", "queue": true}))
}

#[test]
fn a_cold_queue_send_is_accepted_and_journaled_once() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(&fixture.server_root(), Scenario { cold: true, ..Scenario::default() });
    let (_, replies) = run_writer(&fixture, &[queue_send(FREE, "i1")]);
    let reply = &replies[0];
    assert_eq!(reply["result"]["ok"], true, "{reply}");
    assert_eq!(reply["result"]["admitted"], true, "{reply}");
    assert_eq!(reply["result"]["inputId"], "i1", "{reply}");
    assert_eq!(fake.subscribes(), 1, "the lifecycle boundary is crossed once");
    assert_eq!(fake.sends(), 1);
    assert_eq!(fake.sent()[0]["commandId"], "agent-herder:auto:i1");
    let journal = fixture.journal();
    assert!(journal.pending.is_none(), "{journal:?}");
    assert_eq!(journal.sessions.values().filter(|s| s.as_str() == FREE).count(), 1);
}

/// The native store keeps the registered root, with its trailing slash, as the directory.
#[test]
fn a_cold_queue_send_reaches_a_session_stored_with_a_trailing_slash() {
    let fixture = Fixture::new();
    let root = format!("{}/", fixture.cwd.display());
    register_projects(&fixture.server_root(), &[("proj-work", &root)]);
    let db = rusqlite::Connection::open(fixture.native_db()).unwrap();
    db.execute("update session set directory=?1 where id=?2", [root.as_str(), FREE]).unwrap();
    drop(db);
    let fake = Fake::spawn(&fixture.server_root(), Scenario { cold: true, ..Scenario::default() });
    let (_, replies) = run_writer(&fixture, &[queue_send(FREE, "i1")]);
    assert_eq!(replies[0]["result"]["ok"], true, "{}", replies[0]);
    assert_eq!(fake.sends(), 1);
}

#[test]
fn a_connection_lost_after_the_send_stays_pending_and_is_not_repeated() {
    let fixture = Fixture::new();
    let first = Fake::spawn(
        &fixture.server_root(),
        Scenario { cold: true, drop_on_send: true, ..Scenario::default() },
    );
    let (_, replies) = run_writer(&fixture, &[queue_send(FREE, "i1")]);
    let reply = &replies[0];
    assert_eq!(reply["error"]["code"], -32001, "unknown outcome: {reply}");
    assert_eq!(first.sends(), 1);
    assert!(fixture.journal().pending.is_some(), "the unknown send is pending");

    // A second process with the same input id, against a cold session again: it is refused
    // before the lifecycle boundary, and the native server gets no second command.
    let second = Fake::spawn(&fixture.server_root(), Scenario { cold: true, ..Scenario::default() });
    let (_, replies) = run_writer(&fixture, &[queue_send(FREE, "i1")]);
    assert_eq!(replies[0]["error"]["code"], -32000, "{}", replies[0]);
    assert_eq!(second.subscribes(), 0, "no boundary crossing for a repeated input");
    assert_eq!(second.sends(), 0);
}

/// ZCode 4.1.2 answers `failed` when the session's model is gone. Nothing ran, so the caller
/// gets the reason, and the journal does not stay closed for the next message.
#[test]
fn a_send_the_native_server_refuses_names_its_reason_and_does_not_block_the_next_one() {
    for cold in [false, true] {
        let fixture = Fixture::new();
        let fake = Fake::spawn(&fixture.server_root(), Scenario { cold, refuse_first_send: true, ..Scenario::default() });
        let (_, replies) = run_writer(&fixture, &[queue_send(FREE, "i1"), queue_send(FREE, "i2")]);
        let refused = &replies[0]["error"];
        assert_eq!(refused["code"], -32000, "cold {cold}: {refused}");
        assert!(refused["data"]["reason"].as_str().unwrap().contains("modelUnavailable"), "cold {cold}: {refused}");
        assert_eq!(replies[1]["result"]["ok"], true, "cold {cold}: {}", replies[1]);
        assert_eq!(fake.sends(), 2, "cold {cold}");
        assert!(fixture.journal().pending.is_none(), "cold {cold}");
    }
}

/// The message appears in the native store seconds after the answer. The wait for its id must not
/// hold the journal lock, or every other process is refused meanwhile.
#[test]
fn the_journal_stays_readable_while_a_send_waits_for_its_message() {
    for cold in [false, true] {
        let fixture = Fixture::new();
        let stored_after = Some(std::time::Duration::from_secs(3));
        let fake = Fake::spawn(&fixture.server_root(), Scenario { cold, store_inputs_after: stored_after, ..Scenario::default() });
        std::thread::scope(|scope| {
            let send = scope.spawn(|| run_writer(&fixture, &[queue_send(FREE, "i1")]).1);
            while fake.sends() == 0 && !send.is_finished() {
                std::thread::yield_now();
            }
            fixture.journal();
            let reply = &send.join().unwrap()[0];
            assert!(reply["result"]["nativeInputMessageId"].is_string(), "cold {cold}: {reply}");
        });
    }
}

#[test]
fn a_held_cold_session_is_refused_before_any_native_call() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(&fixture.server_root(), Scenario { cold: true, ..Scenario::default() });
    let (_, replies) = run_writer(&fixture, &[queue_send(HELD, "i1")]);
    let reply = &replies[0];
    assert_eq!(reply["error"]["code"], -32000, "{reply}");
    assert!(reply["error"]["data"]["reason"].is_string(), "{reply}");
    assert_eq!(fake.connections(), 0);
    assert_eq!(fake.sends(), 0);
}

#[test]
fn a_refused_attach_keeps_the_owned_draft_for_the_next_send() {
    let fixture = Fixture::new();
    // Counted from the draft's creation. The first send reads three times: the permission
    // check attaches (1) and reads the loaded session (2), then the owned draft's attach (3).
    // The third read is refused before any native send.
    let fake = Fake::spawn(
        &fixture.server_root(),
        Scenario { fail_read_at: Some(3), ..Scenario::default() },
    );
    let cwd = fixture.cwd.to_str().unwrap();
    register_projects(&fixture.server_root(), &[("proj-work", cwd)]);
    let create = json!({"jsonrpc":"2.0","id":5,"method":"createSession","params":{"options":{"cwd":cwd,"name":"draft"}}});
    let automated = json!({"inputId":"d1","message":"hi","queue":true,"origin":"automation"});
    let (_, replies) = run_writer(
        &fixture,
        &[create, send_request(NEW_SESSION, automated.clone()), send_request(NEW_SESSION, automated)],
    );
    assert_eq!(fake.creates(), 1, "create reply: {}", replies[0]);
    assert_eq!(replies[1]["error"]["code"], -32000, "refused attach: {}", replies[1]);
    assert_eq!(replies[2]["result"]["ok"], true, "draft authority kept: {}", replies[2]);
    assert_eq!(fake.sends(), 1);
}

#[test]
fn the_cold_handoff_is_advertised_only_together_with_the_writer() {
    let fixture = Fixture::new();
    let (init, _) = run_writer(&fixture, &[]);
    let caps = &init["result"]["capabilities"];
    assert_eq!(caps["nativeAutomaticContinuation"], COLD_CONTINUATION, "{init}");
    assert!(
        caps["methods"].as_array().unwrap().contains(&json!("getQueuedContinuationState")),
        "{init}"
    );
}

#[test]
fn a_failure_after_the_boundary_stays_pending_and_is_not_repeated() {
    let fixture = Fixture::new();
    // The restored session still holds a queued item: the cold proof fails after the boundary,
    // before any native send. The outcome is unknown, so the input stays pending.
    let first = Fake::spawn(
        &fixture.server_root(),
        Scenario { cold: true, queue_not_empty: true, ..Scenario::default() },
    );
    let (_, replies) = run_writer(&fixture, &[queue_send(FREE, "i1")]);
    assert_eq!(replies[0]["error"]["code"], -32001, "{}", replies[0]);
    assert_eq!(first.subscribes(), 1);
    assert_eq!(first.sends(), 0, "nothing was sent after the boundary");
    assert!(fixture.journal().pending.is_some(), "the unknown input is pending");

    let second = Fake::spawn(&fixture.server_root(), Scenario { cold: true, ..Scenario::default() });
    let (_, replies) = run_writer(&fixture, &[queue_send(FREE, "i1")]);
    assert_eq!(replies[0]["error"]["code"], -32000, "{}", replies[0]);
    assert_eq!(second.subscribes(), 0, "a repeat does not cross the boundary again");
    assert_eq!(second.sends(), 0);
}

#[test]
fn a_busy_journal_refuses_a_cold_send_with_its_reason_and_no_lifecycle_call() {
    let fixture = Fixture::new();
    // Another input is pending: its send left the journal unsettled.
    let store = herder::application::adapter_lease::Store::new(&fixture.state, "local", "zcode-official").unwrap();
    let journal = store.load().unwrap();
    let _ = store.send(&journal, FREE, "send:other", || Err(std::io::Error::other("unknown")));
    let fake = Fake::spawn(&fixture.server_root(), Scenario { cold: true, ..Scenario::default() });
    let (_, replies) = run_writer(&fixture, &[queue_send(FREE, "i1")]);
    let reply = &replies[0];
    assert_eq!(reply["error"]["code"], -32000, "{reply}");
    assert!(reply["error"]["data"]["reason"].as_str().is_some_and(|r| !r.is_empty()), "{reply}");
    assert_eq!(fake.subscribes(), 0, "a closed journal crosses no lifecycle boundary");
    assert_eq!(fake.sends(), 0);
    assert_eq!(fixture.journal().pending.as_deref(), Some("send:other"), "the other input stays pending");
}

#[test]
fn a_restored_draft_is_sent_and_recorded() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(
        &fixture.server_root(),
        Scenario { cold: true, cold_draft: true, ..Scenario::default() },
    );
    let (_, replies) = run_writer(&fixture, &[queue_send(FREE, "i1")]);
    let reply = &replies[0];
    assert_eq!(reply["result"]["ok"], true, "{reply}");
    assert_eq!(fake.subscribes(), 1);
    assert_eq!(fake.sends(), 1);
    let journal = fixture.journal();
    assert!(journal.pending.is_none(), "{journal:?}");
    assert_eq!(journal.sessions.values().filter(|s| s.as_str() == FREE).count(), 1);
}

#[test]
fn a_refusal_before_the_boundary_clears_the_mark_so_the_same_input_can_be_repeated() {
    let fixture = Fixture::new();
    // The second readSession is the preparation's first read, after the mark is written and
    // before the lifecycle boundary: a proven refusal.
    let first = Fake::spawn(
        &fixture.server_root(),
        Scenario { cold: true, refuse_read_any_at: Some(2), ..Scenario::default() },
    );
    let (_, replies) = run_writer(&fixture, &[queue_send(FREE, "i1")]);
    assert_eq!(replies[0]["error"]["code"], -32000, "{}", replies[0]);
    assert!(replies[0]["error"]["data"]["reason"].is_string(), "{}", replies[0]);
    assert_eq!(first.subscribes(), 0, "refused before the boundary");
    assert_eq!(first.sends(), 0);
    let journal = fixture.journal();
    assert!(journal.pending.is_none(), "a proven refusal leaves nothing pending: {journal:?}");
    assert!(journal.sessions.is_empty(), "{journal:?}");

    let second = Fake::spawn(&fixture.server_root(), Scenario { cold: true, ..Scenario::default() });
    let (_, replies) = run_writer(&fixture, &[queue_send(FREE, "i1")]);
    assert_eq!(replies[0]["result"]["ok"], true, "the same input is repeatable: {}", replies[0]);
    assert_eq!(second.sends(), 1);
}

#[test]
fn a_cold_send_with_an_attachment_without_a_path_is_refused_before_the_journal_and_the_boundary() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(&fixture.server_root(), Scenario { cold: true, ..Scenario::default() });
    // The attachment has no path: the refusal is proven before the journal mark and the lifecycle
    // boundary, so nothing stays pending and the next input goes through.
    let bad = send_request(FREE, json!({"inputId": "i1", "message": "hi", "queue": true, "images": [{}]}));
    let (_, replies) = run_writer(&fixture, &[bad, queue_send(FREE, "i2")]);
    let refused = &replies[0];
    assert_eq!(refused["error"]["code"], -32000, "a proven refusal, not unknown: {refused}");
    assert!(refused["error"]["data"]["reason"].as_str().is_some_and(|r| r.contains("путь")), "{refused}");
    assert_eq!(replies[1]["result"]["ok"], true, "the next send passes: {}", replies[1]);
    assert_eq!(fake.subscribes(), 1, "only the valid send crosses the boundary");
    assert_eq!(fake.sends(), 1);
    let journal = fixture.journal();
    assert!(journal.pending.is_none(), "{journal:?}");
    assert_eq!(journal.sessions.values().filter(|s| s.as_str() == FREE).count(), 1, "{journal:?}");
}

/// ZCode answers `Session is not active` to both message reads of a session that is not loaded.
/// Its history is still in the native store, and that is what the caller gets.
#[test]
fn the_messages_of_an_unloaded_session_are_read_from_the_native_store() {
    let fixture = Fixture::new();
    index_task(&fixture.home, FREE, &fixture.cwd);
    store_history(&fixture.native_db(), FREE, &["first", "second", "third"]);
    let fake = Fake::spawn(&fixture.server_root(), Scenario { cold: true, ..Scenario::default() });
    let read = |id: u64, limit: u64| {
        json!({"jsonrpc":"2.0","id":id,"method":"getSessionMessages","params":{"id":FREE,"limit":limit}})
    };
    let (_, replies) = run_writer(&fixture, &[read(3, 50), read(4, 2)]);
    let texts = |reply: &Value| -> Vec<String> {
        let rows = reply["result"].as_array().unwrap_or_else(|| panic!("{reply}"));
        rows.iter().map(|row| row["text"].as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(texts(&replies[0]), ["first", "second", "third"]);
    assert_eq!(texts(&replies[1]), ["second", "third"], "the newest page, oldest first");
    assert_eq!(replies[0]["result"][0]["role"], "user");
    assert_eq!(replies[0]["result"][1]["role"], "assistant");
    assert_eq!(fake.subscribes(), 0, "a read never loads the session");
}
