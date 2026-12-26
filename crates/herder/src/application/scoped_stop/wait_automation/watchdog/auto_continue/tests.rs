use super::*;
use crate::mcp::catalog::DeliveryPeer;

fn record(parent: Option<(&str, &str)>, callback_disabled: bool) -> AttributionRecord {
    let peer = parent.map(|(harness, host_id)| DeliveryPeer {
        host_id: host_id.into(),
        harness: harness.into(),
        native_session_id: "session_parent".into(),
    });
    AttributionRecord {
        callback_disabled,
        created_by_session: peer.clone(),
        parent_session: peer,
        first_delivered_by_session: None,
        created_by_label: None,
    }
}

mod readiness;

#[test]
fn a_parent_attribution_continues_and_a_muted_or_root_session_does_not() {
    let agent = record(Some(("codex", "node")), false);
    let (root, silent, chat, muted_chat, misplaced) = (
        record(None, false),
        record(Some(("codex", "node")), true),
        record(Some(("claude", "claude-web")), false),
        record(Some(("claude", "claude-web")), true),
        record(Some(("claude", "node")), false),
    );
    for (record, notify) in [
        (&agent, true),
        (&root, false),
        (&silent, false),
        (&chat, true),
        (&muted_chat, false),
        (&misplaced, true),
    ] {
        assert_eq!(notify_parent(record, false), notify, "{record:?}");
    }
}

#[test]
fn a_claude_web_enrollment_is_independent_of_the_stored_parent_opt_out() {
    let mut chat = record(Some(("claude", "claude-web")), false);
    chat.created_by_session = None;
    for (disabled, enrolled, notify) in [
        (false, false, false),
        (true, false, false),
        (false, true, true),
        (true, true, true),
    ] {
        chat.callback_disabled = disabled;
        let audience = notify_parent(&chat, enrolled);
        assert_eq!(audience, notify);
        assert!(crate::domain::auto_continue::enabled(
            crate::domain::auto_continue::Mode::All, Some(audience),
        ));
    }
    assert!(notify_parent(&record(None, false), true));
    assert!(notify_parent(&record(None, true), true));
    assert!(!notify_parent(&record(None, false), false));
}

#[test]
fn a_finished_answer_or_a_watchdog_that_gave_up_asks_for_one_callback() {
    for (readiness, expected) in [
        (Readiness::Planned(Plan::Continue, "x"), None),
        (Readiness::Planned(Plan::Wait, "x"), None),
        (
            Readiness::Planned(Plan::Stop, " done \n"),
            Some(("stop", "done".to_owned())),
        ),
        (
            Readiness::GaveUp(NOT_DELIVERED),
            Some(("ask", NOT_DELIVERED.to_owned())),
        ),
        (
            Readiness::GaveUp(NOT_CONFIRMED),
            Some(("ask", NOT_CONFIRMED.to_owned())),
        ),
    ] {
        assert_eq!(readiness_callback(readiness), expected);
    }
}
