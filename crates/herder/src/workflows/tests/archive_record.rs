//! A chat that a workflow opened for one answer leaves the list although the listing cannot say that it rests.
use super::super::archive_sweep::Cache;
use super::*;
use crate::application::coordination::channel_store::ChannelStore;

const NOW_MS: u64 = 1_800_000_000_000;
const HOUR: u64 = 3_600_000;

/// One listed row per chat, as server-100 showed them on 31.12; keeps the chats it was asked to archive.
struct Listing {
    rows: Vec<Value>,
    archived: std::sync::Mutex<Vec<String>>,
}

impl ApplicationPort for Listing {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: catalog::Request) -> crate::mcp::transport::ApplicationFuture<'a> {
        let answer = match request {
            catalog::Request::Sessions(catalog::Sessions::List { .. }) => json!({"sessions": self.rows}),
            catalog::Request::Session(catalog::Session::Archive { session_ref, .. }) => {
                self.archived.lock().unwrap().push(session_ref);
                json!({"ok": true})
            }
            // One chat still shows its messages: the owner typed into it after the answer.
            catalog::Request::Session(catalog::Session::Messages { session_ref, .. }) if session_ref == "session:owner-went-on" => {
                json!({"messages": [{"role": "user", "id": "ask"}, {"role": "assistant", "id": "answer"}, {"role": "user", "id": "mine"}]})
            }
            // A chat without a tab has no readable history.
            _ => json!({"code": "no_mounted_tab"}),
        };
        Box::pin(async move { Some(CallToolResult::structured(answer)) })
    }
}

#[tokio::test]
async fn an_answered_one_off_chat_is_archived_whatever_its_listed_status_says() {
    let directory = tempfile::tempdir().unwrap();
    let app = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
    let asked = NOW_MS - HOUR;
    let moved = chrono::DateTime::from_timestamp_millis(asked as i64).unwrap().to_rfc3339();
    let recent = chrono::DateTime::from_timestamp_millis(NOW_MS as i64 - 60_000).unwrap().to_rfc3339();
    // (session, listed status, last activity, answered)
    let chats = [
        ("session:no-tab", "unknown", None, true),
        ("session:stale-running", "running", Some(&moved), true),
        ("session:idle-unreadable", "idle", Some(&moved), true),
        ("session:at-work", "running", Some(&moved), false),
        ("session:just-continued", "running", Some(&recent), true),
        ("session:owner-went-on", "running", Some(&moved), true),
    ];
    let (mut dispatch, mut journal, mut rows) = (json!({}), json!({}), vec![]);
    for (index, (session, status, last, answered)) in chats.iter().enumerate() {
        let key = format!("{index}:agent.ask");
        dispatch[&key] = json!({"session_ref": session, "created_child": true, "hand_out_item": null,
            "child_instance": "pro", "harness": "chatgpt", "dispatched_at": asked,
            "turn_id": "ask"});
        if *answered {
            journal[&key] = json!({"settlement": {"order": index, "result": {"ok": true, "value": "kind", "rev": 2, "issued_rev": 1}}});
        }
        rows.push(json!({"session_ref": session, "status": status, "lastActivity": last}));
    }
    let job = app.jobs.start("workflow", "one-answer-chats", None).unwrap();
    app.jobs.update(&job.id, |job| job.result = Some(json!({"dispatch": dispatch, "journal": journal}))).unwrap();
    let listing = Arc::new(Listing { rows, archived: Default::default() });
    let _ = app.host.as_ref().unwrap().reads.set(listing.clone());

    let mut cache = Cache::default();
    cache.record(&app, &app.jobs.get(&job.id).unwrap().unwrap());
    cache.sweep(&app, &ChannelStore::new(directory.path().join("channels")), NOW_MS, 60).await;

    let mut archived = listing.archived.lock().unwrap().clone();
    archived.sort();
    assert_eq!(archived, ["session:idle-unreadable", "session:no-tab", "session:stale-running"]);
}

/// The run stops a child whose ask failed, so the listing says "stopped by a human" of a chat nobody will ask again.
#[tokio::test]
async fn a_one_answer_chat_its_run_stopped_is_archived_and_other_held_chats_stay() {
    let directory = tempfile::tempdir().unwrap();
    let app = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
    let asked = NOW_MS - HOUR;
    // (session, listed status, ask failed, work item)
    let chats = [
        ("session:failed-running", "running", true, None),
        ("session:failed-unknown", "unknown", true, None),
        ("session:stopped-mid-ask", "unknown", false, None),
        ("session:stopped-work", "idle", true, Some(json!(["topic", "item"]))),
    ];
    let (mut dispatch, mut journal, mut rows) = (json!({}), json!({}), vec![]);
    for (index, (session, status, failed, item)) in chats.iter().enumerate() {
        let key = format!("{index}:agent.ask");
        dispatch[&key] = json!({"session_ref": session, "created_child": true, "hand_out_item": item,
            "child_instance": "pro", "harness": "chatgpt", "dispatched_at": asked, "turn_id": "ask"});
        if *failed {
            journal[&key] = json!({"settlement": {"order": index, "result": {"ok": false, "error": "wall clock limit", "rev": 2, "issued_rev": 1}}});
        }
        rows.push(json!({"session_ref": session, "status": status, "human_stop": {"held": true}}));
    }
    let job = app.jobs.start("workflow", "stopped-chats", None).unwrap();
    app.jobs.update(&job.id, |job| job.result = Some(json!({"dispatch": dispatch, "journal": journal}))).unwrap();
    let listing = Arc::new(Listing { rows, archived: Default::default() });
    let _ = app.host.as_ref().unwrap().reads.set(listing.clone());

    let mut cache = Cache::default();
    cache.record(&app, &app.jobs.get(&job.id).unwrap().unwrap());
    cache.sweep(&app, &ChannelStore::new(directory.path().join("channels")), NOW_MS, 60).await;

    let mut archived = listing.archived.lock().unwrap().clone();
    archived.sort();
    assert_eq!(archived, ["session:failed-running", "session:failed-unknown"]);
}

/// A short run starts, ends and leaves the live store between two sweeps; its chat must still be known.
#[tokio::test]
async fn a_run_that_left_the_live_store_between_two_sweeps_is_still_read() {
    let directory = tempfile::tempdir().unwrap();
    let app = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
    let mut cache = Cache::default();
    cache.load(&app).unwrap();

    // A run as the store keeps it once it has moved: only in the history file.
    let job = app.jobs.start("workflow", "short-run", None).unwrap();
    let mut finished = app.jobs.get(&job.id).unwrap().unwrap();
    finished.id = "job-moved".into();
    finished.state = JobState::Completed;
    finished.metadata = Some(json!({"dispatch": {"0:agent.ask": {"session_ref": "session:short", "created_child": true}}}));
    let mut line = serde_json::to_vec(&finished).unwrap();
    line.push(b'\n');
    std::fs::write(app.jobs.history_path(), line).unwrap();

    cache.load(&app).unwrap();
    assert!(cache.knows("session:short"));
}
