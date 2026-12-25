use super::*;

#[test]
fn recorded_callback_is_skipped_before_native_history_read() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE settings(scope TEXT, setting_key TEXT, value_json TEXT);")
        .unwrap();
    let child = "session:child";
    let turn = "enrolled-user";
    let key=completion::outbox_key(child,turn);
    db.execute(
        "INSERT INTO settings(scope,setting_key,value_json) VALUES (?1,?2,?3)",
        rusqlite::params![
            "completion-outbox-v1",
            &key,
            json!({
                "item": {"child":child,"parent":"claude-web:parent","event_id":turn,
                    "request_key":key,"payload":{}},
                "attempts":0,"ready_at":0,"finished":false,"receipt":null
            })
            .to_string()
        ],
    )
    .unwrap();
    assert!(callback_recorded_in(&db, child, turn));
    assert!(!callback_recorded_in(&db, child, "another-turn"));
    assert!(skip_recorded_before_native_read(true, true));
}

#[test]
fn codex_recovery_is_not_skipped_for_an_existing_outbox_row() {
    assert!(!skip_recorded_before_native_read(false, true));
}
