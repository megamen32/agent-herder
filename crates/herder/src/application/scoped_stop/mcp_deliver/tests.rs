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

#[test]
fn model_only_fallback_survives_key_bound_delivery() {
    use super::{handoff::KeyBoundHandoff, BoundedNativeHandoff, GateError};
    use crate::domain::{
        adapter::{Admission, DispatchPlan, NativeReceipt, RequestKey, SendPayload, SubmitError},
        address::{InstanceRef, NodeRef, SessionAddress},
        turn_settings::TurnSettings,
    };
    use serde_json::json;

    struct Port { codex: bool }
    impl BoundedNativeHandoff for Port {
        fn accepts_model_request(&self) -> bool { true }
        fn codex_turn_settings(&self) -> bool { self.codex }
        fn submit_bounded(&self, _: DispatchPlan, _: &str, _: &RequestKey) -> Result<Admission, SubmitError> {
            panic!("settings must reach the payload path")
        }
        fn submit_bounded_payload(&self, plan: DispatchPlan, payload: SendPayload<'_>, _: &RequestKey) -> Result<Admission, SubmitError> {
            assert_eq!(payload.settings.unwrap().model.as_deref(), Some("wanted"));
            Ok(Admission {
                receipt: NativeReceipt { target: plan.target, native_id: "receipt".into() },
                warning: Some(json!({"code":"model_not_applied","previous_warning":{"code":"chatgpt_foreign_draft_restore_failed"}})),
            })
        }
    }
    let model = TurnSettings { model: Some("wanted".into()), ..Default::default() };
    let extra = TurnSettings { reasoning_effort: Some("low".into()), ..model.clone() };
    for codex in [false, true] {
        let port = Port { codex };
        let fenced = KeyBoundHandoff { inner: &port, registry: None, principal: "p", session: "s", request_key: "key", sender: None };
        assert!(!fenced.model_switch());
        let payload = SendPayload::from("hi").with_settings(Some(&model));
        assert!(fenced.check_attachment_support(payload).is_ok());
        let checked = fenced.check_attachment_support(SendPayload::from("hi").with_settings(Some(&extra)));
        if codex { assert!(checked.is_ok()); } else {
            let Err(GateError::SettingsUnsupported(body)) = checked else { panic!() };
            assert_eq!(body["unsupported"], json!(["reasoningEffort"]));
            assert_eq!(body["allowed"], json!(["model"]));
            assert_eq!(body["effect"], "none");
        }
        let plan = DispatchPlan {
            target: SessionAddress { instance: InstanceRef { node: NodeRef("node".into()), instance_id: "profile".into() }, native_session_id: "s".into() },
            mode: SendMode::Queue, expected_turn: None,
        };
        let admission = fenced.submit_bounded_payload(plan, payload, &RequestKey("key".into())).unwrap();
        assert_eq!(admission.receipt.native_id, "receipt");
        let warning = admission.warning.unwrap();
        assert_eq!(warning["code"], "model_not_applied");
        assert_eq!(warning["previous_warning"]["code"], "chatgpt_foreign_draft_restore_failed");
    }
}
