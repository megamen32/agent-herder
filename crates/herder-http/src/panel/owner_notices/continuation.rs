//! Decisions for the continuation route. Only the shell reads or writes state.
use herder::application::owner_notices::model::{Kind, Notice, State};
use serde_json::Value;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ChoiceAction {
    Reserve,
    CheckReceipt,
    AlreadyAnswered,
    Unavailable,
}

pub(super) fn choice_action(notice: &Notice, index: usize) -> ChoiceAction {
    if notice.kind != Kind::Finished || index >= notice.options.len() {
        return ChoiceAction::Unavailable;
    }
    match (notice.state, notice.chosen) {
        (State::Open, None) => ChoiceAction::Reserve,
        (State::Open, Some(chosen)) if chosen == index => ChoiceAction::CheckReceipt,
        (State::Answered, Some(chosen)) if chosen == index => ChoiceAction::AlreadyAnswered,
        _ => ChoiceAction::Unavailable,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DeliveryAction<'a> {
    Submit,
    Settle,
    Pending,
    Failed { reason: &'a str, release_choice: bool },
}

pub(super) fn delivery_action<'a>(
    receipt: &'a Value,
    session_ref: &str,
    key: &str,
    before_submit: bool,
) -> DeliveryAction<'a> {
    if receipt["complete"] != true
        || receipt["session_ref"] != session_ref
        || receipt["request_key"] != key
    {
        return DeliveryAction::Pending;
    }
    if receipt["found"] == false && before_submit {
        return DeliveryAction::Submit;
    }
    if receipt["found"] != true {
        return DeliveryAction::Pending;
    }
    match receipt["state"].as_str() {
        Some("confirmed") if receipt.get("turn_failure").is_none() => DeliveryAction::Settle,
        Some("confirmed") => DeliveryAction::Failed {
            reason: receipt["turn_failure"]["reason"].as_str().unwrap_or("native_turn_failed"),
            release_choice: false,
        },
        Some("rejected") => DeliveryAction::Failed {
            reason: receipt["task_result"]["reason"].as_str().unwrap_or("adapter_refused"),
            // A terminal rejection is not by itself proof of no native input.
            release_choice: receipt["task_result"]["native_submit"] == "definitely_not_sent"
                && receipt["native_receipt"].is_null(),
        },
        _ => DeliveryAction::Pending,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_valid_open_option_can_be_reserved_or_checked() {
        use ChoiceAction::*;
        for (kind, state, chosen, index, expected) in [
            (Kind::Finished, State::Open, None, 0, Reserve),
            (Kind::Finished, State::Open, Some(0), 0, CheckReceipt),
            (Kind::Finished, State::Open, Some(0), 1, Unavailable),
            (Kind::Finished, State::Answered, Some(0), 0, AlreadyAnswered),
            (Kind::Finished, State::Closed, Some(0), 0, Unavailable),
            (Kind::Question, State::Open, None, 0, Unavailable),
            (Kind::Finished, State::Open, None, 2, Unavailable),
        ] {
            let notice = serde_json::from_value(json!({
                "id":"n","session":"s","title":"t","text":"t","address":"/","at":1,
                "kind":kind,"state":state,"chosen":chosen,"whose":"owner",
                "options":[{"label":"A","text":"a"},{"label":"B","text":"b"}],
            })).unwrap();
            assert_eq!(choice_action(&notice, index), expected);
        }
    }

    #[test]
    fn receipt_transitions_require_exact_scope_and_no_send_proof() {
        use DeliveryAction::*;
        for (found, state, session, key, complete, before, expected) in [
            (false, "", "s", "k", true, true, Submit),
            (false, "", "s", "k", true, false, Pending),
            (true, "confirmed", "s", "k", true, false, Settle),
            (true, "admitted", "s", "k", true, true, Pending),
            (true, "prepared", "s", "k", true, true, Pending),
            (true, "dispatching", "s", "k", true, true, Pending),
            (true, "unknown", "s", "k", true, true, Pending),
            (true, "rejected", "s", "k", true, true, Failed {
                reason: "adapter_refused", release_choice: false,
            }),
            (false, "", "s", "other", true, true, Pending),
            (true, "confirmed", "other", "k", true, true, Pending),
            (false, "", "s", "k", false, true, Pending),
        ] {
            let receipt = json!({"complete":complete,"found":found,"state":state,"session_ref":session,"request_key":key});
            assert_eq!(delivery_action(&receipt, "s", "k", before), expected, "{receipt}");
        }
        let mut rejected = json!({"complete":true,"found":true,"state":"rejected",
            "session_ref":"s","request_key":"k","task_result":{"native_submit":"definitely_not_sent","reason":"refused"}});
        assert_eq!(delivery_action(&rejected, "s", "k", false), Failed { reason: "refused", release_choice: true });
        rejected["native_receipt"] = json!({"native_id":"sent"});
        assert_eq!(delivery_action(&rejected, "s", "k", false), Failed { reason: "refused", release_choice: false });
        let failed = json!({"complete":true,"found":true,"state":"confirmed",
            "session_ref":"s","request_key":"k","turn_failure":{"reason":"delivery_failed"}});
        assert_eq!(delivery_action(&failed, "s", "k", false), Failed { reason: "delivery_failed", release_choice: false });
        let admission = json!({"outcome":"confirmed","native_id":"admission"});
        assert_eq!(delivery_action(&admission, "s", "k", false), Pending);
    }
}
