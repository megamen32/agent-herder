use super::*;
use crate::application::deferred::{DeferredMessage, State, Storage};

#[test]
fn deferred_invalid_snapshots_fail_closed() {
    assert!(decode(br#"{"version":3,"messages":[]}"#).is_err());
    assert!(digest("not-hex").is_err());
    assert!(digest(&"z".repeat(64)).is_err());
}

#[test]
fn deferred_legacy_format_is_migrated() {
    let data = br#"{"version":1,"messages":[{"id":"a","sessionId":"s","message":"hello","createdAt":"2025-01-01T00:00:00.000Z","harness":"codex","taskOptions":{"model":"x"}},{"id":"b","sessionId":"s","message":"active","createdAt":"2025-01-01T00:00:00.000Z","activeTurn":{"harness":"codex","identity":"i","inputId":"input","digest":"000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f","expiresAt":1735689900000,"state":"pending"}}]}"#;
    let (revision, inbox) = decode(data).unwrap();
    assert_eq!(revision, 0);
    assert_eq!(inbox.messages[0].created_at, 1735689600000);
    assert_eq!(inbox.messages[0].state, State::Pending);
    assert_eq!(
        inbox.messages[0].task_options.as_ref().unwrap()["model"],
        "x"
    );
    assert_eq!(inbox.active[0].digest[31], 31);
}

#[test]
fn deferred_competing_writers_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.json");
    let store = FileStorage::new(path.clone());
    let (_, mut inbox) = store.load().unwrap();
    inbox.messages.push(DeferredMessage {
        id: "1".into(),
        session_id: "s".into(),
        harness: None,
        message: "hello".into(),
        created_at: 1,
        task_options: None,
        state: State::Sending,
    });
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let path = path.clone();
            let inbox = inbox.clone();
            std::thread::spawn(move || FileStorage::new(path).compare_exchange(0, &inbox).unwrap())
        })
        .collect();
    assert_eq!(
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(|won| *won)
            .count(),
        1
    );
    let (revision, recovered) = FileStorage::new(path).load().unwrap();
    assert_eq!(revision, 1);
    assert_eq!(recovered, inbox);
}
