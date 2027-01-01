use super::*;
use super::super::{
    callback_warning::{EnrollmentOperation, enrollment_warning},
    mcp_create::model_fallback::with_warnings,
};

impl<R, C> ApplicationPort for ScopedDeliverApplication<R, C>
where
    R: NativeSessionReader + Send + Sync + 'static,
    C: BoundedNativeHandoff + Send + Sync + 'static,
{
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if let catalog::Request::Deliver(catalog::Deliver::Receipt {
                session_ref,
                request_key,
                reconcile,
            }) = &request
            {
                if *reconcile
                    && !session_ref.starts_with("claude-web:")
                    && let Caller::Principal(principal) = identity.caller()
                {
                    let suffix = delivery_suffix(&principal.id.0, session_ref, request_key);
                    let reconciler =
                        ScopedReceiptReconciler::new(self.authority.clone(), self.reader.clone());
                    let (identity, grants, policy) =
                        (identity.clone(), self.grants.clone(), self.policy.clone());
                    let _ = tokio::task::spawn_blocking(move || {
                        reconciler.reconcile(
                            identity,
                            grants,
                            format!("mcp-delivery-task:{suffix}"),
                            policy,
                        );
                    })
                    .await;
                }
                return Some(
                    match self.read_receipt(identity, session_ref.clone(), request_key.clone()) {
                        Ok(value) => CallToolResult::structured(value),
                        Err(code) => {
                            CallToolResult::structured_error(json!({"code":code,"effect":"none"}))
                        }
                    },
                );
            }
            let catalog::Request::Deliver(catalog::Deliver::Session {
                settings,
                session_ref,
                message,
                attachments,
                mode,
                request_key,
                sender,
                expected_turn,
            }) = request
            else {
                return None;
            };
            let Caller::Principal(principal) = identity.caller() else {
                return Some(CallToolResult::structured_error(
                    json!({"code":"unauthorized","effect":"none"}),
                ));
            };
            let session = SessionRef(session_ref);
            if session.0.starts_with("claude-web:") {
                let Some(cloud_session) =
                    crate::application::claude_web_parent::cloud_wait_session(&session.0)
                else {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"invalid_cloud_session","effect":"none"}),
                    ));
                };
                let resource = PrivateResource::Resource(format!(
                    "instance:{}",
                    serde_json::to_string(&self.instance).expect("instance serializes")
                ));
                if identity
                    .authorize(&self.grants, &resource, Action::Write)
                    .is_err()
                {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"session_grant_required","effect":"none"}),
                    ));
                }
                let extras = attachments.as_ref().is_some_and(|items| !items.is_empty())
                    || settings.is_some()
                    || expected_turn.is_some();
                if !cloud_request_accepted(&message, &request_key, extras) {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"invalid_request","effect":"none"}),
                    ));
                }
                let authority = self.authority.clone();
                let principal = principal.id.0.clone();
                let cloud_session = cloud_session.to_owned();
                let run = tokio::task::spawn_blocking(move || {
                    let sender =
                        crate::application::browser_chat_parent::CloudCallbackSender::default();
                    cloud_delivery(
                        &authority,
                        &principal,
                        &cloud_session,
                        &message,
                        &request_key,
                        || sender.send_explicit(&cloud_session, &message, &request_key),
                    )
                })
                .await;
                return Some(match run {
                    Ok(Ok(status)) => {
                        let refusal = status["receipt"]["outcome"]
                            .as_str()
                            .filter(|code| crate::application::claude_web_parent::session_refused(code));
                        if let Some(code) = refusal {
                            CallToolResult::structured_error(json!({
                                "code":code,"effect":"none","receipt":status
                            }))
                        } else if status["finished"] == true {
                            CallToolResult::structured(
                                json!({"outcome":"delivered","receipt":status}),
                            )
                        } else {
                            CallToolResult::structured_error(json!({
                                "code":"delivery_retry_scheduled","effect":"unknown",
                                "retry_at":status["retry_at"],"receipt":status
                            }))
                        }
                    }
                    Ok(Err("delivery_state_unknown")) => CallToolResult::structured_error(
                        json!({"code":"delivery_state_unknown","effect":"unknown"}),
                    ),
                    Ok(Err(code)) => {
                        CallToolResult::structured_error(json!({"code":code,"effect":"none"}))
                    }
                    Err(_) => CallToolResult::structured_error(
                        json!({"code":"delivery_unavailable","effect":"unknown"}),
                    ),
                });
            }
            let mut effective_grants = self.grants.clone();
            if let Some(policy) = &self.policy {
                for (action, grant) in [
                    (
                        Action::Write,
                        policy.session_write_grant(&principal.id, &self.instance, &session),
                    ),
                    (
                        Action::Read,
                        policy.session_read_grant(&principal.id, &self.instance, &session),
                    ),
                ] {
                    if let Ok(Some(grant)) = grant
                        && grant.principal == principal.id
                        && grant.action == action
                        && grant.resource == PrivateResource::Session(session.clone())
                    {
                        effective_grants.push(grant);
                    }
                }
            }
            if [Action::Write, Action::Read].into_iter().any(|action| {
                identity
                    .authorize(
                        &effective_grants,
                        &PrivateResource::Session(session.clone()),
                        action,
                    )
                    .is_err()
            }) {
                return Some(CallToolResult::structured_error(
                    json!({"code":"session_grant_required","effect":"none"}),
                ));
            }
            let attachments = attachments.unwrap_or_default();
            if request_key.is_empty()
                || request_key.len() > 4096
                || request_key.chars().any(char::is_control)
                || (message.is_empty() && attachments.is_empty())
                || expected_turn.as_deref().is_some_and(|turn| {
                    mode != catalog::DeliveryMode::Current
                        || turn.is_empty()
                        || turn.len() > 4096
                        || turn.chars().any(char::is_control)
                })
            {
                return Some(CallToolResult::structured_error(
                    json!({"code":"invalid_request","effect":"none"}),
                ));
            }
            // The caller must not guess a transport mode. The adapter's live
            // capabilities choose a supported one; the configured mode is only
            // the preference used when the requested one is unsupported.
            let mode = match mode {
                catalog::DeliveryMode::Current => SendMode::Current,
                catalog::DeliveryMode::Queue => SendMode::Queue,
                catalog::DeliveryMode::Start => SendMode::Start,
            };
            let suffix = delivery_suffix(&principal.id.0, &session.0, &request_key);
            let intent_id = format!("mcp-delivery-intent:{suffix}");
            let task_id = format!("mcp-delivery-task:{suffix}");
            let now = match (self.delivery_clock)() {
                Ok(v) => v,
                Err(_) => {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"clock_unavailable","effect":"none"}),
                    ));
                }
            };
            let principal_id = principal.id.0.clone();
            let authority = self.authority.clone();
            let caller = self.authority.caller_session().cloned();
            let authority = std::sync::Arc::new((*authority).clone().with_caller_session(caller));
            let delivery_caller = self.authority.caller_session().cloned();
            let instance = self.instance.clone();
            let grants = effective_grants;
            let reader = self.reader.clone();
            let control = self.control.clone();
            let retain = self.retain_until.clone();
            let identity = identity.clone();
            let delivery_keys = self.delivery_keys.clone();
            let task_lookup = task_id.clone();
            let lookup_inside = task_lookup.clone();
            let run = tokio::task::spawn_blocking(move || {
                use rusqlite::OptionalExtension;
                let without_warning = |status| Ok((status, None));
                let (address, _) = authority.resolve_session(&identity, &grants, &session, &instance)?;
                let payload = SendPayload::new(&message, &attachments)
                    .map_err(GateError::InvalidAttachments)?.with_settings(settings.as_ref());
                let attachment_check = control.check_attachment_support(payload);
                let expected = dispatch_payload_binding_with_sender(
                    &DispatchPlan { target: address.clone(), mode, expected_turn: expected_turn.clone() },
                    payload, sender.as_ref(),
                );
                let alternatives: Vec<String> = [SendMode::Current, SendMode::Queue, SendMode::Start]
                    .into_iter()
                    .map(|mode| dispatch_payload_binding_with_sender(
                        &DispatchPlan { target: address.clone(), mode, expected_turn: expected_turn.clone() },
                        payload, sender.as_ref(),
                    ))
                    .collect();
                let conflicts = |stored: &str| drift::is_conflict(stored, &expected, &alternatives);
                let lookup = || -> Result<Option<String>, GateError> {
                    // A read of the durable ledger never needs the exclusive
                    // write gate. Contending for it here used to turn a
                    // successful delivery into a false unknown outcome.
                    let writer = authority.read_snapshot()?;
                    writer.connection().query_row(
                        "SELECT payload_hash FROM intents WHERE task_id=?1 AND principal=?2 AND target=?3 AND request_key=?4",
                        rusqlite::params![lookup_inside, principal_id, session.0, request_key], |r| r.get(0),
                    ).optional().map_err(|_| GateError::Store)
                };
                let recorded = lookup()?;
                if DeliveryKeyRegistry::applies(&request_key) {
                    let Some(registry)=delivery_keys.as_ref() else {return without_warning("registry_unavailable")};
                    let binding = if attachment_check.is_ok() {
                        registry.reserve(&principal_id, &session.0, &address, &request_key, &expected)
                    } else {
                        // Read an old reservation after a capability change. A fresh
                        // unsupported request must never consume the key.
                        match registry.lookup(&principal_id, &session.0, &address, &request_key) {
                            Ok(Some(binding)) if conflicts(&binding.payload_hash) => return without_warning("conflict"),
                            Ok(None) if recorded.is_some() => return without_warning("registry_unavailable"),
                            Ok(_) => Ok(()),
                            Err(error) => Err(error),
                        }
                    };
                    if let Err(error)=binding {
                        return without_warning(if error.kind()==std::io::ErrorKind::AlreadyExists {"conflict"}else{"registry_unavailable"});
                    }
                }
                match recorded {
                    Some(hash) if conflicts(&hash) => return without_warning("conflict"),
                    Some(_) => return without_warning(if authority.get_delivery_task(&identity,&grants,&lookup_inside)?.is_some(){"task"}else{"unknown"}),
                    None=>(),
                }
                attachment_check?;
                // Native reads/replays above remain available. Every fresh MCP
                // handoff is machine-originated, regardless of caller metadata.
                let migration = match authority.migration_decision(&instance,Some(&address.native_session_id),Some(&request_key)) {
                    Ok(value) => value,
                    Err(_) => return without_warning("migration_unavailable"),
                };
                if migration.blocked { return without_warning("migration_quarantined"); }
                let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_|GateError::Unavailable)?;
                let fenced = KeyBoundHandoff {
                    inner: control.as_ref(), registry: delivery_keys.as_deref(), principal: &principal_id,
                    session: &session.0, request_key: &request_key, sender: sender.as_ref(),
                };
                let request = DeliverRequest {
                    session: &session, intent_id: &intent_id, task_id: &task_id, request_key: &request_key,
                    message: payload, sender: sender.as_ref(), command: SendCommand { mode },
                    now: &now, retain_until: &retain,
                };
                let result = runtime.block_on(deliver_scoped(
                    &authority, &instance, &identity, &grants, reader.as_ref(), &fenced,
                    expected_turn.as_deref(), request,
                ));
                let mut warning = None;
                if let Ok(crate::application::reconcile::DurableDispatch::Admitted(receipt)) = &result {
                    let _ = authority.record_first_delivery(&session.0, delivery_caller.as_ref());
                    if let Some(parent) = sender.as_ref().filter(|peer| crate::application::claude_web_parent::is_claude_web(peer)) {
                        let callback = crate::application::claude_web_parent::CloudCompletion {
                            sender: parent.clone(), turn_id: receipt.native_id.clone(), name: None,
                        };
                        let enrollment = authority.enroll_store(|mut writer| callback.enroll(&mut writer, &session, &now));
                        warning = enrollment_warning(enrollment, EnrollmentOperation::Deliver);
                    }
                }
                // Native admission is authoritative even when resolution or mode
                // negotiation changed the exact dispatch hash during delivery.
                if matches!(
                    result,
                    Ok(crate::application::reconcile::DurableDispatch::Admitted(_) | crate::application::reconcile::DurableDispatch::TurnFailed {..})
                ) {
                    return Ok(("task", warning));
                }
                if let Ok(dispatch) = &result
                    && let Some(reason) = super::super::blocked_reason::refusal(dispatch)
                {
                    return without_warning(reason);
                }
                // Otherwise the durable intent is the reconciliation surface. The
                // hash of a send into a running turn covers that turn, which the
                // caller did not name: a sure refusal of this very send is not a
                // conflict, and calling it one loses the letter.
                let refused = matches!(result, Ok(crate::application::reconcile::DurableDispatch::DefinitelyNotSent(_)));
                match lookup()? {
                    Some(hash) if !refused && conflicts(&hash) => without_warning("conflict"),
                    Some(_) => without_warning(if authority
                        .get_delivery_task(&identity, &grants, &lookup_inside)?
                        .is_some()
                    {
                        "task"
                    } else {
                        "unknown"
                    }),
                    None => without_warning(match result {
                        Err(crate::application::target::TargetError::Busy) => "busy",
                        Err(crate::application::target::TargetError::Store) => "unknown",
                        Ok(crate::application::reconcile::DurableDispatch::DefinitelyNotSent(_)) => {
                            "refused:not_sent"
                        }
                        Err(error) => {
                            crate::application::log_queue::line(format!("[deliver {}] refused: {error:?}", session.0));
                            refusal_reason(&error)
                        }
                        Ok(other) => super::super::blocked_reason::log_blocked(&session.0, &other),
                    }),
                }
            }).await;
            match run {
                Ok(Ok(("task", warning))) => Some(CallToolResult::structured(
                    with_warnings(json!({"_herder_delivery_task":task_lookup}), warning.as_slice()),
                )),
                Ok(Ok(("conflict", _))) => Some(CallToolResult::structured_error(
                    json!({"code":"idempotency_conflict","effect":"unknown","retry":"forbidden"}),
                )),
                Ok(Ok(("blocked", _))) => Some(CallToolResult::structured_error(
                    json!({"code":"delivery_blocked","effect":"none"}),
                )),
                Ok(Ok((refused, _))) if refused.starts_with("refused:") => {
                    Some(CallToolResult::structured_error(json!({
                        "code": "delivery_refused",
                        "effect": "none",
                        "reason": &refused["refused:".len()..],
                    })))
                }
                Ok(Ok(("migration_quarantined", _))) => Some(CallToolResult::structured_error(
                    json!({"code":"legacy_migration_quarantined","effect":"none"}),
                )),
                Ok(Ok(("migration_unavailable", _))) => Some(CallToolResult::structured_error(
                    json!({"code":"legacy_migration_unavailable","effect":"none"}),
                )),
                Ok(Ok(("registry_unavailable", _))) => Some(CallToolResult::structured_error(
                    json!({"code":"canonical_key_registry_unavailable","effect":"none"}),
                )),
                // The canonical gate was held by another operation. Nothing was
                // submitted, so the same request key stays safe to retry.
                Ok(Ok(("busy", _))) | Ok(Err(GateError::Busy)) => Some(
                    CallToolResult::structured_error(json!(Diagnostic::scope_busy())),
                ),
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
                // The operation may already have reached the native adapter.
                // Name the durable receipt so the caller reconciles instead of
                // resubmitting a message that may already be delivered.
                _ => Some(CallToolResult::structured_error(
                    serde_json::to_value(crate::error::Diagnostic::outcome_unknown(Some(
                        task_lookup.clone(),
                    )))
                    .unwrap(),
                )),
            }
        })
    }
}
