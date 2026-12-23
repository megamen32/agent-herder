//! An ask whose prompt the child already accepted must never send that prompt again. The accepted prompt is
//! named by the delivery receipt (`turn_id`); what is not known is only how the child answered. So when the wait
//! runs out (idle timeout) or a read fails, the ask reads on or ends, but it does not deliver the prompt a second
//! time: a second delivery lands as a duplicate message in the child's chat (live 23.12: the retry after an idle
//! timeout was about to send the prompt again into a chat that already held it and its answer).
//! Pure decisions over the dispatch state; the effects stay in `app_ask_poll`/`app_ask_fail`.
use super::{WorkflowCompletion, digest};
use serde_json::Value;

/// What an idle timeout makes of an ask whose prompt was accepted.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum AtTimeout {
    /// Not an ask this rule decides: go on as before (probe, retry, wall clock, question, no receipt).
    Continue,
    /// The child's chat stood still for the whole idle window with an answer in it: that answer is final by
    /// stability (no activity for `idle_ms`), not by an explicit end-of-turn mark.
    Complete(WorkflowCompletion),
    /// The prompt is accepted and the chat stood still without any answer: say so, and do not send again.
    NoAnswer(String),
}

/// Pure: the prompt was accepted by the child (its receipt is known) and the turn did not end in a failure.
pub(super) fn prompt_accepted(dispatch: &Value) -> bool {
    dispatch["dispatched"] == true
        && dispatch["turn_id"].as_str().is_some_and(|turn| !turn.is_empty())
        && dispatch["terminal_turn"] != true
}

/// Pure: the prompt was sent but its outcome is not known (a receipt is awaited and none came): it may be in the
/// chat. Not a reason to send it again; reading the chat for it comes first, and while that is not possible the ask
/// waits or ends with an error.
pub(super) fn delivery_uncertain(dispatch: &Value) -> bool {
    dispatch["dispatched"] == true
        && dispatch["awaiting_receipt"] == true
        && dispatch["turn_id"].as_str().is_none_or(str::is_empty)
        && dispatch["terminal_turn"] != true
}

/// Pure: whether a failed ask may deliver its prompt again. Never when the prompt was accepted, or may have been
/// (unknown outcome), unless the turn failed by itself (an observed failure of the turn, a refusal before it ran, or
/// no dispatch at all keep the retry).
pub(super) fn may_resend(dispatch: Option<&Value>) -> bool {
    dispatch.is_none_or(|dispatch| !prompt_accepted(dispatch) && !delivery_uncertain(dispatch))
}

/// Pure: the decision at an idle timeout. `error` is what `ask_timeout` says. The first idle timeout of a turn is
/// answered by the status probe in the same turn (it is not the prompt again); only when the chat is still silent
/// after the probe (`idle_probe`) the ask ends by what the chat holds.
pub(super) fn at_timeout(dispatch: &Value, error: Option<&str>) -> AtTimeout {
    let Some(error) = error.filter(|error| error.starts_with("idle timeout")) else { return AtTimeout::Continue };
    if delivery_uncertain(dispatch) {
        return AtTimeout::NoAnswer(format!("prompt delivery outcome unknown, not sent again: {error}"));
    }
    if dispatch["idle_probe"] != true || !prompt_accepted(dispatch) {
        return AtTimeout::Continue;
    }
    match dispatch["last_assistant"].as_str().map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => AtTimeout::Complete(WorkflowCompletion {
            message_id: format!("stable:{}", digest(text.as_bytes())),
            text: text.to_owned(),
        }),
        None => AtTimeout::NoAnswer(format!("prompt accepted, no answer: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn accepted() -> Value {
        json!({"dispatched": true, "idle_probe": true, "turn_id": "ahap-receipt:v1:{\"kind\":\"message\",\"native_id\":\"58a08dd2\"}", "last_assistant": "ЛИМОН-1367"})
    }
    const IDLE: &str = "idle timeout: no child activity for 280000 ms";

    #[test]
    fn table_an_accepted_prompt_is_read_on_or_ended_never_sent_again() {
        let no_answer = |dispatch: Value| AtTimeout::NoAnswer(format!("prompt accepted, no answer: {IDLE}")).eq(&at_timeout(&dispatch, Some(IDLE)));
        // The recorded state of job-3d25c7a2 (23.12): accepted, answered, idle timeout.
        match at_timeout(&accepted(), Some(IDLE)) {
            AtTimeout::Complete(done) => assert_eq!(done.text, "ЛИМОН-1367"),
            other => panic!("{other:?}"),
        }
        // Accepted, nothing said: an error, not a second delivery.
        let mut silent = accepted();
        silent["last_assistant"] = Value::Null;
        assert!(no_answer(silent.clone()));
        silent["last_assistant"] = json!("   ");
        assert!(no_answer(silent));
        // Sent with an unknown outcome: ended with an error that says so, whatever the idle probe did.
        let unknown = json!({"dispatched": true, "awaiting_receipt": true, "turn_id": null, "last_assistant": "an older turn's answer"});
        assert!(matches!(at_timeout(&unknown, Some(IDLE)), AtTimeout::NoAnswer(error) if error.contains("outcome unknown")));
        // Not decided here: no receipt, a failed turn, no dispatch, a wall clock, no timeout at all.
        let mut lost = accepted();
        lost["turn_id"] = Value::Null;
        let mut failed = accepted();
        failed["terminal_turn"] = json!(true);
        let mut undispatched = accepted();
        undispatched["dispatched"] = json!(false);
        // The first idle timeout is the probe's: the status nudge goes first, nothing is decided yet.
        let mut unprobed = accepted();
        unprobed["idle_probe"] = json!(false);
        for (dispatch, error) in [
            (lost, Some(IDLE)),
            (failed, Some(IDLE)),
            (undispatched, Some(IDLE)),
            (unprobed, Some(IDLE)),
            (accepted(), Some("wall clock: 600000 ms")),
            (accepted(), None),
        ] {
            assert_eq!(at_timeout(&dispatch, error), AtTimeout::Continue, "{dispatch} {error:?}");
        }
    }

    #[test]
    fn table_a_failed_ask_resends_only_when_the_prompt_never_landed_or_the_turn_failed() {
        let mut failed = accepted();
        failed["terminal_turn"] = json!(true);
        let mut lost = accepted();
        lost["turn_id"] = Value::Null;
        for (dispatch, resend) in [
            (None, true),
            (Some(accepted()), false),
            (Some(failed), true),
            (Some(lost), true),
            (Some(json!({"dispatched": false})), true),
            // Sent, outcome unknown (a receipt is awaited): it may be in the chat, so it is not sent again.
            (Some(json!({"dispatched": true, "awaiting_receipt": true, "turn_id": null})), false),
            (Some(json!({"dispatched": true, "awaiting_receipt": true, "turn_id": "", "terminal_turn": true})), true),
            (Some(json!({"dispatched": true, "awaiting_receipt": false, "turn_id": null})), true),
        ] {
            assert_eq!(may_resend(dispatch.as_ref()), resend, "{dispatch:?}");
        }
    }
}
