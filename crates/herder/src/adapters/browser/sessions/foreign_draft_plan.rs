#[cfg(test)]
use super::json;
use super::{Answer, BrowserSubmitError, Question, Refusal, Value};
pub(super) fn restoration_allowed(result: &Result<String, BrowserSubmitError>) -> bool {
    matches!(
        result,
        Ok(_) | Err(BrowserSubmitError::BeforeSend | BrowserSubmitError::Refused(_))
    )
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ForeignDraftPlan {
    Save(String),
    Ask(Question, Option<String>),
    RefuseSaveFailed,
    Empty,
}

pub(super) fn foreign_draft_plan(value: &Value, durable: Option<bool>) -> ForeignDraftPlan {
    use crate::application::human_request::escalation::{Decision, Risk, policy};
    let text = value["text"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if value["status"] == "empty" {
        return ForeignDraftPlan::Empty;
    }
    let attachments = value["reason"] == "attachments" || value["status"] == "attachments";
    let risk = if !attachments && value["status"] == "save" && text.is_some() {
        Risk::Routine
    } else {
        Risk::DataLoss
    };
    match (policy(risk), text, durable) {
        // Once a captured text cannot be durably saved, clearing it would
        // risk irreversible loss. An earlier attachment consent is not
        // consent to lose the captured text as well.
        (_, Some(_), Some(false)) => ForeignDraftPlan::RefuseSaveFailed,
        (Decision::WarnAndContinue, Some(text), _) => ForeignDraftPlan::Save(text),
        (_, text, _) if attachments => ForeignDraftPlan::Ask(Question::Attachments, text),
        (_, text, _) => ForeignDraftPlan::Ask(Question::Unreadable, text),
    }
}

/// Pure: the refusal an answer about a draft that cannot be kept leads to. With nobody to ask, the send goes on and a warning
/// says what was dropped: a file left in the box of a new chat stopped every new chat of the profile (pro100, 25.12).
pub(super) fn refused_answer(answer: Answer) -> Option<Refusal> {
    match answer {
        Answer::Continue | Answer::Unavailable => None,
        Answer::Cancel => Some(Refusal::ForeignDraftCancelled),
        Answer::Pending => Some(Refusal::ForeignDraftConfirmationPending),
    }
}

#[test]
fn only_a_person_stops_a_send_over_a_draft_that_cannot_be_kept() {
    for (answer, expected) in [
        (Answer::Continue, None),
        (Answer::Unavailable, None),
        (Answer::Cancel, Some(Refusal::ForeignDraftCancelled)),
        (Answer::Pending, Some(Refusal::ForeignDraftConfirmationPending)),
    ] {
        assert_eq!(refused_answer(answer), expected);
    }
}

pub(super) fn refused_restore(result: &Result<(String, String), BrowserSubmitError>) -> bool {
    matches!(
        result,
        Err(BrowserSubmitError::BeforeSend | BrowserSubmitError::Refused(_))
    )
}

#[test]
fn refused_restore_table() {
    use BrowserSubmitError::*;
    for (result, expected) in [
        (Ok(("route".into(), "message".into())), false),
        (Err(BeforeSend), true),
        (Err(Refused(Refusal::Fill)), true),
        (Err(Unknown), false),
    ] {
        assert_eq!(refused_restore(&result), expected);
    }
}

#[test]
fn restoration_policy_table() {
    use BrowserSubmitError::*;
    for (result, expected) in [
        (Ok("message".into()), true),
        (Err(BeforeSend), true),
        (Err(Refused(Refusal::ForeignDraft)), true),
        (Err(Unknown), false),
    ] {
        assert_eq!(restoration_allowed(&result), expected);
    }
    use ForeignDraftPlan::*;
    for (value, durable, expected) in [
        (
            json!({"status":"save","text":"ёж"}),
            None,
            Save("ёж".into()),
        ),
        (
            json!({"status":"save","text":"ёж"}),
            Some(false),
            RefuseSaveFailed,
        ),
        (
            json!({"status":"ask","reason":"attachments","text":"ёж"}),
            Some(false),
            RefuseSaveFailed,
        ),
        (
            json!({"status":"save","text":"ёж"}),
            Some(true),
            Save("ёж".into()),
        ),
        (json!({"status":"empty"}), None, Empty),
        (
            json!({"status":"ask","reason":"attachments","text":"ёж"}),
            None,
            Ask(Question::Attachments, Some("ёж".into())),
        ),
        (
            json!({"status":"ask","reason":"unreadable"}),
            None,
            Ask(Question::Unreadable, None),
        ),
        (
            json!({"status":"save","text":null}),
            None,
            Ask(Question::Unreadable, None),
        ),
        (Value::Null, None, Ask(Question::Unreadable, None)),
    ] {
        assert_eq!(foreign_draft_plan(&value, durable), expected);
    }
}

pub(in crate::adapters::browser) fn receipt_input_matches(
    attempt_input: Option<&str>,
    requested: &str,
) -> bool {
    attempt_input == Some(requested) && !requested.is_empty()
}

#[test]
fn receipt_input_matches_table() {
    for (attempt, input, expected) in [
        (Some("input"), "input", true),
        (Some("other"), "input", false),
        (None, "input", false),
        (Some(""), "", false),
    ] {
        assert_eq!(receipt_input_matches(attempt, input), expected);
    }
}

pub(super) fn should_prepare_foreign(
    result: &Result<(String, String), BrowserSubmitError>,
    armed: bool,
) -> bool {
    !armed
        && matches!(
            result,
            Err(BrowserSubmitError::Refused(
                Refusal::ForeignDraft
                    | Refusal::ForeignDraftAttachments
                    | Refusal::Attachments
                    | Refusal::Draft
            ))
        )
}
#[test]
fn first_send_retry_table() {
    use BrowserSubmitError::*;
    for (result, armed, expected) in [
        (Err(Refused(Refusal::ForeignDraft)), false, true),
        (Err(Refused(Refusal::ForeignDraftAttachments)), false, true),
        (Err(Refused(Refusal::Attachments)), false, true),
        (Err(Refused(Refusal::Draft)), false, true),
        (Err(Refused(Refusal::ForeignDraft)), true, false),
        (Err(Unknown), false, false),
        (Err(BeforeSend), false, false),
        (Ok(("route".into(), "msg".into())), false, false),
    ] {
        assert_eq!(should_prepare_foreign(&result, armed), expected);
    }
}
