use super::*;
use crate::adapters::chatgpt::{NormalizedMessage, Role};
use std::time::Duration;

fn message(
    id: &str,
    role: Role,
    status: Option<&str>,
    end_turn: Option<bool>,
) -> NormalizedMessage {
    NormalizedMessage { question: None,
        id: id.into(),
        role,
        text: " hello  world ".into(),
        attachments: vec![],
        create_time: None,
        model: None,
        phase: None,
        completion_status: status.map(str::to_owned),
        end_turn, tools: None, effort: None,
    }
}
fn user(id: &str) -> NormalizedMessage {
    message(id, Role::User, None, None)
}
fn assistant(id: &str) -> NormalizedMessage {
    message(
        id,
        Role::Assistant,
        Some("finished_successfully"),
        Some(true),
    )
}
fn classify(
    messages: &[NormalizedMessage],
    status: Status<'_>,
    expected: Option<&str>,
    now: u64,
    progress: u64,
) -> Turn {
    classify_turn(
        messages,
        status,
        expected,
        Duration::from_secs(now),
        Duration::from_secs(progress),
        Duration::from_secs(1800),
    )
}
#[test]
fn old_ended_is_not_a_new_answer() {
    assert_eq!(
        classify(
            &[assistant("old"), user("u")],
            Status::Ended,
            Some("u"),
            5,
            0
        ),
        Turn::Waiting
    );
}
#[test]
fn running_waits() {
    assert_eq!(
        classify(
            &[user("u"), assistant("a")],
            Status::Running,
            Some("u"),
            5,
            0
        ),
        Turn::Waiting
    );
}
#[test]
fn streaming_waits() {
    assert_eq!(
        classify(
            &[
                user("u"),
                message("a", Role::Assistant, Some("in_progress"), Some(false))
            ],
            Status::Ended,
            Some("u"),
            5,
            0
        ),
        Turn::Waiting
    );
}
#[test]
fn fast_final_completes() {
    assert_eq!(
        classify(&[user("u"), assistant("a")], Status::Ended, Some("u"), 5, 0),
        Turn::Completed {
            assistant_id: "a".into(),
            text_fingerprint: "hello world".into()
        }
    );
}
#[test]
fn missing_expected_user_waits() {
    assert_eq!(
        classify(
            &[user("other"), assistant("a")],
            Status::Ended,
            Some("u"),
            5,
            0
        ),
        Turn::Waiting
    );
}
#[test]
fn intervening_user_fails() {
    assert!(matches!(
        classify(
            &[user("u"), user("other"), assistant("a")],
            Status::Ended,
            Some("u"),
            5,
            0
        ),
        Turn::Failed(_)
    ));
}
#[test]
fn error_fails() {
    assert_eq!(
        classify(&[], Status::Failed("broken"), Some("u"), 5, 0),
        Turn::Failed("broken".into())
    );
}
#[test]
fn timeout_uses_last_progress() {
    assert_eq!(
        classify(&[], Status::Running, Some("u"), 1900, 100),
        Turn::TimedOut
    );
    assert_eq!(
        classify(&[], Status::Running, Some("u"), 1899, 100),
        Turn::Waiting
    );
}
#[test]
fn first_review_uses_last_final_in_supplied_pre_command_history() {
    assert_eq!(
        classify(&[assistant("a"), user("u")], Status::Ended, None, 5, 0),
        Turn::Completed {
            assistant_id: "a".into(),
            text_fingerprint: "hello world".into()
        }
    );
}
#[test]
fn first_review_skips_unfinished_later_answer() {
    let messages = [
        assistant("a"),
        user("u"),
        message("b", Role::Assistant, Some("in_progress"), Some(false)),
    ];
    assert_eq!(
        classify(&messages, Status::Ended, None, 5, 0),
        Turn::Completed {
            assistant_id: "a".into(),
            text_fingerprint: "hello world".into(),
        }
    );
    assert_eq!(
        classify(&messages, Status::Ended, Some("u"), 5, 0),
        Turn::Waiting
    );
}
#[test]
fn missing_end_turn_waits() {
    assert_eq!(
        classify(
            &[
                user("u"),
                message("a", Role::Assistant, Some("finished_successfully"), None)
            ],
            Status::Ended,
            Some("u"),
            5,
            0
        ),
        Turn::Waiting
    );
}
#[test]
fn fingerprint_normalizes_whitespace() {
    assert_eq!(
        fingerprint(" \tHello\n world  "),
        fingerprint("Hello world")
    );
}
#[test]
fn repeated_old_assistant_id_is_not_new() {
    assert_eq!(
        classify(
            &[assistant("old"), user("u"), assistant("old")],
            Status::Ended,
            Some("u"),
            5,
            0
        ),
        Turn::Waiting
    );
}
#[test]
fn failed_message_stops() {
    assert!(matches!(
        classify(
            &[
                user("u"),
                message("a", Role::Assistant, Some("finished_error"), Some(true))
            ],
            Status::Ended,
            Some("u"),
            5,
            0
        ),
        Turn::Failed(_)
    ));
}
