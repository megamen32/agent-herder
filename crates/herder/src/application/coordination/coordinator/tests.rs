use super::super::Store;
use serde_json::json;

use super::*;

#[test]
fn quiet_window_and_restart_preserve_exact_batch() {
    let path = super::super::fixture_path();
    let store = Store::new(&path);
    let flush = json!({"action":"flush","project":"A","batchId":"b"});
    store
        .digest_at(json!({"action":"presence","project":"A","quietMs":100}), 10)
        .unwrap();
    let queue = json!({"action":"queue","project":"A","id":"a","text":"first"});
    assert_eq!(store.digest_at(queue.clone(), 11).unwrap()["queued"], true);
    store.digest_at(queue, 12).unwrap();
    assert_eq!(store.digest_at(flush.clone(), 109).unwrap()["held"], true);
    assert_eq!(
        store.digest_at(flush.clone(), 110).unwrap()["digest"],
        "first"
    );
    let reopened = Store::new(&path);
    reopened
        .digest_at(
            json!({"action":"queue","project":"A","id":"c","text":"second"}),
            111,
        )
        .unwrap();
    assert_eq!(reopened.digest_at(flush, 112).unwrap()["digest"], "first");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn citations_reference_original_accepted_text() {
    let path = super::super::fixture_path();
    let store = Store::new(&path);
    let source = Source {
        harness: "codex".into(),
        session_id: "a".into(),
        cwd: "/A".into(),
    };
    store
        .record_human_input(&source, "composer:a", "original", 100)
        .unwrap();
    store
        .record_human_input(&source, "composer:a", "changed", 200)
        .unwrap();
    let envelope = store
        .render_citations(
            "delegate",
            &[Citation {
                source,
                event_id: "composer:a".into(),
            }],
            |_| true,
        )
        .unwrap();
    let result = store
        .human_messages(json!({"envelope":envelope}), |_| true)
        .unwrap();
    assert_eq!(result["verified"], true);
    assert_eq!(result["humanMessages"][0]["text"], "original");
    assert_eq!(
        store
            .human_messages(json!({"envelope":envelope}), |_| false)
            .unwrap_err()
            .0,
        "session_grant_required"
    );
    std::fs::remove_file(path).unwrap();
}
