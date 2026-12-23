//! Attachments and the synchronous send on the built binary, against the fake native server.
//! A queued send carries `payload.attachments` on the live and the cold path; an image without
//! a path is refused with its reason before any native call. The synchronous send waits for
//! the native turn and reports the native user message id; a turn that fails after admission
//! is reported and never sent again.
#[path = "support/zcode_fake.rs"]
mod zcode_fake;

use serde_json::{Value, json};
use zcode_fake::*;

fn image() -> Value {
    json!({"path": "/work/pic.png", "fileName": "pic.png", "mimeType": "image/png", "bytes": "aGk="})
}

fn queued_with_image(session: &str, input: &str) -> Value {
    send_request(session, json!({"inputId": input, "message": "look", "queue": true, "images": [image()]}))
}

/// A native user message anchored to the input, as the native store writes it.
fn add_user_message(fixture: &Fixture, session: &str, input: &str) {
    let db = rusqlite::Connection::open(fixture.native_db()).unwrap();
    let data = json!({"role": "user", "anchor": {"sourceCommandId": input}}).to_string();
    db.execute(
        "insert into message values(?1, ?2, 1, 0, 0, ?3)",
        [session, &format!("msg-{input}"), &data],
    )
    .unwrap();
}

#[test]
fn a_queued_send_with_images_carries_them_in_the_envelope() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let (_, replies) = run_writer(&fixture, &[queued_with_image(FREE, "a1")]);
    assert_eq!(replies[0]["result"]["ok"], true, "{}", replies[0]);
    let attachments = &fake.sent()[0]["payload"]["attachments"];
    assert_eq!(attachments.as_array().map(Vec::len), Some(1), "{attachments}");
    assert_eq!(attachments[0]["ref"], "/work/pic.png", "{attachments}");
    assert_eq!(attachments[0]["mime"], "image/png", "{attachments}");
}

#[test]
fn a_cold_queued_send_with_images_carries_them_too() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(&fixture.server_root(), Scenario { cold: true, ..Scenario::default() });
    let (_, replies) = run_writer(&fixture, &[queued_with_image(FREE, "a1")]);
    assert_eq!(replies[0]["result"]["ok"], true, "{}", replies[0]);
    assert_eq!(fake.subscribes(), 1);
    assert_eq!(fake.sent()[0]["payload"]["attachments"][0]["ref"], "/work/pic.png");
}

#[test]
fn an_image_without_a_path_is_refused_with_its_reason_before_any_native_send() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let bad = send_request(FREE, json!({"inputId": "a2", "message": "x", "queue": true, "images": [{"fileName": "x"}]}));
    let (_, replies) = run_writer(&fixture, &[bad]);
    assert_eq!(replies[0]["error"]["code"], -32000, "{}", replies[0]);
    let reason = replies[0]["error"]["data"]["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("Вложение 0"), "{}", replies[0]);
    assert_eq!(fake.sends(), 0);
    assert!(fixture.journal().pending.is_none());
}

#[test]
fn a_sync_send_reports_the_native_turn_and_user_message() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(
        &fixture.server_root(),
        Scenario { turn_event: Some("turn.started"), ..Scenario::default() },
    );
    // The native command is the normalized automation id; the user message is anchored to it.
    add_user_message(&fixture, FREE, "agent-herder:auto:s1");
    let (_, replies) = run_writer(&fixture, &[send_request(FREE, json!({"inputId": "s1", "message": "hi", "queue": false}))]);
    let reply = &replies[0]["result"];
    assert_eq!(reply["ok"], true, "{}", replies[0]);
    assert_eq!(reply["turnId"], "turn-1", "{}", replies[0]);
    assert_eq!(reply["nativeInputMessageId"], "msg-agent-herder:auto:s1", "{}", replies[0]);
    assert_eq!(fake.prompts(), 1);
    assert!(fixture.journal().pending.is_none());
}

#[test]
fn a_turn_that_fails_after_admission_is_reported_and_never_sent_again() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(
        &fixture.server_root(),
        Scenario { turn_event: Some("turn.failed"), ..Scenario::default() },
    );
    let (_, replies) = run_writer(&fixture, &[send_request(FREE, json!({"inputId": "s2", "message": "hi", "queue": false}))]);
    let error = &replies[0]["error"];
    assert_eq!(error["data"]["admitted"], true, "{}", replies[0]);
    assert_eq!(error["data"]["nonRetryable"], true, "{}", replies[0]);
    assert!(error["data"]["reason"].is_string(), "{}", replies[0]);
    assert_eq!(fake.prompts(), 1, "admitted once, never replayed");
}
