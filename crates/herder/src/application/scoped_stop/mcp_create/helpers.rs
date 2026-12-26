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
/// A model id as harnesses write it: `gpt-x`, `provider/model`, `provider/model$level`.
pub(super) fn valid_owner_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 128
        && model.as_bytes()[0].is_ascii_alphanumeric()
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:$".contains(&b))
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
