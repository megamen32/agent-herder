#[cfg(test)]
use super::json;
use super::{BrowserSubmitError, Question, Refusal, Value};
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
    ProceedWithWarning(String),
    Empty,
}

pub(super) fn foreign_draft_plan(value: &Value, durable: Option<bool>) -> ForeignDraftPlan {
    let text = value["text"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if value["status"] == "empty" {
        return ForeignDraftPlan::Empty;
    }
    if value["reason"] == "attachments" || value["status"] == "attachments" {
        return ForeignDraftPlan::Ask(Question::Attachments, text);
    }
    match (value["status"].as_str(), text, durable) {
        (Some("save"), Some(text), Some(false)) => ForeignDraftPlan::ProceedWithWarning(text),
        (Some("save"), Some(text), _) => ForeignDraftPlan::Save(text),
        (_, text, _) => ForeignDraftPlan::Ask(Question::Unreadable, text),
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
            ProceedWithWarning("ёж".into()),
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
