use super::{ScopedCreateApplication, helpers::{first_message_settings, input_error, model_accepted}, model_fallback::with_warnings};
use crate::{
    application::{
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff, GateError, ScopeGenerationIssuer,
            create_prompt::{FreshSessionGrantPolicy, create_with_options, delivery_identifiers},
        },
        target::{CreateRequest, SessionRefIssuer},
    },
    auth::identity::{Action, Caller, ConnectionIdentity, PrivateResource},
    domain::adapter::{NativeSessionReader, SendPayload},
    error::Diagnostic,
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use serde_json::json;
use std::sync::Arc;

use super::super::create_recovery::RecoveredCreate;

fn enrollment_warning(result: Result<Result<(), ()>, &'static str>) -> Option<serde_json::Value> {
    let code = match result {
        Ok(Ok(())) => return None,
        Ok(Err(())) => "callback_enrollment_failed",
        Err(code) => code,
    };
    Some(json!({
        "code": code,
        "message": "Session created, but the sender could not be enrolled for completion callbacks.",
    }))
}

#[test]
fn enrollment_failures_preserve_the_store_diagnostic() {
    for (result, expected) in [
        (Ok(Ok(())), None),
        (Ok(Err(())), Some("callback_enrollment_failed")),
        (Err("callback_store_busy"), Some("callback_store_busy")),
    ] {
        let warning = enrollment_warning(result);
        assert_eq!(warning.as_ref().and_then(|w| w["code"].as_str()), expected);
    }
}

/// Pure named-create recovery classification (no I/O): the decision is kept
/// out of ApplicationPort::call per the functional-core rule.
fn named_create_recovery_response(
    result: Result<Result<RecoveredCreate, GateError>, ()>,
    receipt_ref: &str,
    cwd: &str,
    warnings: &[serde_json::Value],
) -> CallToolResult {
    match result {
        Ok(Ok(RecoveredCreate::Created { session, address, .. })) => CallToolResult::structured(
            with_warnings(
                json!({"state":"created","session_ref":session,"address":address,"launchCwd":cwd}),
                warnings,
            ),
        ),
        Ok(Ok(RecoveredCreate::DefinitelyNotSent { .. })) => CallToolResult::structured_error(
            json!({"code":"create_not_sent","effect":"none"}),
        ),
        Ok(Err(GateError::IdempotencyConflict)) => CallToolResult::structured_error(
            json!({"code":"idempotency_conflict","effect":"none"}),
        ),
        // The canonical gate was held by another operation. Nothing was
        // created, so the same request stays safe to repeat.
        Ok(Err(GateError::Busy)) => {
            CallToolResult::structured_error(json!(Diagnostic::scope_busy()))
        }
        // Missing is only a read snapshot. A delayed original named request
        // can still reach admission after recover_only returns; only a durable
        // DefinitelyNotSent above proves absence.
        Ok(Ok(_)) | Ok(Err(_)) | Err(()) => CallToolResult::structured_error(json!(
            Diagnostic::create_unknown(Some(receipt_ref.to_string()))
        )),
    }
}

impl<C, I, G, R, D, P> ApplicationPort for ScopedCreateApplication<C, I, G, R, D, P>
where
    C: BoundedFreshRootCreate + Send + Sync + 'static,
    I: SessionRefIssuer + Send + Sync + 'static,
    G: ScopeGenerationIssuer + Send + Sync + 'static,
    R: NativeSessionReader + Send + Sync + 'static,
    D: BoundedNativeHandoff + Send + Sync + 'static,
    P: FreshSessionGrantPolicy + Send + Sync + 'static,
{
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if let catalog::Request::Create(catalog::Create::Named {
                instance_ref,
                name,
                title,
                recover_only,
                cwd,
                model,
                reasoning_effort,
                service_tier,
            }) = &request
            {
                let recover_only = *recover_only;
                let invalid_target = instance_ref != &self.instance_ref
                    || self
                        .named_cwd
                        .as_deref()
                        .is_some_and(|path| path != std::path::Path::new(cwd))
                    || name.is_empty()
                    || !std::path::Path::new(cwd).is_absolute();
                if invalid_target {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"invalid_named_target","effect":"none"}),
                    ));
                }
                let (model, warnings) = if recover_only {
                    (model.clone(), vec![])
                } else {
                    Self::settle_model(self.creator.as_ref(), true, model.as_deref())
                };
                let Caller::Principal(principal) = identity.caller() else {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"unauthorized","effect":"none"}),
                    ));
                };
                let key = format!(
                    "named:{}",
                    crate::application::fleet::browser_scope(name, cwd)
                );
                let target = json!([self.creator.instance(), key]).to_string();
                let suffix = crate::application::fleet::browser_scope(&principal.id.0, &target);
                // The durable intent of this named create. A repeat with the
                // same name and cwd recovers it instead of creating a second
                // session.
                let receipt_ref = format!("named-intent:{suffix}");
                let options = super::super::CodexCreateOptions {
                    name: Some(title.clone().unwrap_or_else(|| name.clone())),
                    cwd: Some(cwd.clone()),
                    model: model.clone(),
                    reasoning_effort: reasoning_effort.clone(),
                    service_tier: service_tier.clone(),
                };
                let authority = self.authority.clone();
                let creator = self.creator.clone();
                let issuer = self.issuer.clone();
                let generations = self.generations.clone();
                let grants = self.grants.clone();
                let identity = identity.clone();
                let retain = self.retain_until.clone();
                let name = name.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let now = super::super::mcp_deliver::utc_now().map_err(|_| GateError::Unavailable)?;
                    let request = CreateRequest {
                        intent_id: &format!("named-intent:{suffix}"),
                        task_id: &format!("named-task:{suffix}"),
                        request_key: &key,
                        specification: name.as_str(),
                        now: &now,
                        retain_until: &retain,
                    };
                    if !recover_only {
                        authority.create_bound_root(
                            &identity,
                            &grants,
                            creator.as_ref(),
                            issuer.as_ref(),
                            generations.as_ref(),
                            &request.into_payload_request(),
                            &options,
                        )?;
                    }
                    authority.recover_create_with_options(
                        &identity,
                        &grants,
                        creator.instance(),
                        &key,
                        name.as_str(),
                        &options,
                    )
                })
                .await;
                return Some(named_create_recovery_response(
                    result.map_err(|_| ()),
                    &receipt_ref,
                    &cwd,
                    &warnings,
                ));
            }
            let catalog::Request::Create(catalog::Create::Create {
                on_complete,
                sender,
                settings,
                instance_ref,
                project_ref,
                model,
                reasoning_effort,
                service_tier,
                prompt,
                attachments,
                request_key,
            }) = request
            else {
                return None;
            };
            let Caller::Principal(principal) = identity.caller() else {
                return Some(CallToolResult::structured_error(
                    json!({"code":"unauthorized","effect":"none"}),
                ));
            };
            let instance = self.creator.instance().clone();
            let target = match serde_json::to_string(&instance) {
                Ok(v) => v,
                Err(_) => {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"invalid_instance","effect":"none"}),
                    ));
                }
            };
            if identity
                .authorize(
                    &self.grants,
                    &PrivateResource::Resource(format!("instance:{target}")),
                    Action::Write,
                )
                .is_err()
            {
                return Some(CallToolResult::structured_error(
                    json!({"code":"unauthorized","effect":"none"}),
                ));
            }
            if instance_ref != self.instance_ref {
                return Some(input_error(
                    "instance_mismatch",
                    "instance_ref",
                    "instance reference is not the configured target",
                    "the configured instance reference",
                    "Select the authorized instance reference from discovery and retry.",
                ));
            }
            let owner = self
                .owner
                .as_ref()
                .filter(|(id, _, _)| id == &principal.id.0);
            if project_ref.is_some() && !matches!(owner, Some((_, false, _))) {
                return Some(input_error(
                    "project_unsupported",
                    "project_ref",
                    "project-scoped create is unsupported",
                    "omit project_ref for an isolated root",
                    "Omit project_ref and retry, or select an application that supports project-scoped creation.",
                ));
            }
            if project_ref.as_ref().is_some_and(|p| {
                !std::path::Path::new(p).is_absolute()
                    || p.len() > 4096
                    || p.chars().any(char::is_control)
                    || p.split('/').any(|s| s == "..")
            }) {
                return Some(input_error(
                    "invalid_cwd",
                    "project_ref",
                    "invalid working directory",
                    "absolute target directory",
                    "Use an absolute existing path without traversal.",
                ));
            }
            let flat = crate::domain::turn_settings::TurnSettings {
                model,
                reasoning_effort,
                service_tier,
                output_schema: None,
            };
            let settings = settings.unwrap_or_default().overlay(&flat);
            let per_send = self.delivery.model_switch();
            let supported = settings.model.as_deref().is_none_or(|model| model_accepted(owner.is_some(), per_send, model));
            let (effective_model, model_warnings) = Self::settle_model(self.creator.as_ref(), supported, settings.model.as_deref());
            let settings = crate::domain::turn_settings::TurnSettings { model: effective_model, ..settings };
            let crate::domain::turn_settings::TurnSettings {
                model,
                reasoning_effort,
                service_tier,
                output_schema: _,
            } = settings.clone();
            let settings = (settings != Default::default()).then_some(settings);
            let at_create = owner.is_some_and(|(_, _, id)| crate::adapters::ahap_dispatch::manifest::caps(id).model_at_create);
            let delivery_settings = first_message_settings(settings.clone(), at_create);
            let admission = crate::mcp::transport::QUEUED_CREATE
                .try_with(Clone::clone)
                .ok();
            if reasoning_effort.as_deref().is_some_and(|s| {
                owner.is_none()
                    || !matches!(
                        s,
                        "none" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
                    )
            }) {
                return Some(input_error(
                    "invalid_reasoning_effort",
                    "reasoningEffort",
                    "unsupported reasoning effort",
                    "Codex reasoning effort",
                    "Choose a supported effort for the Codex owner.",
                ));
            }
            if service_tier
                .as_deref()
                .is_some_and(|s| owner.is_none() || !matches!(s, "normal" | "fast"))
            {
                return Some(input_error(
                    "invalid_service_tier",
                    "serviceTier",
                    "unsupported service tier",
                    "normal or fast",
                    "Choose a supported tier for the Codex owner.",
                ));
            }
            let options = super::super::CodexCreateOptions {
                name: None,
                cwd: project_ref,
                // Without an owner the model belongs to the first message, not to the empty session.
                model: model.filter(|_| owner.is_some()),
                reasoning_effort,
                service_tier,
            };
            if let Some(peer) = sender
                .as_ref()
                .filter(|peer| !crate::application::claude_web_parent::is_claude_web(peer))
                && !super::super::attribution::valid_parent(peer)
            {
                return Some(input_error(
                    "invalid_sender",
                    "sender",
                    "sender is not a usable parent address",
                    "host, harness and native session id of at most 128 characters each, 256 together, without control characters",
                    "Pass the parent's exact hostId, harness and nativeSessionId, or omit sender.",
                ));
            }
            let attachments = attachments.unwrap_or_default();
            if prompt.is_empty() && attachments.is_empty() {
                return Some(input_error(
                    "prompt_required",
                    "prompt",
                    "prompt is empty",
                    "prompt text or at least one attachment",
                    "Provide the intended prompt or an attachment and retry.",
                ));
            }
            if request_key.is_empty()
                || request_key.len() > 4096
                || request_key.chars().any(char::is_control)
            {
                return Some(input_error(
                    "request_key_invalid",
                    "request_key",
                    "request key is empty, too long, or contains control characters",
                    "a non-empty key of at most 4096 bytes without control characters",
                    "Provide a valid request key and retry.",
                ));
            }
            let suffix = match super::super::create_recovery::mcp_create_suffix(
                &principal.id,
                &instance,
                &request_key,
            ) {
                Ok(v) => v,
                Err(_) => {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"invalid_request","effect":"none"}),
                    ));
                }
            };
            let intent = format!("mcp-create-intent:{suffix}");
            let task = format!("mcp-create-lineage:{suffix}");
            let receipt_ref = intent.clone();
            let child = match delivery_identifiers(&principal.id, &instance, &request_key) {
                Ok((_, _, v)) => v,
                Err(_) => {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"invalid_request","effect":"none"}),
                    ));
                }
            };
            let authority = Arc::new(
                (*self.authority).clone().with_caller_session(
                    identity
                        .caller_session()
                        .cloned()
                        .or_else(|| self.authority.caller_session().cloned()),
                ),
            );
            let grants = self.grants.clone();
            let creator = self.creator.clone();
            let issuer = self.issuer.clone();
            let generations = self.generations.clone();
            let reader = self.reader.clone();
            let delivery = self.delivery.clone();
            let policy = self.policy.clone();
            let retain = self.retain_until.clone();
            let identity = identity.clone();
            let principal_id = principal.id.clone();
            use super::super::create_prompt::CreatePromptOutcome;
            let pending_reply = |task: String| {
                Some(CallToolResult::structured(with_warnings(
                    json!({"_herder_create_task":task,"state":"queued"}),
                    &model_warnings,
                )))
            };
            let pending = if let Some((admission, deadline)) = admission {
                let payload = match SendPayload::new(&prompt, &attachments) {
                    Ok(payload) => payload.with_settings(delivery_settings.as_ref()),
                    Err(reason) => {
                        return Some(CallToolResult::structured_error(json!(
                            Diagnostic::invalid_attachments(reason)
                        )));
                    }
                };
                let reservation = admission.reserve(
                    intent.clone(),
                    options.payload_hash(&instance, payload),
                    deadline.is_none(),
                    || {
                        authority.record_create_task(
                            &identity,
                            &grants,
                            &instance,
                            &child,
                            &intent,
                            &request_key,
                            payload,
                            &options,
                            CreatePromptOutcome::CreateQueued,
                            &model_warnings,
                        )
                    },
                );
                match reservation {
                    Ok((task, Some(reservation))) => Some((admission, task, reservation, deadline)),
                    Ok((task, None)) => return pending_reply(task),
                    Err("idempotency_conflict") => {
                        return Some(CallToolResult::structured_error(
                            json!({"code":"idempotency_conflict","effect":"none","retry":"forbidden"}),
                        ));
                    }
                    Err(code) => {
                        return Some(CallToolResult::structured_error(
                            json!({"code":code,"effect":"none"}),
                        ));
                    }
                }
            } else {
                None
            };
            let queued = pending.is_some();
            let inline = matches!(&pending, Some((_, _, _, Some(_))));
            let mut task_warnings = model_warnings.clone();
            let execute = move || {
                let payload = SendPayload::new(&prompt, &attachments)
                    .map_err(GateError::InvalidAttachments)?
                    .with_settings(delivery_settings.as_ref());
                let record = |outcome: CreatePromptOutcome, warnings: Vec<serde_json::Value>| loop {
                    let result = authority.record_create_task(
                        &identity,
                        &grants,
                        &instance,
                        &child,
                        &intent,
                        &request_key,
                        payload,
                        &options,
                        outcome.clone(),
                        &warnings,
                    );
                    if queued && matches!(result, Err(GateError::Busy)) {
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    } else {
                        break result.map(|id| (id, warnings));
                    }
                };
                let now = match super::super::mcp_deliver::utc_now() {
                    Ok(now) => now,
                    Err(_) if queued => {
                        return record(CreatePromptOutcome::CreateQueueFailed {
                            code: "clock_unavailable",
                            effect: "none",
                            reason: None,
                        }, task_warnings);
                    }
                    Err(_) => return Err(GateError::Unavailable),
                };
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| GateError::Unavailable)?;
                let outcome = match runtime.block_on(create_with_options(
                    &authority,
                    &identity,
                    &grants,
                    creator.as_ref(),
                    issuer.as_ref(),
                    generations.as_ref(),
                    reader.as_ref(),
                    delivery.as_ref(),
                    policy.as_ref(),
                    CreateRequest {
                        intent_id: &intent,
                        task_id: &task,
                        request_key: &request_key,
                        specification: payload,
                        now: &now,
                        retain_until: &retain,
                    },
                    &options,
                    on_complete == Some(catalog::OnComplete::None),
                    // Every sender is the parent; a claude.ai one keeps its
                    // explicit enrollment and is not the creator the scan notifies.
                    sender.as_ref(),
                )) {
                    Ok(outcome) => outcome,
                    Err(error) if queued => {
                        let (code, effect, reason) = match &error {
                            GateError::InvalidAttachments(reason) => {
                                ("invalid_attachments", "none", Some(*reason))
                            }
                            GateError::SettingsUnsupported => (
                                "turn_settings_unsupported",
                                "none",
                                Some("turn_settings_unsupported"),
                            ),
                            GateError::AttachmentsUnsupported(reason) => {
                                ("attachments_unsupported", "none", Some(*reason))
                            }
                            _ => ("create_outcome_unknown", "unknown", None),
                        };
                        let recorded = record(CreatePromptOutcome::CreateQueueFailed {
                            code, effect, reason,
                        }, task_warnings);
                        return if inline { Err(error) } else { recorded };
                    }
                    Err(error) => return Err(error),
                };
                if let super::super::create_prompt::CreatePromptOutcome::Admitted {
                    session,
                    receipt,
                    recovered,
                } = &outcome
                {
                    let opted_out = on_complete == Some(catalog::OnComplete::None);
                    let stored = (*recovered && !opted_out && sender.is_none())
                        .then(|| authority.read_attribution(&identity, &principal_id, &session.0).ok())
                        .flatten()
                        .flatten();
                    let callback_sender =
                        super::super::attribution::callback_target(opted_out, *recovered, sender.clone(), stored);
                    if let Some(sender) =
                        callback_sender.filter(crate::application::claude_web_parent::is_claude_web)
                    {
                        let callback = crate::application::claude_web_parent::CloudCompletion {
                            sender,
                            turn_id: receipt.native_id.clone(),
                            name: None,
                        };
                        let enrollment = authority.enroll_store(|mut writer| {
                            callback.enroll(&mut writer, session, &now)
                        });
                        task_warnings.extend(enrollment_warning(enrollment));
                    }
                }
                record(outcome, task_warnings)
            };
            let run = if let Some((_, task, reservation, Some(deadline))) = pending {
                // Keep the original slot and key until the worker records its receipt.
                let active = crate::mcp::transport::retain_admission();
                let worker = tokio::task::spawn_blocking(move || {
                    let _guards = (active, reservation);
                    execute()
                });
                match tokio::time::timeout_at(deadline, worker).await {
                    Ok(run) => run,
                    Err(_) => return pending_reply(task),
                }
            } else if let Some((admission, task, reservation, None)) = pending {
                tokio::spawn(async move {
                    let active = admission.acquire().await;
                    let _ = tokio::task::spawn_blocking(move || {
                        let _reservation = reservation;
                        let result = execute();
                        active.set_reason(if result.is_ok() {
                            "receipt_recorded"
                        } else {
                            "receipt_error"
                        });
                        result
                    })
                    .await;
                });
                return pending_reply(task);
            } else {
                tokio::task::spawn_blocking(execute).await
            };
            match run {
                Ok(Ok((id, warnings))) => Some(CallToolResult::structured(
                    with_warnings(json!({"_herder_create_task":id}), &warnings),
                )),
                Ok(Err(GateError::InvalidAttachments(reason))) => {
                    Some(CallToolResult::structured_error(json!(
                        Diagnostic::invalid_attachments(reason)
                    )))
                }
                Ok(Err(GateError::SettingsUnsupported)) => Some(CallToolResult::structured_error(
                    json!({"code":"turn_settings_unsupported","effect":"none"}),
                )),
                Ok(Err(GateError::AttachmentsUnsupported(reason))) => {
                    Some(CallToolResult::structured_error(json!(
                        Diagnostic::attachments_unsupported(reason)
                    )))
                }
                Ok(Err(GateError::IdempotencyConflict)) => Some(CallToolResult::structured_error(
                    json!({"code":"idempotency_conflict","effect":"none","retry":"forbidden"}),
                )),
                _ => Some(CallToolResult::structured_error(
                    serde_json::to_value(crate::error::Diagnostic::create_unknown(Some(
                        receipt_ref,
                    )))
                    .unwrap(),
                )),
            }
        })
    }
}

#[cfg(test)]
mod named_recovery_tests {
    use super::super::super::create_recovery::RecoveredCreate;
    use super::{GateError, named_create_recovery_response};
    use crate::domain::address::{InstanceRef, NodeRef, SessionAddress, SessionRef};

    #[test]
    fn named_recovery_table_classifies_outcomes_without_io() {
        let cases: Vec<(Result<Result<RecoveredCreate, GateError>, ()>, &str, &str)> = vec![
            (Ok(Ok(RecoveredCreate::Missing)), "create_outcome_unknown", ""),
            (
                Ok(Ok(RecoveredCreate::Created {
                    task_id: "task".to_string(),
                    session: SessionRef("session-ref".to_string()),
                    address: SessionAddress {
                        instance: InstanceRef {
                            node: NodeRef("node".to_string()),
                            instance_id: "instance".to_string(),
                        },
                        native_session_id: "native".to_string(),
                    },
                })),
                "",
                "created",
            ),
            (
                Ok(Ok(RecoveredCreate::DefinitelyNotSent {
                    task_id: "task".to_string(),
                    diagnostic: None,
                })),
                "create_not_sent",
                "",
            ),
            (
                Ok(Err(GateError::IdempotencyConflict)),
                "idempotency_conflict",
                "",
            ),
            (Ok(Err(GateError::Busy)), "scope_busy", ""),
            (Ok(Err(GateError::Store)), "create_outcome_unknown", ""),
            (Err(()), "create_outcome_unknown", ""),
        ];
        for (input, code, state) in cases {
            let observed = named_create_recovery_response(input, "named-intent:abc", "/tmp/cwd", &[])
                .structured_content
                .expect("structured body");
            assert_eq!(
                observed.get("code").and_then(|v| v.as_str()).unwrap_or(""),
                code
            );
            assert_eq!(
                observed.get("state").and_then(|v| v.as_str()).unwrap_or(""),
                state
            );
        }
    }
}
