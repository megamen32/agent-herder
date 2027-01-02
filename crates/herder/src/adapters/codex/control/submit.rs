use serde_json::{Value, json};

use crate::domain::{
    adapter::{Admission, DispatchPlan, NativeReceipt, NativeSessionControl, RequestKey, SendMode, SubmitError},
};

use super::{errors::*, types::*};

impl CodexControl {
    pub fn submit_bounded(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.submit_bounded_input(plan, json!([{"type": "text", "text": message}]), key)
    }

    /// Submit validated native input parts without changing the durable
    /// admission and no-replay rules of the text-only path.
    pub fn submit_bounded_input(
        &self,
        plan: DispatchPlan,
        input: Value,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.submit_input(plan, input, key, None)
    }

    /// The scoped owner has already authorized this registered session.
    pub fn submit_with_settings(
        &self,
        plan: DispatchPlan,
        input: Value,
        key: &RequestKey,
        settings: Option<&crate::domain::turn_settings::TurnSettings>,
    ) -> Result<Admission, SubmitError> {
        if plan.mode == SendMode::Start && plan.expected_turn.is_none() {
            self.reattach_idle_thread(&plan.target)?;
        }
        self.submit_input(plan, input, key, settings)
    }

    fn submit_input(
        &self,
        plan: DispatchPlan,
        input: Value,
        key: &RequestKey,
        settings: Option<&crate::domain::turn_settings::TurnSettings>,
    ) -> Result<Admission, SubmitError> {
        if plan.target.instance != self.instance || plan.target.native_session_id.is_empty() {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Codex dispatch target does not belong to this configured instance".into(),
            });
        }
        if key.0.is_empty() || key.0.len() > 4096 {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Codex request key is empty or too long".into(),
            });
        }
        if !input.is_array() || input.as_array().is_some_and(Vec::is_empty) {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Codex input must be a non-empty array".into(),
            });
        }
        let method_and_params = match plan.mode {
            SendMode::Start if plan.expected_turn.is_none() => (
                "turn/start",
                json!({
                    "threadId": plan.target.native_session_id,
                    "input": input,
                    "clientUserMessageId": key.0,
                }),
            ),
            SendMode::Start => {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "Codex turn/start does not accept an expected-turn precondition".into(),
                });
            }
            SendMode::Current => {
                let Some(expected_turn) = plan.expected_turn.as_deref().filter(|id| !id.is_empty())
                else {
                    return Err(SubmitError::DefinitelyNotSent {
                        reason: "Codex turn/steer requires the exact expected turn ID".into(),
                    });
                };
                (
                    "turn/steer",
                    json!({
                        "threadId": plan.target.native_session_id,
                        "expectedTurnId": expected_turn,
                        "input": input,
                        "clientUserMessageId": key.0,
                    }),
                )
            }
            SendMode::Queue => {
                return Err(SubmitError::DefinitelyNotSent {
                    reason:
                        "Codex app-server has no native queued-turn operation; no submit was sent"
                            .into(),
                });
            }
        };

        let (method, mut params) = method_and_params;
        if method == "turn/start"
            && let Some(settings) = settings
        {
            if let Some(model) = &settings.model {
                params["model"] = json!(model);
            }
            if let Some(effort) = &settings.reasoning_effort {
                params["effort"] = json!(effort);
            }
            if let Some(tier) = &settings.service_tier {
                params["serviceTier"] = json!(if tier == "normal" {
                    "default"
                } else {
                    tier.as_str()
                });
            }
            if let Some(schema) = &settings.output_schema {
                params["outputSchema"] = schema.clone();
            }
        }
        let result = {
            let mut state = self.next_turn().ok_or_else(|| SubmitError::DefinitelyNotSent {
                reason: "Codex control connection is busy or unavailable".into(),
            })?;
            if method == "turn/start" && !state.owned_threads.contains(&plan.target.native_session_id) {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "Codex turn/start is allowed only on a thread created by this control instance".into(),
                });
            }
            state.initial_settings.remove(&plan.target.native_session_id);
            state.connection.request(method, params, self.timeout)
        }
        .map_err(map_rpc_error)?;

        let native_id = match method {
            "turn/start" => result
                .get("turn")
                .and_then(|turn| turn.get("id"))
                .and_then(Value::as_str),
            "turn/steer" => result.get("turnId").and_then(Value::as_str),
            _ => None,
        }
        .filter(|id| !id.is_empty());
        let Some(native_id) = native_id else {
            return Err(SubmitError::OutcomeUnknown {
                receipt: None,
                reason: format!("Codex {method} response omitted its native turn ID"),
            });
        };
        if method == "turn/steer" && plan.expected_turn.as_deref() != Some(native_id) {
            return Err(SubmitError::OutcomeUnknown {
                receipt: None,
                reason: "Codex turn/steer response did not match expectedTurnId".into(),
            });
        }
        Ok(Admission::from(NativeReceipt {
            target: plan.target,
            native_id: native_id.to_owned(),
        }))
    }
}

impl NativeSessionControl for CodexControl {
    async fn submit(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.submit_bounded(plan, message, key)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl crate::application::scoped_stop::BoundedNativeHandoff for CodexControl {
    fn supports_attachments(&self) -> bool {
        true
    }

    fn attachment_refusal_reason(&self) -> Option<&'static str> {
        None
    }

    fn session_place(&self, address: &crate::domain::address::SessionAddress) -> crate::application::scoped_stop::SessionPlace {
        let folder = self.read_snapshot_thread(address).ok().and_then(|thread| thread["cwd"].as_str().map(str::to_owned));
        crate::application::scoped_stop::SessionPlace { folder, model: None }
    }

    fn codex_turn_settings(&self) -> bool {
        true
    }

    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        CodexControl::submit_bounded(self, plan, message, key)
    }

    fn submit_bounded_payload(
        &self,
        plan: DispatchPlan,
        payload: crate::domain::adapter::SendPayload<'_>,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        if let Err(error) = self.check_attachment_support(payload) {
            return Err(SubmitError::DefinitelyNotSent {
                reason: match error {
                    crate::application::scoped_stop::GateError::AttachmentsUnsupported(reason) => reason.into(),
                    crate::application::scoped_stop::GateError::InvalidAttachments(reason) => reason.into(),
                    crate::application::scoped_stop::GateError::SettingsUnsupported(body) => body.to_string(),
                    _ => "attachment_check_refused".into(),
                },
            });
        }

        let input = turn_input(payload)?;
        self.submit_with_settings(plan, input, key, payload.decided())
    }
}

/// What the model behind Codex can look at.
const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// The `input` of `turn/start` and `turn/steer`: the text, then each picture as a
/// data URL (`UserInput` of the app-server schema, codex-cli 0.170.0).
pub fn turn_input(payload: crate::domain::adapter::SendPayload<'_>) -> Result<Value, SubmitError> {
    let mut input = vec![json!({"type": "text", "text": payload.text})];
    for file in payload.attachments() {
        if !IMAGE_TYPES.contains(&file.mime_type.as_str()) {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Codex accepts PNG, JPEG, WebP and GIF pictures only".into(),
            });
        }
        input.push(json!({
            "type": "image",
            "url": format!("data:{};base64,{}", file.mime_type, file.data_base64),
        }));
    }
    Ok(Value::Array(input))
}

/// What this adapter says about itself in `discover_instances`; the web UI shows
/// its attach buttons from these flags.
pub fn declared_capabilities() -> Value {
    json!({"turnReceipt":true,"scanWorkspaces":true,"exclusiveWriter":true,"nativeWorkflowTurns":true,
        "quotaProvider":"codex","stopHook":{"ingressId":crate::adapters::LEGACY_AUTOPILOT_INGRESS},
        "create":true,"createOptions":{"serviceTier":true,"reasoningEffort":true},
        "controlCapabilities": {"imageInput":true,"fileInput":false,"steer":true,"serviceTier":true,
            "continueByMessage":true,"indexedSearch":true,"autopilot":true}})
}
