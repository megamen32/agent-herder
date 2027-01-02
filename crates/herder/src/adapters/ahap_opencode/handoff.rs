use super::*;
impl BoundedFreshRootCreate for AhapOpenCode {
    fn default_create_folder(&self) -> Option<String> {
        self.workspace().to_str().map(str::to_owned)
    }

    fn account_create_models(&self) -> Vec<String> {
        let capabilities = self.capabilities();
        if !self.mutation_ready() || !self.client.supports("listModels")
            || !(capabilities["modelAtCreate"] == true
                || self.client.supports("createSessionWithOptions"))
        {
            return Vec::new();
        }
        self.client.call("listModels", json!({})).ok()
            .and_then(|listed| serde_json::from_value(listed).ok())
            .unwrap_or_default()
    }

    fn supports_child_create(&self) -> bool {
        (self.capabilities()["createInsideSession"] == true || self.capabilities()["createFromSession"] == true)
            && self.client.supports("createSession")
    }

    fn create_child(&self, parent: &str, key: &str, prompt: &str) -> Result<crate::domain::adapter::NativeReceipt, SubmitError> {
        if !self.supports_child_create() || !self.mutation_ready() || !valid_native_id(parent) {
            return Err(SubmitError::DefinitelyNotSent { reason: "Cannot create inside this session".into() });
        }
        let mut options = json!({"parent":parent,"requestKey":key,"prompt":prompt,"cwd":self.cwd,
            "name":crate::domain::session_title::session_title(None, Some(prompt), key)});
        let from_session = self.capabilities()["createFromSession"] == true;
        if from_session { options["sourceSessionId"] = json!(parent); }
        let row = self.client.call("createSession", json!({"options":options})).map_err(transport_failure)?;
        if row["notSubmitted"] == true {
            return Err(SubmitError::DefinitelyNotSent { reason:row["reason"].as_str().unwrap_or("Parent rejected").into() });
        }
        let unknown = || SubmitError::OutcomeUnknown {receipt:None, reason:"Missing child creation receipt".into()};
        let id = row["id"].as_str().filter(|id| valid_native_id(id) && *id != parent).ok_or_else(unknown)?;
        if from_session {
            // This capability creates and submits in one call. The session id is the receipt.
            return Ok(crate::domain::adapter::NativeReceipt {
                target: SessionAddress {instance:self.instance.clone(), native_session_id:id.into()},
                native_id:id.into(),
            });
        }
        if row["parentThreadId"] != parent || row["harness"] != self.policy.harness { return Err(unknown()); }
        Ok(crate::domain::adapter::NativeReceipt {
            target: SessionAddress {instance:self.instance.clone(), native_session_id:id.into()},
            native_id:row["nativeInputMessageId"].as_str().filter(|id| valid_native_id(id)).ok_or_else(unknown)?.into(),
        })
    }
    fn parent_place(&self, address: &SessionAddress) -> SessionPlace {
        self.session_place(address)
    }
    fn instance(&self) -> &InstanceRef {
        &self.instance
    }
    fn initial_delivery_mode(&self) -> SendMode {
        self.policy.initial_delivery_mode
    }
    /// Asked only of an adapter whose create takes a model and whose runner lists its models.
    fn model_in_catalog(&self, model: &str) -> Result<bool, String> {
        if !crate::adapters::profiles::profile(&self.policy.harness).model_at_create
            || !self.client.supports("listModels")
        {
            return Ok(true);
        }
        let listed = self.client.call("listModels", json!({})).map_err(|error| format!("{error:?}"))?;
        Ok(listed.as_array().is_some_and(|models| models.iter().any(|known| known == model)))
    }
    fn create_root_bounded(&self, key: &str, prompt: &str) -> Result<SessionAddress, SubmitError> {
        self.create_root_with_options(key, prompt, &Default::default())
    }
    fn create_root_with_options(
        &self,
        key: &str,
        prompt: &str,
        options: &crate::application::scoped_stop::CodexCreateOptions,
    ) -> Result<SessionAddress, SubmitError> {
        if !self.client.supports("createSession") {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "AHAP runner does not advertise createSession".into(),
            });
        }
        if !valid_native_id(key) {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "invalid request key".into(),
            });
        }
        let name = options.name.clone().unwrap_or_else(|| {
            crate::domain::session_title::session_title(None, Some(prompt), key)
        });
        let mut native = json!({"name":name, "cwd":options.cwd.as_deref().map(std::path::Path::new).unwrap_or(self.cwd.as_path())});
        if self.policy.harness == "opencode"
            && options.model.is_some()
            && self.capabilities()["nativeProtocol"].as_str() != Some("v2")
        {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "OpenCode v22 cannot bind an explicit model".into(),
            });
        }
        if self.policy.harness == "opencode"
            && options.model.as_deref().is_some_and(|model| {
                !model
                    .split_once('/')
                    .is_some_and(|(provider, model)| !provider.is_empty() && !model.is_empty())
            })
        {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "OpenCode model must use provider/model".into(),
            });
        }
        let extended = options.name.is_none() && *options != Default::default()
            || options.model.is_some()
            || options.reasoning_effort.is_some()
            || options.service_tier.is_some();
        let method = if self.policy.harness == "codex" && extended {
            if self.policy.harness != "codex" || !self.client.supports("createSessionWithOptions") {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "Codex executor lacks create options support".into(),
                });
            }
            if let Some(v) = &options.model {
                native["model"] = json!(v);
            }
            if let Some(v) = &options.cwd {
                native["cwd"] = json!(v);
            }
            if let Some(v) = &options.reasoning_effort {
                native["reasoningEffort"] = json!(v);
            }
            if let Some(v) = &options.service_tier {
                native["serviceTier"] = json!(v);
            }
            "createSessionWithOptions"
        } else {
            if options.reasoning_effort.is_some() || options.service_tier.is_some() {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "OpenCode executor lacks turn settings support".into(),
                });
            }
            if let Some(v) = &options.model {
                native["model"] = json!(v);
            }
            "createSession"
        };
        let result = self
            .client
            .call(method, crate::adapters::ahap::tab_limit::params(&self.policy.harness, native))
            .map_err(transport_failure)?;
        let id = result
            .get("id")
            .and_then(Value::as_str)
            .filter(|v| valid_native_id(v));
        if result.get("harness").and_then(Value::as_str) != Some(self.policy.harness.as_str())
            || id.is_none()
        {
            return Err(SubmitError::OutcomeUnknown {
                receipt: None,
                reason: "invalid AHAP create receipt".into(),
            });
        }
        Ok(SessionAddress {
            instance: self.instance.clone(),
            native_session_id: id.unwrap().into(),
        })
    }
}
fn place_of(session: &Value) -> SessionPlace {
    let text = |key: &str| session[key].as_str().filter(|text| !text.is_empty()).map(str::to_owned);
    SessionPlace { folder: text("cwd"), model: text("model") }
}

impl BoundedNativeHandoff for AhapOpenCode {
    fn uses_opencode_model_ids(&self) -> bool {
        self.policy.harness == "opencode"
    }

    fn session_place(&self, address: &SessionAddress) -> SessionPlace {
        if !self.matches(address) { return SessionPlace::default(); }
        self.raw_call("getSession", json!({"id":address.native_session_id})).map(|row| place_of(&row)).unwrap_or_default()
    }
    fn preferred_delivery_mode(&self) -> Option<SendMode> {
        Some(self.policy.initial_delivery_mode)
    }
    /// The AHAP Codex port carries the per-turn model and reasoning effort in
    /// its sendMessage options. Other harnesses have no such contract.
    fn codex_turn_settings(&self) -> bool {
        self.policy.harness == "codex" && self.mutation_ready()
    }
    fn model_switch(&self) -> bool { model_switch::declared(&self.capabilities()) && self.mutation_ready() }
    fn accepts_model_request(&self) -> bool { self.mutation_ready() }
    fn current_turn_settings(
        &self,
        address: &SessionAddress,
    ) -> Result<crate::domain::turn_settings::TurnSettings, SubmitError> {
        use crate::domain::turn_settings::TurnSettings;
        if self.policy.harness != "codex" || !self.matches(address) {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Codex turn settings unavailable".into(),
            });
        }
        let session = self
            .raw_call("getSession", json!({"id":address.native_session_id}))
            .map_err(|_| SubmitError::DefinitelyNotSent {
                reason: "Codex session settings unavailable".into(),
            })?;
        Ok(TurnSettings {
            model: session
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_owned),
            reasoning_effort: session
                .get("reasoningEffort")
                .and_then(Value::as_str)
                .map(str::to_owned),
            service_tier: session
                .get("serviceTier")
                .and_then(Value::as_str)
                .map(str::to_owned),
            output_schema: None,
        })
    }
    fn requires_attachment_caption(&self) -> bool {
        self.capabilities()
            .pointer("/browserFeatures/attachmentCaptionRequired")
            .and_then(Value::as_bool)
            == Some(true)
    }

    fn supports_attachments(&self) -> bool {
        self.attachment_refusal_reason().is_none()
    }

    fn attachment_refusal_reason(&self) -> Option<&'static str> {
        attachment_capability_reason(
            &self.policy.harness,
            self.capabilities()["nativeProtocol"].as_str(),
            ["init", "sendMessage", "getSession", "getSessionMessages"]
                .map(|method| self.client.supports(method)),
            self.capabilities()
                .pointer("/browserFeatures/attachments")
                .and_then(Value::as_bool)
                == Some(true),
        )
    }

    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.submit_bounded_payload(plan, message.into(), key)
    }

    fn submit_bounded_payload(
        &self,
        plan: DispatchPlan,
        payload: SendPayload<'_>,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        if let Err(error) = self.check_attachment_support(payload) {
            return Err(SubmitError::DefinitelyNotSent {
                reason: match error {
                    GateError::AttachmentsUnsupported(reason) => reason.into(),
                    GateError::InvalidAttachments(_) => "attachment_caption_required".into(),
                    GateError::SettingsUnsupported(body) => body.to_string(),
                    _ => "attachment_check_refused".into(),
                },
            });
        }
        if let Some(reason) = handoff_request_refusal(
            self.mutation_ready(),
            self.matches(&plan.target),
            payload.is_empty(),
            valid_native_id(&key.0),
        ) {
            return Err(SubmitError::DefinitelyNotSent {
                reason: reason.into(),
            });
        }
        if self.automatic_delivery
            && (plan.mode != SendMode::Queue || !self.automatic_continuation_supported())
        {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "verified OpenCode automatic queue admission unavailable".into(),
            });
        }
        // Recheck native status and declared modes; the scoped core owns the
        // durable HumanStop/intent ledger, and the TS port owns native admission.
        let snapshot =
            self.read_snapshot(&plan.target)
                .map_err(|_| SubmitError::DefinitelyNotSent {
                    reason: "AHAP pre-admission snapshot unavailable".into(),
                })?;
        let checked = crate::domain::adapter::recheck_send(&snapshot, plan.mode)
        .map_err(|_| SubmitError::DefinitelyNotSent {
            reason: "AHAP mode, activity or stop guard rejected delivery".into(),
        })?;
        if checked.expected_turn != plan.expected_turn {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "AHAP native turn changed".into(),
            });
        }
        let message = payload.text;
        let mut options = match plan.mode {
            // The TS "sync" mode starts an idle session without the special
            // fresh-only OpenCode start flag. It is an explicit wire mapping.
            SendMode::Start if self.advertises_mode("sync") => {
                json!({"message":message,"queue":false,"activeTurnOnly":false,"inputId":key.0})
            }
            SendMode::Start => {
                json!({"message":message,"queue":false,"start":true,"activeTurnOnly":false,"inputId":key.0})
            }
            SendMode::Queue => {
                json!({"message":message,"queue":true,"activeTurnOnly":false,"inputId":key.0})
            }
            SendMode::Current => {
                json!({"message":message,"queue":false,"steer":true,"activeTurnOnly":true,"inputId":key.0})
            }
        };
        if !payload.attachments().is_empty() {
            options["attachments"] = json!(payload.attachments());
        }
        // The decided Codex settings travel with the turn. The model of an
        // existing session is fixed at creation, so a different model is
        // refused instead of being silently dropped.
        if let Some(decided) = payload.decided() {
            if let Some(model) = decided.model.as_ref() {
                let current = self
                    .current_turn_settings(&plan.target)
                    .ok()
                    .and_then(|settings| settings.model);
                if current.as_deref().is_some_and(|current| current != model) {
                    return Err(SubmitError::DefinitelyNotSent {
                        reason: "the session model is fixed at creation; create a new session for another model"
                            .into(),
                    });
                }
                options["model"] = json!(model);
            }
            if let Some(effort) = decided.reasoning_effort.as_ref() {
                options["reasoningEffort"] = json!(effort);
            }
            if let Some(tier) = decided.service_tier.as_ref() {
                options["serviceTier"] = json!(tier);
            }
        }
        if options.get("model").is_none() && let Some(model) = model_switch::requested_model(&self.capabilities(), payload.settings) { options["model"] = json!(model); }
        if let Some(turn) = &plan.expected_turn { options["expectedTurnId"] = json!(turn); }
        if self.automatic_delivery {
            options["origin"] = json!("automation");
        }
        let warning = model_switch::unapplied_warning(payload.settings, options.get("model").is_some());
        self.send_message(plan.target, options, key, None).map(|mut admission| {
            admission.warning = model_switch::combine_warning(warning, admission.warning);
            admission
        })
    }
}
/// A rejected or unknown send cannot claim that its attachments were delivered.
fn failed_draft_warning(mut warning: Value) -> Option<Value> {
    let previous = warning.as_object_mut()?.remove("previous_warning").and_then(failed_draft_warning);
    if warning["code"] == "chatgpt_dot_attachment_count_mismatch" { return previous; }
    if let Some(previous) = previous { warning["previous_warning"] = previous; }
    Some(warning)
}

#[test]
fn failed_draft_warning_keeps_drafts_without_claiming_attachment_delivery() {
    let draft = json!({"code":"chatgpt_foreign_draft_restore_failed","text":"synthetic"});
    let attachment = json!({"code":"chatgpt_dot_attachment_count_mismatch","expected":1,"observed":0});
    assert_eq!(failed_draft_warning(attachment.clone()), None);
    let mut mixed = attachment;
    mixed["previous_warning"] = draft.clone();
    assert_eq!(failed_draft_warning(mixed), Some(draft));
}

impl AhapOpenCode {
    pub(super) fn send_message(
        &self,
        target: SessionAddress,
        options: Value,
        key: &RequestKey,
        recovery: Option<&RecoveryInput>,
    ) -> Result<Admission, SubmitError> {
        let mut params = json!({"id":target.native_session_id,"options":options});
        if let Some(guard) = recovery {
            params["expectedRecovery"] = json!(guard);
        }
        let result = self
            .client
            .call("sendMessage", params)
            .map_err(|error| turn_failure(error, &target, key, &self.policy.harness, recovery))?;
        let warning = crate::domain::adapter::foreign_draft_warning(self.capabilities()["foreignDraftWarnings"] == true, &self.policy.harness, &key.0, &target.native_session_id, &result);
        let admitted = result.get("admitted").and_then(Value::as_bool) == Some(true)
            || matches!(
                result.get("admission").and_then(Value::as_str),
                Some("accepted" | "pending")
            )
            || result
                .get("nativeInputMessageId")
                .and_then(Value::as_str)
                .is_some();
        let unknown = result.get("admissionUnknown").and_then(Value::as_bool) == Some(true)
            || result.get("admission").and_then(Value::as_str) == Some("unknown");
        let correlated = result
            .get("inputId")
            .map_or(recovery.is_none(), |v| v.as_str() == Some(key.0.as_str()))
            && result.get("sessionId").map_or(recovery.is_none(), |v| {
                v.as_str() == Some(target.native_session_id.as_str())
            })
            && result.get("harness").map_or(recovery.is_none(), |v| {
                v.as_str() == Some(self.policy.harness.as_str())
            });
        if correlated
            && !admitted
            && !unknown
            && (result.get("notSubmitted").and_then(Value::as_bool) == Some(true)
                || result.get("admission").and_then(Value::as_str) == Some("not_submitted"))
        {
            return Err(SubmitError::DefinitelyNotSent {
                reason: result["reason"].as_str().and_then(crate::error::safe_refusal_reason).unwrap_or("native_not_submitted").into(),
            }.with_warning(warning.and_then(failed_draft_warning)));
        }
        let id = result
            .get("nativeInputMessageId")
            .and_then(Value::as_str)
            .filter(|s| {
                valid_native_id(s)
                    && recovery.is_none_or(|guard| *s != guard.input_item_id && *s != guard.turn_id)
            })
            .map(|id| ReceiptReference::Message(id.into()).encode())
            .or_else(|| {
                // A turn ID without explicit admission is not evidence of a send.
                (recovery.is_none()
                    && result.get("admitted").and_then(Value::as_bool) == Some(true)
                    && result.get("admissionKind").and_then(Value::as_str)
                        != Some("current_turn_context"))
                .then(|| {
                    result
                        .get("turnId")
                        .and_then(Value::as_str)
                        .filter(|id| valid_native_id(id))
                        .map(|id| ReceiptReference::Turn(id.into()).encode())
                })
                .flatten()
            });
        let conflicting = result.get("notSubmitted").and_then(Value::as_bool) == Some(true)
            || result.get("admission").and_then(Value::as_str) == Some("not_submitted")
            || result.get("ok").and_then(Value::as_bool) == Some(false)
            || result.get("admitted").and_then(Value::as_bool) == Some(false)
            || !correlated;
        if !admitted || unknown || conflicting || id.is_none() {
            return Err(SubmitError::OutcomeUnknown {
                receipt: id.filter(|_| correlated).map(|native_id| NativeReceipt {
                    target: target.clone(),
                    native_id,
                }),
                reason: "native input receipt unavailable or invalid".into(),
            }.with_warning(warning.and_then(failed_draft_warning)));
        }
        Ok(Admission { warning,
            receipt: NativeReceipt {
                target,
                native_id: id.unwrap(),
            },
        })
    }
}
