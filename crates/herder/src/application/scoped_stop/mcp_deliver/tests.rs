#[test]
fn cloud_delivery_status_table() {
    use super::cloud_delivery_status;
    use serde_json::json;
    for (status, unknown) in [
        (json!({"state":"unknown"}), true),
        (
            json!({"state":"sent","last_attempt":{"outcome":"sending"}}),
            true,
        ),
        (json!({"state":"queued","retry_at":42}), false),
        (json!({"state":"failed","finished":true}), false),
        (json!({"state":"acked","finished":true}), false),
    ] {
        assert_eq!(cloud_delivery_status(status).is_err(), unknown);
    }
}
use super::{is_composed_delivery_mode, refusal_reason};
use crate::application::target::TargetError;
use crate::domain::adapter::{DecisionError, SendMode};
#[test]
fn busy_current_delivery_is_admitted_to_native_steering() {
    assert!(is_composed_delivery_mode(SendMode::Current));
}
#[test]
fn activity_unknown_refusal_reason_is_stable() {
    assert_eq!(
        refusal_reason(&TargetError::Decision(DecisionError::ActivityUnknown)),
        "refused:activity_unknown"
    );
}

#[test]
fn a_cloud_request_needs_a_text_and_a_clean_key_and_no_extras() {
    use super::cloud_request_accepted;
    let long = "k".repeat(4097);
    for (message, key, extras, accepted) in [
        ("m", "k", false, true),
        ("m", "k", true, false),
        ("", "k", false, false),
        ("m", "", false, false),
        ("m", "a\nb", false, false),
        ("m", long.as_str(), false, false),
    ] {
        assert_eq!(
            cloud_request_accepted(message, key, extras),
            accepted,
            "{message:?} {extras}"
        );
    }
}
