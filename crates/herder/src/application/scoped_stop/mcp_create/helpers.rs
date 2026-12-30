use rmcp::model::CallToolResult;
use serde_json::json;

pub(super) fn input_error(
    code: &'static str,
    field: &'static str,
    issue: &'static str,
    expected: &'static str,
    correction: &'static str,
) -> CallToolResult {
    let diagnostic = crate::error::Diagnostic {
        code,
        reason: None,
        field: Some(field),
        received: Some(issue),
        expected: Some(vec![expected]),
        fix: None,
        effect: crate::error::Effect::None,
        retry: crate::error::Retry::SafeSameKey,
        receipt_ref: None,
        diagnostic_ref: None,
    };
    let mut value = serde_json::to_value(diagnostic).expect("static diagnostic");
    value["message"] = json!(issue);
    value["correction"] = json!(correction);
    CallToolResult::structured_error(value)
}
/// The reasoning efforts a Codex owner accepts, in the order callers should see them.
pub(super) const REASONING_EFFORTS: &[&str] = &["none", "low", "medium", "high", "xhigh", "max", "ultra"];
/// Why a create refused `reasoning_effort`: the instance takes none at all, or the value is not on the list.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum EffortRefusal {
    InstanceTakesNoEffort,
    Unknown,
}
/// Decide a create's `reasoning_effort` from the single list of accepted values.
/// `has_owner` is whether the instance has a Codex owner that can take an effort.
pub(super) fn reasoning_effort_refusal(has_owner: bool, effort: Option<&str>) -> Option<EffortRefusal> {
    let effort = effort?;
    if !has_owner {
        return Some(EffortRefusal::InstanceTakesNoEffort);
    }
    (!REASONING_EFFORTS.contains(&effort)).then_some(EffortRefusal::Unknown)
}
/// Refusal for an effort that is not on `REASONING_EFFORTS`; `expected` names every accepted value.
pub(super) fn unknown_effort_error() -> CallToolResult {
    let diagnostic = crate::error::Diagnostic {
        code: "invalid_reasoning_effort",
        reason: None,
        field: Some("reasoningEffort"),
        received: Some("unsupported reasoning effort"),
        expected: Some(REASONING_EFFORTS.to_vec()),
        fix: None,
        effect: crate::error::Effect::None,
        retry: crate::error::Retry::SafeSameKey,
        receipt_ref: None,
        diagnostic_ref: None,
    };
    let mut value = serde_json::to_value(diagnostic).expect("static diagnostic");
    value["message"] = json!("unsupported reasoning effort");
    value["correction"] = json!("Choose one of the accepted reasoning efforts.");
    CallToolResult::structured_error(value)
}
/// Refusal for an effort on an instance that has no Codex owner to take one.
pub(super) fn effort_without_owner_error() -> CallToolResult {
    input_error(
        "invalid_reasoning_effort",
        "reasoningEffort",
        "unsupported reasoning effort",
        "this instance takes no reasoning effort",
        "Omit reasoningEffort, or select an instance that accepts one.",
    )
}
/// A model id as harnesses write it: `gpt-x`, `provider/model`, `provider/model$level`.
pub(super) fn valid_owner_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 128
        && model.as_bytes()[0].is_ascii_alphanumeric()
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:$?=&+".contains(&b))
}
/// A model as a page shows it in its picker, name and level: `6.2 Sol Instant`.
fn valid_model_label(model: &str) -> bool {
    !model.trim().is_empty() && model.len() <= 200 && !model.contains(char::is_control)
}
/// Whether this create may name `model`: a trusted owner takes a model id, and an adapter that selects a model on every
/// send (`per_send`) takes a picker label with the first message.
pub(super) fn model_accepted(owner: bool, per_send: bool, model: &str) -> bool {
    owner && valid_owner_model(model) || per_send && valid_model_label(model)
}
pub(super) fn first_message_settings(
    settings: Option<crate::domain::turn_settings::TurnSettings>,
    model_at_create: bool,
) -> Option<crate::domain::turn_settings::TurnSettings> {
    if !model_at_create {
        return settings;
    }
    settings.and_then(|mut settings| {
        settings.model = None;
        (settings != Default::default()).then_some(settings)
    })
}
