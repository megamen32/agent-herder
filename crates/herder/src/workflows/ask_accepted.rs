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
    /// An answer is there but the turn is still running: keep waiting, with no probe (activity keeps the wait alive).
    Wait,
}

/// What the child's own status says about its turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChildTurn {
    Running,
    Idle,
    /// A chat with no tab of ours: its status is `unknown` / `no_mounted_tab` and only its messages can be read.
    NoTab,
    Unknown,
}

/// Pure: the turn of a child from the result of its `session status`.
pub(super) fn child_turn(status: &Value) -> ChildTurn {
    // A status that its adapter says may lag behind the child (a cached page) says nothing about the turn. No flag: the
    // status is taken as it is (OpenCode and the others).
    if status["status_authoritative"] == false {
        return ChildTurn::Unknown;
    }
    // The page's own stream, from the browser's ring of script events (also for a chat with no tab): a turn that
    // ended for sure is idle, one that runs is running. `ended_guess` is only a guess and says nothing.
    match status["turn"].as_str() {
        Some("running") => return ChildTurn::Running,
        Some("ended") => return ChildTurn::Idle,
        _ => {}
    }
    match status["status"].as_str() {
        Some("running" | "active") => ChildTurn::Running,
        Some("idle" | "completed" | "finished") => ChildTurn::Idle,
        Some("unknown") if status["cacheMiss"] == "no_mounted_tab" => ChildTurn::NoTab,
        _ => ChildTurn::Unknown,
    }
}

/// How long an answer must stay unchanged, with the turn known not to run, before it is taken as final: two reads
/// of the chat a short pause apart, not two idle intervals.
pub(super) const QUIET_MS: u64 = 25_000;

fn answer_of(dispatch: &Value) -> Option<&str> {
    dispatch["last_assistant"].as_str().map(str::trim).filter(|text| !text.is_empty())
}

fn stable_completion(text: &str) -> WorkflowCompletion {
    WorkflowCompletion { message_id: format!("stable:{}", digest(text.as_bytes())), text: text.to_owned() }
}

/// Pure: the answer of an accepted prompt of a child on another owner that stopped changing while its turn is known
/// not to run (`Idle`: `QUIET_MS`): taken as final, with no probe and no wait for the idle timeout.
pub(super) fn when_quiet(dispatch: &Value, turn: ChildTurn, now_ms: u64) -> Option<WorkflowCompletion> {
    let changed_at = dispatch["last_activity_at"].as_u64().or_else(|| dispatch["dispatched_at"].as_u64())?;
    // Only a status that is known to be authoritative and idle ends the wait early. A chat with no tab, a cached page
    // that may lag, a status that says nothing: the answer waits for the idle timeout, never for a short quiet.
    if turn != ChildTurn::Idle {
        return None;
    }
    let wait = QUIET_MS;
    (dispatch["remote"] == true && prompt_accepted(dispatch) && now_ms.saturating_sub(changed_at) >= wait)
        .then(|| answer_of(dispatch).map(stable_completion))
        .flatten()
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
pub(super) fn at_timeout(dispatch: &Value, error: Option<&str>, turn: ChildTurn) -> AtTimeout {
    let Some(error) = error.filter(|error| error.starts_with("idle timeout")) else { return AtTimeout::Continue };
    if delivery_uncertain(dispatch) {
        return AtTimeout::NoAnswer(format!("prompt delivery outcome unknown, not sent again: {error}"));
    }
    if !prompt_accepted(dispatch) {
        return AtTimeout::Continue;
    }
    // A child on another owner that already answered is not nudged: a running turn is waited for, any other state
    // ends the ask by that answer.
    if dispatch["remote"] == true && let Some(text) = answer_of(dispatch) {
        return if turn == ChildTurn::Running { AtTimeout::Wait } else { AtTimeout::Complete(stable_completion(text)) };
    }
    if dispatch["idle_probe"] != true {
        return AtTimeout::Continue;
    }
    match answer_of(dispatch) {
        Some(text) => AtTimeout::Complete(stable_completion(text)),
        None => AtTimeout::NoAnswer(format!("prompt accepted, no answer: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn accepted() -> Value {
        json!({"dispatched": true, "remote": true, "last_activity_at": 1_000_000u64,
            "turn_id": "ahap-receipt:v1:{\"kind\":\"message\",\"native_id\":\"58a08dd2\"}", "last_assistant": "ЯБЛОКО-341"})
    }
    const IDLE: &str = "idle timeout: no child activity for 280000 ms";

    fn completed(decision: AtTimeout) -> String {
        match decision {
            AtTimeout::Complete(done) => done.text,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn table_an_answer_that_stopped_changing_ends_the_ask_without_a_probe() {
        let now = 1_000_000 + QUIET_MS;
        // The job of 23.12: accepted, answered, the turn known not to run, silent for the quiet interval.
        assert_eq!(when_quiet(&accepted(), ChildTurn::Idle, now).map(|done| done.text), Some("ЯБЛОКО-341".to_owned()));
        // Not yet quiet, a running turn, a turn that says nothing (a chat with no tab): wait for the idle timeout.
        assert!(when_quiet(&accepted(), ChildTurn::Idle, now - 1).is_none());
        assert!(when_quiet(&accepted(), ChildTurn::Running, now).is_none());
        assert!(when_quiet(&accepted(), ChildTurn::Unknown, now).is_none());
        // A child that is not on another owner (a local codex) keeps its probe; no receipt, no answer: nothing to end.
        let mut local = accepted();
        local["remote"] = json!(false);
        let mut lost = accepted();
        lost["turn_id"] = Value::Null;
        let mut silent = accepted();
        silent["last_assistant"] = json!("  ");
        for dispatch in [local, lost, silent] {
            assert!(when_quiet(&dispatch, ChildTurn::Idle, now).is_none(), "{dispatch}");
        }
    }

    /// The recorded status of a chat with no tab (tests/fixtures/chatgpt-runner, 22.12): `unknown` / `no_mounted_tab`.
    #[test]
    fn table_only_an_authoritative_idle_status_ends_the_wait_early() {
        let status: Value = serde_json::from_str::<Value>(include_str!("../../tests/fixtures/chatgpt-runner/leader_escape.session_status.json")).unwrap()["result"].clone();
        assert_eq!(child_turn(&status), ChildTurn::NoTab);
        for (status, turn) in [
            (json!({"status": "running"}), ChildTurn::Running),
            (json!({"status": "idle", "turn": "ended"}), ChildTurn::Idle),
            // The cached page of a runner tab says idle while a new turn streams (live 23.12): not a status.
            (json!({"status": "idle", "source": "page_cache", "status_authoritative": false}), ChildTurn::Unknown),
            (json!({"status": "idle", "status_authoritative": true}), ChildTurn::Idle),
            (json!({"status": "unknown", "cacheMiss": "no_mounted_tab", "turn": "ended", "status_authoritative": true}), ChildTurn::Idle),
            (json!({"status": "unknown", "cacheMiss": "no_mounted_tab", "turn": "running", "status_authoritative": true}), ChildTurn::Running),
            (json!({"status": "unknown", "cacheMiss": "no_mounted_tab", "turn": "ended_guess", "status_authoritative": true}), ChildTurn::NoTab),
            (json!({"status": "unknown"}), ChildTurn::Unknown),
            (json!({"status": "unknown", "cacheMiss": "write_in_flight"}), ChildTurn::Unknown),
            (Value::Null, ChildTurn::Unknown),
        ] {
            assert_eq!(child_turn(&status), turn, "{status}");
        }
        let now = 1_000_000 + QUIET_MS;
        assert!(when_quiet(&accepted(), ChildTurn::NoTab, now + 10 * QUIET_MS).is_none(), "a chat with no tab waits for the idle timeout");
        assert!(when_quiet(&accepted(), ChildTurn::Unknown, now + 10 * QUIET_MS).is_none());
    }

    #[test]
    fn table_at_the_idle_timeout_an_answer_is_waited_for_or_taken_never_nudged() {
        // Answer there, turn not known to run or known idle: taken at once (no probe).
        assert_eq!(completed(at_timeout(&accepted(), Some(IDLE), ChildTurn::Unknown)), "ЯБЛОКО-341");
        assert_eq!(completed(at_timeout(&accepted(), Some(IDLE), ChildTurn::Idle)), "ЯБЛОКО-341");
        // A turn that runs is waited for, with no probe either.
        assert_eq!(at_timeout(&accepted(), Some(IDLE), ChildTurn::Running), AtTimeout::Wait);
        // Nothing answered yet: the probe goes first (Continue), and only a silent chat after it is an error.
        let mut silent = accepted();
        silent["last_assistant"] = Value::Null;
        assert_eq!(at_timeout(&silent, Some(IDLE), ChildTurn::Unknown), AtTimeout::Continue);
        silent["idle_probe"] = json!(true);
        assert!(matches!(at_timeout(&silent, Some(IDLE), ChildTurn::Unknown), AtTimeout::NoAnswer(error) if error.contains("no answer")));
        // A child that is not on another owner keeps the probe even with text (its text may be a commentary).
        let mut local = accepted();
        local["remote"] = json!(false);
        assert_eq!(at_timeout(&local, Some(IDLE), ChildTurn::Unknown), AtTimeout::Continue);
        local["idle_probe"] = json!(true);
        assert_eq!(completed(at_timeout(&local, Some(IDLE), ChildTurn::Unknown)), "ЯБЛОКО-341");
        // Not decided here: no receipt, a failed turn, no dispatch, a wall clock, no timeout at all.
        let mut lost = accepted();
        lost["turn_id"] = Value::Null;
        let mut failed = accepted();
        failed["terminal_turn"] = json!(true);
        let mut undispatched = accepted();
        undispatched["dispatched"] = json!(false);
        for (dispatch, error) in [
            (lost, Some(IDLE)),
            (failed, Some(IDLE)),
            (undispatched, Some(IDLE)),
            (accepted(), Some("wall clock: 600000 ms")),
            (accepted(), None),
        ] {
            assert_eq!(at_timeout(&dispatch, error, ChildTurn::Unknown), AtTimeout::Continue, "{dispatch} {error:?}");
        }
    }

    #[test]
    fn a_prompt_sent_with_an_unknown_outcome_is_not_sent_again() {
        let unknown = json!({"dispatched": true, "awaiting_receipt": true, "turn_id": null, "last_assistant": "an older turn's answer"});
        assert!(matches!(at_timeout(&unknown, Some(IDLE), ChildTurn::Unknown), AtTimeout::NoAnswer(error) if error.contains("outcome unknown")));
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
            (Some(json!({"dispatched": true, "awaiting_receipt": true, "turn_id": null})), false),
            (Some(json!({"dispatched": true, "awaiting_receipt": true, "turn_id": "", "terminal_turn": true})), true),
            (Some(json!({"dispatched": true, "awaiting_receipt": false, "turn_id": null})), true),
        ] {
            assert_eq!(may_resend(dispatch.as_ref()), resend, "{dispatch:?}");
        }
    }
}
