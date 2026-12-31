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

use super::super::callback_warning::{EnrollmentOperation, enrollment_warning};

mod named_recovery;
use named_recovery::named_create_recovery_response;

#[path = "port/decide.rs"]
mod decide;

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
                let target_valid = decide::named_target_valid(
                    instance_ref == &self.instance_ref,
                    self.named_cwd.as_deref().is_none_or(|path| path == std::path::Path::new(cwd)),
                    name,
                    cwd,
                );
                if !target_valid {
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
                    parent: None,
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
                    use crate::application::target::CreateResult;
                    let created = decide::should_attempt_named_create(recover_only).then(|| authority.create_bound_root(
                        &identity,
                        &grants,
                        creator.as_ref(),
                        issuer.as_ref(),
                        generations.as_ref(),
                        &request.into_payload_request(),
                        &options,
                    )).transpose()?;
                    // A refusal before the durable intent leaves no record to recover it from.
                    if let Some(CreateResult::DefinitelyNotSent { reason }) = &created {
                        return Ok(super::super::create_recovery::RecoveredCreate::DefinitelyNotSent {
                            task_id: String::new(),
                            diagnostic: Some(json!({"reason": reason}).to_string()),
                        });
                    }
                    if let Some(CreateResult::Created(session)) = created {
                        // Who asked: a workflow or the owner in the web panel. Attribution only.
                        let _ = authority.record_attribution(
                            &session.0,
                            authority.caller_session(),
                            None,
                            Some(super::super::attribution::named_create_label(&name)),
                            false,
                        );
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
                parent,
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
            if !decide::project_ref_supported(project_ref.is_some(), matches!(owner, Some((_, false, _)))) {
                return Some(input_error(
                    "project_unsupported",
                    "project_ref",
                    "project-scoped create is unsupported",
                    "omit project_ref for an isolated root",
                    "Omit project_ref and retry, or select an application that supports project-scoped creation.",
                ));
            }
            if project_ref.as_deref().is_some_and(decide::invalid_project_ref) {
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
            match super::helpers::reasoning_effort_refusal(owner.is_some(), reasoning_effort.as_deref()) {
                None => {}
                Some(super::helpers::EffortRefusal::InstanceTakesNoEffort) => {
                    return Some(super::helpers::effort_without_owner_error());
                }
                Some(super::helpers::EffortRefusal::Unknown) => {
                    return Some(super::helpers::unknown_effort_error());
                }
            }
            if !decide::valid_service_tier(owner.is_some(), service_tier.as_deref()) {
                return Some(input_error(
                    "invalid_service_tier",
                    "serviceTier",
                    "unsupported service tier",
                    "normal or fast",
                    "Choose a supported tier for the Codex owner.",
                ));
            }
            if !decide::child_create_supported(parent.is_some(), self.creator.supports_child_create()) {
                return Some(CallToolResult::structured_error(json!({"effect":"none","code":"parent_unsupported",
                    "reason":"This adapter cannot create a chat inside another session"})));
            }
            if !decide::child_prompt_supported(parent.is_some(), attachments.as_ref().is_some_and(|a| !a.is_empty()), &prompt) {
                return Some(CallToolResult::structured_error(json!({"effect":"none","code":"child_requires_text_only"})));
            }
            let options = super::super::CodexCreateOptions {
                parent,
                name: None,
                cwd: project_ref,
                // Without an owner the model belongs to the first message, not to the empty session.
                model: model.filter(|_| owner.is_some()),
                reasoning_effort,
                service_tier,
            };
            if sender.as_ref().is_some_and(|peer| !decide::sender_supported(
                crate::application::claude_web_parent::is_claude_web(peer),
                super::super::attribution::valid_parent(peer),
            )) {
                return Some(input_error(
                    "invalid_sender",
                    "sender",
                    "sender is not a usable parent address",
                    "host, harness and native session id of at most 128 characters each, 256 together, without control characters",
                    "Pass the parent's exact hostId, harness and nativeSessionId, or omit sender.",
                ));
            }
            let attachments = attachments.unwrap_or_default();
            if !decide::prompt_present(&prompt, !attachments.is_empty()) {
                return Some(input_error(
                    "prompt_required",
                    "prompt",
                    "prompt is empty",
                    "prompt text or at least one attachment",
                    "Provide the intended prompt or an attachment and retry.",
                ));
            }
            if !decide::valid_request_key(&request_key) {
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
                    decide::queue_waits_for_slot(deadline.is_some()),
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
                    Err(code) => return Some(match decide::admission_failure(code) {
                        decide::AdmissionFailure::IdempotencyConflict => CallToolResult::structured_error(
                            json!({"code":"idempotency_conflict","effect":"none","retry":"forbidden"}),
                        ),
                        decide::AdmissionFailure::Unavailable => CallToolResult::structured_error(
                            json!({"code":code,"effect":"none"}),
                        ),
                    }),
                }
            } else {
                None
            };
            let execution_path = decide::execution_path(
                pending.is_some(),
                pending.as_ref().is_some_and(|(_, _, _, deadline)| deadline.is_some()),
            );
            let queued = execution_path != decide::ExecutionPath::Synchronous;
            let inline = execution_path == decide::ExecutionPath::DeadlineBound;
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
                    decide::opted_out(on_complete.as_ref()),
                    // Every sender is the parent; a claude.ai one keeps its
                    // explicit enrollment and is not the creator the scan notifies.
                    sender.as_ref(),
                )) {
                    Ok(outcome) => outcome,
                    Err(error) if queued => {
                        let (code, effect, reason) = decide::queued_failure(&error);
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
                    let opted_out = decide::opted_out(on_complete.as_ref());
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
                        task_warnings.extend(enrollment_warning(enrollment, EnrollmentOperation::Create));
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
                Ok(Err(GateError::SettingsUnsupported(body))) => Some(CallToolResult::structured_error(body)),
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
mod named_recovery_tests;
