use super::*;
use herder::{adapters::opencode::read::OpenCodeMessage, workflows::WorkflowReadError};

fn message(
    id: &str,
    role: &str,
    text: &str,
    created: f64,
    phase: Option<&'static str>,
) -> OpenCodeMessage {
    OpenCodeMessage {
        id: id.into(),
        parent_id: None,
        role: role.into(),
        text: text.into(),
        created,
        completed: None,
        partial: None,
        phase,
        running_tool: false,
        activity: created,
        error: None,
    }
}

#[test]
fn observes_only_the_finished_assistant_message_of_the_requested_turn() {
    let mut page = OpenCodeSessionMessages {
        session_id: "ses_fixture".into(),
        previous: None,
        next: None,
        messages: vec![
            message("user", "user", "Answer", 1.0, None),
            message("intermediate", "assistant", "I will check", 2.0, None),
        ],
    };
    let observe =
        |page: &OpenCodeSessionMessages| opencode_observation(Ok(page.clone()), Some("user"), None);
    let intermediate = observe(&page);
    assert!(!intermediate.terminal_turn);
    assert!(intermediate.last_assistant.is_none());

    page.messages
        .insert(0, message("final", "assistant", "PONG", 3.0, Some("stop")));
    let finished = observe(&page);
    assert!(finished.terminal_turn);
    assert_eq!(finished.last_assistant.as_deref(), Some("PONG"));
    assert_eq!(finished.outcome.unwrap().unwrap().message_id, "final");

    page.messages[2].running_tool = true;
    page.messages[2].activity = 4.0;
    let running = observe(&page);
    assert!(!running.terminal_turn);
    assert!(running.outcome.unwrap().is_none());
    assert_eq!(running.activity.as_deref(), Some("4"));

    assert!(!opencode_observation(Ok(page.clone()), Some("another_turn"), None).terminal_turn);

    page.messages[2].running_tool = false;
    let failed_message = &mut page.messages[0];
    failed_message.phase = None;
    failed_message.completed = Some(5.0);
    failed_message.error = Some(json!({"status":401,"message":"provider rejected the request"}));
    let failed = observe(&page);
    assert!(failed.terminal_turn);
    assert!(failed.outcome.is_err());
}

#[test]
fn callback_turn_uses_the_enrolled_user_message_id() {
    let mut messages = vec![
        message("assistant", "assistant", "failed", 2.0, None),
        message("enrolled-user", "user", "work", 1.0, None),
        message("queued-user", "user", "next", 3.0, None),
        message("queued-tool", "assistant", "working", 4.0, None),
    ];
    messages[0].completed = Some(2.0);
    messages[0].error = Some(json!({
        "type": "unrecognized_provider",
        "message":"provider rejected the request"
    }));
    messages[0].parent_id = Some("enrolled-user".into());
    messages[3].parent_id = Some("queued-user".into());
    messages[3].running_tool = true;

    let turn = opencode_native_turn(&messages, false, Some("enrolled-user")).unwrap();
    assert_eq!(turn.turn_id, "enrolled-user");
    assert_eq!(
        turn.status,
        herder::application::scoped_stop::NativeTurnStatus::Failed
    );
    assert_eq!(turn.last_assistant.as_deref(), Some("failed"));
    assert_eq!(
        turn.failure.as_deref(),
        Some("FAILED (unrecognized_provider): provider rejected the request")
    );
}

#[test]
fn maps_read_failures_to_workflow_observations() {
    for (error, expected) in [
        (
            "OpenCode message history returned HTTP 404",
            WorkflowReadError::SessionMissing,
        ),
        ("transport timed out", WorkflowReadError::Timeout),
    ] {
        let observation = opencode_observation(Err(ReadError(error.into())), None, None);
        assert_eq!(observation.read_error, Some(expected));
        assert!(!observation.terminal_turn);
    }
}

#[test]
fn workflow_error_keeps_http_status_for_retry_classification() {
    let mut failed = message("failed", "assistant", "", 2.0, None);
    failed.completed = Some(2.0);
    failed.error = Some(json!({"type":"provider.internal","status":503}));
    let observation = opencode_observation(
        Ok(OpenCodeSessionMessages {
            session_id: "ses_fixture".into(),
            previous: None,
            next: None,
            messages: vec![message("user", "user", "work", 1.0, None), failed],
        }),
        Some("user"),
        None,
    );

    assert!(observation.outcome.unwrap_err().contains("503"));
}
